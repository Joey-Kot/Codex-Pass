package proxy

import (
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
)

func TestConfiguredBodyLimitAcrossProxyEndpoints(t *testing.T) {
	var calls atomic.Int32
	upstream := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		calls.Add(1)
		writer.Header().Set("Content-Type", "text/event-stream")
		_, _ = io.WriteString(writer, codexSSE)
	}))
	defer upstream.Close()
	server, cleanup := newTestProxyConfigured(t, upstream, upstream.URL+"/refresh", "", func(config *Config) {
		config.EnableCodex = true
		config.MaxBodyBytes = 1024
	})
	defer cleanup()

	for _, path := range []string{"/v1/responses", "/v1/chat/completions", "/codex/responses", "/v1/images/edits", "/codex/images/edits"} {
		t.Run(path, func(t *testing.T) {
			body := fmt.Sprintf(`{"input":%q}`, strings.Repeat("x", 2048))
			request, err := http.NewRequest(http.MethodPost, server.URL+path, strings.NewReader(body))
			if err != nil {
				t.Fatal(err)
			}
			request.Header.Set("Authorization", "Bearer sk-local-secret")
			request.Header.Set("Content-Type", "application/json")
			response, err := server.Client().Do(request)
			if err != nil {
				t.Fatal(err)
			}
			response.Body.Close()
			if response.StatusCode != http.StatusRequestEntityTooLarge {
				t.Fatalf("oversized request status=%d, want 413", response.StatusCode)
			}
		})
	}
	if calls.Load() != 0 {
		t.Fatalf("%d oversized requests reached the upstream", calls.Load())
	}

	request, err := http.NewRequest(http.MethodPost, server.URL+"/v1/responses", strings.NewReader(`{"input":"hello","stream":true}`))
	if err != nil {
		t.Fatal(err)
	}
	request.Header.Set("Authorization", "Bearer sk-local-secret")
	response, err := server.Client().Do(request)
	if err != nil {
		t.Fatal(err)
	}
	_, _ = io.Copy(io.Discard, response.Body)
	response.Body.Close()
	if response.StatusCode != http.StatusOK || calls.Load() != 1 {
		t.Fatalf("small request status=%d upstream calls=%d", response.StatusCode, calls.Load())
	}
}
