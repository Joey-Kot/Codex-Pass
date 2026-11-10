package main

import (
	"context"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"runtime"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"
)

type serverResult struct {
	restarting bool
	err        error
}

func TestScheduledRestartWaitsForActiveAndRecentRequests(t *testing.T) {
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	activity := newRequestActivity()
	release := make(chan struct{})
	var releaseOnce sync.Once
	finishStream := func() { releaseOnce.Do(func() { close(release) }) }
	started := make(chan struct{})
	next := http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		if request.URL.Path != "/stream" {
			writer.WriteHeader(http.StatusNoContent)
			return
		}
		_, _ = io.WriteString(writer, "start ")
		writer.(http.Flusher).Flush()
		close(started)
		<-release
		_, _ = io.WriteString(writer, "finish")
	})
	tracked := activity.handler(next)
	server := &http.Server{Handler: tracked}
	done := make(chan serverResult, 1)
	go func() {
		restarting, err := serveProxyServer(server, listener, activity, 80*time.Millisecond, 400*time.Millisecond, nil)
		done <- serverResult{restarting, err}
	}()
	t.Cleanup(func() {
		finishStream()
		_ = server.Close()
	})
	client := &http.Client{Timeout: 3 * time.Second}
	response, err := client.Get("http://" + listener.Addr().String() + "/stream")
	if err != nil {
		t.Fatal(err)
	}
	defer response.Body.Close()
	<-started
	assertServerStillRunning(t, done, 600*time.Millisecond)

	finishStream()
	body, err := io.ReadAll(response.Body)
	if err != nil || string(body) != "start finish" {
		t.Fatalf("stream interrupted: body %q, error %v", body, err)
	}
	assertServerStillRunning(t, done, 200*time.Millisecond)

	// Even a short request, including a health check, restarts the idle window.
	response, err = client.Get("http://" + listener.Addr().String() + "/healthz")
	if err != nil {
		t.Fatal(err)
	}
	response.Body.Close()
	assertServerStillRunning(t, done, 230*time.Millisecond)

	select {
	case result := <-done:
		if result.err != nil || !result.restarting {
			t.Fatalf("server result = %#v, want a scheduled restart", result)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("server did not restart after the idle window")
	}

	// A handler racing with shutdown cannot start after the idle check.
	recorder := httptest.NewRecorder()
	tracked.ServeHTTP(recorder, httptest.NewRequest(http.MethodGet, "/healthz", nil))
	if recorder.Code != http.StatusServiceUnavailable {
		t.Fatalf("request during restart = %d, want 503", recorder.Code)
	}
}

func TestScheduledRestartStartsIdleWindowAfterInterval(t *testing.T) {
	activity := newRequestActivity()
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	type result struct {
		restarting bool
		finished   time.Time
	}
	started := time.Now()
	done := make(chan result, 1)
	go func() {
		restarting := activity.waitForRestart(ctx, 120*time.Millisecond, 180*time.Millisecond)
		done <- result{restarting, time.Now()}
	}()
	select {
	case result := <-done:
		if !result.restarting {
			t.Fatal("scheduler stopped without restarting")
		}
		if elapsed := result.finished.Sub(started); elapsed < 300*time.Millisecond {
			t.Fatalf("restart happened after %s, before the interval and idle window elapsed", elapsed)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("scheduler did not restart after the idle window")
	}
}

func TestScheduledRestartCancellation(t *testing.T) {
	activity := newRequestActivity()
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan bool, 1)
	go func() { done <- activity.waitForRestart(ctx, time.Hour, time.Minute) }()
	cancel()
	select {
	case restarting := <-done:
		if restarting {
			t.Fatal("canceled scheduler requested a restart")
		}
	case <-time.After(3 * time.Second):
		t.Fatal("canceled scheduler did not stop")
	}
}

func TestSignalShutdownWaitsForHandlers(t *testing.T) {
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	started := make(chan struct{})
	release := make(chan struct{})
	var releaseOnce sync.Once
	finish := func() { releaseOnce.Do(func() { close(release) }) }
	server := &http.Server{Handler: http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		close(started)
		<-release
		_, _ = io.WriteString(writer, "finished")
	})}
	interrupts := make(chan os.Signal, 1)
	done := make(chan serverResult, 1)
	go func() {
		restarting, err := serveProxyServer(server, listener, nil, 0, 0, interrupts)
		done <- serverResult{restarting, err}
	}()
	t.Cleanup(func() {
		finish()
		_ = server.Close()
	})
	response := make(chan error, 1)
	go func() {
		client := &http.Client{Timeout: 3 * time.Second}
		result, err := client.Get("http://" + listener.Addr().String())
		if err == nil {
			var body []byte
			body, err = io.ReadAll(result.Body)
			result.Body.Close()
			if err == nil && string(body) != "finished" {
				err = fmt.Errorf("unexpected response %q", body)
			}
		}
		response <- err
	}()
	<-started
	interrupts <- os.Interrupt
	assertServerStillRunning(t, done, 100*time.Millisecond)
	finish()
	if err := <-response; err != nil {
		t.Fatalf("response interrupted during shutdown: %v", err)
	}
	select {
	case result := <-done:
		if result.err != nil || result.restarting {
			t.Fatalf("signal shutdown result = %#v", result)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("signal shutdown did not finish")
	}
}

type shutdownObservedListener struct {
	net.Listener
	closed chan struct{}
	once   sync.Once
}

func (listener *shutdownObservedListener) Close() error {
	err := listener.Listener.Close()
	listener.once.Do(func() { close(listener.closed) })
	return err
}

func TestSignalDuringScheduledShutdownStopsWithoutRestart(t *testing.T) {
	base, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	listener := &shutdownObservedListener{Listener: base, closed: make(chan struct{})}
	accepted := make(chan struct{}, 1)
	activity := newRequestActivity()
	server := &http.Server{
		Handler: activity.handler(http.HandlerFunc(func(http.ResponseWriter, *http.Request) {})),
		ConnState: func(_ net.Conn, state http.ConnState) {
			if state == http.StateNew {
				select {
				case accepted <- struct{}{}:
				default:
				}
			}
		},
	}
	interrupts := make(chan os.Signal, 1)
	done := make(chan serverResult, 1)
	go func() {
		restarting, err := serveProxyServer(server, listener, activity, 100*time.Millisecond, 100*time.Millisecond, interrupts)
		done <- serverResult{restarting, err}
	}()
	t.Cleanup(func() { _ = server.Close() })
	conn, err := net.Dial("tcp", listener.Addr().String())
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	if _, err := conn.Write([]byte("GET /healthz HTTP/1.1\r\nHost: localhost\r\n")); err != nil {
		t.Fatal(err)
	}
	select {
	case <-accepted:
	case <-time.After(3 * time.Second):
		t.Fatal("request was not accepted")
	}
	select {
	case <-listener.closed:
	case <-time.After(3 * time.Second):
		t.Fatal("scheduled shutdown did not begin")
	}
	interrupts <- os.Interrupt
	conn.Close()
	select {
	case result := <-done:
		if result.restarting || result.err != nil {
			t.Fatalf("shutdown result = %#v; expected stop without restart", result)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("shutdown did not stop after interrupt")
	}
}

func assertServerStillRunning(t *testing.T, done <-chan serverResult, duration time.Duration) {
	t.Helper()
	select {
	case result := <-done:
		t.Fatalf("server stopped while handling or waiting for requests: %#v", result)
	case <-time.After(duration):
	}
}

func TestRestartProcess(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("Windows uses a supervisor instead of replacing the parent process")
	}
	const stageEnv = "CODEXPASS_TEST_RESTART_STAGE"
	switch os.Getenv(stageEnv) {
	case "before":
		fmt.Printf("before=%d\n", os.Getpid())
		if err := os.Setenv(stageEnv, "after"); err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		if err := restartProcess(); err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		os.Exit(0)
	case "after":
		fmt.Printf("after=%d\n", os.Getpid())
		os.Exit(0)
	}

	ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
	defer cancel()
	command := exec.CommandContext(ctx, os.Args[0], "-test.run=^TestRestartProcess$")
	command.Env = append(os.Environ(), stageEnv+"=before")
	output, err := command.CombinedOutput()
	if err != nil {
		t.Fatalf("restart subprocess: %v\n%s", err, output)
	}
	var before, after int
	for _, line := range strings.Split(string(output), "\n") {
		if value, ok := strings.CutPrefix(line, "before="); ok {
			before, _ = strconv.Atoi(value)
		}
		if value, ok := strings.CutPrefix(line, "after="); ok {
			after, _ = strconv.Atoi(value)
		}
	}
	if before == 0 || after == 0 {
		t.Fatalf("restart subprocess did not run both stages: %s", output)
	}
	if before != after {
		t.Fatalf("Unix restart changed PID from %d to %d", before, after)
	}
}
