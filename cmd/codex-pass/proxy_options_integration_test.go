package main

import (
	"bytes"
	"context"
	"io"
	"net"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func TestProxyOptionsFromEnvironmentEndToEnd(t *testing.T) {
	const helperEnv = "CODEXPASS_TEST_PROXY_OPTIONS_HELPER"
	if os.Getenv(helperEnv) == "1" {
		os.Exit(run(nil))
	}
	authPath := filepath.Join(t.TempDir(), "auth.json")
	if err := os.WriteFile(authPath, []byte(`{"auth_mode":"chatgpt","tokens":{"access_token":"test-access","refresh_token":"test-refresh","account_id":"test-account"}}`), 0o600); err != nil {
		t.Fatal(err)
	}
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	address := listener.Addr().String()
	listener.Close()

	ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
	defer cancel()
	command := exec.CommandContext(ctx, os.Args[0], "-test.run=^TestProxyOptionsFromEnvironmentEndToEnd$")
	command.Env = append(os.Environ(),
		helperEnv+"=1",
		"CODEXPASS_KEY=test-key",
		"CODEXPASS_AUTH_FILE="+authPath,
		"CODEX_PROXY_LISTEN="+address,
		"CODEXPASS_SQLITE=",
		"CODEXPASS_DEBUG=",
		"CODEXPASS_SCHEDULED_RESTART=",
		"CODEXPASS_UPSTREAM_TIMEOUT=1",
		"CODEXPASS_MAX_REQUEST_BODY=1",
	)
	var diagnostics bytes.Buffer
	command.Stdout = &diagnostics
	command.Stderr = &diagnostics
	if err := command.Start(); err != nil {
		t.Fatal(err)
	}
	finished := false
	t.Cleanup(func() {
		if !finished {
			_ = command.Process.Kill()
			_ = command.Wait()
		}
	})
	client := &http.Client{Timeout: 5 * time.Second}
	for {
		response, err := client.Get("http://" + address + "/healthz")
		if err == nil {
			response.Body.Close()
			break
		}
		select {
		case <-ctx.Done():
			t.Fatal("proxy did not start")
		case <-time.After(20 * time.Millisecond):
		}
	}

	for _, test := range []struct {
		size int
		want int
	}{
		{size: 1 << 20, want: http.StatusBadRequest},
		{size: (1 << 20) + 1, want: http.StatusRequestEntityTooLarge},
	} {
		request, err := http.NewRequest(http.MethodPost, "http://"+address+"/v1/responses", strings.NewReader(strings.Repeat(" ", test.size)))
		if err != nil {
			t.Fatal(err)
		}
		request.Header.Set("Authorization", "Bearer test-key")
		response, err := client.Do(request)
		if err != nil {
			t.Fatal(err)
		}
		body, _ := io.ReadAll(response.Body)
		response.Body.Close()
		if response.StatusCode != test.want {
			t.Fatalf("body size %d: status=%d body=%s, want %d", test.size, response.StatusCode, body, test.want)
		}
	}
	_ = command.Process.Kill()
	_ = command.Wait()
	finished = true
	if !strings.Contains(diagnostics.String(), "scheduled restart enabled every 60 minute(s)") {
		t.Fatalf("default scheduled restart not enabled: %s", diagnostics.String())
	}
}
