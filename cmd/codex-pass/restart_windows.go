package main

import (
	"errors"
	"fmt"
	"os"
	"os/signal"
	"syscall"
)

func prepareProxyProcess(options proxyOptions) (bool, int, <-chan struct{}, func()) {
	if control := os.Getenv(supervisorControlEnv); control != "" {
		parentGone, cleanup, err := connectSupervisor(control)
		if err != nil {
			fmt.Fprintln(os.Stderr, "supervisor connection error:", err)
			return true, 1, nil, nil
		}
		return false, 0, parentGone, cleanup
	}
	if options.restartMinutes == 0 {
		return false, 0, nil, nil
	}
	executable, err := os.Executable()
	if err != nil {
		fmt.Fprintln(os.Stderr, "supervisor error:", err)
		return true, 1, nil, nil
	}
	interrupts := make(chan os.Signal, 1)
	signal.Notify(interrupts, syscall.SIGINT, syscall.SIGTERM)
	defer signal.Stop(interrupts)
	spec := supervisorCommand{
		executable:  executable,
		arguments:   os.Args[1:],
		environment: os.Environ(),
	}
	// Windows services may start without one or more standard handles.
	if os.Stdin != nil {
		spec.stdin = os.Stdin
	}
	if os.Stdout != nil {
		spec.stdout = os.Stdout
	}
	if os.Stderr != nil {
		spec.stderr = os.Stderr
	}
	code := superviseProxy(spec, interrupts)
	return true, code, nil, nil
}

func restartProcess() error {
	return errors.New("Windows workers are restarted by their supervisor")
}
