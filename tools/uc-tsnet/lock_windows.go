//go:build windows

package main

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"unsafe"
)

var (
	kernel32DLL  = syscall.NewLazyDLL("kernel32.dll")
	procLockEx   = kernel32DLL.NewProc("LockFileEx")
	procUnlockEx = kernel32DLL.NewProc("UnlockFileEx")
)

const (
	lockfileFailImmediately = 0x00000001
	lockfileExclusiveLock   = 0x00000002
)

type stateDirLock struct {
	file *os.File
	path string
}

// acquireStateDirLock acquires a non-blocking OS exclusive lock on `<stateDir>/uc-tsnet.lock`.
// Prevents multiple uc-tsnet processes from competing on the same tsnet state-dir while
// allowing independent isolated state-dirs to coexist cleanly. The OS kernel automatically
// releases the lock if the owning process exits or crashes abnormally.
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
	var ov syscall.Overlapped
	r1, _, callErr := procLockEx.Call(
		f.Fd(),
		uintptr(lockfileExclusiveLock|lockfileFailImmediately),
		0,
		1,
		0,
		uintptr(unsafe.Pointer(&ov)),
	)
	if r1 == 0 {
		_ = f.Close()
		return nil, fmt.Errorf("state-dir %q is already locked by another running uc-tsnet process (%v)", dir, callErr)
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
	var ov syscall.Overlapped
	_, _, _ = procUnlockEx.Call(l.file.Fd(), 0, 1, 0, uintptr(unsafe.Pointer(&ov)))
	_ = l.file.Close()
	l.file = nil
}
