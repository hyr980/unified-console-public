package main

import (
	"bufio"
	"bytes"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"strings"
	"sync"
	"testing"
	"time"
)

func TestValidateRoutesSecurity(t *testing.T) {
	blocked := map[int]bool{19390: true, 19391: true, 19392: true}

	t.Run("rejects non-funnel port", func(t *testing.T) {
		_, err := NormalizeAndValidateRoute(RouteRule{
			ID: "bad-port", Enabled: true, PublicPort: 8080,
			PathPrefix: "/app", TargetURL: "http://127.0.0.1:3000",
			AuthMode: AuthModeBearer, BearerToken: "secret",
		}, blocked)
		if err == nil {
			t.Fatal("expected error for disallowed funnel port 8080")
		}
	})

	t.Run("allows funnel ports 443 8443 10000", func(t *testing.T) {
		for _, port := range []int{443, 8443, 10000} {
			r, err := NormalizeAndValidateRoute(RouteRule{
				ID: fmt.Sprintf("ok-%d", port), Enabled: true, PublicPort: port,
				PathPrefix: "/app", TargetURL: "http://127.0.0.1:3000",
				AuthMode: AuthModeBearer, BearerToken: "secret",
			}, blocked)
			if err != nil {
				t.Fatalf("unexpected error for port %d: %v", port, err)
			}
			if r.PublicPort != port {
				t.Fatalf("got port %d want %d", r.PublicPort, port)
			}
		}
	})

	t.Run("rejects SSRF non-loopback targets", func(t *testing.T) {
		targets := []string{
			"http://example.com:80",
			"http://192.168.1.10:3000",
			"http://169.254.169.254:80",
			"http://[::1]:3000",
			"https://127.0.0.1:3000",
			"http://user:pass@127.0.0.1:3000",
			"http://127.0.0.1:3000?foo=bar",
			"http://127.0.0.1",
		}
		for _, target := range targets {
			_, err := NormalizeAndValidateRoute(RouteRule{
				ID: "ssrf", Enabled: false, PublicPort: 443,
				PathPrefix: "/app", TargetURL: target, AuthMode: AuthModeBearer,
			}, blocked)
			if err == nil {
				t.Fatalf("expected SSRF rejection for target %q", target)
			}
		}
	})

	t.Run("rejects blocked core ports", func(t *testing.T) {
		_, err := NormalizeAndValidateRoute(RouteRule{
			ID: "core", Enabled: true, PublicPort: 443,
			PathPrefix: "/office", TargetURL: "http://127.0.0.1:19391",
			AuthMode: AuthModeBearer, BearerToken: "secret",
		}, blocked)
		if err == nil {
			t.Fatal("expected blocked core port rejection")
		}
	})

	t.Run("rejects authMode none on MCP preset", func(t *testing.T) {
		_, err := NormalizeAndValidateRoute(RouteRule{
			ID: "mcp", Enabled: true, PublicPort: 443,
			PathPrefix: "/mcp", TargetURL: "http://127.0.0.1:19399",
			AuthMode: AuthModeNone, AllowUnauthenticated: true, IsMCPPreset: true,
		}, blocked)
		if err == nil {
			t.Fatal("expected MCP preset to reject authMode=none")
		}
	})

	t.Run("rejects enabled bearer without token", func(t *testing.T) {
		_, err := NormalizeAndValidateRoute(RouteRule{
			ID: "no-tok", Enabled: true, PublicPort: 443,
			PathPrefix: "/app", TargetURL: "http://127.0.0.1:3000",
			AuthMode: AuthModeBearer,
		}, blocked)
		if err == nil {
			t.Fatal("expected error for enabled bearer route without token")
		}
	})
}

func TestPortHandlerRoutingAuthAndAudit(t *testing.T) {
	var seenPath string
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		seenPath = r.URL.Path
		if r.URL.Path == "/sse" {
			w.Header().Set("Content-Type", "text/event-stream")
			w.WriteHeader(http.StatusOK)
			_, _ = w.Write([]byte("data: hello\n\n"))
			if f, ok := w.(http.Flusher); ok {
				f.Flush()
			}
			return
		}
		w.WriteHeader(http.StatusOK)
		_, _ = w.Write([]byte("ok:" + r.URL.Path))
	}))
	defer upstream.Close()

	audit := NewAuditRing(MaxAuditEntries)
	handler := NewPortHandler(443, []RouteRule{
		{
			ID: "dev", Name: "Dev", Enabled: true, PublicPort: 443,
			PathPrefix: "/dev", TargetURL: upstream.URL, StripPrefix: true,
			AuthMode: AuthModeBearer, BearerToken: "tok-dev",
		},
		{
			ID: "dev-v2", Name: "DevV2", Enabled: true, PublicPort: 443,
			PathPrefix: "/dev/v2", TargetURL: upstream.URL, StripPrefix: false,
			AuthMode: AuthModeBearer, BearerToken: "tok-v2",
		},
		{
			ID: "mcp", Name: "MCP", Enabled: true, PublicPort: 443,
			PathPrefix: "/.well-known", TargetURL: upstream.URL, StripPrefix: false,
			AuthMode: AuthModeOAuth2, IsMCPPreset: true,
		},
	}, audit)

	// Deny-by-default 404.
	rr := httptest.NewRecorder()
	handler.ServeHTTP(rr, httptest.NewRequest(http.MethodGet, "/unknown?secret=abc", nil))
	if rr.Code != http.StatusNotFound {
		t.Fatalf("got %d want 404", rr.Code)
	}

	// Missing bearer token -> 401.
	rr = httptest.NewRecorder()
	handler.ServeHTTP(rr, httptest.NewRequest(http.MethodGet, "/dev/hello", nil))
	if rr.Code != http.StatusUnauthorized {
		t.Fatalf("got %d want 401", rr.Code)
	}

	// Valid bearer token + stripPrefix.
	req := httptest.NewRequest(http.MethodGet, "/dev/hello", nil)
	req.Header.Set("Authorization", "Bearer tok-dev")
	req.Header.Set("Cookie", "session=should-not-log")
	rr = httptest.NewRecorder()
	handler.ServeHTTP(rr, req)
	if rr.Code != http.StatusOK || seenPath != "/hello" {
		t.Fatalf("got status=%d path=%q want 200 /hello", rr.Code, seenPath)
	}

	// Longest prefix match (/dev/v2 wins over /dev).
	req = httptest.NewRequest(http.MethodGet, "/dev/v2/ping", nil)
	req.Header.Set("Authorization", "Bearer tok-v2")
	rr = httptest.NewRecorder()
	handler.ServeHTTP(rr, req)
	if rr.Code != http.StatusOK || seenPath != "/dev/v2/ping" {
		t.Fatalf("got status=%d path=%q want 200 /dev/v2/ping", rr.Code, seenPath)
	}

	// OAuth discovery allowed without Bearer token.
	rr = httptest.NewRecorder()
	handler.ServeHTTP(rr, httptest.NewRequest(http.MethodGet, "/.well-known/oauth-protected-resource", nil))
	if rr.Code != http.StatusOK {
		t.Fatalf("got %d want 200 for OAuth discovery", rr.Code)
	}

	// Audit log must not contain secrets or query strings.
	raw, _ := json.Marshal(audit.List(0))
	s := string(raw)
	for _, forbidden := range []string{"tok-dev", "tok-v2", "should-not-log", "secret=abc"} {
		if strings.Contains(s, forbidden) {
			t.Fatalf("audit log leaked sensitive value %q: %s", forbidden, s)
		}
	}
}

func TestAuditRingCap(t *testing.T) {
	ring := NewAuditRing(MaxAuditEntries)
	for i := 0; i < 250; i++ {
		ring.Add(AuditEntry{Path: fmt.Sprintf("/p/%d", i), Method: http.MethodGet, StatusCode: 200})
	}
	entries := ring.List(0)
	if len(entries) != MaxAuditEntries {
		t.Fatalf("got %d entries want %d", len(entries), MaxAuditEntries)
	}
	if entries[0].Path != "/p/50" || entries[len(entries)-1].Path != "/p/249" {
		t.Fatalf("unexpected ring bounds: first=%q last=%q", entries[0].Path, entries[len(entries)-1].Path)
	}
}

func TestControlAPIDefaultOffAndAuth(t *testing.T) {
	eng := NewEngine("uc-tunnel", t.TempDir(), map[int]bool{19390: true})
	ctrl := NewControlHandler(eng, "ctrl-secret", nil)

	// Health does not require auth and reports default-off.
	rr := httptest.NewRecorder()
	ctrl.ServeHTTP(rr, httptest.NewRequest(http.MethodGet, "/v1/health", nil))
	if rr.Code != http.StatusOK {
		t.Fatalf("health status=%d want 200", rr.Code)
	}
	var health map[string]any
	_ = json.Unmarshal(rr.Body.Bytes(), &health)
	if health["running"] != false {
		t.Fatalf("expected default-off running=false, got %v", health["running"])
	}

	// Status requires control token.
	rr = httptest.NewRecorder()
	ctrl.ServeHTTP(rr, httptest.NewRequest(http.MethodGet, "/v1/status", nil))
	if rr.Code != http.StatusUnauthorized {
		t.Fatalf("status without token=%d want 401", rr.Code)
	}

	// PUT /v1/routes stores sanitized routes without returning bearerToken.
	body := `{"routes":[{"id":"r1","name":"Test","enabled":true,"publicPort":443,"pathPrefix":"/test","targetUrl":"http://127.0.0.1:3000","stripPrefix":false,"authMode":"bearer","bearerToken":"super-secret"}]}`
	req := httptest.NewRequest(http.MethodPut, "/v1/routes", bytes.NewBufferString(body))
	req.Header.Set("Authorization", "Bearer ctrl-secret")
	rr = httptest.NewRecorder()
	ctrl.ServeHTTP(rr, req)
	if rr.Code != http.StatusOK {
		b, _ := io.ReadAll(rr.Body)
		t.Fatalf("PUT /v1/routes status=%d body=%s", rr.Code, string(b))
	}
	if strings.Contains(rr.Body.String(), "super-secret") {
		t.Fatalf("control response leaked bearerToken: %s", rr.Body.String())
	}

	// Stop (emergency stop) keeps running=false.
	req = httptest.NewRequest(http.MethodPost, "/v1/stop", nil)
	req.Header.Set("Authorization", "Bearer ctrl-secret")
	rr = httptest.NewRecorder()
	ctrl.ServeHTTP(rr, req)
	if rr.Code != http.StatusOK {
		t.Fatalf("POST /v1/stop status=%d want 200", rr.Code)
	}
}

func TestRoutesPersistenceAcrossEngineRestart(t *testing.T) {
	dir := t.TempDir()
	eng1 := NewEngine("uc-test", dir, map[int]bool{19395: true})
	_, err := eng1.SetRoutes([]RouteRule{
		{
			ID:         "r-mcp",
			Name:       "Gemini MCP",
			Enabled:    true,
			PublicPort: 443,
			PathPrefix: "/mcp",
			TargetURL:  "http://127.0.0.1:8788",
			AuthMode:   AuthModeOAuth2,
		},
	})
	if err != nil {
		t.Fatalf("SetRoutes failed: %v", err)
	}

	// Simulate full process restart with a fresh Engine pointing at the same stateDir.
	eng2 := NewEngine("uc-test", dir, map[int]bool{19395: true})
	if eng2.Status().Running {
		t.Fatal("restarted engine must remain default-off (running=false)")
	}
	routes := eng2.Routes()
	if len(routes) != 1 || routes[0].ID != "r-mcp" || routes[0].TargetURL != "http://127.0.0.1:8788" {
		t.Fatalf("expected persisted route to reload, got %+v", routes)
	}
}

func TestOAuthProtocolPathsAndConflictIsolation(t *testing.T) {
	// 1) ValidateRoutes rejects two enabled OAuth2 routes sharing the same Funnel port,
	//    while allowing them on distinct ports (e.g. 443 custom MCP + 8443 standard gateway).
	blocked := map[int]bool{19395: true, 8787: true, 19391: true}
	_, err := ValidateRoutes([]RouteRule{
		{
			ID: "custom", Name: "Custom", Enabled: true, PublicPort: 443,
			PathPrefix: "/mcp", TargetURL: "http://127.0.0.1:8788", AuthMode: AuthModeOAuth2,
		},
		{
			ID: "std", Name: "Standard", Enabled: true, PublicPort: 443,
			PathPrefix: "/std-mcp", TargetURL: "http://127.0.0.1:19399", AuthMode: AuthModeOAuth2, IsMCPPreset: true,
		},
	}, blocked)
	if err == nil {
		t.Fatal("expected ValidateRoutes to reject two enabled OAuth2 routes on the same port 443")
	}

	okRoutes, err := ValidateRoutes([]RouteRule{
		{
			ID: "custom", Name: "Custom", Enabled: true, PublicPort: 443,
			PathPrefix: "/mcp", TargetURL: "http://127.0.0.1:8788", AuthMode: AuthModeOAuth2,
		},
		{
			ID: "std", Name: "Standard", Enabled: true, PublicPort: 8443,
			PathPrefix: "/mcp", TargetURL: "http://127.0.0.1:19399", AuthMode: AuthModeOAuth2, IsMCPPreset: true,
		},
	}, blocked)
	if err != nil || len(okRoutes) != 2 {
		t.Fatalf("expected distinct Funnel ports 443/8443 to coexist, got err=%v", err)
	}

	// 2) Standard gateway OAuth paths (/oauth/*) + discovery + X-Forwarded-Host + X-UC-Proxy-Secret
	stdUpstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("X-Seen-Path", r.URL.Path)
		w.Header().Set("X-Seen-Fwd-Host", r.Header.Get("X-Forwarded-Host"))
		w.Header().Set("X-Seen-Fwd-Proto", r.Header.Get("X-Forwarded-Proto"))
		w.Header().Set("X-Seen-Proxy-Secret", r.Header.Get("X-UC-Proxy-Secret"))
		w.WriteHeader(http.StatusOK)
		_, _ = w.Write([]byte("std:" + r.Method + ":" + r.URL.Path))
	}))
	defer stdUpstream.Close()

	customUpstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(http.StatusOK)
		_, _ = w.Write([]byte("custom:" + r.Method + ":" + r.URL.Path))
	}))
	defer customUpstream.Close()

	stdHandler := NewPortHandler(8443, []RouteRule{
		{
			ID: "std", Name: "UC Standard MCP", Enabled: true, PublicPort: 8443,
			PathPrefix: "/mcp", TargetURL: stdUpstream.URL, AuthMode: AuthModeOAuth2, IsMCPPreset: true,
		},
	}, NewAuditRing(MaxAuditEntries))

	for _, tc := range []struct {
		method string
		path   string
		want   int
	}{
		{http.MethodGet, "/.well-known/oauth-protected-resource", http.StatusOK},
		{http.MethodGet, "/.well-known/oauth-protected-resource/mcp", http.StatusOK},
		{http.MethodGet, "/.well-known/oauth-authorization-server", http.StatusOK},
		{http.MethodPost, "/oauth/register", http.StatusOK},
		{http.MethodGet, "/oauth/authorize", http.StatusOK},
		{http.MethodPost, "/oauth/authorize/decision", http.StatusOK},
		{http.MethodPost, "/oauth/token", http.StatusOK},
		{http.MethodOptions, "/mcp", http.StatusOK},
		// Wrong methods or unrelated paths must NOT bypass auth/routing:
		{http.MethodGet, "/oauth/register", http.StatusNotFound},
		{http.MethodGet, "/oauth/token", http.StatusNotFound},
		{http.MethodGet, "/oauth/authorize/decision", http.StatusNotFound},
		{http.MethodOptions, "/unregistered-secret", http.StatusNotFound},
		{http.MethodGet, "/oauth/other", http.StatusNotFound},
		// /mcp without Bearer token must still return 401:
		{http.MethodPost, "/mcp", http.StatusUnauthorized},
	} {
		req := httptest.NewRequest(tc.method, tc.path, nil)
		req.Host = "uc-tunnel.example.ts.net:8443"
		rr := httptest.NewRecorder()
		stdHandler.ServeHTTP(rr, req)
		if rr.Code != tc.want {
			t.Fatalf("%s %s: got %d want %d (body=%s)", tc.method, tc.path, rr.Code, tc.want, rr.Body.String())
		}
		if tc.want == http.StatusOK && tc.path == "/.well-known/oauth-authorization-server" {
			if rr.Header().Get("X-Seen-Fwd-Host") != "uc-tunnel.example.ts.net:8443" ||
				rr.Header().Get("X-Seen-Fwd-Proto") != "https" {
				t.Fatalf("missing X-Forwarded headers: host=%q proto=%q", rr.Header().Get("X-Seen-Fwd-Host"), rr.Header().Get("X-Seen-Fwd-Proto"))
			}
		}
	}

	// 3) Custom MCP short paths (/register, /authorize, /token) remain fully compatible on port 443
	customHandler := NewPortHandler(443, []RouteRule{
		{
			ID: "custom", Name: "Custom MCP", Enabled: true, PublicPort: 443,
			PathPrefix: "/mcp", TargetURL: customUpstream.URL, AuthMode: AuthModeOAuth2,
		},
	}, NewAuditRing(MaxAuditEntries))

	for _, tc := range []struct {
		method string
		path   string
		want   int
	}{
		{http.MethodGet, "/.well-known/oauth-protected-resource", http.StatusOK},
		{http.MethodPost, "/register", http.StatusOK},
		{http.MethodGet, "/authorize", http.StatusOK},
		{http.MethodPost, "/authorize", http.StatusOK},
		{http.MethodPost, "/token", http.StatusOK},
		{http.MethodPost, "/mcp", http.StatusUnauthorized},
	} {
		req := httptest.NewRequest(tc.method, tc.path, nil)
		rr := httptest.NewRecorder()
		customHandler.ServeHTTP(rr, req)
		if rr.Code != tc.want {
			t.Fatalf("custom %s %s: got %d want %d", tc.method, tc.path, rr.Code, tc.want)
		}
		if tc.want == http.StatusOK && !strings.HasPrefix(rr.Body.String(), "custom:") {
			t.Fatalf("custom %s %s routed unexpectedly: %q", tc.method, tc.path, rr.Body.String())
		}
	}

	// 4) Runtime handler returns 409 Conflict instead of guessing when two OAuth2 routes somehow share a port
	conflictHandler := NewPortHandler(443, []RouteRule{
		{ID: "a", Enabled: true, PublicPort: 443, PathPrefix: "/a", TargetURL: customUpstream.URL, AuthMode: AuthModeOAuth2},
		{ID: "b", Enabled: true, PublicPort: 443, PathPrefix: "/b", TargetURL: stdUpstream.URL, AuthMode: AuthModeOAuth2},
	}, NewAuditRing(MaxAuditEntries))
	rr := httptest.NewRecorder()
	conflictHandler.ServeHTTP(rr, httptest.NewRequest(http.MethodPost, "/oauth/register", nil))
	if rr.Code != http.StatusConflict {
		t.Fatalf("ambiguous OAuth2 port route: got %d want 409", rr.Code)
	}

	// 5) M11: Path traversal segments or backslashes must be rejected with 400
	for _, bad := range []string{"/mcp/../secret", "/mcp/..\\secret"} {
		req := httptest.NewRequest(http.MethodGet, "http://uc.example.ts.net"+bad, nil)
		rr = httptest.NewRecorder()
		stdHandler.ServeHTTP(rr, req)
		if rr.Code != http.StatusBadRequest {
			t.Fatalf("traversal %q: got %d want 400", bad, rr.Code)
		}
	}

	// 6) H3: swapHandler supports concurrent hot-reload Store() and ServeHTTP() without data race
	sh := newSwapHandler(stdHandler)
	done := make(chan struct{})
	go func() {
		defer close(done)
		for i := 0; i < 50; i++ {
			sh.Store(stdHandler)
		}
	}()
	for i := 0; i < 50; i++ {
		rr = httptest.NewRecorder()
		sh.ServeHTTP(rr, httptest.NewRequest(http.MethodGet, "/.well-known/oauth-protected-resource", nil))
		if rr.Code != http.StatusOK {
			t.Fatalf("swapHandler concurrent request %d: got %d", i, rr.Code)
		}
	}
	<-done

	// 7) M13: Canonical FQDN + X-UC-Proxy-Secret overrides spoofed Host & strips client-forged proof headers
	pinnedHandler := NewPortHandlerWithOriginAndSecret(8443, []RouteRule{
		{
			ID: "std", Name: "UC Standard MCP", Enabled: true, PublicPort: 8443,
			PathPrefix: "/mcp", TargetURL: stdUpstream.URL, AuthMode: AuthModeOAuth2, IsMCPPreset: true,
		},
	}, NewAuditRing(MaxAuditEntries), func() string { return "trusted-node.tail1234.ts.net" }, "proxy-secret-xyz", stdUpstream.URL)

	spoofReq := httptest.NewRequest(http.MethodGet, "/.well-known/oauth-authorization-server", nil)
	spoofReq.Host = "evil.attacker.test"
	spoofReq.Header.Set("X-Forwarded-Host", "evil2.attacker.test")
	spoofReq.Header.Set("X-UC-Proxy-Secret", "forged-secret")
	rr = httptest.NewRecorder()
	pinnedHandler.ServeHTTP(rr, spoofReq)
	if rr.Code != http.StatusOK ||
		rr.Header().Get("X-Seen-Fwd-Host") != "trusted-node.tail1234.ts.net:8443" ||
		rr.Header().Get("X-Seen-Proxy-Secret") != "proxy-secret-xyz" {
		t.Fatalf("expected canonical FQDN & authentic secret, got status=%d host=%q secret=%q",
			rr.Code, rr.Header().Get("X-Seen-Fwd-Host"), rr.Header().Get("X-Seen-Proxy-Secret"))
	}

	// When Engine has no known FQDN yet, NEVER reflect untrusted request Host headers
	emptyFqdnHandler := NewPortHandlerWithOriginAndSecret(8443, []RouteRule{
		{
			ID: "std", Name: "UC Standard MCP", Enabled: true, PublicPort: 8443,
			PathPrefix: "/mcp", TargetURL: stdUpstream.URL, AuthMode: AuthModeOAuth2, IsMCPPreset: true,
		},
	}, NewAuditRing(MaxAuditEntries), func() string { return "" }, "proxy-secret-xyz", stdUpstream.URL)
	noFqdnReq := httptest.NewRequest(http.MethodGet, "/.well-known/oauth-authorization-server", nil)
	noFqdnReq.Host = "evil.tail9999.ts.net"
	noFqdnReq.Header.Set("X-UC-Proxy-Secret", "forged")
	rr = httptest.NewRecorder()
	emptyFqdnHandler.ServeHTTP(rr, noFqdnReq)
	if rr.Code != http.StatusOK || rr.Header().Get("X-Seen-Fwd-Host") != "" || rr.Header().Get("X-Seen-Proxy-Secret") != "" {
		t.Fatalf("empty FQDN must not reflect spoofed Host or secret, got host=%q secret=%q",
			rr.Header().Get("X-Seen-Fwd-Host"), rr.Header().Get("X-Seen-Proxy-Secret"))
	}

	unauthSpoof := httptest.NewRequest(http.MethodPost, "/mcp", nil)
	unauthSpoof.Host = "evil.attacker.test"
	rr = httptest.NewRecorder()
	pinnedHandler.ServeHTTP(rr, unauthSpoof)
	if rr.Code != http.StatusUnauthorized || !strings.Contains(rr.Header().Get("WWW-Authenticate"), "https://trusted-node.tail1234.ts.net:8443/.well-known/oauth-protected-resource") {
		t.Fatalf("expected canonical FQDN in WWW-Authenticate, got status=%d hdr=%q", rr.Code, rr.Header().Get("WWW-Authenticate"))
	}

	// 8) Empty control token fails closed; Shutdown prevents subsequent Start; AuditRing.Clear zeroes slice
	engEmpty := NewEngine("uc-empty", t.TempDir(), nil)
	emptyCtrl := NewControlHandler(engEmpty, "", nil)
	rr = httptest.NewRecorder()
	emptyCtrl.ServeHTTP(rr, httptest.NewRequest(http.MethodGet, "/v1/status", nil))
	if rr.Code != http.StatusUnauthorized {
		t.Fatalf("empty control token must fail closed with 401, got %d", rr.Code)
	}
	engEmpty.Shutdown()
	if err := engEmpty.Start(); err == nil {
		t.Fatal("expected Start() after Shutdown() to fail")
	}

	ring := NewAuditRing(4)
	ring.Add(AuditEntry{Path: "/" + strings.Repeat("a", 800), Method: http.MethodGet, StatusCode: 200})
	if got := len(ring.List(0)[0].Path); got > 512 {
		t.Fatalf("expected truncated audit path <= 512, got %d", got)
	}
	ring.Clear()
	if ring.entries[0].Path != "" {
		t.Fatalf("expected AuditRing.Clear() to zero backing slice, got %q", ring.entries[0].Path)
	}
}

func TestStateDirLockHelperProcess(t *testing.T) {
	dir := os.Getenv("UC_TEST_LOCK_DIR")
	if dir == "" {
		return
	}
	lock, err := acquireStateDirLock(dir)
	if err != nil {
		fmt.Fprintf(os.Stderr, "LOCK_ERR:%v\n", err)
		os.Exit(3)
	}
	defer lock.Release()
	fmt.Println("LOCK_ACQUIRED")
	// Hold lock until parent terminates us (simulates live uc-tsnet process).
	time.Sleep(30 * time.Second)
}

func TestStateDirExclusiveLockContentionIsolationAndCrashRecovery(t *testing.T) {
	dirA := t.TempDir()
	dirB := t.TempDir()
	selfExe, err := os.Executable()
	if err != nil {
		t.Fatalf("os.Executable: %v", err)
	}

	spawnHolder := func(dir string) (*exec.Cmd, error) {
		cmd := exec.Command(selfExe, "-test.run=^TestStateDirLockHelperProcess$")
		cmd.Env = append(os.Environ(), "UC_TEST_LOCK_DIR="+dir)
		stdout, err := cmd.StdoutPipe()
		if err != nil {
			return nil, err
		}
		var stderr bytes.Buffer
		cmd.Stderr = &stderr
		if err := cmd.Start(); err != nil {
			return nil, err
		}
		ch := make(chan string, 1)
		go func() {
			sc := bufio.NewScanner(stdout)
			for sc.Scan() {
				if strings.Contains(sc.Text(), "LOCK_ACQUIRED") {
					ch <- "ok"
					return
				}
			}
			ch <- "eof"
		}()
		select {
		case res := <-ch:
			if res == "ok" {
				return cmd, nil
			}
			_ = cmd.Wait()
			return nil, fmt.Errorf("holder exited without lock: %s", stderr.String())
		case <-time.After(5 * time.Second):
			_ = cmd.Process.Kill()
			_ = cmd.Wait()
			return nil, fmt.Errorf("timed out waiting for lock holder: %s", stderr.String())
		}
	}

	// 1. Instance 1 acquires exclusive lock on dirA.
	holder1, err := spawnHolder(dirA)
	if err != nil {
		t.Fatalf("instance 1 failed to acquire dirA lock: %v", err)
	}
	defer func() {
		if holder1.Process != nil {
			_ = holder1.Process.Kill()
			_ = holder1.Wait()
		}
	}()

	// 2. Second instance targeting the SAME dirA must fail immediately with contention error.
	if holder2, err := spawnHolder(dirA); err == nil {
		_ = holder2.Process.Kill()
		_ = holder2.Wait()
		t.Fatal("expected second instance on same state-dir to be rejected")
	} else if !strings.Contains(err.Error(), "already locked") {
		t.Fatalf("unexpected contention error: %v", err)
	}

	// 3. Independent isolated state-dir dirB must NOT be blocked by dirA.
	holderB, err := spawnHolder(dirB)
	if err != nil {
		t.Fatalf("isolated dirB must not be blocked by dirA: %v", err)
	}
	_ = holderB.Process.Kill()
	_ = holderB.Wait()

	// 4. Abruptly killing holder1 (simulating crash / Job Object termination) releases OS lock immediately;
	//    a restarted instance on dirA succeeds cleanly.
	_ = holder1.Process.Kill()
	_ = holder1.Wait()
	holder1.Process = nil

	holderRestart, err := spawnHolder(dirA)
	if err != nil {
		t.Fatalf("restarted instance on dirA failed after crash recovery: %v", err)
	}
	_ = holderRestart.Process.Kill()
	_ = holderRestart.Wait()
}

func TestProxySecretStrictlyScopedToTrustedTarget(t *testing.T) {
	type seenHeaders struct {
		fwdHost     string
		fwdProto    string
		proxySecret string
	}
	var stdSeen, privSeen, ordSeen seenHeaders

	// 1) UC-managed standard MCP gateway upstream (also echoes proof header on response/redirect to test ModifyResponse stripping)
	trustedStdUpstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		stdSeen = seenHeaders{
			fwdHost:     r.Header.Get("X-Forwarded-Host"),
			fwdProto:    r.Header.Get("X-Forwarded-Proto"),
			proxySecret: r.Header.Get("X-UC-Proxy-Secret"),
		}
		// Simulate an upstream attempting to echo or redirect with X-UC-Proxy-Secret
		w.Header().Set("X-UC-Proxy-Secret", r.Header.Get("X-UC-Proxy-Secret"))
		if r.URL.Path == "/oauth/authorize" {
			w.Header().Set("Location", "https://client.example/cb?code=1")
			w.WriteHeader(http.StatusFound)
			return
		}
		w.WriteHeader(http.StatusOK)
		_, _ = w.Write([]byte("trusted-std"))
	}))
	defer trustedStdUpstream.Close()

	// 2) Private/custom MCP upstream sharing IDENTICAL user-editable flags (IsMCPPreset=true, OAuth2, /mcp)
	privateMcpUpstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		privSeen = seenHeaders{
			fwdHost:     r.Header.Get("X-Forwarded-Host"),
			fwdProto:    r.Header.Get("X-Forwarded-Proto"),
			proxySecret: r.Header.Get("X-UC-Proxy-Secret"),
		}
		w.WriteHeader(http.StatusOK)
		_, _ = w.Write([]byte("private-mcp"))
	}))
	defer privateMcpUpstream.Close()

	// 3) Ordinary local reverse-proxy app (Bearer auth)
	ordinaryUpstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		ordSeen = seenHeaders{
			fwdHost:     r.Header.Get("X-Forwarded-Host"),
			fwdProto:    r.Header.Get("X-Forwarded-Proto"),
			proxySecret: r.Header.Get("X-UC-Proxy-Secret"),
		}
		w.WriteHeader(http.StatusOK)
		_, _ = w.Write([]byte("ordinary"))
	}))
	defer ordinaryUpstream.Close()

	fqdn := func() string { return "node.tail1234.ts.net" }
	const secret = "super-secret-proxy-proof-999"

	// Case A: Fail-closed when trustedProofTarget is empty -> NONE of the upstreams receive X-UC-Proxy-Secret
	audit := NewAuditRing(MaxAuditEntries)
	unsealed := NewPortHandlerWithOriginAndSecret(8443, []RouteRule{
		{
			ID: "std", Name: "Std", Enabled: true, PublicPort: 8443,
			PathPrefix: "/mcp", TargetURL: trustedStdUpstream.URL, AuthMode: AuthModeOAuth2, IsMCPPreset: true,
		},
	}, audit, fqdn, secret, "")
	req := httptest.NewRequest(http.MethodGet, "/.well-known/oauth-authorization-server", nil)
	req.Header.Set("X-UC-Proxy-Secret", "client-forged-secret")
	rr := httptest.NewRecorder()
	unsealed.ServeHTTP(rr, req)
	if rr.Code != http.StatusOK || stdSeen.proxySecret != "" {
		t.Fatalf("fail-closed: expected empty proxySecret when target unbound, got status=%d secret=%q", rr.Code, stdSeen.proxySecret)
	}
	if stdSeen.fwdHost != "node.tail1234.ts.net:8443" {
		t.Fatalf("expected canonical X-Forwarded-Host even when unbound, got %q", stdSeen.fwdHost)
	}

	// Case B: Bound strictly to trustedStdUpstream.URL across multiple routes & ports
	// - Port 8443: trusted standard gateway + ordinary local app
	port8443 := NewPortHandlerWithOriginAndSecret(8443, []RouteRule{
		{
			ID: "std", Name: "Std", Enabled: true, PublicPort: 8443,
			PathPrefix: "/mcp", TargetURL: trustedStdUpstream.URL, AuthMode: AuthModeOAuth2, IsMCPPreset: true,
		},
		{
			ID: "ord", Name: "Ordinary", Enabled: true, PublicPort: 8443,
			PathPrefix: "/app", TargetURL: ordinaryUpstream.URL, AuthMode: AuthModeBearer, BearerToken: "app-tok",
		},
	}, audit, fqdn, secret, trustedStdUpstream.URL)

	// - Port 443: private/custom MCP with SAME IsMCPPreset=true, AuthModeOAuth2, PathPrefix="/mcp", DIFFERENT target!
	port443 := NewPortHandlerWithOriginAndSecret(443, []RouteRule{
		{
			ID: "priv", Name: "Private MCP", Enabled: true, PublicPort: 443,
			PathPrefix: "/mcp", TargetURL: privateMcpUpstream.URL, AuthMode: AuthModeOAuth2, IsMCPPreset: true,
		},
	}, audit, fqdn, secret, trustedStdUpstream.URL)

	// B1: Trusted standard gateway receives exact secret AND response/redirect strips it
	stdSeen = seenHeaders{}
	req = httptest.NewRequest(http.MethodGet, "/.well-known/oauth-authorization-server", nil)
	req.Header.Set("X-UC-Proxy-Secret", "client-forged-secret")
	rr = httptest.NewRecorder()
	port8443.ServeHTTP(rr, req)
	if rr.Code != http.StatusOK || stdSeen.proxySecret != secret || stdSeen.fwdHost != "node.tail1234.ts.net:8443" {
		t.Fatalf("trusted standard gateway must receive secret & canonical host, got status=%d seen=%+v", rr.Code, stdSeen)
	}
	if rr.Header().Get("X-UC-Proxy-Secret") != "" {
		t.Fatalf("response must strip X-UC-Proxy-Secret, got %q", rr.Header().Get("X-UC-Proxy-Secret"))
	}

	// Redirect response also strips X-UC-Proxy-Secret
	req = httptest.NewRequest(http.MethodGet, "/oauth/authorize", nil)
	rr = httptest.NewRecorder()
	port8443.ServeHTTP(rr, req)
	if rr.Code != http.StatusFound || rr.Header().Get("X-UC-Proxy-Secret") != "" {
		t.Fatalf("redirect must strip X-UC-Proxy-Secret, got status=%d hdr=%q", rr.Code, rr.Header().Get("X-UC-Proxy-Secret"))
	}

	// B2: Ordinary local app NEVER receives X-UC-Proxy-Secret (client-forged header stripped), keeps canonical host
	ordSeen = seenHeaders{}
	req = httptest.NewRequest(http.MethodGet, "/app/hello", nil)
	req.Header.Set("Authorization", "Bearer app-tok")
	req.Header.Set("X-UC-Proxy-Secret", "client-forged-secret")
	rr = httptest.NewRecorder()
	port8443.ServeHTTP(rr, req)
	if rr.Code != http.StatusOK || ordSeen.proxySecret != "" || ordSeen.fwdHost != "node.tail1234.ts.net:8443" {
		t.Fatalf("ordinary upstream must NOT receive proxySecret, got status=%d seen=%+v", rr.Code, ordSeen)
	}

	// B3: Private/custom MCP (even with identical IsMCPPreset=true, OAuth2, /mcp) NEVER receives X-UC-Proxy-Secret,
	//     forged client proof is stripped, AND canonical X-Forwarded-Host is preserved for normal private MCP operation
	privSeen = seenHeaders{}
	req = httptest.NewRequest(http.MethodGet, "/.well-known/oauth-authorization-server", nil)
	req.Header.Set("X-UC-Proxy-Secret", "client-forged-secret")
	rr = httptest.NewRecorder()
	port443.ServeHTTP(rr, req)
	if rr.Code != http.StatusOK || privSeen.proxySecret != "" || privSeen.fwdHost != "node.tail1234.ts.net" {
		t.Fatalf("private MCP must NOT receive proxySecret and must keep canonical host, got status=%d seen=%+v", rr.Code, privSeen)
	}

	// Audit log never leaks secret
	rawAudit, _ := json.Marshal(audit.List(0))
	if strings.Contains(string(rawAudit), secret) {
		t.Fatalf("audit log leaked proxy secret: %s", string(rawAudit))
	}

	// Case C: Control API PUT /v1/proxy-proof-target enforces auth, validates loopback/blocked ports, and clears fail-closed
	eng := NewEngine("uc-proof", t.TempDir(), map[int]bool{19391: true})
	ctrl := NewControlHandler(eng, "ctrl-tok", nil)

	// Unauthenticated -> 401
	rr = httptest.NewRecorder()
	ctrl.ServeHTTP(rr, httptest.NewRequest(http.MethodPut, "/v1/proxy-proof-target", bytes.NewBufferString(`{"targetUrl":"http://127.0.0.1:19399"}`)))
	if rr.Code != http.StatusUnauthorized {
		t.Fatalf("unauthenticated PUT /v1/proxy-proof-target: got %d want 401", rr.Code)
	}

	// Invalid / non-loopback / path / blocked port -> 400
	for _, bad := range []string{
		`{"targetUrl":"http://example.com:19399"}`,
		`{"targetUrl":"https://127.0.0.1:19399"}`,
		`{"targetUrl":"http://127.0.0.1:19399/mcp"}`,
		`{"targetUrl":"http://127.0.0.1:19391"}`,
	} {
		req = httptest.NewRequest(http.MethodPut, "/v1/proxy-proof-target", bytes.NewBufferString(bad))
		req.Header.Set("Authorization", "Bearer ctrl-tok")
		rr = httptest.NewRecorder()
		ctrl.ServeHTTP(rr, req)
		if rr.Code != http.StatusBadRequest {
			t.Fatalf("bad proxy-proof-target %s: got %d want 400", bad, rr.Code)
		}
	}

	// Valid bind -> 200 and engine stores normalized origin
	req = httptest.NewRequest(http.MethodPut, "/v1/proxy-proof-target", bytes.NewBufferString(`{"targetUrl":"http://127.0.0.1:19399"}`))
	req.Header.Set("Authorization", "Bearer ctrl-tok")
	rr = httptest.NewRecorder()
	ctrl.ServeHTTP(rr, req)
	if rr.Code != http.StatusOK || eng.ProxyProofTarget() != "http://127.0.0.1:19399" {
		t.Fatalf("valid bind failed: status=%d target=%q", rr.Code, eng.ProxyProofTarget())
	}

	// Clear -> 200 and fails closed to empty string
	req = httptest.NewRequest(http.MethodPut, "/v1/proxy-proof-target", bytes.NewBufferString(`{"targetUrl":""}`))
	req.Header.Set("Authorization", "Bearer ctrl-tok")
	rr = httptest.NewRecorder()
	ctrl.ServeHTTP(rr, req)
	if rr.Code != http.StatusOK || eng.ProxyProofTarget() != "" {
		t.Fatalf("clear bind failed: status=%d target=%q", rr.Code, eng.ProxyProofTarget())
	}
}

func TestConcurrentHotReloadAndClearNeverResurrectsStaleTarget(t *testing.T) {
	var seenSecret string
	var seenMu sync.Mutex
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		seenMu.Lock()
		seenSecret = r.Header.Get("X-UC-Proxy-Secret")
		seenMu.Unlock()
		w.WriteHeader(http.StatusOK)
	}))
	defer upstream.Close()

	eng := NewEngine("uc-race", t.TempDir(), nil)
	eng.SetProxySecret("secret-race-check")

	routes := []RouteRule{
		{
			ID: "std", Name: "Std", Enabled: true, PublicPort: 8443,
			PathPrefix: "/mcp", TargetURL: upstream.URL, AuthMode: AuthModeOAuth2, IsMCPPreset: true,
		},
	}
	if _, err := eng.SetRoutes(routes); err != nil {
		t.Fatalf("SetRoutes: %v", err)
	}
	if _, err := eng.SetProxyProofTarget(upstream.URL); err != nil {
		t.Fatalf("SetProxyProofTarget: %v", err)
	}

	// Attach a live activeListener with swapHandler (no real tsnet/network needed).
	sh := newSwapHandler(NewPortHandlerWithOriginAndSecret(8443, routes, eng.audit, func() string { return "node.tail1234.ts.net" }, "secret-race-check", upstream.URL))
	eng.mu.Lock()
	eng.running = true
	eng.fqdn = "node.tail1234.ts.net"
	eng.listeners[8443] = &activeListener{port: 8443, handler: sh}
	eng.mu.Unlock()

	// Verify bound handler initially injects X-UC-Proxy-Secret.
	rr := httptest.NewRecorder()
	sh.ServeHTTP(rr, httptest.NewRequest(http.MethodGet, "/.well-known/oauth-authorization-server", nil))
	seenMu.Lock()
	initial := seenSecret
	seenMu.Unlock()
	if initial != "secret-race-check" {
		t.Fatalf("expected initial handler to inject secret, got %q", initial)
	}

	// Hammer concurrent SetRoutes/reloadListeners alongside SetProxyProofTarget("").
	var wg sync.WaitGroup
	for i := 0; i < 6; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for j := 0; j < 20; j++ {
				_, _ = eng.SetRoutes(routes)
			}
		}()
	}
	// Clear target while hot reloads are running.
	if _, err := eng.SetProxyProofTarget(""); err != nil {
		t.Fatalf("SetProxyProofTarget clear: %v", err)
	}
	wg.Wait()
	// Final clear check: even after all concurrent SetRoutes finished, active handler MUST remain cleared!
	if eng.ProxyProofTarget() != "" {
		t.Fatalf("expected cleared proxyProofTarget, got %q", eng.ProxyProofTarget())
	}
	seenMu.Lock()
	seenSecret = "sentinel"
	seenMu.Unlock()
	rr = httptest.NewRecorder()
	req := httptest.NewRequest(http.MethodGet, "/.well-known/oauth-authorization-server", nil)
	req.Header.Set("X-UC-Proxy-Secret", "forged")
	sh.ServeHTTP(rr, req)
	seenMu.Lock()
	afterClear := seenSecret
	seenMu.Unlock()
	if afterClear != "" {
		t.Fatalf("stale hot-reload resurrected X-UC-Proxy-Secret after clear: got %q", afterClear)
	}
}

func TestNormalizePathPrefixAndAuditUTF8(t *testing.T) {
	if _, err := normalizePathPrefix(`/api\evil`); err == nil {
		t.Fatal("expected backslash in pathPrefix to be rejected")
	}
	if _, err := NormalizeLoopbackTargetOrigin("http://127.0.0.1:99999"); err == nil {
		t.Fatal("expected out-of-range port to be rejected")
	}
	if _, err := NormalizeLoopbackTargetOrigin("http://127.0.0.1:0"); err == nil {
		t.Fatal("expected port 0 to be rejected")
	}
	ring := NewAuditRing(2)
	ring.Add(AuditEntry{
		Path:     "/" + strings.Repeat("中", 200),
		RuleName: strings.Repeat("测", 60),
		Method:   "GET",
	})
	entries := ring.List(1)
	if len(entries) != 1 {
		t.Fatalf("expected 1 audit entry, got %d", len(entries))
	}
	if len(entries[0].Path) > 512 || !isValidUTF8(entries[0].Path) {
		t.Fatalf("audit Path must be <=512 bytes and valid UTF-8, got len=%d", len(entries[0].Path))
	}
	if len(entries[0].RuleName) > 128 || !isValidUTF8(entries[0].RuleName) {
		t.Fatalf("audit RuleName must be <=128 bytes and valid UTF-8, got len=%d", len(entries[0].RuleName))
	}
}

func isValidUTF8(s string) bool {
	for _, r := range s {
		if r == '\uFFFD' {
			return false
		}
	}
	return true
}
