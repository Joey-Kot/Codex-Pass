//go:build unix

package main

import (
	"os"
	"syscall"
)

func prepareProxyProcess(proxyOptions) (bool, int, <-chan struct{}, func()) {
	return false, 0, nil, nil
}

func restartProcess() error {
	executable, err := os.Executable()
	if err != nil {
		return err
	}
	return syscall.Exec(executable, os.Args, os.Environ())
}
