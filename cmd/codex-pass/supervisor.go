package main

import (
	"crypto/rand"
	"crypto/subtle"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"os/exec"
	"strings"
	"time"
)

const (
	supervisorControlEnv  = "CODEXPASS_INTERNAL_SUPERVISOR"
	supervisorRestartCode = 75
	supervisorHandshake   = 15 * time.Second
	supervisorStopWait    = 20 * time.Second
)

type supervisorCommand struct {
	executable  string
	arguments   []string
	environment []string
	stdin       io.Reader
	stdout      io.Writer
	stderr      io.Writer
}

// superviseProxy keeps the original process under its caller's control while
// starting a fresh worker for each scheduled restart. The control connection
// also lets a worker detect an unexpected supervisor exit.
func superviseProxy(spec supervisorCommand, interrupts <-chan os.Signal) int {
	diagnostics := spec.stderr
	if diagnostics == nil {
		diagnostics = io.Discard
	}
	for {
		select {
		case <-interrupts:
			return 0
		default:
		}
		listener, err := net.Listen("tcp", "127.0.0.1:0")
		if err != nil {
			fmt.Fprintln(diagnostics, "supervisor listen error:", err)
			return 1
		}
		var secretBytes [32]byte
		if _, err := rand.Read(secretBytes[:]); err != nil {
			listener.Close()
			fmt.Fprintln(diagnostics, "supervisor token error:", err)
			return 1
		}
		secret := hex.EncodeToString(secretBytes[:])
		control := listener.Addr().String() + "|" + secret
		command := exec.Command(spec.executable, spec.arguments...)
		command.Env = supervisorEnvironment(spec.environment, control)
		command.Stdin, command.Stdout, command.Stderr = spec.stdin, spec.stdout, spec.stderr
		if err := command.Start(); err != nil {
			listener.Close()
			fmt.Fprintln(diagnostics, "supervisor start error:", err)
			return 1
		}
		workerDone := make(chan error, 1)
		go func() { workerDone <- command.Wait() }()
		accepted := make(chan net.Conn)
		stopAccept := make(chan struct{})
		go acceptSupervisorWorker(listener, secret, accepted, stopAccept)
		timer := time.NewTimer(supervisorHandshake)
		var controlConn net.Conn
		select {
		case <-interrupts:
			close(stopAccept)
			listener.Close()
			timer.Stop()
			_ = command.Process.Kill()
			<-workerDone
			return 0
		case err := <-workerDone:
			close(stopAccept)
			listener.Close()
			timer.Stop()
			code := supervisorExitCode(err, diagnostics)
			if code == supervisorRestartCode {
				continue
			}
			return code
		case controlConn = <-accepted:
			close(stopAccept)
			listener.Close()
			timer.Stop()
		case <-timer.C:
			close(stopAccept)
			listener.Close()
			_ = command.Process.Kill()
			<-workerDone
			fmt.Fprintln(diagnostics, "supervisor error: worker did not connect")
			return 1
		}

		select {
		case <-interrupts:
			_ = controlConn.Close()
			waitTimer := time.NewTimer(supervisorStopWait)
			select {
			case <-workerDone:
				waitTimer.Stop()
			case <-waitTimer.C:
				_ = command.Process.Kill()
				<-workerDone
			}
			return 0
		case err := <-workerDone:
			_ = controlConn.Close()
			select {
			case <-interrupts:
				return 0
			default:
			}
			code := supervisorExitCode(err, diagnostics)
			if code != supervisorRestartCode {
				return code
			}
		}
	}
}

func supervisorEnvironment(environment []string, control string) []string {
	result := make([]string, 0, len(environment)+1)
	for _, value := range environment {
		key, _, _ := strings.Cut(value, "=")
		if !strings.EqualFold(key, supervisorControlEnv) {
			result = append(result, value)
		}
	}
	return append(result, supervisorControlEnv+"="+control)
}

func supervisorExitCode(err error, diagnostics io.Writer) int {
	if err == nil {
		return 0
	}
	var exit *exec.ExitError
	if errors.As(err, &exit) && exit.ExitCode() >= 0 {
		return exit.ExitCode()
	}
	fmt.Fprintln(diagnostics, "supervisor worker error:", err)
	return 1
}

func acceptSupervisorWorker(listener net.Listener, secret string, accepted chan<- net.Conn, stop <-chan struct{}) {
	for {
		conn, err := listener.Accept()
		if err != nil {
			return
		}
		_ = conn.SetDeadline(time.Now().Add(supervisorHandshake))
		provided := make([]byte, len(secret))
		_, err = io.ReadFull(conn, provided)
		if err != nil || subtle.ConstantTimeCompare(provided, []byte(secret)) != 1 {
			conn.Close()
			continue
		}
		if _, err := conn.Write([]byte{1}); err != nil {
			conn.Close()
			continue
		}
		_ = conn.SetDeadline(time.Time{})
		select {
		case accepted <- conn:
		case <-stop:
			conn.Close()
		}
		return
	}
}

// connectSupervisor joins the authenticated control channel and reports when
// it closes, including when the parent is terminated without handling a signal.
func connectSupervisor(control string) (<-chan struct{}, func(), error) {
	address, secret, found := strings.Cut(control, "|")
	host, _, err := net.SplitHostPort(address)
	if !found || err != nil || host != "127.0.0.1" || len(secret) != 64 {
		return nil, nil, errors.New("invalid supervisor connection details")
	}
	conn, err := net.DialTimeout("tcp", address, supervisorHandshake)
	if err != nil {
		return nil, nil, err
	}
	_ = conn.SetDeadline(time.Now().Add(supervisorHandshake))
	if _, err := io.WriteString(conn, secret); err != nil {
		conn.Close()
		return nil, nil, err
	}
	var ack [1]byte
	if _, err := io.ReadFull(conn, ack[:]); err != nil || ack[0] != 1 {
		conn.Close()
		return nil, nil, errors.New("supervisor did not acknowledge the worker")
	}
	_ = conn.SetDeadline(time.Time{})
	parentGone := make(chan struct{})
	go func() {
		_, _ = io.Copy(io.Discard, conn)
		close(parentGone)
	}()
	return parentGone, func() { _ = conn.Close() }, nil
}
