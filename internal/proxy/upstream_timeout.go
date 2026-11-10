package proxy

import (
	"context"
	"fmt"
	"io"
	"log"
	"net/http"
	"net/http/httptrace"
	"sync"
	"sync/atomic"
	"time"
)

// idleTimeoutTransport cancels one request, rather than setting a deadline on
// its connection, so other streams on a shared HTTP/2 connection can continue.
type idleTimeoutTransport struct {
	transport http.RoundTripper
	timeout   time.Duration
}

func (t *idleTimeoutTransport) RoundTrip(request *http.Request) (*http.Response, error) {
	ctx, cancel := context.WithCancel(request.Context())
	watch := &upstreamWriteWatch{timeout: t.timeout, cancel: cancel}
	trace := &httptrace.ClientTrace{
		GotConn:      func(httptrace.GotConnInfo) { watch.start() },
		WroteRequest: func(httptrace.WroteRequestInfo) { watch.stopWriting() },
	}
	ctx = httptrace.WithClientTrace(ctx, trace)
	clone := request.Clone(ctx)
	if clone.Body != nil && clone.Body != http.NoBody {
		clone.Body = &upstreamWriteBody{ReadCloser: clone.Body, watch: watch}
		if clone.GetBody != nil {
			getBody := clone.GetBody
			clone.GetBody = func() (io.ReadCloser, error) {
				body, err := getBody()
				if err != nil {
					return nil, err
				}
				return &upstreamWriteBody{ReadCloser: body, watch: watch}, nil
			}
		}
	}
	response, err := t.transport.RoundTrip(clone)
	if err != nil {
		timedOut := watch.finish()
		cancel()
		if timedOut && request.Context().Err() == nil {
			return nil, watch.timeoutError()
		}
		return nil, err
	}
	if response.Body == nil {
		watch.finish()
		cancel()
		return response, nil
	}
	body := &idleTimeoutBody{body: response.Body, timeout: t.timeout, cancel: cancel, fired: make(chan struct{}), writeWatch: watch, parent: request.Context()}
	// HTTP/2 may deliver response headers before the request body has finished
	// sending. Closing the body on cancellation also unblocks a flow-controlled
	// upload when the transport is still waiting for the peer to read it.
	body.stopCancel = context.AfterFunc(ctx, func() { _ = body.closeBody() })
	if watch.hasTimedOut() && request.Context().Err() == nil {
		_ = body.Close()
		return nil, watch.timeoutError()
	}
	response.Body = body
	return response, nil
}

// Track upload progress per request, including the final socket write after
// the body has been read. A connection deadline would interrupt unrelated
// HTTP/2 streams sharing the same connection.
type upstreamWriteWatch struct {
	mu       sync.Mutex
	timeout  time.Duration
	cancel   context.CancelFunc
	timer    *time.Timer
	deadline time.Time
	writing  bool
	finished bool
	timedOut bool
}

func (w *upstreamWriteWatch) start() {
	w.mu.Lock()
	defer w.mu.Unlock()
	if w.finished || w.timedOut {
		return
	}
	w.writing = true
	w.resetLocked()
}

func (w *upstreamWriteWatch) progress() {
	w.mu.Lock()
	defer w.mu.Unlock()
	if w.writing && !w.finished && !w.timedOut {
		w.resetLocked()
	}
}

func (w *upstreamWriteWatch) resetLocked() {
	w.deadline = time.Now().Add(w.timeout)
	if w.timer == nil {
		w.timer = time.AfterFunc(w.timeout, w.expire)
	} else {
		w.timer.Reset(w.timeout)
	}
}

func (w *upstreamWriteWatch) expire() {
	w.mu.Lock()
	if w.finished || !w.writing || w.timedOut {
		w.mu.Unlock()
		return
	}
	if remaining := time.Until(w.deadline); remaining > 0 {
		w.timer.Reset(remaining)
		w.mu.Unlock()
		return
	}
	w.timedOut = true
	w.mu.Unlock()
	w.cancel()
}

func (w *upstreamWriteWatch) stopWriting() {
	w.mu.Lock()
	defer w.mu.Unlock()
	w.writing = false
	if w.timer != nil {
		w.timer.Stop()
	}
}

func (w *upstreamWriteWatch) finish() bool {
	w.mu.Lock()
	defer w.mu.Unlock()
	w.finished = true
	if w.timer != nil {
		w.timer.Stop()
	}
	return w.timedOut
}

func (w *upstreamWriteWatch) hasTimedOut() bool {
	w.mu.Lock()
	defer w.mu.Unlock()
	return w.timedOut
}

func (w *upstreamWriteWatch) timeoutError() error {
	return fmt.Errorf("upstream request write idle timeout after %s: %w", w.timeout, context.DeadlineExceeded)
}

type upstreamWriteBody struct {
	io.ReadCloser
	watch *upstreamWriteWatch
}

func (b *upstreamWriteBody) Read(buffer []byte) (int, error) {
	n, err := b.ReadCloser.Read(buffer)
	if n > 0 {
		b.watch.progress()
	}
	return n, err
}

func (t *idleTimeoutTransport) CloseIdleConnections() {
	if closer, ok := t.transport.(interface{ CloseIdleConnections() }); ok {
		closer.CloseIdleConnections()
	}
}

// The timer runs only while waiting for upstream data. A slow downstream
// client or application processing between reads does not consume the idle
// timeout, and each successful read starts a fresh waiting period.
type idleTimeoutBody struct {
	body       io.ReadCloser
	timeout    time.Duration
	cancel     context.CancelFunc
	timer      *time.Timer
	fired      chan struct{}
	timedOut   atomic.Bool
	writeWatch *upstreamWriteWatch
	parent     context.Context
	stopCancel func() bool
	closeOnce  sync.Once
	closeErr   error
}

func (b *idleTimeoutBody) Read(buffer []byte) (int, error) {
	if b.timedOut.Load() {
		return 0, b.timeoutError()
	}
	if len(buffer) == 0 {
		return b.body.Read(buffer)
	}
	// Response bodies support concurrent Close, but not concurrent Reads. Reuse
	// the same timer for each read rather than allocating one for every SSE chunk.
	if b.timer == nil {
		b.timer = time.AfterFunc(b.timeout, func() {
			b.timedOut.Store(true)
			b.cancel()
			close(b.fired)
		})
	} else {
		b.timer.Reset(b.timeout)
	}
	n, err := b.body.Read(buffer)
	if !b.timer.Stop() {
		<-b.fired
		log.Printf("upstream response read idle timeout after %s", b.timeout)
		return n, b.timeoutError()
	}
	if err != nil {
		if parentErr := b.parent.Err(); parentErr != nil {
			return n, parentErr
		}
		if b.writeWatch != nil && b.writeWatch.hasTimedOut() {
			return n, b.writeWatch.timeoutError()
		}
	}
	return n, err
}

func (b *idleTimeoutBody) timeoutError() error {
	return fmt.Errorf("upstream response read idle timeout after %s: %w", b.timeout, context.DeadlineExceeded)
}

func (b *idleTimeoutBody) Close() error {
	if b.writeWatch != nil {
		b.writeWatch.finish()
	}
	if b.stopCancel != nil {
		b.stopCancel()
	}
	err := b.closeBody()
	b.cancel()
	return err
}

func (b *idleTimeoutBody) closeBody() error {
	b.closeOnce.Do(func() { b.closeErr = b.body.Close() })
	return b.closeErr
}
