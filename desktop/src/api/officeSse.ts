import type { OfficeV2Event } from './types';
import { getInstanceConfig } from './clientTransport';
import { fetchOfficeV2EventsTicket } from './clientOfficeV2';
import { isTauriDesktop } from '../utils/tauriGlobal';

const OFFICE_V2_SSE_EVENT_NAMES = new Set<OfficeV2Event['type']>([
  'message_created', 'delivery_updated', 'member_slot_updated', 'room_updated', 'lagged',
]);
const MAX_EVENT_CHARS = 2 * 1024 * 1024;

/** Stream URL never contains a ticket. The optional legacy argument is intentionally ignored. */
export function getOfficeV2EventsUrl(officePort?: number, _legacyTicket?: string): string {
  return Number.isInteger(officePort) && officePort! > 0 && officePort! <= 65535
    ? `http://127.0.0.1:${officePort}/api/v2/events`
    : '/proxy/office/api/v2/events';
}

/** Incremental SSE parser: handles UTF-8 decoding upstream, CRLF split across
 * chunks, bare CR, repeated data lines, comments and incomplete final events. */
export function createOfficeSseDecoder(onEvent: (event: OfficeV2Event) => void) {
  let buffer = '';
  let eventName = '';
  let data: string[] = [];
  let dataChars = 0;
  function processLine(line: string) {
    if (line === '') {
      if (OFFICE_V2_SSE_EVENT_NAMES.has(eventName as OfficeV2Event['type']) && data.length > 0) {
        let parsed: OfficeV2Event | undefined;
        try { parsed = JSON.parse(data.join('\n')) as OfficeV2Event; } catch { /* malformed payload */ }
        if (parsed?.type === eventName) onEvent(parsed);
      }
      eventName = '';
      data = [];
      dataChars = 0;
      return;
    }
    if (line.startsWith(':')) return;
    const colon = line.indexOf(':');
    const field = colon < 0 ? line : line.slice(0, colon);
    let value = colon < 0 ? '' : line.slice(colon + 1);
    if (value.startsWith(' ')) value = value.slice(1);
    if (field === 'event') eventName = value;
    if (field === 'data') {
      dataChars += value.length + 1;
      if (dataChars > MAX_EVENT_CHARS) throw new Error('SSE event exceeds safety limit');
      data.push(value);
    }
  }
  return {
    push(chunk: string) {
      buffer += chunk;
      let start = 0;
      for (let i = 0; i < buffer.length; i++) {
        const char = buffer[i];
        if (char !== '\n' && char !== '\r') continue;
        // Hold CR at the end of the chunk in case the next begins with LF.
        if (char === '\r' && i === buffer.length - 1) break;
        processLine(buffer.slice(start, i));
        if (char === '\r' && buffer[i + 1] === '\n') i++;
        start = i + 1;
      }
      buffer = buffer.slice(start);
      if (buffer.length > MAX_EVENT_CHARS) throw new Error('SSE line exceeds safety limit');
    },
    finish() {
      // EOF after a bare CR completes that line. Any event not followed by
      // an empty line is incomplete and must be discarded.
      if (buffer.endsWith('\r')) processLine(buffer.slice(0, -1));
      buffer = '';
      data = [];
      dataChars = 0;
      eventName = '';
    },
  };
}

export interface OfficeSubscriptionOptions {
  officePort?: number;
  ticket?: string;
  url?: string;
  onError?: (err: Event) => void;
  onOpen?: () => void;
}

async function resolveEventsUrl(opts: OfficeSubscriptionOptions): Promise<string> {
  let url = opts.url;
  if (!url) {
    let port = opts.officePort;
    if (port === undefined && isTauriDesktop()) {
      const config = await getInstanceConfig();
      if (!config || !Number.isInteger(config.officePort) || config.officePort <= 0 || config.officePort > 65535) {
        throw new Error('Office port is unavailable');
      }
      port = config.officePort;
    }
    url = getOfficeV2EventsUrl(port);
  }
  // Do not put the credential into any URL or send it to an arbitrary host.
  const parsed = new URL(url, 'http://127.0.0.1');
  const relative = url.startsWith('/') && !url.startsWith('//');
  if (relative
    ? parsed.pathname !== '/proxy/office/api/v2/events'
    : parsed.protocol !== 'http:' || !['127.0.0.1', 'localhost', '[::1]'].includes(parsed.hostname)
      || parsed.pathname !== '/api/v2/events' || !!parsed.username || !!parsed.password) {
    throw new Error('Office SSE must use a loopback endpoint');
  }
  for (const key of [...parsed.searchParams.keys()]) {
    if (key.toLowerCase() === 'ticket') parsed.searchParams.delete(key);
  }
  parsed.hash = '';
  return relative ? parsed.pathname + parsed.search : parsed.toString();
}

/** Open a single authenticated stream using Fetch, not EventSource. A caller
 * reconnects with a fresh one-use ticket, so a dropped stream never reuses it. */
export function subscribeOfficeV2Events(
  onEvent: (event: OfficeV2Event) => void,
  opts: OfficeSubscriptionOptions = {},
): () => void {
  const controller = new AbortController();
  let reader: ReadableStreamDefaultReader<Uint8Array> | undefined;
  void (async () => {
    try {
      const url = await resolveEventsUrl(opts);
      if (controller.signal.aborted) return;
      const ticket = opts.ticket?.trim();
      const response = await fetch(url, {
        method: 'GET',
        headers: {
          Accept: 'text/event-stream',
          ...(ticket ? { 'X-SSE-Ticket': ticket } : {}),
        },
        signal: controller.signal,
        cache: 'no-store',
        credentials: 'omit',
        redirect: 'error',
      });
      if (!response.ok || !response.headers.get('content-type')?.toLowerCase().startsWith('text/event-stream') || !response.body) {
        await response.body?.cancel();
        throw new Error('Office SSE unavailable');
      }
      if (controller.signal.aborted) {
        await response.body.cancel();
        return;
      }
      reader = response.body.getReader();
      opts.onOpen?.();
      const decoder = new TextDecoder();
      const parser = createOfficeSseDecoder((event) => {
        if (!controller.signal.aborted) onEvent(event);
      });
      while (!controller.signal.aborted) {
        const { value, done } = await reader.read();
        if (done) {
          parser.push(decoder.decode());
          parser.finish();
          break;
        }
        parser.push(decoder.decode(value, {stream: true}));
      }
      if (!controller.signal.aborted) throw new Error('Office SSE disconnected');
    } catch {
      // Never expose URL, ticket, response body or request object in diagnostics.
      if (!controller.signal.aborted) opts.onError?.(new Event('error'));
    } finally {
      try { await reader?.cancel(); } catch { /* already closed */ }
      try { reader?.releaseLock(); } catch { /* already released */ }
    }
  })();
  return () => {
    controller.abort();
    void reader?.cancel().catch(() => undefined);
  };
}

/** Own the reconnect timer and ticket lifecycle, separate from page state.
 * The existing polling fallback remains active while disconnected. */
export function connectOfficeV2Events(
  onEvent: (event: OfficeV2Event) => void,
  onConnected: (connected: boolean) => void,
  dependencies: {
    fetchTicket?: () => Promise<string | undefined>;
    subscribe?: typeof subscribeOfficeV2Events;
    reconnectMs?: number;
    officePort?: number;
  } = {},
): () => void {
  const fetchTicket = dependencies.fetchTicket ?? (async () => {
    const result = await fetchOfficeV2EventsTicket();
    return result.ok && result.data?.ok ? result.data.ticket?.trim() : undefined;
  });
  const subscribe = dependencies.subscribe ?? subscribeOfficeV2Events;
  let disposed = false;
  let unsubscribe: (() => void) | undefined;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let attempt = 0;
  const connect = async () => {
    const generation = ++attempt;
    let ticket: string | undefined;
    try { ticket = await fetchTicket(); } catch { /* fall back to unconfigured preview */ }
    if (disposed || generation !== attempt) return;
    unsubscribe = subscribe((event) => {
      if (!disposed && generation === attempt) onEvent(event);
    }, {
      officePort: dependencies.officePort,
      ticket,
      onOpen: () => {
        if (!disposed && generation === attempt) onConnected(true);
      },
      onError: () => {
        if (disposed || generation !== attempt) return;
        onConnected(false);
        unsubscribe?.();
        unsubscribe = undefined;
        if (timer !== undefined) clearTimeout(timer);
        timer = setTimeout(() => {
          timer = undefined;
          if (!disposed) void connect();
        }, dependencies.reconnectMs ?? 3000);
      },
    });
  };
  onConnected(false);
  void connect();
  return () => {
    disposed = true;
    ++attempt;
    if (timer !== undefined) clearTimeout(timer);
    unsubscribe?.();
  };
}
