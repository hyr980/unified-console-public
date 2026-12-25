package main

import (
	"sync"
	"time"
	"unicode/utf8"
)

func truncateUTF8Bytes(s string, maxBytes int) string {
	if len(s) <= maxBytes {
		return s
	}
	for maxBytes > 0 && !utf8.RuneStart(s[maxBytes]) {
		maxBytes--
	}
	return s[:maxBytes]
}

// AuditEntry records a sanitized summary of one external tunnel request.
// Sensitive data (Authorization headers, Cookies, query strings, bodies) is never stored.
type AuditEntry struct {
	Timestamp  time.Time `json:"timestamp"`
	RuleID     string    `json:"ruleId,omitempty"`
	RuleName   string    `json:"ruleName,omitempty"`
	PublicPort int       `json:"publicPort"`
	Path       string    `json:"path"`
	Method     string    `json:"method"`
	StatusCode int       `json:"statusCode"`
	DurationMs int64     `json:"durationMs"`
	AuthResult string    `json:"authResult"`
}

// AuditRing is a thread-safe fixed-capacity ring buffer of AuditEntry items.
type AuditRing struct {
	mu      sync.RWMutex
	entries []AuditEntry
	cap     int
	next    int
	count   int
}

// NewAuditRing creates a ring buffer with the given capacity (defaults to MaxAuditEntries).
func NewAuditRing(capacity int) *AuditRing {
	if capacity <= 0 {
		capacity = MaxAuditEntries
	}
	return &AuditRing{
		entries: make([]AuditEntry, capacity),
		cap:     capacity,
	}
}

// Add appends a new entry, overwriting the oldest entry when full.
func (r *AuditRing) Add(e AuditEntry) {
	if e.Timestamp.IsZero() {
		e.Timestamp = time.Now().UTC()
	}
	e.Path = truncateUTF8Bytes(e.Path, 512)
	e.RuleName = truncateUTF8Bytes(e.RuleName, 128)
	r.mu.Lock()
	r.entries[r.next] = e
	r.next = (r.next + 1) % r.cap
	if r.count < r.cap {
		r.count++
	}
	r.mu.Unlock()
}

// List returns entries in chronological order (oldest first).
// If limit > 0 and limit < count, returns only the most recent limit entries.
func (r *AuditRing) List(limit int) []AuditEntry {
	r.mu.RLock()
	defer r.mu.RUnlock()

	if r.count == 0 {
		return []AuditEntry{}
	}
	n := r.count
	if limit > 0 && limit < n {
		n = limit
	}
	out := make([]AuditEntry, n)
	start := (r.next - n + r.cap) % r.cap
	for i := 0; i < n; i++ {
		out[i] = r.entries[(start+i)%r.cap]
	}
	return out
}

// Clear removes all recorded entries and zeroes the backing slice.
func (r *AuditRing) Clear() {
	r.mu.Lock()
	clear(r.entries)
	r.next = 0
	r.count = 0
	r.mu.Unlock()
}
