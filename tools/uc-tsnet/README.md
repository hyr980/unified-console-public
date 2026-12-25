# `uc-tsnet` — UC 0.3.0 Standalone Go Tunnel Helper (Phase 2)

> **Status**: Implemented and built on Windows amd64; custom OAuth MCP discovery and unauthenticated rejection have been checked over the embedded Funnel. Standard OAuth long paths and custom short paths, method restrictions, port conflicts and isolated maintenance authorization have passed automated checks; verify actual external-client onboarding before production use. Use the public [configuration guide](../../docs/guide/advanced/web-gemini-and-tunnel.md).

## Build & Verify (Local Windows)

```powershell
# Verify Go toolchain (refresh PATH or check default install path)
go version
# Fallback: & "C:\Program Files\Go\bin\go.exe" version

cd tools/uc-tsnet
go mod verify
go vet ./...
go test -v ./...
go build -ldflags="-s -w" -o uc-tsnet.exe .
```

## CLI Flags

- `--hostname <name>` — Tailscale node hostname (default: `uc-tunnel`)
- `--state-dir <path>` — Persistent private directory for `tsnet` login state (e.g. `<dataRoot>/tsnet-state/`; never commit)
- `--control-addr <host:port>` — Localhost-only control API bind address (default: `127.0.0.1:0`; prints JSON `{"event":"ready","controlAddr":"...","version":"0.3.0"}` to stdout)
- `--control-token <token>` — Optional bearer token required on local control API requests (recommended when spawned by Tauri)
- `--blocked-ports <csv>` — Comma-separated UC core service ports that routes may never target (e.g. `control_port,office_port,memory_port`)

## Control API (Localhost Only)

| Method | Path | Purpose |
| --- | --- | --- |
| `GET` | `/v1/health` | Liveness check (`{ ok, version, running }`) |
| `GET` | `/v1/status` | Node state, `authUrl`, `fqdn`, `loggedIn`, `activePorts`, `routeCount`, `blockedPorts`, `lastError` |
| `POST` | `/v1/start` | Start `tsnet.Server` (if needed), capture `authUrl`, and open Funnel listeners for enabled routes |
| `POST` | `/v1/stop` | Emergency stop: immediately close all Funnel listeners and sever active connections (preserves `tsnet-state`) |
| `GET` | `/v1/routes` | List sanitized routes (tokens redacted as `hasBearerToken`) |
| `PUT` | `/v1/routes` | Validate & atomically replace route list (hot-reloads listeners if running) |
| `GET` | `/v1/logs` | Read sanitized in-memory audit ring buffer (max 200 entries; optional `?limit=`) |
| `POST` | `/v1/logs/clear` | Clear in-memory audit ring buffer |
| `POST` | `/v1/shutdown` | Stop listeners, close `tsnet.Server`, and exit cleanly |

## Security Invariants

1. **Default-off**: Starts stopped with zero public Funnel listeners; unmatched paths return `404`.
2. **Funnel ports only**: Strictly allows `443`, `8443`, and `10000`.
3. **SSRF guard**: Target URLs must be `http://127.0.0.1:<port>` or `http://localhost:<port>` only (no userinfo, query, fragment, IPv6, or external hosts).
4. **Core port blocklist**: Ports supplied via `--blocked-ports` are hard-rejected.
5. **Pre-proxy auth gate**: `bearer` uses constant-time comparison; `oauth2` requires a Bearer token (except supported OAuth discovery and short-path registration/authorization/token exchange endpoints (see `proxy.go`; the standard UC gateway's `/oauth/*` and custom short endpoints are covered by regression checks)); `none` is forbidden on MCP presets and requires explicit `allowUnauthenticated: true`.
6. **Sanitized audit log**: 200-entry in-memory ring buffer; never logs `Authorization`, `Cookie`, query strings, or bodies.
7. **Pure HTTP/SSE reverse proxy**: `FlushInterval: -1` for SSE; zero static file serving or disk passthrough.
8. **BSD-3-Clause notice**: Archive Tailscale's license and the actual linked module/Go runtime [license notices](../../third-party-licenses/uc-tsnet-go-dependencies-windows-amd64.txt), cross-check against `go version -m` for the actual artifact, and verify the final installer includes all applicable notices. Embedded assets require separate checks.
