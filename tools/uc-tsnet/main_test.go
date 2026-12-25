package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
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

	// 2) Standard gateway OAuth paths (/oauth/*) + discovery + X-Forwarded-Host
	stdUpstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("X-Seen-Path", r.URL.Path)
		w.Header().Set("X-Seen-Fwd-Host", r.Header.Get("X-Forwarded-Host"))
		w.Header().Set("X-Seen-Fwd-Proto", r.Header.Get("X-Forwarded-Proto"))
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
}
