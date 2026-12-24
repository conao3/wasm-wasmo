package wasmo

import (
	"context"
	"errors"
	"net/http"
	"testing"
)

func TestResetRecoversFromATrap(t *testing.T) {
	ctx := context.Background()
	m, err := New(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer m.Close(ctx)
	m.poisoned = errors.New("trap")
	req, err := http.NewRequest(http.MethodGet, "https://s3.us-east-1.amazonaws.com/", nil)
	if err != nil {
		t.Fatal(err)
	}
	req.Header.Set("Authorization", "AWS4-HMAC-SHA256 Credential=test/20300101/us-east-1/s3/aws4_request, SignedHeaders=host, Signature=0")
	if _, err := m.Do(req); err == nil {
		t.Fatal("a poisoned instance served a request")
	}
	if err := m.Reset(ctx); err != nil {
		t.Fatal(err)
	}
	res, err := m.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	if res.StatusCode != http.StatusOK {
		t.Fatalf("status = %d", res.StatusCode)
	}
}
