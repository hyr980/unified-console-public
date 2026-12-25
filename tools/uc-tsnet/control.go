package main

import (
	"crypto/subtle"
	"encoding/json"
	"net/http"
	"strconv"
	"strings"
)

// NewControlHandler builds the localhost-only HTTP control API handler.
// When controlToken is non-empty, every endpoint except /v1/health requires
// Authorization: Bearer <controlToken>.
func NewControlHandler(engine *Engine, controlToken string, onShutdown func()) http.Handler {
	mux := http.NewServeMux()
	controlToken = strings.TrimSpace(controlToken)

	requireAuth := func(next http.HandlerFunc) http.HandlerFunc {
		return func(w http.ResponseWriter, r *http.Request) {
			// Fail closed when controlToken is missing or does not match.
			if controlToken == "" {
				writeJSON(w, http.StatusUnauthorized, map[string]any{
					"ok":    false,
					"error": "control token not configured",
				})
				return
			}
			tok, ok := extractBearerToken(r.Header.Get("Authorization"))
			if !ok || subtle.ConstantTimeCompare([]byte(tok), []byte(controlToken)) != 1 {
				writeJSON(w, http.StatusUnauthorized, map[string]any{
					"ok":    false,
					"error": "unauthorized",
				})
				return
			}
			next(w, r)
		}
	}

	mux.HandleFunc("GET /v1/health", func(w http.ResponseWriter, r *http.Request) {
		st := engine.Status()
		writeJSON(w, http.StatusOK, map[string]any{
			"ok":      true,
			"version": AppVersion,
			"running": st.Running,
		})
	})

	mux.HandleFunc("GET /v1/status", requireAuth(func(w http.ResponseWriter, r *http.Request) {
		writeJSON(w, http.StatusOK, engine.Status())
	}))

	mux.HandleFunc("POST /v1/start", requireAuth(func(w http.ResponseWriter, r *http.Request) {
		if err := engine.Start(); err != nil {
			writeJSON(w, http.StatusInternalServerError, map[string]any{
				"ok":    false,
				"error": err.Error(),
			})
			return
		}
		writeJSON(w, http.StatusOK, engine.Status())
	}))

	mux.HandleFunc("POST /v1/stop", requireAuth(func(w http.ResponseWriter, r *http.Request) {
		engine.Stop()
		writeJSON(w, http.StatusOK, engine.Status())
	}))

	mux.HandleFunc("GET /v1/routes", requireAuth(func(w http.ResponseWriter, r *http.Request) {
		writeJSON(w, http.StatusOK, map[string]any{
			"routes": engine.Routes(),
		})
	}))

	mux.HandleFunc("PUT /v1/routes", requireAuth(func(w http.ResponseWriter, r *http.Request) {
		var payload struct {
			Routes []RouteRule `json:"routes"`
		}
		r.Body = http.MaxBytesReader(w, r.Body, 1<<20)
		dec := json.NewDecoder(r.Body)
		if err := dec.Decode(&payload); err != nil {
			writeJSON(w, http.StatusBadRequest, map[string]any{
				"ok":    false,
				"error": "invalid request body: " + err.Error(),
			})
			return
		}
		updated, err := engine.SetRoutes(payload.Routes)
		if err != nil {
			writeJSON(w, http.StatusBadRequest, map[string]any{
				"ok":    false,
				"error": err.Error(),
			})
			return
		}
		writeJSON(w, http.StatusOK, map[string]any{
			"ok":     true,
			"routes": updated,
		})
	}))

	mux.HandleFunc("PUT /v1/proxy-proof-target", requireAuth(func(w http.ResponseWriter, r *http.Request) {
		var payload struct {
			TargetURL string `json:"targetUrl"`
		}
		r.Body = http.MaxBytesReader(w, r.Body, 4096)
		dec := json.NewDecoder(r.Body)
		dec.DisallowUnknownFields()
		if err := dec.Decode(&payload); err != nil {
			writeJSON(w, http.StatusBadRequest, map[string]any{
				"ok":    false,
				"error": "invalid request body: " + err.Error(),
			})
			return
		}
		bound, err := engine.SetProxyProofTarget(payload.TargetURL)
		if err != nil {
			writeJSON(w, http.StatusBadRequest, map[string]any{
				"ok":    false,
				"error": err.Error(),
			})
			return
		}
		writeJSON(w, http.StatusOK, map[string]any{
			"ok":        true,
			"targetUrl": bound,
		})
	}))

	mux.HandleFunc("GET /v1/logs", requireAuth(func(w http.ResponseWriter, r *http.Request) {
		limit := 0
		if raw := strings.TrimSpace(r.URL.Query().Get("limit")); raw != "" {
			if n, err := strconv.Atoi(raw); err == nil && n > 0 {
				limit = n
			}
		}
		writeJSON(w, http.StatusOK, map[string]any{
			"entries": engine.Logs(limit),
		})
	}))

	mux.HandleFunc("POST /v1/logs/clear", requireAuth(func(w http.ResponseWriter, r *http.Request) {
		engine.ClearLogs()
		writeJSON(w, http.StatusOK, map[string]any{"ok": true})
	}))

	mux.HandleFunc("POST /v1/shutdown", requireAuth(func(w http.ResponseWriter, r *http.Request) {
		writeJSON(w, http.StatusOK, map[string]any{"ok": true})
		if onShutdown != nil {
			go onShutdown()
		}
	}))

	return mux
}

func writeJSON(w http.ResponseWriter, status int, v any) {
	w.Header().Set("Content-Type", "application/json; charset=utf-8")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(v)
}
