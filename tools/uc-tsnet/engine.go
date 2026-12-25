package main

import (
	"context"
	"encoding/json"
	"fmt"
	"net"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"tailscale.com/tsnet"
)

const AppVersion = "0.3.1"

// TunnelStatus is the sanitized status snapshot returned by GET /v1/status.
type TunnelStatus struct {
	Version         string    `json:"version"`
	Running         bool      `json:"running"`
	Hostname        string    `json:"hostname"`
	FQDN            string    `json:"fqdn"`
	StateDir        string    `json:"stateDir"`
	AuthURL         string    `json:"authUrl"`
	LoggedIn        bool      `json:"loggedIn"`
	TailscaleStatus string    `json:"tailscaleStatus"`
	ActivePorts     []int     `json:"activePorts"`
	RouteCount      int       `json:"routeCount"`
	EnabledRoutes   int       `json:"enabledRoutes"`
	BlockedPorts    []int     `json:"blockedPorts"`
	LastError       string    `json:"lastError,omitempty"`
	UpdatedAt       time.Time `json:"updatedAt"`
}

type swapHandler struct {
	ptr atomic.Pointer[http.Handler]
}

func newSwapHandler(h http.Handler) *swapHandler {
	sh := &swapHandler{}
	sh.Store(h)
	return sh
}

func (sh *swapHandler) Store(h http.Handler) {
	sh.ptr.Store(&h)
}

func (sh *swapHandler) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	if hp := sh.ptr.Load(); hp != nil && *hp != nil {
		(*hp).ServeHTTP(w, r)
		return
	}
	http.Error(w, "service unavailable", http.StatusServiceUnavailable)
}

type activeListener struct {
	port     int
	listener net.Listener
	server   *http.Server
	handler  *swapHandler
}

// Engine manages the tsnet node lifecycle, Funnel listeners, routes, and audit log.
type Engine struct {
	hostname         string
	stateDir         string
	blockedPorts     map[int]bool
	proxySecret      string
	proxyProofTarget string
	audit            *AuditRing

	mu              sync.Mutex
	reloadMu        sync.Mutex
	reloadGen       uint64
	running         bool
	shuttingDown    bool
	routes          []RouteRule
	listeners       map[int]*activeListener
	srv             *tsnet.Server
	watchCancel     context.CancelFunc
	authURL         string
	fqdn            string
	loggedIn        bool
	tailscaleStatus string
	lastError       string
	updatedAt       time.Time
}

// NewEngine creates a tunnel Engine in the default-off (stopped) state.
func NewEngine(hostname, stateDir string, blockedPorts map[int]bool) *Engine {
	hostname = strings.TrimSpace(hostname)
	if hostname == "" {
		hostname = DefaultHostname
	}
	if blockedPorts == nil {
		blockedPorts = make(map[int]bool)
	}
	e := &Engine{
		hostname:        hostname,
		stateDir:        strings.TrimSpace(stateDir),
		blockedPorts:    blockedPorts,
		audit:           NewAuditRing(MaxAuditEntries),
		listeners:       make(map[int]*activeListener),
		routes:          []RouteRule{},
		tailscaleStatus: "Stopped",
		updatedAt:       time.Now().UTC(),
	}
	e.loadPersistedRoutes()
	return e
}

func (e *Engine) routesFilePath() string {
	if e.stateDir == "" {
		return ""
	}
	return filepath.Join(e.stateDir, "routes.json")
}

func (e *Engine) loadPersistedRoutes() {
	path := e.routesFilePath()
	if path == "" {
		return
	}
	raw, err := os.ReadFile(path)
	if err != nil || len(raw) == 0 {
		return
	}
	var saved []RouteRule
	if err := json.Unmarshal(raw, &saved); err != nil {
		return
	}
	if validated, err := ValidateRoutes(saved, e.blockedPorts); err == nil {
		e.routes = validated
	}
}

func (e *Engine) persistRoutes(routes []RouteRule) error {
	path := e.routesFilePath()
	if path == "" {
		return nil
	}
	if err := os.MkdirAll(e.stateDir, 0o700); err != nil {
		return fmt.Errorf("create state dir: %w", err)
	}
	data, err := json.MarshalIndent(routes, "", "  ")
	if err != nil {
		return fmt.Errorf("marshal routes: %w", err)
	}
	f, err := os.CreateTemp(e.stateDir, "routes-*.tmp")
	if err != nil {
		return fmt.Errorf("create routes temp file: %w", err)
	}
	tmp := f.Name()
	cleanup := true
	defer func() {
		if cleanup {
			_ = os.Remove(tmp)
		}
	}()
	if err := f.Chmod(0o600); err != nil {
		_ = f.Close()
		return fmt.Errorf("chmod routes temp file: %w", err)
	}
	if _, err := f.Write(data); err != nil {
		_ = f.Close()
		return fmt.Errorf("write routes temp file: %w", err)
	}
	if err := f.Close(); err != nil {
		return fmt.Errorf("close routes temp file: %w", err)
	}
	if err := os.Rename(tmp, path); err != nil {
		return fmt.Errorf("commit routes file: %w", err)
	}
	cleanup = false
	return nil
}

// Status returns a snapshot of the current tunnel state.
func (e *Engine) Status() TunnelStatus {
	e.mu.Lock()
	defer e.mu.Unlock()

	ports := make(map[int]bool, len(e.listeners))
	for p := range e.listeners {
		ports[p] = true
	}
	enabledCount := 0
	for _, r := range e.routes {
		if r.Enabled {
			enabledCount++
		}
	}
	return TunnelStatus{
		Version:         AppVersion,
		Running:         e.running,
		Hostname:        e.hostname,
		FQDN:            e.fqdn,
		StateDir:        e.stateDir,
		AuthURL:         e.authURL,
		LoggedIn:        e.loggedIn,
		TailscaleStatus: e.tailscaleStatus,
		ActivePorts:     SortedPorts(ports),
		RouteCount:      len(e.routes),
		EnabledRoutes:   enabledCount,
		BlockedPorts:    SortedPorts(e.blockedPorts),
		LastError:       e.lastError,
		UpdatedAt:       e.updatedAt,
	}
}

// Routes returns sanitized copies of all configured routes.
func (e *Engine) Routes() []PublicRouteRule {
	e.mu.Lock()
	defer e.mu.Unlock()

	out := make([]PublicRouteRule, len(e.routes))
	for i, r := range e.routes {
		out[i] = r.ToPublic()
	}
	return out
}

// SetRoutes validates and atomically replaces the route table, persisting it under stateDir.
// If the tunnel is currently running, Funnel listeners are reloaded immediately.
func (e *Engine) SetRoutes(routes []RouteRule) ([]PublicRouteRule, error) {
	// Preserve existing bearer tokens when UI submits sanitized routes without re-entering secrets.
	e.mu.Lock()
	existingTokens := make(map[string]string, len(e.routes))
	for _, old := range e.routes {
		if old.ID != "" && old.BearerToken != "" {
			existingTokens[old.ID] = old.BearerToken
		}
	}
	e.mu.Unlock()

	merged := make([]RouteRule, len(routes))
	copy(merged, routes)
	for i := range merged {
		if strings.EqualFold(strings.TrimSpace(merged[i].AuthMode), AuthModeBearer) &&
			strings.TrimSpace(merged[i].BearerToken) == "" {
			if prevTok, ok := existingTokens[strings.TrimSpace(merged[i].ID)]; ok {
				merged[i].BearerToken = prevTok
			}
		}
	}

	validated, err := ValidateRoutes(merged, e.blockedPorts)
	if err != nil {
		return nil, err
	}

	e.mu.Lock()
	if err := e.persistRoutes(validated); err != nil {
		e.mu.Unlock()
		return nil, err
	}
	e.routes = validated
	e.reloadGen++
	e.updatedAt = time.Now().UTC()
	isRunning := e.running && !e.shuttingDown
	e.mu.Unlock()

	if isRunning {
		if err := e.reloadListeners(); err != nil {
			e.setLastError(err.Error())
			return nil, err
		}
	}
	return e.Routes(), nil
}

// Logs returns up to limit sanitized audit entries from the ring buffer.
func (e *Engine) Logs(limit int) []AuditEntry {
	return e.audit.List(limit)
}

// ClearLogs empties the in-memory audit ring buffer.
func (e *Engine) ClearLogs() {
	e.audit.Clear()
}

// Start initializes tsnet (if needed) and opens Funnel listeners for enabled routes.
func (e *Engine) Start() error {
	e.mu.Lock()
	if e.shuttingDown {
		e.mu.Unlock()
		return fmt.Errorf("engine is shutting down")
	}
	e.mu.Unlock()

	srv, err := e.ensureServer()
	if err != nil {
		e.setLastError(err.Error())
		return err
	}

	e.mu.Lock()
	if e.shuttingDown || e.srv != srv {
		e.mu.Unlock()
		return fmt.Errorf("engine stopped during startup")
	}
	e.running = true
	e.lastError = ""
	e.updatedAt = time.Now().UTC()
	e.mu.Unlock()

	// Kick off status watcher for AuthURL / FQDN updates.
	e.startStatusWatcher(srv)

	if err := e.reloadListeners(); err != nil {
		e.setLastError(err.Error())
		return err
	}
	return nil
}

// Stop is the emergency stop: it immediately closes all Funnel HTTP servers
// and listeners, severing active external connections while keeping tsnet-state.
func (e *Engine) Stop() {
	e.mu.Lock()
	e.running = false
	e.reloadGen++
	toClose := make([]*activeListener, 0, len(e.listeners))
	for _, al := range e.listeners {
		toClose = append(toClose, al)
	}
	e.listeners = make(map[int]*activeListener)
	if !e.loggedIn {
		e.tailscaleStatus = "Stopped"
	}
	e.updatedAt = time.Now().UTC()
	e.mu.Unlock()

	for _, al := range toClose {
		_ = al.server.Close()
		_ = al.listener.Close()
	}
}

// Shutdown stops all listeners, cancels background polling, and closes tsnet.Server.
func (e *Engine) Shutdown() {
	e.mu.Lock()
	e.shuttingDown = true
	e.mu.Unlock()

	e.Stop()

	e.mu.Lock()
	cancel := e.watchCancel
	e.watchCancel = nil
	srv := e.srv
	e.srv = nil
	e.tailscaleStatus = "Shutdown"
	e.updatedAt = time.Now().UTC()
	e.mu.Unlock()

	if cancel != nil {
		cancel()
	}
	if srv != nil {
		_ = srv.Close()
	}
}

func (e *Engine) ensureServer() (*tsnet.Server, error) {
	e.mu.Lock()
	if e.srv != nil {
		srv := e.srv
		e.mu.Unlock()
		return srv, nil
	}
	hostname := e.hostname
	stateDir := e.stateDir
	e.mu.Unlock()

	if stateDir != "" {
		if err := os.MkdirAll(stateDir, 0o700); err != nil {
			return nil, fmt.Errorf("create state dir %q: %w", stateDir, err)
		}
	}

	srv := &tsnet.Server{
		Hostname: hostname,
		Dir:      stateDir,
		Logf:     func(format string, args ...any) {}, // Keep stdout clean for JSON ready event.
	}

	e.mu.Lock()
	if e.srv != nil {
		existing := e.srv
		e.mu.Unlock()
		_ = srv.Close()
		return existing, nil
	}
	e.srv = srv
	e.tailscaleStatus = "Starting"
	e.updatedAt = time.Now().UTC()
	e.mu.Unlock()

	return srv, nil
}

func (e *Engine) startStatusWatcher(srv *tsnet.Server) {
	e.mu.Lock()
	if e.watchCancel != nil || e.shuttingDown || e.srv != srv {
		e.mu.Unlock()
		return
	}
	ctx, cancel := context.WithCancel(context.Background())
	e.watchCancel = cancel
	e.mu.Unlock()

	go func() {
		ticker := time.NewTicker(2 * time.Second)
		defer ticker.Stop()

		poll := func() {
			pctx, pcancel := context.WithTimeout(ctx, 5*time.Second)
			defer pcancel()

			lc, err := srv.LocalClient()
			if err != nil {
				return
			}
			st, err := lc.StatusWithoutPeers(pctx)
			if err != nil || st == nil {
				return
			}
			fqdn := ""
			if st.Self != nil {
				fqdn = strings.TrimSuffix(st.Self.DNSName, ".")
			}

			e.mu.Lock()
			if e.shuttingDown || e.srv != srv {
				e.mu.Unlock()
				return
			}
			e.tailscaleStatus = st.BackendState
			e.authURL = st.AuthURL
			e.fqdn = fqdn
			e.loggedIn = st.BackendState == "Running"
			e.updatedAt = time.Now().UTC()
			e.mu.Unlock()
		}

		poll()
		for {
			select {
			case <-ctx.Done():
				return
			case <-ticker.C:
				poll()
			}
		}
	}()
}

// SetProxySecret sets an optional per-session secret stamped on `X-UC-Proxy-Secret`
// strictly for the bound `proxyProofTarget` loopback origin (M13).
func (e *Engine) SetProxySecret(secret string) {
	e.mu.Lock()
	e.proxySecret = strings.TrimSpace(secret)
	e.mu.Unlock()
}

// SetProxyProofTarget binds (or clears, when empty) the exact loopback origin of the
// UC-managed standard MCP gateway authorized to receive `X-UC-Proxy-Secret` (M13).
// Hot-reloads active Funnel listeners immediately so gateway port changes or stops stay fail-closed.
func (e *Engine) SetProxyProofTarget(rawTarget string) (string, error) {
	norm, err := NormalizeLoopbackTargetOrigin(rawTarget)
	if err != nil {
		return "", err
	}
	if norm != "" {
		if u, err := url.Parse(norm); err == nil {
			if p, err := strconv.Atoi(u.Port()); err == nil && e.blockedPorts[p] {
				return "", fmt.Errorf("target port %d is blocked", p)
			}
		}
	}

	e.mu.Lock()
	e.proxyProofTarget = norm
	e.reloadGen++
	e.updatedAt = time.Now().UTC()
	isRunning := e.running && !e.shuttingDown
	e.mu.Unlock()

	if isRunning {
		if err := e.reloadListeners(); err != nil {
			e.setLastError(err.Error())
			return "", err
		}
	}
	return norm, nil
}

// ProxyProofTarget returns the currently bound trusted gateway origin (empty means fail-closed).
func (e *Engine) ProxyProofTarget() string {
	e.mu.Lock()
	defer e.mu.Unlock()
	return e.proxyProofTarget
}

// currentFQDN returns the active Tailscale node DNS name (without trailing dot), if known.
func (e *Engine) currentFQDN() string {
	e.mu.Lock()
	defer e.mu.Unlock()
	return e.fqdn
}

func (e *Engine) reloadListeners() error {
	// Serialize listener reloads so a stale hot-reload can never overwrite a newer clear/stop.
	e.reloadMu.Lock()
	defer e.reloadMu.Unlock()

	// Atomically read the freshest routes + proxyProofTarget and swap all existing listeners
	// under the SAME mutex hold so an older target can never overwrite a concurrent clear.
	e.mu.Lock()
	srv := e.srv
	running := e.running && !e.shuttingDown
	if !running {
		e.mu.Unlock()
		return nil
	}
	snapGen := e.reloadGen
	proxySecret := e.proxySecret
	proxyProofTarget := e.proxyProofTarget
	routes := make([]RouteRule, len(e.routes))
	copy(routes, e.routes)

	neededPorts := make(map[int]bool)
	for _, r := range routes {
		if r.Enabled && AllowedFunnelPorts[r.PublicPort] {
			neededPorts[r.PublicPort] = true
		}
	}

	var toClose []*activeListener
	for port, al := range e.listeners {
		if !neededPorts[port] {
			toClose = append(toClose, al)
			delete(e.listeners, port)
		} else {
			// Hot-swap handler atomically using the latest state read under e.mu.
			al.handler.Store(NewPortHandlerWithOriginAndSecret(port, routes, e.audit, e.currentFQDN, proxySecret, proxyProofTarget))
		}
	}
	missing := make([]int, 0)
	if srv != nil {
		for port := range neededPorts {
			if _, exists := e.listeners[port]; !exists {
				missing = append(missing, port)
			}
		}
	}
	e.mu.Unlock()

	for _, al := range toClose {
		_ = al.server.Close()
		_ = al.listener.Close()
	}

	if srv == nil || len(missing) == 0 {
		return nil
	}

	// Open all newly needed listeners first; roll back all newly opened ones on partial failure.
	opened := make([]*activeListener, 0, len(missing))
	rollbackOpened := func() {
		for _, al := range opened {
			_ = al.server.Close()
			_ = al.listener.Close()
		}
	}

	for _, port := range missing {
		addr := fmt.Sprintf(":%d", port)
		ln, err := srv.ListenFunnel("tcp", addr)
		if err != nil {
			rollbackOpened()
			return fmt.Errorf("listen funnel on %s: %w", addr, err)
		}
		sh := newSwapHandler(NewPortHandlerWithOriginAndSecret(port, routes, e.audit, e.currentFQDN, proxySecret, proxyProofTarget))
		httpSrv := &http.Server{
			Handler:           sh,
			ReadHeaderTimeout: 15 * time.Second,
		}
		opened = append(opened, &activeListener{
			port:     port,
			listener: ln,
			server:   httpSrv,
			handler:  sh,
		})
	}

	if len(opened) > 0 {
		e.mu.Lock()
		if !e.running || e.shuttingDown || e.srv != srv {
			e.mu.Unlock()
			rollbackOpened()
			return nil
		}
		// If routes or proxyProofTarget changed while ListenFunnel was in flight, refresh newly
		// opened handlers with the latest state before serving so stale target can never leak.
		if e.reloadGen != snapGen {
			latestRoutes := make([]RouteRule, len(e.routes))
			copy(latestRoutes, e.routes)
			latestSecret := e.proxySecret
			latestTarget := e.proxyProofTarget
			for _, al := range opened {
				al.handler.Store(NewPortHandlerWithOriginAndSecret(al.port, latestRoutes, e.audit, e.currentFQDN, latestSecret, latestTarget))
			}
		}
		for _, al := range opened {
			e.listeners[al.port] = al
		}
		e.updatedAt = time.Now().UTC()
		e.mu.Unlock()

		for _, al := range opened {
			go func(s *http.Server, l net.Listener) {
				_ = s.Serve(l)
			}(al.server, al.listener)
		}
	}

	return nil
}

func (e *Engine) setLastError(msg string) {
	e.mu.Lock()
	e.lastError = msg
	e.updatedAt = time.Now().UTC()
	e.mu.Unlock()
}
