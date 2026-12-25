package main

import (
	"fmt"
	"net/url"
	"sort"
	"strconv"
	"strings"
)

const (
	// DefaultHostname is the default Tailscale node hostname when none is configured.
	DefaultHostname = "uc-tunnel"
	// DefaultPublicPort is the default HTTPS Funnel port.
	DefaultPublicPort = 443
	// MaxAuditEntries is the maximum number of sanitized access log entries kept in memory.
	MaxAuditEntries = 200
)

// Auth mode constants for tunnel routing rules.
const (
	AuthModeOAuth2 = "oauth2"
	AuthModeBearer = "bearer"
	AuthModeNone   = "none"
)

// AllowedFunnelPorts lists the only ports permitted by Tailscale Funnel.
var AllowedFunnelPorts = map[int]bool{
	443:   true,
	8443:  true,
	10000: true,
}

// RouteRule describes one reverse-proxy forwarding rule exposed over Funnel.
type RouteRule struct {
	ID                   string `json:"id"`
	Name                 string `json:"name"`
	Enabled              bool   `json:"enabled"`
	PublicPort           int    `json:"publicPort"`
	PathPrefix           string `json:"pathPrefix"`
	TargetURL            string `json:"targetUrl"`
	StripPrefix          bool   `json:"stripPrefix"`
	AuthMode             string `json:"authMode"`
	BearerToken          string `json:"bearerToken,omitempty"`
	AllowUnauthenticated bool   `json:"allowUnauthenticated,omitempty"`
	IsMCPPreset          bool   `json:"isMcpPreset,omitempty"`
}

// PublicRouteRule is the sanitized representation returned by control APIs (never leaks tokens).
type PublicRouteRule struct {
	ID                   string `json:"id"`
	Name                 string `json:"name"`
	Enabled              bool   `json:"enabled"`
	PublicPort           int    `json:"publicPort"`
	PathPrefix           string `json:"pathPrefix"`
	TargetURL            string `json:"targetUrl"`
	StripPrefix          bool   `json:"stripPrefix"`
	AuthMode             string `json:"authMode"`
	HasBearerToken       bool   `json:"hasBearerToken"`
	AllowUnauthenticated bool   `json:"allowUnauthenticated,omitempty"`
	IsMCPPreset          bool   `json:"isMcpPreset,omitempty"`
}

// ToPublic strips secrets from a RouteRule for status/list responses.
func (r RouteRule) ToPublic() PublicRouteRule {
	return PublicRouteRule{
		ID:                   r.ID,
		Name:                 r.Name,
		Enabled:              r.Enabled,
		PublicPort:           r.PublicPort,
		PathPrefix:           r.PathPrefix,
		TargetURL:            r.TargetURL,
		StripPrefix:          r.StripPrefix,
		AuthMode:             r.AuthMode,
		HasBearerToken:       strings.TrimSpace(r.BearerToken) != "",
		AllowUnauthenticated: r.AllowUnauthenticated,
		IsMCPPreset:          r.IsMCPPreset,
	}
}

// NormalizeAndValidateRoute validates and normalizes a single RouteRule against
// Funnel port constraints, loopback-only SSRF guards, blocked core ports, and auth rules.
func NormalizeAndValidateRoute(r RouteRule, blockedPorts map[int]bool) (RouteRule, error) {
	r.ID = strings.TrimSpace(r.ID)
	if r.ID == "" {
		return r, fmt.Errorf("route id is required")
	}
	r.Name = strings.TrimSpace(r.Name)
	if r.Name == "" {
		r.Name = r.ID
	}

	if r.PublicPort == 0 {
		r.PublicPort = DefaultPublicPort
	}
	if !AllowedFunnelPorts[r.PublicPort] {
		return r, fmt.Errorf("route %q: publicPort %d is not allowed (must be 443, 8443, or 10000)", r.ID, r.PublicPort)
	}

	prefix, err := normalizePathPrefix(r.PathPrefix)
	if err != nil {
		return r, fmt.Errorf("route %q: %w", r.ID, err)
	}
	r.PathPrefix = prefix

	normalizedTarget, targetPort, err := validateLoopbackTarget(r.TargetURL)
	if err != nil {
		return r, fmt.Errorf("route %q: %w", r.ID, err)
	}
	if blockedPorts[targetPort] {
		return r, fmt.Errorf("route %q: target port %d is blocked (UC core service cannot be exposed directly)", r.ID, targetPort)
	}
	r.TargetURL = normalizedTarget

	r.AuthMode = strings.ToLower(strings.TrimSpace(r.AuthMode))
	if r.AuthMode == "" {
		r.AuthMode = AuthModeBearer
	}
	switch r.AuthMode {
	case AuthModeBearer:
		r.BearerToken = strings.TrimSpace(r.BearerToken)
		if r.Enabled && r.BearerToken == "" {
			return r, fmt.Errorf("route %q: bearer authMode requires a non-empty bearerToken when enabled", r.ID)
		}
	case AuthModeOAuth2:
		r.BearerToken = strings.TrimSpace(r.BearerToken)
	case AuthModeNone:
		if r.IsMCPPreset {
			return r, fmt.Errorf("route %q: MCP preset routes must use oauth2 or bearer authMode (none is forbidden)", r.ID)
		}
		if r.Enabled && !r.AllowUnauthenticated {
			return r, fmt.Errorf("route %q: authMode=none requires explicit allowUnauthenticated=true confirmation", r.ID)
		}
	default:
		return r, fmt.Errorf("route %q: unsupported authMode %q (must be oauth2, bearer, or none)", r.ID, r.AuthMode)
	}

	return r, nil
}

// ValidateRoutes validates a batch of routes and ensures no duplicate IDs,
// no conflicting (publicPort, pathPrefix) entries, and at most one enabled OAuth 2.1
// route per publicPort (OAuth discovery/authorize/token endpoints share the port root).
func ValidateRoutes(routes []RouteRule, blockedPorts map[int]bool) ([]RouteRule, error) {
	out := make([]RouteRule, 0, len(routes))
	seenID := make(map[string]bool, len(routes))
	seenPortPrefix := make(map[string]string, len(routes))
	seenOAuthPort := make(map[int]string)

	for _, raw := range routes {
		r, err := NormalizeAndValidateRoute(raw, blockedPorts)
		if err != nil {
			return nil, err
		}
		if seenID[r.ID] {
			return nil, fmt.Errorf("duplicate route id %q", r.ID)
		}
		seenID[r.ID] = true

		if r.Enabled {
			key := fmt.Sprintf("%d:%s", r.PublicPort, r.PathPrefix)
			if prev, exists := seenPortPrefix[key]; exists {
				return nil, fmt.Errorf("route %q conflicts with %q on port %d prefix %q", r.ID, prev, r.PublicPort, r.PathPrefix)
			}
			seenPortPrefix[key] = r.ID

			if r.AuthMode == AuthModeOAuth2 {
				if prev, exists := seenOAuthPort[r.PublicPort]; exists {
					return nil, fmt.Errorf("oauth2 route %q conflicts with %q on port %d (use a separate Funnel port 443/8443/10000 for each OAuth2 MCP server)", r.ID, prev, r.PublicPort)
				}
				seenOAuthPort[r.PublicPort] = r.ID
			}
		}
		out = append(out, r)
	}
	return out, nil
}

func normalizePathPrefix(raw string) (string, error) {
	p := strings.TrimSpace(raw)
	if p == "" {
		return "", fmt.Errorf("pathPrefix is required")
	}
	if !strings.HasPrefix(p, "/") {
		p = "/" + p
	}
	if strings.Contains(p, "?") || strings.Contains(p, "#") {
		return "", fmt.Errorf("pathPrefix must not contain query or fragment")
	}
	if strings.Contains(p, "..") {
		return "", fmt.Errorf("pathPrefix must not contain '..'")
	}
	if strings.Contains(p, `\`) {
		return "", fmt.Errorf("pathPrefix must not contain '\\\\'")
	}
	for len(p) > 1 && strings.HasSuffix(p, "/") {
		p = strings.TrimSuffix(p, "/")
	}
	return p, nil
}

func validateLoopbackTarget(raw string) (string, int, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return "", 0, fmt.Errorf("targetUrl is required")
	}
	u, err := url.Parse(trimmed)
	if err != nil {
		return "", 0, fmt.Errorf("invalid targetUrl %q: %w", trimmed, err)
	}
	if u.Scheme != "http" {
		return "", 0, fmt.Errorf("targetUrl scheme must be http (got %q)", u.Scheme)
	}
	if u.User != nil {
		return "", 0, fmt.Errorf("targetUrl must not contain userinfo")
	}
	host := strings.ToLower(u.Hostname())
	if host != "127.0.0.1" && host != "localhost" {
		return "", 0, fmt.Errorf("targetUrl host %q is forbidden (only 127.0.0.1 or localhost allowed)", u.Hostname())
	}
	portStr := u.Port()
	if portStr == "" {
		return "", 0, fmt.Errorf("targetUrl must specify an explicit port")
	}
	port, err := strconv.Atoi(portStr)
	if err != nil || port < 1 || port > 65535 {
		return "", 0, fmt.Errorf("targetUrl port %q is invalid", portStr)
	}
	if u.RawQuery != "" || u.Fragment != "" {
		return "", 0, fmt.Errorf("targetUrl must not contain query or fragment")
	}
	normalized := &url.URL{
		Scheme: "http",
		Host:   fmt.Sprintf("%s:%d", host, port),
		Path:   u.Path,
	}
	return normalized.String(), port, nil
}

// ParseBlockedPorts parses a comma-separated list of TCP ports that routes may never target.
func ParseBlockedPorts(raw string) (map[int]bool, error) {
	result := make(map[int]bool)
	raw = strings.TrimSpace(raw)
	if raw == "" {
		return result, nil
	}
	for _, part := range strings.Split(raw, ",") {
		part = strings.TrimSpace(part)
		if part == "" {
			continue
		}
		p, err := strconv.Atoi(part)
		if err != nil || p < 1 || p > 65535 {
			return nil, fmt.Errorf("invalid blocked port %q", part)
		}
		result[p] = true
	}
	return result, nil
}

// SortedPorts converts a port map into a deterministic ascending slice.
func SortedPorts(ports map[int]bool) []int {
	out := make([]int, 0, len(ports))
	for p, ok := range ports {
		if ok {
			out = append(out, p)
		}
	}
	sort.Ints(out)
	return out
}
