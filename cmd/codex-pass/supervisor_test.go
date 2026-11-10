package main

import (
	"bufio"
	"bytes"
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
	"time"
)

// The helper runs on every platform so the supervisor lifecycle can be
// exercised even on hosts that cannot execute the Windows binary.
func TestProxySupervisorLifecycle(t *testing.T) {
	const helperEnv = "CODEXPASS_TEST_SUPERVISOR_HELPER"
	const countEnv = "CODEXPASS_TEST_SUPERVISOR_COUNT_FILE"
	const modeEnv = "CODEXPASS_TEST_SUPERVISOR_MODE"
	if os.Getenv(helperEnv) == "1" {
		if control := os.Getenv(supervisorControlEnv); control != "" {
			parentGone, cleanup, err := connectSupervisor(control)
			if err != nil {
				fmt.Fprintln(os.Stderr, err)
				os.Exit(1)
			}
			countPath := os.Getenv(countEnv)
			previous, _ := os.ReadFile(countPath)
			generation, _ := strconv.Atoi(string(previous))
			generation++
			if err := os.WriteFile(countPath, []byte(strconv.Itoa(generation)), 0o600); err != nil {
				fmt.Fprintln(os.Stderr, err)
				os.Exit(1)
			}
			fmt.Printf("worker %d %d\n", generation, os.Getpid())
			if generation == 1 && os.Getenv(modeEnv) == "restart" {
				cleanup()
				os.Exit(supervisorRestartCode)
			}
			if os.Getenv(modeEnv) == "failure" {
				cleanup()
				os.Exit(2)
			}
			<-parentGone
			fmt.Printf("stopped %d\n", os.Getpid())
			cleanup()
			os.Exit(0)
		}
		fmt.Printf("supervisor %d\n", os.Getpid())
		interrupts := make(chan os.Signal, 1)
		go func() {
			if _, err := bufio.NewReader(os.Stdin).ReadByte(); err == nil {
				interrupts <- os.Interrupt
			}
		}()
		code := superviseProxy(supervisorCommand{
			executable:  os.Args[0],
			arguments:   []string{"-test.run=^TestProxySupervisorLifecycle$"},
			environment: os.Environ(),
			stdin:       os.Stdin,
			stdout:      os.Stdout,
			stderr:      os.Stderr,
		}, interrupts)
		os.Exit(code)
	}

	for _, mode := range []string{"restart", "parent-death", "failure"} {
		t.Run(mode, func(t *testing.T) {
			ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
			defer cancel()
			command := exec.CommandContext(ctx, os.Args[0], "-test.run=^TestProxySupervisorLifecycle$")
			command.Env = append(os.Environ(),
				helperEnv+"=1",
				countEnv+"="+filepath.Join(t.TempDir(), "count"),
				modeEnv+"="+mode,
				supervisorControlEnv+"=",
			)
			stdin, err := command.StdinPipe()
			if err != nil {
				t.Fatal(err)
			}
			stdout, err := command.StdoutPipe()
			if err != nil {
				t.Fatal(err)
			}
			var diagnostics bytes.Buffer
			command.Stderr = &diagnostics
			if err := command.Start(); err != nil {
				t.Fatal(err)
			}
			waited := false
			t.Cleanup(func() {
				if !waited {
					_ = command.Process.Kill()
					_ = command.Wait()
				}
			})
			lines := make(chan string, 8)
			go func() {
				scanner := bufio.NewScanner(stdout)
				for scanner.Scan() {
					lines <- scanner.Text()
				}
				close(lines)
			}()
			next := func() string {
				t.Helper()
				select {
				case line, ok := <-lines:
					if !ok {
						t.Fatal("supervisor output ended early")
					}
					return line
				case <-ctx.Done():
					t.Fatal("timed out waiting for supervisor output")
					return ""
				}
			}
			if want := fmt.Sprintf("supervisor %d", command.Process.Pid); next() != want {
				t.Fatalf("wrong supervisor PID, expected %s", want)
			}
			var firstPID int
			if line := next(); scanLine(line, "worker 1 %d", &firstPID) != nil || firstPID == command.Process.Pid {
				t.Fatalf("invalid first worker: %q", line)
			}
			if mode == "failure" {
				err := command.Wait()
				waited = true
				var exit *exec.ExitError
				if !errors.As(err, &exit) || exit.ExitCode() != 2 {
					t.Fatalf("worker failure exit=%v, want code 2", err)
				}
				return
			}
			workerPID := firstPID
			if mode == "restart" {
				if line := next(); scanLine(line, "worker 2 %d", &workerPID) != nil || workerPID == firstPID || workerPID == command.Process.Pid {
					t.Fatalf("invalid replacement worker: %q", line)
				}
				if _, err := io.WriteString(stdin, "stop\n"); err != nil {
					t.Fatal(err)
				}
			} else {
				if err := command.Process.Kill(); err != nil {
					t.Fatal(err)
				}
			}
			if want := fmt.Sprintf("stopped %d", workerPID); next() != want {
				t.Fatalf("worker did not stop after supervisor exit; expected %s", want)
			}
			err = command.Wait()
			waited = true
			if mode == "restart" && err != nil {
				t.Fatalf("supervisor exit: %v: %s", err, diagnostics.String())
			}
		})
	}
}

func scanLine(line, format string, value *int) error {
	_, err := fmt.Sscanf(strings.TrimSpace(line), format, value)
	return err
}

func TestSupervisorStartFailureWithoutStandardHandles(t *testing.T) {
	code := superviseProxy(supervisorCommand{
		executable: filepath.Join(t.TempDir(), "missing-executable"),
	}, nil)
	if code != 1 {
		t.Fatalf("supervisor exit=%d, want 1", code)
	}
}
