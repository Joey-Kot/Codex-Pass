package main

import (
	"context"
	"errors"
	"log"
	"net"
	"net/http"
	"os"
	"sync"
	"time"
)

const restartIdlePeriod = time.Minute

// requestActivity includes the entire handler lifetime, including streaming
// responses. The lock also prevents a new handler from starting between the
// idle check and the beginning of a restart.
type requestActivity struct {
	mu         sync.Mutex
	active     int
	idleSince  time.Time
	restarting bool
	changed    chan struct{}
}

func newRequestActivity() *requestActivity {
	return &requestActivity{idleSince: time.Now(), changed: make(chan struct{}, 1)}
}

func (a *requestActivity) handler(next http.Handler) http.Handler {
	return http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		a.mu.Lock()
		if a.restarting {
			a.mu.Unlock()
			writer.Header().Set("Retry-After", "1")
			http.Error(writer, "server restarting", http.StatusServiceUnavailable)
			return
		}
		a.active++
		if a.active == 1 {
			a.notify()
		}
		a.mu.Unlock()
		defer func() {
			a.mu.Lock()
			a.active--
			if a.active == 0 {
				a.idleSince = time.Now()
				a.notify()
			}
			a.mu.Unlock()
		}()
		next.ServeHTTP(writer, request)
	})
}

// notify is called with a.mu held; changes may be coalesced because the waiter
// always checks the current state while holding the same lock.
func (a *requestActivity) notify() {
	select {
	case a.changed <- struct{}{}:
	default:
	}
}

// waitForRestart starts the idle window only after the configured interval.
// It returns with new requests blocked if a complete idle window is reached.
func (a *requestActivity) waitForRestart(ctx context.Context, interval, idlePeriod time.Duration) bool {
	timer := time.NewTimer(interval)
	select {
	case <-ctx.Done():
		timer.Stop()
		return false
	case <-timer.C:
	}
	eligibleSince := time.Now()
	log.Printf("scheduled restart is due; waiting for %s without requests", idlePeriod)

	for {
		if ctx.Err() != nil {
			return false
		}
		a.mu.Lock()
		var wait time.Duration
		if a.active == 0 {
			idleSince := a.idleSince
			if idleSince.Before(eligibleSince) {
				idleSince = eligibleSince
			}
			wait = time.Until(idleSince.Add(idlePeriod))
			if wait <= 0 {
				a.restarting = true
				a.mu.Unlock()
				return true
			}
		} else {
			wait = -1
		}
		a.mu.Unlock()

		var timeout <-chan time.Time
		if wait >= 0 {
			timer = time.NewTimer(wait)
			timeout = timer.C
		}
		select {
		case <-ctx.Done():
			if timeout != nil {
				timer.Stop()
			}
			return false
		case <-a.changed:
		case <-timeout:
		}
		if timeout != nil {
			timer.Stop()
		}
	}
}

// serveProxyServer waits for shutdown to finish before allowing resources to
// close or the process to restart. Scheduled restarts have no forced timeout.
func serveProxyServer(server *http.Server, listener net.Listener, activity *requestActivity, interval, idlePeriod time.Duration, interrupts <-chan os.Signal) (bool, error) {
	serverDone := make(chan error, 1)
	go func() { serverDone <- server.Serve(listener) }()

	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	var restartReady <-chan struct{}
	if activity != nil {
		ready := make(chan struct{})
		waitDone := make(chan struct{})
		go func() {
			defer close(waitDone)
			if activity.waitForRestart(ctx, interval, idlePeriod) {
				close(ready)
			}
		}()
		defer func() {
			cancel()
			<-waitDone
		}()
		restartReady = ready
	}

	restarting := false
	select {
	case err := <-serverDone:
		if errors.Is(err, http.ErrServerClosed) {
			return false, nil
		}
		return false, err
	case <-interrupts:
		cancel()
		shutdownOnInterrupt(server)
	case <-restartReady:
		restarting = true
		log.Print("scheduled restart: no requests remain; shutting down")
		shutdownContext, shutdownCancel := context.WithCancel(context.Background())
		shutdownDone := make(chan error, 1)
		go func() { shutdownDone <- server.Shutdown(shutdownContext) }()
		select {
		case <-interrupts:
			restarting = false
			shutdownCancel()
			<-shutdownDone
			shutdownOnInterrupt(server)
		case err := <-shutdownDone:
			if err != nil {
				shutdownCancel()
				return false, err
			}
		}
		shutdownCancel()
		// A stop and a completed shutdown may become ready at the same time.
		select {
		case <-interrupts:
			restarting = false
		default:
		}
	}

	if err := <-serverDone; err != nil && !errors.Is(err, http.ErrServerClosed) {
		return false, err
	}
	return restarting, nil
}

func shutdownOnInterrupt(server *http.Server) {
	shutdownContext, cancel := context.WithTimeout(context.Background(), 15*time.Second)
	defer cancel()
	if err := server.Shutdown(shutdownContext); err != nil {
		log.Printf("shutdown error: %v", err)
		_ = server.Close()
	}
}
