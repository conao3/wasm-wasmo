// Package wasmo runs a stateful AWS mock inside the test process for AWS SDK
// for Go v2, backed by a single WebAssembly module executed with wazero
// (pure Go, CGO_ENABLED=0).
//
// Call [New] to create an isolated [Mock], pass [Mock.Config] to any AWS SDK
// for Go v2 service client, bind Go callbacks to Lambda functions with
// [Mock.RegisterFunction], send unsigned raw HTTP requests (such as API
// Gateway execute-api calls or presigned S3 URLs) through [Mock.Do], move the
// mock's clock with [Mock.Advance] and [Mock.SetTime], drop all state with
// [Mock.Reset], and release the instance with [Mock.Close]. SigV4 signatures are not
// cryptographically verified because traffic never leaves the test process;
// requests are routed from the credential scope and request headers.
package wasmo

import (
	"bytes"
	"context"
	"crypto/rand"
	_ "embed"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"strings"
	"sync"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/credentials"
	"github.com/tetratelabs/wazero"
	"github.com/tetratelabs/wazero/api"
)

//go:embed wasmo.wasm
var wasmBinary []byte

const endpoint = "http://wasmo.local"

var errClosed = errors.New("wasmo: mock is closed")

type engine struct {
	runtime  wazero.Runtime
	compiled wazero.CompiledModule
}

var (
	engineOnce sync.Once
	sharedEng  *engine
	engineErr  error
)

func loadEngine(ctx context.Context) (*engine, error) {
	engineOnce.Do(func() {
		rt := wazero.NewRuntime(ctx)
		_, err := rt.NewHostModuleBuilder("wasmo").
			NewFunctionBuilder().WithFunc(func(ctx context.Context) float64 {
			now := time.Now()
			if c, ok := ctx.Value(hostCallKey{}).(*hostCall); ok {
				now = now.Add(c.clockOffset)
			}
			return float64(now.UnixMicro()) / 1e3
		}).Export("now_ms").
			NewFunctionBuilder().WithFunc(func(_ context.Context, m api.Module, ptr, length uint32) {
			buf, ok := m.Memory().Read(ptr, length)
			if !ok {
				panic("wasmo: random_fill out of range")
			}
			if _, err := rand.Read(buf); err != nil {
				panic(err)
			}
		}).Export("random_fill").
			NewFunctionBuilder().WithFunc(func(ctx context.Context, m api.Module, metaPtr, metaLen, payloadPtr, payloadLen uint32) {
			c, ok := ctx.Value(hostCallKey{}).(*hostCall)
			if !ok {
				panic("wasmo: invoke outside a request")
			}
			meta, ok1 := m.Memory().Read(metaPtr, metaLen)
			payload, ok2 := m.Memory().Read(payloadPtr, payloadLen)
			if !ok1 || !ok2 {
				panic("wasmo: invoke out of range")
			}
			*c.pending = append(*c.pending, invocation{meta: append([]byte(nil), meta...), payload: append([]byte(nil), payload...)})
		}).Export("invoke").
			Instantiate(ctx)
		if err != nil {
			engineErr = err
			return
		}
		compiled, err := rt.CompileModule(ctx, wasmBinary)
		if err != nil {
			engineErr = err
			return
		}
		sharedEng = &engine{runtime: rt, compiled: compiled}
	})
	return sharedEng, engineErr
}

// Mock is an isolated in-process AWS. It implements aws.HTTPClient.
type Mock struct {
	mu         sync.Mutex
	module     api.Module
	alloc      api.Function
	free       api.Function
	handle     api.Function
	complete   api.Function
	closed     bool
	poisoned   error
	generation uint64
	// clockOffset is what Advance and SetTime add to the wall clock.
	clockOffset time.Duration

	fnMu      sync.Mutex
	functions map[string]Handler
}

// New starts a Mock with empty state.
func New(ctx context.Context) (*Mock, error) {
	eng, err := loadEngine(ctx)
	if err != nil {
		return nil, err
	}
	mod, err := eng.runtime.InstantiateModule(ctx, eng.compiled, wazero.NewModuleConfig().WithName(""))
	if err != nil {
		return nil, err
	}
	m := &Mock{}
	m.use(mod)
	return m, nil
}

func (m *Mock) use(mod api.Module) {
	m.module = mod
	m.alloc = mod.ExportedFunction("wasmo_alloc")
	m.free = mod.ExportedFunction("wasmo_free")
	m.handle = mod.ExportedFunction("wasmo_handle")
	m.complete = mod.ExportedFunction("wasmo_complete")
}

// Reset drops all state and returns the clock to the wall clock. Existing
// clients and registered functions keep working against the empty state. A
// request that is still running a Lambda handler fails, and Reset fails after
// Close.
func (m *Mock) Reset(ctx context.Context) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.closed {
		return errClosed
	}
	eng, err := loadEngine(ctx)
	if err != nil {
		return err
	}
	mod, err := eng.runtime.InstantiateModule(ctx, eng.compiled, wazero.NewModuleConfig().WithName(""))
	if err != nil {
		return err
	}
	old := m.module
	m.use(mod)
	m.generation++
	m.poisoned = nil
	m.clockOffset = 0
	return old.Close(ctx)
}

// Advance moves the mock's clock by d, so visibility timeouts, TTLs, and
// schedules that depend on time pass without waiting. The clock keeps ticking
// from there. It fails after Close.
func (m *Mock) Advance(d time.Duration) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.closed {
		return errClosed
	}
	m.clockOffset += d
	return nil
}

// SetTime sets the mock's clock to t. The clock keeps ticking from there. It
// fails after Close.
func (m *Mock) SetTime(t time.Time) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.closed {
		return errClosed
	}
	m.clockOffset = time.Until(t)
	return nil
}

// Close releases the WebAssembly instance.
func (m *Mock) Close(ctx context.Context) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.closed {
		return nil
	}
	m.closed = true
	m.generation++
	mod := m.module
	m.module = nil
	m.alloc = nil
	m.free = nil
	m.handle = nil
	m.complete = nil
	if mod == nil {
		return nil
	}
	return mod.Close(ctx)
}

// Config returns an aws.Config whose clients talk to this Mock.
func (m *Mock) Config() aws.Config {
	return aws.Config{
		Region:       "us-east-1",
		Credentials:  credentials.NewStaticCredentialsProvider("test", "test", ""),
		HTTPClient:   m,
		BaseEndpoint: aws.String(endpoint),
	}
}

type requestMeta struct {
	Method  string      `json:"method"`
	URL     string      `json:"url"`
	Headers [][2]string `json:"headers"`
}

type responseMeta struct {
	Await   string      `json:"await"`
	Status  int         `json:"status"`
	Headers [][2]string `json:"headers"`
}

func (m *Mock) put(ctx context.Context, data []byte) (uint32, error) {
	res, err := m.alloc.Call(ctx, uint64(len(data)))
	if err != nil {
		m.poisoned = err
		return 0, err
	}
	ptr := uint32(res[0])
	if len(data) > 0 && !m.module.Memory().Write(ptr, data) {
		if m.free != nil {
			_, _ = m.free.Call(ctx, uint64(ptr), uint64(len(data)))
		}
		werr := fmt.Errorf("wasmo: write out of range")
		m.poisoned = werr
		return 0, werr
	}
	return ptr, nil
}

// Do sends one HTTP request to the mock.
func (m *Mock) Do(r *http.Request) (*http.Response, error) {
	var body []byte
	if r.Body != nil {
		defer r.Body.Close()
		var err error
		if body, err = io.ReadAll(r.Body); err != nil {
			return nil, err
		}
	}
	headers := [][2]string{{"host", r.URL.Host}}
	for k, vs := range r.Header {
		headers = append(headers, [2]string{strings.ToLower(k), strings.Join(vs, ",")})
	}
	meta, err := json.Marshal(requestMeta{Method: r.Method, URL: r.URL.String(), Headers: headers})
	if err != nil {
		return nil, err
	}

	res, respBody, err := m.exchange(r.Context(), meta, body)
	if err != nil {
		return nil, err
	}
	h := http.Header{}
	for _, kv := range res.Headers {
		h.Add(kv[0], kv[1])
	}
	return &http.Response{
		StatusCode:    res.Status,
		Status:        fmt.Sprintf("%d %s", res.Status, http.StatusText(res.Status)),
		Header:        h,
		Body:          io.NopCloser(bytes.NewReader(respBody)),
		ContentLength: int64(len(respBody)),
		Request:       r,
	}, nil
}

func decodeFrame(frame []byte) (*responseMeta, []byte, error) {
	if len(frame) < 4 {
		return nil, nil, fmt.Errorf("wasmo: truncated response frame")
	}
	metaLen := binary.BigEndian.Uint32(frame[:4])
	if uint64(len(frame)) < 4+uint64(metaLen) {
		return nil, nil, fmt.Errorf("wasmo: response meta length out of bounds")
	}
	var res responseMeta
	if err := json.Unmarshal(frame[4:4+metaLen], &res); err != nil {
		return nil, nil, fmt.Errorf("wasmo: decode response meta: %w", err)
	}
	return &res, frame[4+metaLen:], nil
}

func (m *Mock) abortPending(gen uint64, awaiting string, current *invocation, rest []invocation) {
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.closed || m.poisoned != nil || m.generation != gen {
		return
	}
	empty := ""
	failOne := func(inv invocation) {
		var im invocationMeta
		if json.Unmarshal(inv.meta, &im) != nil || im.ID == "" {
			return
		}
		rm, err := json.Marshal(resultMeta{
			ID:         im.ID,
			Registered: true,
			Await:      &empty,
			Error:      &functionError{Type: "Aborted", Message: "invocation aborted"},
		})
		if err != nil {
			return
		}
		var ignored []invocation
		_, _ = m.roundtrip(context.Background(), m.complete, &ignored, rm, nil)
	}
	if current != nil {
		failOne(*current)
	}
	for _, inv := range rest {
		failOne(inv)
	}
	if awaiting != "" {
		cm, err := json.Marshal(resultMeta{
			Registered:  true,
			Await:       &empty,
			CancelAwait: awaiting,
		})
		if err == nil {
			var ignored []invocation
			_, _ = m.roundtrip(context.Background(), m.complete, &ignored, cm, nil)
		}
	}
}

// exchange calls handle and then runs every Lambda invocation the module
// announces, outside the lock, answering each with wasmo_complete until the
// response no longer waits for one.
func (m *Mock) exchange(ctx context.Context, meta, body []byte) (*responseMeta, []byte, error) {
	var pending []invocation
	m.mu.Lock()
	gen := m.generation
	frame, err := m.roundtrip(ctx, m.handle, &pending, meta, body)
	m.mu.Unlock()
	if err != nil {
		return nil, nil, err
	}
	res, respBody, err := decodeFrame(frame)
	if err != nil {
		return nil, nil, err
	}
	awaiting := res.Await
	completed := false
	var active *invocation
	defer func() {
		if !completed {
			m.abortPending(gen, awaiting, active, pending)
		}
	}()
	for len(pending) > 0 {
		inv := pending[0]
		pending = pending[1:]
		active = &inv
		resObj, payload, err := m.run(ctx, inv)
		if err != nil {
			return nil, nil, err
		}
		active = nil
		resObj.Await = &awaiting
		resMeta, err := json.Marshal(resObj)
		if err != nil {
			return nil, nil, err
		}
		m.mu.Lock()
		if m.closed {
			m.mu.Unlock()
			return nil, nil, errClosed
		}
		if m.generation != gen {
			m.mu.Unlock()
			return nil, nil, fmt.Errorf("wasmo: mock was reset during invocation")
		}
		f, err := m.roundtrip(ctx, m.complete, &pending, resMeta, payload)
		m.mu.Unlock()
		if err != nil {
			return nil, nil, err
		}
		if f != nil {
			res, respBody, err = decodeFrame(f)
			if err != nil {
				return nil, nil, err
			}
			awaiting = res.Await
		}
	}
	if awaiting != "" {
		pollMeta, err := json.Marshal(resultMeta{
			Registered:  true,
			Await:       &awaiting,
			CancelAwait: awaiting,
		})
		if err != nil {
			return nil, nil, err
		}
		m.mu.Lock()
		if m.closed {
			m.mu.Unlock()
			return nil, nil, errClosed
		}
		if m.generation != gen {
			m.mu.Unlock()
			return nil, nil, fmt.Errorf("wasmo: mock was reset during invocation")
		}
		f, err := m.roundtrip(ctx, m.complete, &pending, pollMeta, nil)
		m.mu.Unlock()
		completed = true
		if err != nil {
			return nil, nil, err
		}
		if f != nil {
			res, respBody, err = decodeFrame(f)
			if err != nil {
				return nil, nil, err
			}
			if res.Await == "" {
				return res, respBody, nil
			}
			awaiting = res.Await
		}
		return nil, nil, fmt.Errorf("wasmo: invocation %s was never answered", awaiting)
	}
	completed = true
	return res, respBody, nil
}

func (m *Mock) roundtrip(ctx context.Context, fn api.Function, pending *[]invocation, meta, body []byte) ([]byte, error) {
	if m.closed {
		return nil, errClosed
	}
	if m.poisoned != nil {
		return nil, fmt.Errorf("wasmo: instance poisoned by previous trap: %w", m.poisoned)
	}
	metaPtr, err := m.put(ctx, meta)
	if err != nil {
		return nil, err
	}
	bodyPtr, err := m.put(ctx, body)
	if err != nil {
		if m.free != nil {
			_, _ = m.free.Call(ctx, uint64(metaPtr), uint64(len(meta)))
		}
		return nil, err
	}
	res, err := fn.Call(context.WithValue(ctx, hostCallKey{}, &hostCall{pending: pending, clockOffset: m.clockOffset}), uint64(metaPtr), uint64(len(meta)), uint64(bodyPtr), uint64(len(body)))
	if err != nil {
		m.poisoned = err
		return nil, err
	}
	if res[0] == 0 {
		return nil, nil
	}
	ptr, length := uint32(res[0]>>32), uint32(res[0])
	out, ok := m.module.Memory().Read(ptr, length)
	if !ok {
		rerr := fmt.Errorf("wasmo: response out of range")
		m.poisoned = rerr
		return nil, rerr
	}
	frame := append([]byte(nil), out...)
	if _, err := m.free.Call(ctx, uint64(ptr), uint64(length)); err != nil {
		m.poisoned = err
		return nil, err
	}
	return frame, nil
}
