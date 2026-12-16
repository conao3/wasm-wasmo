package wasmo

import (
	"context"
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
