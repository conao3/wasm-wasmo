package wasmo

import (
	"bytes"
	"compress/gzip"
	"context"
	"io"
	"net/http"
	"strings"
	"testing"
)

func TestWasmRequestFrames(t *testing.T) {
	ctx := context.Background()
	mock, err := New(ctx)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = mock.Close(ctx) })

	// This deliberately crosses the real module boundary with invalid UTF-8
	// in the JSON metadata, then reuses the instance for valid requests.
	meta := []byte("{\"method\":\"\xff\",\"url\":\"http://wasmo.local\",\"headers\":[]}")
	res, body, err := mock.exchange(ctx, meta, nil)
	if err != nil {
		t.Fatal(err)
	}
	if res.Status != http.StatusBadRequest || !strings.Contains(string(body), "invalid request meta") {
		t.Fatalf("invalid metadata: status=%d body=%q", res.Status, body)
	}

	// No slash before the query: the SigV4 credential must still reach the
	// router, and the signed root request must use the S3 XML protocol.
	req, err := http.NewRequestWithContext(ctx, http.MethodGet,
		"http://wasmo.local?X-Amz-Credential=test%2F20260101%2Fus-east-1%2Fs3%2Faws4_request", nil)
	if err != nil {
		t.Fatal(err)
	}
	reply, err := mock.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	defer reply.Body.Close()
	if mime := reply.Header.Get("Content-Type"); reply.StatusCode != http.StatusOK || !strings.Contains(mime, "xml") {
		t.Fatalf("root query: status=%d content-type=%q", reply.StatusCode, mime)
	}
}

func TestWasmZeroByteBuffersAndEmptyFrames(t *testing.T) {
	ctx := context.Background()
	mock, err := New(ctx)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = mock.Close(ctx) })

	// Direct 0-byte alloc/free across the Wasm FFI boundary must never trap.
	mock.mu.Lock()
	ptr, err := mock.put(ctx, nil)
	if err == nil {
		_, err = mock.free.Call(ctx, uint64(ptr), 0)
	}
	mock.mu.Unlock()
	if err != nil {
		t.Fatalf("0-byte alloc/free failed: %v", err)
	}

	// Empty metadata slice (0 bytes) must return a clean 400 response without poisoning.
	res, body, err := mock.exchange(ctx, []byte{}, []byte{})
	if err != nil {
		t.Fatalf("empty meta exchange error: %v", err)
	}
	if res.Status != http.StatusBadRequest || !strings.Contains(string(body), "invalid request meta") {
		t.Fatalf("empty meta: status=%d body=%q", res.Status, body)
	}

	// Instance must remain healthy for subsequent empty-body requests.
	validMeta := []byte(`{"method":"GET","url":"http://wasmo.local?X-Amz-Credential=test%2F20260101%2Fus-east-1%2Fs3%2Faws4_request","headers":[["host","wasmo.local"]]}`)
	res, _, err = mock.exchange(ctx, validMeta, []byte{})
	if err != nil {
		t.Fatalf("follow-up exchange error: %v", err)
	}
	if res.Status != http.StatusOK {
		t.Fatalf("follow-up status = %d, want 200", res.Status)
	}
}

func TestWasm32HugePaginationLimits(t *testing.T) {
	ctx := context.Background()
	mock, err := New(ctx)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = mock.Close(ctx) })

	rpcCall := func(service, contentType, target, payload string) (int, string) {
		t.Helper()
		req, err := http.NewRequestWithContext(ctx, http.MethodPost, "http://wasmo.local/", strings.NewReader(payload))
		if err != nil {
			t.Fatal(err)
		}
		req.Header.Set("Authorization", "AWS4-HMAC-SHA256 Credential=test/20260101/us-east-1/"+service+"/aws4_request, SignedHeaders=host, Signature=x")
		req.Header.Set("Content-Type", contentType)
		req.Header.Set("X-Amz-Target", target)
		resp, err := mock.Do(req)
		if err != nil {
			t.Fatal(err)
		}
		defer resp.Body.Close()
		b, err := io.ReadAll(resp.Body)
		if err != nil {
			t.Fatal(err)
		}
		return resp.StatusCode, string(b)
	}

	status, out := rpcCall("dynamodb", "application/x-amz-json-1.0", "DynamoDB_20120810.CreateTable",
		`{"TableName":"items","AttributeDefinitions":[{"AttributeName":"id","AttributeType":"S"}],"KeySchema":[{"AttributeName":"id","KeyType":"HASH"}],"BillingMode":"PAY_PER_REQUEST"}`)
	if status != http.StatusOK {
		t.Fatalf("CreateTable: status=%d body=%s", status, out)
	}
	for _, itemID := range []string{"item-1", "item-2"} {
		status, out = rpcCall("dynamodb", "application/x-amz-json-1.0", "DynamoDB_20120810.PutItem",
			`{"TableName":"items","Item":{"id":{"S":"`+itemID+`"}}}`)
		if status != http.StatusOK {
			t.Fatalf("PutItem(%s): status=%d body=%s", itemID, status, out)
		}
	}

	// Limit = 4294967295 (u32::MAX) and 4294967297 (u32::MAX + 2) must not
	// overflow or truncate to 1 on 32-bit wasm32 usize.
	for _, rawLimit := range []string{"4294967295", "4294967297"} {
		status, out = rpcCall("dynamodb", "application/x-amz-json-1.0", "DynamoDB_20120810.Scan",
			`{"TableName":"items","Limit":`+rawLimit+`}`)
		if status != http.StatusOK {
			t.Fatalf("Scan(Limit=%s): status=%d body=%s", rawLimit, status, out)
		}
		if !strings.Contains(out, `"item-1"`) || !strings.Contains(out, `"item-2"`) {
			t.Fatalf("Scan(Limit=%s) truncated items: %s", rawLimit, out)
		}
	}

	// SQS ListQueues with start=1 (NextToken="MQ==") + MaxResults=u32::MAX / u32::MAX+2
	// exercises 32-bit start.saturating_add(limit) without wrapping or truncating.
	for _, qName := range []string{"q-1", "q-2", "q-3"} {
		status, out = rpcCall("sqs", "application/x-amz-json-1.0", "AmazonSQS.CreateQueue",
			`{"QueueName":"`+qName+`"}`)
		if status != http.StatusOK {
			t.Fatalf("CreateQueue(%s): status=%d body=%s", qName, status, out)
		}
	}
	for _, rawMax := range []string{"4294967295", "4294967297"} {
		status, out = rpcCall("sqs", "application/x-amz-json-1.0", "AmazonSQS.ListQueues",
			`{"NextToken":"MQ==","MaxResults":`+rawMax+`}`)
		if status != http.StatusOK {
			t.Fatalf("ListQueues(MaxResults=%s): status=%d body=%s", rawMax, status, out)
		}
		if !strings.Contains(out, "/q-2") || !strings.Contains(out, "/q-3") {
			t.Fatalf("ListQueues(MaxResults=%s) truncated queues: %s", rawMax, out)
		}
	}
}

func TestWasmGzipDecompressionLimitGuard(t *testing.T) {
	ctx := context.Background()
	mock, err := New(ctx)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = mock.Close(ctx) })

	// Compress 64 MiB + 4 KiB of zeros into a small GZIP payload.
	var compressed bytes.Buffer
	gz, err := gzip.NewWriterLevel(&compressed, gzip.BestCompression)
	if err != nil {
		t.Fatal(err)
	}
	chunk := make([]byte, 64*1024)
	total := 64*1024*1024 + 4*1024
	for written := 0; written < total; written += len(chunk) {
		n := len(chunk)
		if total-written < n {
			n = total - written
		}
		if _, err := gz.Write(chunk[:n]); err != nil {
			t.Fatal(err)
		}
	}
	if err := gz.Close(); err != nil {
		t.Fatal(err)
	}

	req, err := http.NewRequestWithContext(ctx, http.MethodPost, "http://wasmo.local/", bytes.NewReader(compressed.Bytes()))
	if err != nil {
		t.Fatal(err)
	}
	req.Header.Set("Authorization", "AWS4-HMAC-SHA256 Credential=test/20260101/us-east-1/dynamodb/aws4_request, SignedHeaders=host, Signature=x")
	req.Header.Set("Content-Type", "application/x-amz-json-1.0")
	req.Header.Set("Content-Encoding", "gzip")
	req.Header.Set("X-Amz-Target", "DynamoDB_20120810.ListTables")

	resp, err := mock.Do(req)
	if err != nil {
		t.Fatalf("oversized gzip request trapped instead of returning HTTP error: %v", err)
	}
	body, _ := io.ReadAll(resp.Body)
	resp.Body.Close()
	if resp.StatusCode != http.StatusRequestEntityTooLarge {
		t.Fatalf("oversized gzip status = %d, want 413 (body=%q)", resp.StatusCode, body)
	}

	// Subsequent normal request on the same Mock must still succeed.
	okReq, err := http.NewRequestWithContext(ctx, http.MethodPost, "http://wasmo.local/", strings.NewReader(`{}`))
	if err != nil {
		t.Fatal(err)
	}
	okReq.Header.Set("Authorization", "AWS4-HMAC-SHA256 Credential=test/20260101/us-east-1/dynamodb/aws4_request, SignedHeaders=host, Signature=x")
	okReq.Header.Set("Content-Type", "application/x-amz-json-1.0")
	okReq.Header.Set("X-Amz-Target", "DynamoDB_20120810.ListTables")
	okResp, err := mock.Do(okReq)
	if err != nil {
		t.Fatalf("post-bomb request failed: %v", err)
	}
	defer okResp.Body.Close()
	if okResp.StatusCode != http.StatusOK {
		t.Fatalf("post-bomb status = %d, want 200", okResp.StatusCode)
	}
}
