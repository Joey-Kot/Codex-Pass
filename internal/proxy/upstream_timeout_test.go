package proxy

import (
	"context"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"

	"codex-pass/internal/requestlog"
)

func TestUpstreamResponseHeaderTimeout(t *testing.T) {
	upstream := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		<-request.Context().Done()
	}))
	defer upstream.Close()
	client := NewHTTPClient(100 * time.Millisecond)
	defer client.CloseIdleConnections()
	response, err := client.Get(upstream.URL)
	if response != nil {
		response.Body.Close()
	}
	if !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("waiting for response headers: %v, want timeout", err)
	}
}

func TestUpstreamRequestWriteIdleTimeout(t *testing.T) {
	release := make(chan struct{})
	started := make(chan struct{})
	upstream := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		close(started)
		<-release // Deliberately leave the request body unread.
	}))
	defer upstream.Close()
	defer close(release)
	client := NewHTTPClient(100 * time.Millisecond)
	defer client.CloseIdleConnections()
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	request, err := http.NewRequestWithContext(ctx, http.MethodPost, upstream.URL, strings.NewReader(strings.Repeat("x", 32<<20)))
	if err != nil {
		t.Fatal(err)
	}
	done := make(chan error, 1)
	go func() {
		response, err := client.Do(request)
		if response != nil {
			response.Body.Close()
		}
		done <- err
	}()
	select {
	case <-started:
	case <-ctx.Done():
		t.Fatal("upstream did not receive the request")
	}
	select {
	case err := <-done:
		if !errors.Is(err, context.DeadlineExceeded) || !strings.Contains(err.Error(), "request write idle timeout") {
			t.Fatalf("blocked upload error=%v, want upstream write timeout", err)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("blocked upload did not time out")
	}
}

type slowUploadBody struct {
	remaining int
}

func (b *slowUploadBody) Read(buffer []byte) (int, error) {
	if b.remaining == 0 {
		return 0, io.EOF
	}
	time.Sleep(60 * time.Millisecond)
	buffer[0] = 'x'
	b.remaining--
	return 1, nil
}

func (b *slowUploadBody) Close() error { return nil }

func TestUpstreamRequestWriteTimeoutAllowsProgress(t *testing.T) {
	upstream := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		body, _ := io.ReadAll(request.Body)
		_, _ = writer.Write(body)
	}))
	defer upstream.Close()
	client := NewHTTPClient(200 * time.Millisecond)
	defer client.CloseIdleConnections()
	request, err := http.NewRequest(http.MethodPost, upstream.URL, &slowUploadBody{remaining: 8})
	if err != nil {
		t.Fatal(err)
	}
	started := time.Now()
	response, err := client.Do(request)
	if err != nil {
		t.Fatal(err)
	}
	body, err := io.ReadAll(response.Body)
	response.Body.Close()
	if err != nil || string(body) != "xxxxxxxx" || time.Since(started) < 200*time.Millisecond {
		t.Fatalf("progressing upload body=%q duration=%s error=%v", body, time.Since(started), err)
	}
}

func TestUpstreamRequestWriteTimeoutPreservesRedirectBody(t *testing.T) {
	upstream := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		body, _ := io.ReadAll(request.Body)
		if string(body) != "request-data" {
			t.Errorf("%s received body %q", request.URL.Path, body)
		}
		if request.URL.Path == "/start" {
			writer.Header().Set("Location", "/target")
			writer.WriteHeader(http.StatusTemporaryRedirect)
			return
		}
		_, _ = io.WriteString(writer, "ok")
	}))
	defer upstream.Close()
	client := NewHTTPClient(time.Second)
	defer client.CloseIdleConnections()
	response, err := client.Post(upstream.URL+"/start", "text/plain", strings.NewReader("request-data"))
	if err != nil {
		t.Fatal(err)
	}
	body, err := io.ReadAll(response.Body)
	response.Body.Close()
	if err != nil || response.StatusCode != http.StatusOK || string(body) != "ok" {
		t.Fatalf("redirect response status=%d body=%q error=%v", response.StatusCode, body, err)
	}
}

func TestUpstreamWriteTimeoutIsolatedBetweenHTTP2Streams(t *testing.T) {
	release := make(chan struct{})
	started := make(chan struct{})
	addresses := make(chan string, 3)
	upstream := httptest.NewUnstartedServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		addresses <- fmt.Sprintf("%d %s", request.ProtoMajor, request.RemoteAddr)
		if request.URL.Path == "/blocked" {
			close(started)
			<-release
			return
		}
		_, _ = io.WriteString(writer, "ok")
	}))
	upstream.EnableHTTP2 = true
	upstream.StartTLS()
	defer upstream.Close()
	defer close(release)
	client := upstream.Client()
	client.Transport = &idleTimeoutTransport{transport: client.Transport, timeout: 200 * time.Millisecond}
	defer client.CloseIdleConnections()
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	request, err := http.NewRequestWithContext(ctx, http.MethodPost, upstream.URL+"/blocked", strings.NewReader(strings.Repeat("x", 32<<20)))
	if err != nil {
		t.Fatal(err)
	}
	blockedDone := make(chan error, 1)
	go func() {
		response, err := client.Do(request)
		if response != nil {
			response.Body.Close()
		}
		blockedDone <- err
	}()
	select {
	case <-started:
	case <-ctx.Done():
		t.Fatal("blocked HTTP/2 request did not start")
	}
	blockedAddress := <-addresses
	get := func() string {
		t.Helper()
		response, err := client.Get(upstream.URL + "/healthy")
		if err != nil {
			t.Fatal(err)
		}
		body, err := io.ReadAll(response.Body)
		response.Body.Close()
		if err != nil || string(body) != "ok" {
			t.Fatalf("healthy HTTP/2 stream body=%q error=%v", body, err)
		}
		return <-addresses
	}
	first := get()
	select {
	case err := <-blockedDone:
		if !errors.Is(err, context.DeadlineExceeded) || !strings.Contains(err.Error(), "request write idle timeout") {
			t.Fatalf("blocked HTTP/2 upload error=%v", err)
		}
	case <-ctx.Done():
		t.Fatal("blocked HTTP/2 upload did not time out")
	}
	second := get()
	if blockedAddress != first || first != second || !strings.HasPrefix(first, "2 ") {
		t.Fatalf("HTTP/2 connection was disrupted: blocked=%q before=%q after=%q", blockedAddress, first, second)
	}
}

func TestUpstreamWriteTimeoutContinuesAfterEarlyHTTP2Response(t *testing.T) {
	release := make(chan struct{})
	upstream := httptest.NewUnstartedServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		writer.Header().Set("Content-Type", "text/event-stream")
		_, _ = io.WriteString(writer, ": ready\n\n")
		writer.(http.Flusher).Flush()
		ticker := time.NewTicker(40 * time.Millisecond)
		defer ticker.Stop()
		for {
			select {
			case <-ticker.C:
				_, _ = io.WriteString(writer, ": keepalive\n\n")
				writer.(http.Flusher).Flush()
			case <-request.Context().Done():
				return
			case <-release:
				return
			}
		}
	}))
	upstream.EnableHTTP2 = true
	upstream.StartTLS()
	defer upstream.Close()
	defer close(release)
	client := upstream.Client()
	client.Transport = &idleTimeoutTransport{transport: client.Transport, timeout: 200 * time.Millisecond}
	defer client.CloseIdleConnections()
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	request, err := http.NewRequestWithContext(ctx, http.MethodPost, upstream.URL, strings.NewReader(strings.Repeat("x", 32<<20)))
	if err != nil {
		t.Fatal(err)
	}
	response, err := client.Do(request)
	if err != nil {
		t.Fatalf("early response: %v", err)
	}
	body, err := io.ReadAll(response.Body)
	response.Body.Close()
	if response.ProtoMajor != 2 || !strings.Contains(string(body), ": ready") || !errors.Is(err, context.DeadlineExceeded) || !strings.Contains(err.Error(), "request write idle timeout") {
		t.Fatalf("early response proto=%s body=%q error=%v", response.Proto, body, err)
	}
}

func TestClientCancellationAfterEarlyHTTP2Response(t *testing.T) {
	release := make(chan struct{})
	upstream := httptest.NewUnstartedServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		_, _ = io.WriteString(writer, "ready")
		writer.(http.Flusher).Flush()
		select {
		case <-request.Context().Done():
		case <-release:
		}
	}))
	upstream.EnableHTTP2 = true
	upstream.StartTLS()
	defer upstream.Close()
	defer close(release)
	client := upstream.Client()
	client.Transport = &idleTimeoutTransport{transport: client.Transport, timeout: 5 * time.Second}
	defer client.CloseIdleConnections()
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	request, err := http.NewRequestWithContext(ctx, http.MethodPost, upstream.URL, strings.NewReader(strings.Repeat("x", 32<<20)))
	if err != nil {
		t.Fatal(err)
	}
	response, err := client.Do(request)
	if err != nil {
		t.Fatal(err)
	}
	first := make([]byte, len("ready"))
	if _, err := io.ReadFull(response.Body, first); err != nil {
		response.Body.Close()
		t.Fatal(err)
	}
	cancel()
	done := make(chan error, 1)
	go func() {
		_, err := io.ReadAll(response.Body)
		done <- err
	}()
	select {
	case err := <-done:
		if !errors.Is(err, context.Canceled) {
			t.Fatalf("canceled HTTP/2 read error=%v", err)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("canceled HTTP/2 response did not unblock")
	}
	response.Body.Close()
}

func TestUpstreamReadIdleTimeout(t *testing.T) {
	canceled := make(chan struct{})
	upstream := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		_, _ = io.WriteString(writer, "first")
		writer.(http.Flusher).Flush()
		<-request.Context().Done()
		close(canceled)
	}))
	defer upstream.Close()
	client := NewHTTPClient(100 * time.Millisecond)
	defer client.CloseIdleConnections()
	response, err := client.Get(upstream.URL)
	if err != nil {
		t.Fatal(err)
	}
	body, err := io.ReadAll(response.Body)
	response.Body.Close()
	if string(body) != "first" || !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("upstream body=%q error=%v, want partial body and timeout", body, err)
	}
	select {
	case <-canceled:
	case <-time.After(3 * time.Second):
		t.Fatal("read timeout did not cancel the upstream request")
	}
}

func TestUpstreamReadStopsWhenClientCancels(t *testing.T) {
	upstream := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		_, _ = io.WriteString(writer, "first")
		writer.(http.Flusher).Flush()
		<-request.Context().Done()
	}))
	defer upstream.Close()
	client := NewHTTPClient(time.Second)
	defer client.CloseIdleConnections()
	ctx, cancel := context.WithCancel(context.Background())
	request, err := http.NewRequestWithContext(ctx, http.MethodGet, upstream.URL, nil)
	if err != nil {
		t.Fatal(err)
	}
	response, err := client.Do(request)
	if err != nil {
		cancel()
		t.Fatal(err)
	}
	defer response.Body.Close()
	first := make([]byte, len("first"))
	if _, err := io.ReadFull(response.Body, first); err != nil {
		cancel()
		t.Fatal(err)
	}
	cancel()
	_, err = io.ReadAll(response.Body)
	if !errors.Is(err, context.Canceled) {
		t.Fatalf("canceled read error=%v, want context canceled", err)
	}
}

func TestUpstreamIdleTimeoutIsNotTotalRequestTimeout(t *testing.T) {
	upstream := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		for i := 0; i < 8; i++ {
			_, _ = io.WriteString(writer, "x")
			writer.(http.Flusher).Flush()
			time.Sleep(60 * time.Millisecond)
		}
	}))
	defer upstream.Close()
	client := NewHTTPClient(200 * time.Millisecond)
	defer client.CloseIdleConnections()
	started := time.Now()
	response, err := client.Get(upstream.URL)
	if err != nil {
		t.Fatal(err)
	}
	body, err := io.ReadAll(response.Body)
	response.Body.Close()
	if err != nil || string(body) != "xxxxxxxx" || time.Since(started) < 200*time.Millisecond {
		t.Fatalf("long active stream body=%q duration=%s error=%v", body, time.Since(started), err)
	}
}

func TestUpstreamIdleTimeoutDoesNotCountDownstreamProcessing(t *testing.T) {
	continueWriting := make(chan struct{})
	var release sync.Once
	releaseWriter := func() { release.Do(func() { close(continueWriting) }) }
	upstream := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		_, _ = io.WriteString(writer, "a")
		writer.(http.Flusher).Flush()
		select {
		case <-continueWriting:
			_, _ = io.WriteString(writer, "b")
		case <-request.Context().Done():
		}
	}))
	defer upstream.Close()
	defer releaseWriter()
	client := NewHTTPClient(150 * time.Millisecond)
	defer client.CloseIdleConnections()
	response, err := client.Get(upstream.URL)
	if err != nil {
		t.Fatal(err)
	}
	defer response.Body.Close()
	first := make([]byte, 1)
	if _, err := io.ReadFull(response.Body, first); err != nil || string(first) != "a" {
		t.Fatalf("first byte=%q error=%v", first, err)
	}
	time.Sleep(250 * time.Millisecond)
	releaseWriter()
	rest, err := io.ReadAll(response.Body)
	if err != nil || string(rest) != "b" {
		t.Fatalf("body after slow downstream processing=%q error=%v", rest, err)
	}
}

func TestDisabledUpstreamTimeout(t *testing.T) {
	release := make(chan struct{})
	var once sync.Once
	finish := func() { once.Do(func() { close(release) }) }
	upstream := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		select {
		case <-release:
			_, _ = io.WriteString(writer, "ok")
		case <-request.Context().Done():
		}
	}))
	defer upstream.Close()
	defer finish()
	client := NewHTTPClient(0)
	defer client.CloseIdleConnections()
	done := make(chan error, 1)
	go func() {
		response, err := client.Get(upstream.URL)
		if err == nil {
			_, err = io.ReadAll(response.Body)
			response.Body.Close()
		}
		done <- err
	}()
	select {
	case err := <-done:
		t.Fatalf("disabled timeout returned before the upstream replied: %v", err)
	case <-time.After(200 * time.Millisecond):
	}
	finish()
	select {
	case err := <-done:
		if err != nil {
			t.Fatal(err)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("upstream response did not finish")
	}
}

func TestUpstreamTimeoutRetainsAndClosesIdleConnections(t *testing.T) {
	addresses := make(chan string, 3)
	upstream := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		addresses <- request.RemoteAddr
		_, _ = io.WriteString(writer, "ok")
	}))
	defer upstream.Close()
	client := NewHTTPClient(time.Second)
	defer client.CloseIdleConnections()
	get := func() string {
		t.Helper()
		response, err := client.Get(upstream.URL)
		if err != nil {
			t.Fatal(err)
		}
		_, err = io.Copy(io.Discard, response.Body)
		response.Body.Close()
		if err != nil {
			t.Fatal(err)
		}
		return <-addresses
	}
	first, second := get(), get()
	if first != second {
		t.Fatalf("upstream idle connection was not reused: %s and %s", first, second)
	}
	client.CloseIdleConnections()
	if third := get(); third == second {
		t.Fatalf("CloseIdleConnections did not close the upstream connection: %s", third)
	}
}

func TestReadIdleTimeoutIsIsolatedBetweenHTTP2Streams(t *testing.T) {
	slowCanceled := make(chan struct{})
	remoteAddresses := make(chan string, 2)
	upstream := httptest.NewUnstartedServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		remoteAddresses <- fmt.Sprintf("%d %s", request.ProtoMajor, request.RemoteAddr)
		if request.URL.Path == "/slow" {
			_, _ = io.WriteString(writer, "a")
			writer.(http.Flusher).Flush()
			<-request.Context().Done()
			close(slowCanceled)
			return
		}
		_, _ = io.WriteString(writer, "b")
		writer.(http.Flusher).Flush()
		select {
		case <-slowCanceled:
			_, _ = io.WriteString(writer, "c")
		case <-request.Context().Done():
		}
	}))
	upstream.EnableHTTP2 = true
	upstream.StartTLS()
	defer upstream.Close()
	client := upstream.Client()
	client.Transport = &idleTimeoutTransport{transport: client.Transport, timeout: 250 * time.Millisecond}
	defer client.CloseIdleConnections()
	slow, err := client.Get(upstream.URL + "/slow")
	if err != nil {
		t.Fatal(err)
	}
	defer slow.Body.Close()
	fast, err := client.Get(upstream.URL + "/fast")
	if err != nil {
		t.Fatal(err)
	}
	defer fast.Body.Close()
	if first, second := <-remoteAddresses, <-remoteAddresses; first != second || !strings.HasPrefix(first, "2 ") {
		t.Fatalf("requests did not share one HTTP/2 connection: %q and %q", first, second)
	}
	body, err := io.ReadAll(slow.Body)
	if string(body) != "a" || !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("slow stream body=%q error=%v", body, err)
	}
	body, err = io.ReadAll(fast.Body)
	if string(body) != "bc" || err != nil {
		t.Fatalf("other HTTP/2 stream body=%q error=%v", body, err)
	}
}

func TestTimedOutStreamIsRecordedAsFailure(t *testing.T) {
	upstream := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		writer.Header().Set("Content-Type", "text/event-stream")
		_, _ = io.WriteString(writer, "event: response.created\ndata: {}\n\n")
		writer.(http.Flusher).Flush()
		<-request.Context().Done()
	}))
	defer upstream.Close()
	recorder := newCaptureRecorder()
	client := NewHTTPClient(100 * time.Millisecond)
	defer client.CloseIdleConnections()
	server, cleanup := newTestProxyConfigured(t, upstream, upstream.URL+"/refresh", "", func(config *Config) {
		config.HTTPClient = client
	}, recorder)
	defer cleanup()
	request, _ := http.NewRequest(http.MethodPost, server.URL+"/v1/responses", strings.NewReader(`{"model":"test","input":"hello","stream":true}`))
	request.Header.Set("Authorization", "Bearer sk-local-secret")
	response, err := server.Client().Do(request)
	if err != nil {
		t.Fatal(err)
	}
	body, readErr := io.ReadAll(response.Body)
	response.Body.Close()
	if readErr == nil || !strings.Contains(string(body), "response.created") {
		t.Fatalf("timed-out stream body=%q error=%v; want partial data and a transport error", body, readErr)
	}
	completion := recorder.waitForCompletion(t)
	if completion.Outcome != requestlog.OutcomeFailure || completion.ErrorKind != "stream_forward" {
		t.Fatalf("timed-out request outcome=%s kind=%s", completion.Outcome, completion.ErrorKind)
	}
}

func TestTimedOutCodexStreamAborts(t *testing.T) {
	upstream := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		writer.Header().Set("Content-Type", "text/event-stream")
		_, _ = io.WriteString(writer, "event: response.created\ndata: {}\n\n")
		writer.(http.Flusher).Flush()
		<-request.Context().Done()
	}))
	defer upstream.Close()
	client := NewHTTPClient(100 * time.Millisecond)
	defer client.CloseIdleConnections()
	server, cleanup := newTestProxyConfigured(t, upstream, upstream.URL+"/refresh", "", func(config *Config) {
		config.HTTPClient = client
		config.EnableCodex = true
	})
	defer cleanup()
	response := codexRequest(t, server, []byte(`{"model":"test","input":"hello","stream":true}`), "")
	body, readErr := io.ReadAll(response.Body)
	response.Body.Close()
	if readErr == nil || !strings.Contains(string(body), "response.created") {
		t.Fatalf("timed-out Codex stream body=%q error=%v; want partial data and a transport error", body, readErr)
	}
}

func TestTimedOutStreamWithoutBodyDoesNotReturnSuccess(t *testing.T) {
	upstream := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		writer.Header().Set("Content-Type", "text/event-stream")
		writer.WriteHeader(http.StatusOK)
		writer.(http.Flusher).Flush()
		<-request.Context().Done()
	}))
	defer upstream.Close()
	client := NewHTTPClient(100 * time.Millisecond)
	defer client.CloseIdleConnections()
	server, cleanup := newTestProxyConfigured(t, upstream, upstream.URL+"/refresh", "", func(config *Config) {
		config.HTTPClient = client
	})
	defer cleanup()
	request, err := http.NewRequest(http.MethodPost, server.URL+"/v1/responses", strings.NewReader(`{"model":"test","input":"hello","stream":true}`))
	if err != nil {
		t.Fatal(err)
	}
	request.Header.Set("Authorization", "Bearer sk-local-secret")
	response, err := server.Client().Do(request)
	if err == nil {
		_, err = io.ReadAll(response.Body)
		response.Body.Close()
	}
	if err == nil {
		t.Fatal("silent upstream returned a successful empty stream")
	}
}

func TestTimedOutStreamDoesNotAbortOtherHTTP2Responses(t *testing.T) {
	slowCanceled := make(chan struct{})
	upstream := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		writer.Header().Set("Content-Type", "text/event-stream")
		_, _ = io.WriteString(writer, "event: response.created\ndata: {}\n\n")
		writer.(http.Flusher).Flush()
		if request.Header.Get("X-Test-Stream") == "slow" {
			<-request.Context().Done()
			close(slowCanceled)
			return
		}
		ticker := time.NewTicker(40 * time.Millisecond)
		defer ticker.Stop()
		for {
			select {
			case <-slowCanceled:
				_, _ = io.WriteString(writer, codexSSE)
				return
			case <-ticker.C:
				_, _ = io.WriteString(writer, ": keepalive\n\n")
				writer.(http.Flusher).Flush()
			case <-request.Context().Done():
				return
			}
		}
	}))
	defer upstream.Close()
	upstreamClient := NewHTTPClient(200 * time.Millisecond)
	defer upstreamClient.CloseIdleConnections()
	server, cleanup := newTestProxyConfigured(t, upstream, upstream.URL+"/refresh", "", func(config *Config) {
		config.HTTPClient = upstreamClient
	})
	defer cleanup()
	serverHTTP2 := httptest.NewUnstartedServer(server.Config.Handler)
	serverHTTP2.EnableHTTP2 = true
	serverHTTP2.StartTLS()
	defer serverHTTP2.Close()
	client := serverHTTP2.Client()
	post := func(mode string) *http.Response {
		t.Helper()
		request, err := http.NewRequest(http.MethodPost, serverHTTP2.URL+"/v1/responses", strings.NewReader(`{"model":"test","input":"hello","stream":true}`))
		if err != nil {
			t.Fatal(err)
		}
		request.Header.Set("Authorization", "Bearer sk-local-secret")
		request.Header.Set("X-Test-Stream", mode)
		response, err := client.Do(request)
		if err != nil {
			t.Fatal(err)
		}
		if response.ProtoMajor != 2 {
			t.Fatalf("protocol=%s, want HTTP/2", response.Proto)
		}
		return response
	}
	slow, fast := post("slow"), post("fast")
	slowBody, slowErr := io.ReadAll(slow.Body)
	slow.Body.Close()
	if slowErr == nil || !strings.Contains(string(slowBody), "response.created") {
		t.Fatalf("slow HTTP/2 stream body=%q error=%v", slowBody, slowErr)
	}
	fastBody, fastErr := io.ReadAll(fast.Body)
	fast.Body.Close()
	if fastErr != nil || !strings.Contains(string(fastBody), "response.completed") {
		t.Fatalf("other HTTP/2 stream body=%q error=%v", fastBody, fastErr)
	}
}

func TestProxyReportsUpstreamHeaderTimeout(t *testing.T) {
	release := make(chan struct{})
	upstream := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		select {
		case <-request.Context().Done():
		case <-release:
		}
	}))
	defer upstream.Close()
	defer close(release)
	recorder := newCaptureRecorder()
	client := NewHTTPClient(100 * time.Millisecond)
	defer client.CloseIdleConnections()
	server, cleanup := newTestProxyConfigured(t, upstream, upstream.URL+"/refresh", "", func(config *Config) {
		config.HTTPClient = client
	}, recorder)
	defer cleanup()
	request, err := http.NewRequest(http.MethodPost, server.URL+"/v1/responses", strings.NewReader(`{"model":"test","input":"hello"}`))
	if err != nil {
		t.Fatal(err)
	}
	request.Header.Set("Authorization", "Bearer sk-local-secret")
	response, err := server.Client().Do(request)
	if err != nil {
		t.Fatal(err)
	}
	body, err := io.ReadAll(response.Body)
	response.Body.Close()
	if err != nil || response.StatusCode != http.StatusBadGateway || !strings.Contains(string(body), "timeout") {
		t.Fatalf("header timeout status=%d body=%s error=%v", response.StatusCode, body, err)
	}
	if completion := recorder.waitForCompletion(t); completion.Outcome != requestlog.OutcomeFailure {
		t.Fatalf("header timeout outcome=%s", completion.Outcome)
	}
}
