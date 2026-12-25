package main

import (
	"context"
	"encoding/json"
	"flag"
	"fmt"
	"net"
	"net/http"
	"os"
	"os/signal"
	"strings"
	"sync"
	"syscall"
	"time"
)

func main() {
	hostname := flag.String("hostname", DefaultHostname, "Tailscale node hostname")
	stateDir := flag.String("state-dir", "", "Persistent directory for tsnet login state")
	controlAddr := flag.String("control-addr", "127.0.0.1:0", "Localhost-only control API bind address")
	controlTokenFlag := flag.String("control-token", "", "Bearer token for local control API requests (prefer UC_TSNET_CONTROL_TOKEN env)")
	blockedPortsRaw := flag.String("blocked-ports", "", "Comma-separated UC core service ports that routes may never target")
	flag.Parse()

	// Prefer environment variable so the control token is not exposed in process command-line arguments.
	controlToken := strings.TrimSpace(os.Getenv("UC_TSNET_CONTROL_TOKEN"))
	if controlToken == "" {
		controlToken = strings.TrimSpace(*controlTokenFlag)
	}
	if controlToken == "" {
		fmt.Fprintln(os.Stderr, "control token is required via UC_TSNET_CONTROL_TOKEN or --control-token")
		os.Exit(2)
	}

	host, _, err := net.SplitHostPort(*controlAddr)
	if err != nil {
		fmt.Fprintf(os.Stderr, "invalid --control-addr %q: %v\n", *controlAddr, err)
		os.Exit(2)
	}
	if !isLoopbackHost(host) {
		fmt.Fprintf(os.Stderr, "--control-addr must bind to localhost or 127.0.0.1 (got %q)\n", host)
		os.Exit(2)
	}

	blockedPorts, err := ParseBlockedPorts(*blockedPortsRaw)
	if err != nil {
		fmt.Fprintf(os.Stderr, "invalid --blocked-ports: %v\n", err)
		os.Exit(2)
	}

	// Enforce single active uc-tsnet process per state-dir (prevents orphan/duplicate node competition).
	// Isolated test/dev directories lock their own independent `<stateDir>/uc-tsnet.lock`.
	dirLock, err := acquireStateDirLock(*stateDir)
	if err != nil {
		fmt.Fprintf(os.Stderr, "%v\n", err)
		os.Exit(3)
	}
	defer dirLock.Release()

	ln, err := net.Listen("tcp", *controlAddr)
	if err != nil {
		fmt.Fprintf(os.Stderr, "failed to listen on %q: %v\n", *controlAddr, err)
		os.Exit(1)
	}

	// Never allow a Funnel route to proxy back into uc-tsnet's own control port.
	if tcpAddr, ok := ln.Addr().(*net.TCPAddr); ok && tcpAddr.Port > 0 {
		blockedPorts[tcpAddr.Port] = true
	}

	engine := NewEngine(*hostname, *stateDir, blockedPorts)
	engine.SetProxySecret(os.Getenv("UC_TSNET_PROXY_SECRET"))
	if initialTarget := strings.TrimSpace(os.Getenv("UC_TSNET_PROXY_PROOF_TARGET")); initialTarget != "" {
		if _, err := engine.SetProxyProofTarget(initialTarget); err != nil {
			fmt.Fprintf(os.Stderr, "invalid UC_TSNET_PROXY_PROOF_TARGET: %v\n", err)
			os.Exit(2)
		}
	}
	done := make(chan struct{})
	var closeOnce sync.Once
	shutdown := func() {
		closeOnce.Do(func() {
			close(done)
		})
	}

	httpSrv := &http.Server{
		Handler:           NewControlHandler(engine, controlToken, shutdown),
		ReadHeaderTimeout: 10 * time.Second,
	}

	go func() {
		if err := httpSrv.Serve(ln); err != nil && err != http.ErrServerClosed {
			fmt.Fprintf(os.Stderr, "control server error: %v\n", err)
			os.Exit(1)
		}
	}()

	ready := map[string]any{
		"event":       "ready",
		"controlAddr": ln.Addr().String(),
		"version":     AppVersion,
	}
	_ = json.NewEncoder(os.Stdout).Encode(ready)

	sigCh := make(chan os.Signal, 1)
	signal.Notify(sigCh, os.Interrupt, syscall.SIGTERM)

	select {
	case <-sigCh:
	case <-done:
	}

	engine.Shutdown()
	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
	defer cancel()
	_ = httpSrv.Shutdown(ctx)
}

func isLoopbackHost(host string) bool {
	h := strings.ToLower(strings.TrimSpace(host))
	return h == "127.0.0.1" || h == "localhost"
}
