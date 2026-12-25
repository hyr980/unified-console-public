package main

import (
	"crypto/subtle"
	"fmt"
	"net/http"
	"net/http/httputil"
	"net/url"
	"sort"
	"strconv"
	"strings"
	"time"
)

type compiledRoute struct {
	rule  RouteRule
	proxy *httputil.ReverseProxy
}

type statusRecorder struct {
	http.ResponseWriter
	status int
}

func (sr *statusRecorder) WriteHeader(code int) {
	sr.status = code
	sr.ResponseWriter.WriteHeader(code)
}

func (sr *statusRecorder) Flush() {
	if flusher, ok := sr.ResponseWriter.(http.Flusher); ok {
		flusher.Flush()
	}
}

// NewPortHandler builds a deny-by-default HTTP/SSE reverse proxy handler for one Funnel port.
// Routes are matched by longest path prefix. Unmatched paths return 404.
// Auth middleware runs before proxying; rejected requests return 401/403 without reaching upstream.
func NewPortHandler(publicPort int, routes []RouteRule, audit *AuditRing) http.Handler {
	return NewPortHandlerWithOriginAndSecret(publicPort, routes, audit, nil, "", "")
}

// NewPortHandlerWithOrigin binds forwarded host & WWW-Authenticate origin to the canonical
// Tailscale node FQDN when available (M13), preventing Host-header spoofing.
func NewPortHandlerWithOrigin(publicPort int, routes []RouteRule, audit *AuditRing, fqdnFn func() string) http.Handler {
	return NewPortHandlerWithOriginAndSecret(publicPort, routes, audit, fqdnFn, "", "")
}

// NewPortHandlerWithOriginAndSecret binds forwarded host & WWW-Authenticate origin to the
// canonical Tailscale node FQDN, and injects `X-UC-Proxy-Secret` ONLY for routes whose exact
// loopback target origin matches `trustedProofTarget` (M13).
// When `trustedProofTarget` is empty, fails closed (NO upstream receives `X-UC-Proxy-Secret`).
func NewPortHandlerWithOriginAndSecret(publicPort int, routes []RouteRule, audit *AuditRing, fqdnFn func() string, proxySecret string, trustedProofTarget string) http.Handler {
	proxySecret = strings.TrimSpace(proxySecret)
	trustedOrigin, _ := NormalizeLoopbackTargetOrigin(trustedProofTarget)

	canonicalHost := func(reqHost string) string {
		if fqdnFn != nil {
			// When bound to a live Engine, NEVER reflect untrusted request Host headers.
			if fqdn := strings.TrimSpace(strings.TrimSuffix(fqdnFn(), ".")); fqdn != "" && isSafeRequestHost(fqdn) {
				if publicPort == 443 {
					return fqdn
				}
				return fmt.Sprintf("%s:%d", fqdn, publicPort)
			}
			return ""
		}
		if isSafeRequestHost(reqHost) {
			return reqHost
		}
		return ""
	}

	compiled := make([]compiledRoute, 0, len(routes))
	for _, rule := range routes {
		if !rule.Enabled || rule.PublicPort != publicPort {
			continue
		}
		target, err := url.Parse(rule.TargetURL)
		if err != nil {
			continue
		}
		// Inject proxySecret ONLY when this route's exact loopback target matches the
		// UC-managed standard MCP gateway origin (never keyed on user-editable flags).
		routeSecret := ""
		if proxySecret != "" && trustedOrigin != "" {
			if ruleOrigin, err := NormalizeLoopbackTargetOrigin(rule.TargetURL); err == nil && ruleOrigin == trustedOrigin {
				routeSecret = proxySecret
			}
		}
		proxy := newSSEReverseProxy(target, rule.StripPrefix, rule.PathPrefix, canonicalHost, routeSecret)
		compiled = append(compiled, compiledRoute{
			rule:  rule,
			proxy: proxy,
		})
	}

	// Longest prefix first so /mcp/v2 matches before /mcp and /.
	sort.Slice(compiled, func(i, j int) bool {
		return len(compiled[i].rule.PathPrefix) > len(compiled[j].rule.PathPrefix)
	})

	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		start := time.Now()
		rec := &statusRecorder{ResponseWriter: w, status: http.StatusOK}
		pathOnly := r.URL.Path

		// M11: Reject path traversal segments or backslashes before prefix matching / stripPrefix.
		if hasUnsafePathTraversal(pathOnly, r.URL.RawPath) {
			http.Error(rec, "bad request", http.StatusBadRequest)
			if audit != nil {
				audit.Add(AuditEntry{
					Timestamp:  start.UTC(),
					PublicPort: publicPort,
					Path:       pathOnly,
					Method:     r.Method,
					StatusCode: rec.status,
					DurationMs: time.Since(start).Milliseconds(),
					AuthResult: "denied",
				})
			}
			return
		}

		matched := matchLongestPrefix(compiled, pathOnly)
		if matched == nil && isOAuthProtocolPath(pathOnly, r.Method) {
			var conflict bool
			matched, conflict = resolveOAuth2Route(compiled, pathOnly)
			if conflict {
				http.Error(rec, "ambiguous oauth2 route on this port", http.StatusConflict)
				if audit != nil {
					audit.Add(AuditEntry{
						Timestamp:  start.UTC(),
						PublicPort: publicPort,
						Path:       pathOnly,
						Method:     r.Method,
						StatusCode: rec.status,
						DurationMs: time.Since(start).Milliseconds(),
						AuthResult: "denied",
					})
				}
				return
			}
		}
		if matched == nil {
			http.Error(rec, "not found", http.StatusNotFound)
			if audit != nil {
				audit.Add(AuditEntry{
					Timestamp:  start.UTC(),
					PublicPort: publicPort,
					Path:       pathOnly,
					Method:     r.Method,
					StatusCode: rec.status,
					DurationMs: time.Since(start).Milliseconds(),
					AuthResult: "not_found",
				})
			}
			return
		}

		authOK, authStatus, authResult := checkRouteAuth(matched.rule, r)
		if !authOK {
			if authStatus == http.StatusUnauthorized {
				if originHost := canonicalHost(r.Host); matched.rule.AuthMode == AuthModeOAuth2 && originHost != "" {
					rec.Header().Set(
						"WWW-Authenticate",
						`Bearer realm="uc-tunnel", resource_metadata="https://`+originHost+`/.well-known/oauth-protected-resource"`,
					)
				} else {
					rec.Header().Set("WWW-Authenticate", `Bearer realm="uc-tunnel"`)
				}
			}
			http.Error(rec, http.StatusText(authStatus), authStatus)
			if audit != nil {
				audit.Add(AuditEntry{
					Timestamp:  start.UTC(),
					RuleID:     matched.rule.ID,
					RuleName:   matched.rule.Name,
					PublicPort: publicPort,
					Path:       pathOnly,
					Method:     r.Method,
					StatusCode: rec.status,
					DurationMs: time.Since(start).Milliseconds(),
					AuthResult: authResult,
				})
			}
			return
		}

		matched.proxy.ServeHTTP(rec, r)

		if audit != nil {
			audit.Add(AuditEntry{
				Timestamp:  start.UTC(),
				RuleID:     matched.rule.ID,
				RuleName:   matched.rule.Name,
				PublicPort: publicPort,
				Path:       pathOnly,
				Method:     r.Method,
				StatusCode: rec.status,
				DurationMs: time.Since(start).Milliseconds(),
				AuthResult: authResult,
			})
		}
	})
}

func matchLongestPrefix(compiled []compiledRoute, reqPath string) *compiledRoute {
	for i := range compiled {
		p := compiled[i].rule.PathPrefix
		if p == "/" {
			return &compiled[i]
		}
		if reqPath == p || strings.HasPrefix(reqPath, p+"/") {
			return &compiled[i]
		}
	}
	return nil
}

func checkRouteAuth(rule RouteRule, r *http.Request) (ok bool, statusCode int, authResult string) {
	switch rule.AuthMode {
	case AuthModeNone:
		if rule.AllowUnauthenticated && !rule.IsMCPPreset {
			return true, http.StatusOK, "none"
		}
		return false, http.StatusForbidden, "denied"
	case AuthModeBearer:
		tok, ok := extractBearerToken(r.Header.Get("Authorization"))
		if !ok {
			return false, http.StatusUnauthorized, "denied"
		}
		if subtle.ConstantTimeCompare([]byte(tok), []byte(rule.BearerToken)) != 1 {
			return false, http.StatusUnauthorized, "denied"
		}
		return true, http.StatusOK, "passed"
	case AuthModeOAuth2:
		// Allow CORS preflight strictly on matched OAuth2 route prefix or OAuth protocol paths.
		if r.Method == http.MethodOptions {
			return true, http.StatusOK, "none"
		}
		// Allow explicit OAuth 2.1 discovery, DCR, authorize/decision, and token endpoints only.
		if isOAuthProtocolPath(r.URL.Path, r.Method) {
			return true, http.StatusOK, "none"
		}
		tok, ok := extractBearerToken(r.Header.Get("Authorization"))
		if !ok {
			return false, http.StatusUnauthorized, "denied"
		}
		if rule.BearerToken != "" && subtle.ConstantTimeCompare([]byte(tok), []byte(rule.BearerToken)) != 1 {
			return false, http.StatusUnauthorized, "denied"
		}
		return true, http.StatusOK, "passed"
	default:
		return false, http.StatusForbidden, "denied"
	}
}

// resolveOAuth2Route finds the owning OAuth2 route for a port-level OAuth protocol path.
// For path-suffixed well-known discovery (e.g. `/.well-known/oauth-protected-resource/mcp`),
// an exact route prefix match takes precedence. Otherwise, if multiple OAuth2 routes share
// the same port, returns conflict=true instead of guessing.
func resolveOAuth2Route(compiled []compiledRoute, reqPath string) (*compiledRoute, bool) {
	oauthRoutes := make([]*compiledRoute, 0, len(compiled))
	for i := range compiled {
		if compiled[i].rule.AuthMode == AuthModeOAuth2 {
			oauthRoutes = append(oauthRoutes, &compiled[i])
		}
	}
	if len(oauthRoutes) == 0 {
		return nil, false
	}

	if suffix, ok := extractWellKnownSuffix(reqPath); ok && suffix != "" {
		for _, candidate := range oauthRoutes {
			if candidate.rule.PathPrefix == suffix {
				return candidate, false
			}
		}
	}

	if len(oauthRoutes) == 1 {
		return oauthRoutes[0], false
	}
	return nil, true
}

func extractWellKnownSuffix(p string) (string, bool) {
	for _, base := range []string{
		"/.well-known/oauth-protected-resource",
		"/.well-known/oauth-authorization-server",
	} {
		if p == base {
			return "", true
		}
		if strings.HasPrefix(p, base+"/") {
			return strings.TrimPrefix(p, base), true
		}
	}
	return "", false
}

// isOAuthProtocolPath strictly matches known OAuth 2.1 protocol endpoints by path and HTTP method.
// Supports both UC standard gateway paths (`/oauth/register`, `/oauth/authorize`,
// `/oauth/authorize/decision`, `/oauth/token`) and custom MCP short paths (`/register`,
// `/authorize`, `/token`), plus RFC 9728 / RFC 8414 discovery endpoints.
// Never acts as a wildcard bypass for arbitrary paths.
func isOAuthProtocolPath(p string, method string) bool {
	if _, isWellKnown := extractWellKnownSuffix(p); isWellKnown {
		return method == http.MethodGet || method == http.MethodOptions
	}
	switch p {
	case "/oauth/register", "/register", "/oauth/token", "/token":
		return method == http.MethodPost || method == http.MethodOptions
	case "/oauth/authorize":
		return method == http.MethodGet || method == http.MethodPost || method == http.MethodOptions
	case "/oauth/authorize/decision":
		return method == http.MethodPost || method == http.MethodOptions
	case "/authorize":
		return method == http.MethodGet || method == http.MethodPost || method == http.MethodOptions
	default:
		return false
	}
}

func hasUnsafePathTraversal(decodedPath, rawPath string) bool {
	if strings.Contains(decodedPath, "\\") || strings.Contains(rawPath, "\\") {
		return true
	}
	for _, seg := range strings.Split(decodedPath, "/") {
		if seg == ".." {
			return true
		}
	}
	if rawPath != "" {
		lower := strings.ToLower(rawPath)
		if strings.Contains(lower, "%2e%2e") || strings.Contains(lower, "%5c") {
			return true
		}
		for _, seg := range strings.Split(rawPath, "/") {
			if seg == ".." {
				return true
			}
		}
	}
	return false
}

func isSafeRequestHost(host string) bool {
	if host == "" || len(host) > 253 {
		return false
	}
	for i := 0; i < len(host); i++ {
		c := host[i]
		ok := (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9') || c == '.' || c == '-' || c == ':'
		if !ok {
			return false
		}
	}
	return true
}

func extractBearerToken(authHeader string) (string, bool) {
	authHeader = strings.TrimSpace(authHeader)
	if len(authHeader) < 7 {
		return "", false
	}
	if !strings.EqualFold(authHeader[:7], "Bearer ") {
		return "", false
	}
	tok := strings.TrimSpace(authHeader[7:])
	if tok == "" {
		return "", false
	}
	return tok, true
}

// NormalizeLoopbackTargetOrigin strictly parses a plain loopback HTTP target origin
// (`http://127.0.0.1:<port>` or `http://[::1]:<port>`) with no userinfo, path, query, or fragment.
// Returns ("", nil) when raw is empty (fail-closed disabled state).
func NormalizeLoopbackTargetOrigin(raw string) (string, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return "", nil
	}
	u, err := url.Parse(trimmed)
	if err != nil {
		return "", fmt.Errorf("invalid target url: %w", err)
	}
	if u.Scheme != "http" {
		return "", fmt.Errorf("trusted proxy proof target must use http:// (got %q)", u.Scheme)
	}
	if u.User != nil || (u.Path != "" && u.Path != "/") || u.RawQuery != "" || u.Fragment != "" {
		return "", fmt.Errorf("trusted proxy proof target must be a bare loopback origin without path/query/userinfo")
	}
	host := strings.ToLower(u.Hostname())
	portStr := u.Port()
	if portStr == "" {
		return "", fmt.Errorf("trusted proxy proof target must specify an explicit port")
	}
	portNum, err := strconv.Atoi(portStr)
	if err != nil || portNum < 1 || portNum > 65535 {
		return "", fmt.Errorf("trusted proxy proof target port %q is invalid", portStr)
	}
	switch host {
	case "127.0.0.1", "localhost":
		return fmt.Sprintf("http://127.0.0.1:%d", portNum), nil
	case "::1":
		return fmt.Sprintf("http://[::1]:%d", portNum), nil
	default:
		return "", fmt.Errorf("trusted proxy proof target must be loopback (got %q)", host)
	}
}

func newSSEReverseProxy(target *url.URL, stripPrefix bool, prefix string, canonicalHost func(string) string, routeSecret string) *httputil.ReverseProxy {
	proxy := &httputil.ReverseProxy{
		FlushInterval: -1, // Immediately flush SSE streams.
		Rewrite: func(pr *httputil.ProxyRequest) {
			pr.SetURL(target)
			if stripPrefix && prefix != "" && prefix != "/" {
				stripped := strings.TrimPrefix(pr.In.URL.Path, prefix)
				if stripped == "" {
					stripped = "/"
				} else if !strings.HasPrefix(stripped, "/") {
					stripped = "/" + stripped
				}
				pr.Out.URL.Path = stripped
				pr.Out.URL.RawPath = ""
			}
			// Always strip attacker-supplied or legacy forwarding & proof headers (M13).
			pr.Out.Header.Del("X-Forwarded-Host")
			pr.Out.Header.Del("X-Forwarded-Proto")
			pr.Out.Header.Del("X-UC-Forwarded-By")
			pr.Out.Header.Del("X-UC-Proxy-Secret")
			if host := canonicalHost(pr.In.Host); host != "" {
				pr.Out.Header.Set("X-Forwarded-Host", host)
				pr.Out.Header.Set("X-Forwarded-Proto", "https")
				// Only injected for the exact UC-managed standard MCP gateway target.
				if routeSecret != "" {
					pr.Out.Header.Set("X-UC-Proxy-Secret", routeSecret)
				}
			}
		},
		ModifyResponse: func(resp *http.Response) error {
			// Never allow an upstream to echo/propagate proof headers into responses or redirects.
			resp.Header.Del("X-UC-Proxy-Secret")
			resp.Header.Del("X-UC-Forwarded-By")
			return nil
		},
		ErrorHandler: func(w http.ResponseWriter, r *http.Request, err error) {
			http.Error(w, "upstream unavailable", http.StatusBadGateway)
		},
	}
	return proxy
}
