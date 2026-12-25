//go:build !windows

package main

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"syscall"
)

type stateDirLock struct {
	file *os.File
	path string
}

// acquireStateDirLock acquires a non-blocking OS exclusive lock on `<stateDir>/uc-tsnet.lock`.
func acquireStateDirLock(stateDir string) (*stateDirLock, error) {
	dir := strings.TrimSpace(stateDir)
	if dir == "" {
		return nil, nil
	}
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return nil, fmt.Errorf("create state dir %q: %w", dir, err)
	}
	lockPath := filepath.Join(dir, "uc-tsnet.lock")
	f, err := os.OpenFile(lockPath, os.O_CREATE|os.O_RDWR, 0o600)
	if err != nil {
		return nil, fmt.Errorf("open state-dir lock %q: %w", lockPath, err)
	}
	if err := syscall.Flock(int(f.Fd()), syscall.LOCK_EX|syscall.LOCK_NB); err != nil {
		_ = f.Close()
		return nil, fmt.Errorf("state-dir %q is already locked by another running uc-tsnet process (%v)", dir, err)
	}
	_ = f.Truncate(0)
	_, _ = f.Seek(0, 0)
	_, _ = fmt.Fprintf(f, "pid=%d\n", os.Getpid())
	return &stateDirLock{file: f, path: lockPath}, nil
}

func (l *stateDirLock) Release() {
	if l == nil || l.file == nil {
		return
	}
	_ = syscall.Flock(int(l.file.Fd()), syscall.LOCK_UN)
	_ = l.file.Close()
	l.file = nil
}
