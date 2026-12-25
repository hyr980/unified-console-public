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
	"syscall"
	"time"
)

func main() {
	hostname := flag.String("hostname", DefaultHostname, "Tailscale node hostname")
	stateDir := flag.String("state-dir", "", "Persistent directory for tsnet login state")
	controlAddr := flag.String("control-addr", "127.0.0.1:0", "Localhost-only control API bind address")
	controlToken := flag.String("control-token", "", "Optional bearer token for local control API requests")
	blockedPortsRaw := flag.String("blocked-ports", "", "Comma-separated UC core service ports that routes may never target")
	flag.Parse()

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

	ln, err := net.Listen("tcp", *controlAddr)
	if err != nil {
		fmt.Fprintf(os.Stderr, "failed to listen on %q: %v\n", *controlAddr, err)
		os.Exit(1)
	}

	engine := NewEngine(*hostname, *stateDir, blockedPorts)
	done := make(chan struct{})
	var closeOnce func()
	closed := false
	shutdown := func() {
		if !closed {
			closed = true
			close(done)
		}
	}
	closeOnce = shutdown

	httpSrv := &http.Server{
		Handler:           NewControlHandler(engine, *controlToken, closeOnce),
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
