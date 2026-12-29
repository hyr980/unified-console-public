// Read-only Frontier IM WebSocket passive observer for Douyin WebView2.
// Never creates new sockets, never sends frames, never modifies payloads, never persists text.
(() => {
  const KEY = Symbol.for('__ucDyWsTap');
  if (window[KEY] || typeof window.WebSocket !== 'function') return;

  const MAX_RECORDS = 60;
  const MAX_SAMPLES = 8;
  const MAX_FRAME_BYTES = 1024 * 1024;
  const td = new TextDecoder('utf-8', { fatal: false });

  const state = {
    installed: true,
    wsCount: 0,
    wsHosts: [],
    framesTotal: 0,
    framesParsed: 0,
    framesSkipped: 0,
    lastFrameAt: 0,
    lastError: null,
    // Parsed DM records ready for inbound.js consumption (never logged or persisted)
    records: [],
    seenIds: new Set(),
    // Sanitized wire structure samples (tags/methods/lengths only, no message body) for live verification
    samples: [],
  };

  function rememberHost(urlStr) {
    try {
      const u = new URL(String(urlStr), location.href);
      const tag = u.host + u.pathname;
      if (!state.wsHosts.includes(tag) && state.wsHosts.length < 10) state.wsHosts.push(tag);
      return /^frontier/i.test(u.hostname) && u.hostname.endsWith('douyin.com');
    } catch (_) {
      return false;
    }
  }

  function readVarint(buf, pos) {
    let result = 0n;
    let shift = 0n;
    while (pos < buf.length && shift < 70n) {
      const b = buf[pos++];
      result |= BigInt(b & 0x7f) << shift;
      if ((b & 0x80) === 0) return { val: result, pos };
      shift += 7n;
    }
    return null;
  }

  function parseProto(buf) {
    const fields = [];
    let pos = 0;
    while (pos < buf.length) {
      const tag = readVarint(buf, pos);
      if (!tag) break;
      pos = tag.pos;
      const fn = Number(tag.val >> 3n);
      const wt = Number(tag.val & 7n);
      if (fn <= 0 || fn > 100000) break;
      if (wt === 0) {
        const v = readVarint(buf, pos);
        if (!v) break;
        pos = v.pos;
        fields.push({ fn, wt, val: v.val });
      } else if (wt === 2) {
        const len = readVarint(buf, pos);
        if (!len) break;
        pos = len.pos;
        const n = Number(len.val);
        if (n < 0 || pos + n > buf.length) break;
        fields.push({ fn, wt, bytes: buf.subarray(pos, pos + n) });
        pos += n;
      } else if (wt === 5) {
        if (pos + 4 > buf.length) break;
        fields.push({ fn, wt, bytes: buf.subarray(pos, pos + 4) });
        pos += 4;
      } else if (wt === 1) {
        if (pos + 8 > buf.length) break;
        fields.push({ fn, wt, bytes: buf.subarray(pos, pos + 8) });
        pos += 8;
      } else {
        break;
      }
    }
    return pos === buf.length ? fields : null;
  }

  function fieldBytes(fields, fn) {
    const f = fields && fields.find(x => x.fn === fn && x.wt === 2);
    return f ? f.bytes : null;
  }

  function fieldStr(fields, fn) {
    const b = fieldBytes(fields, fn);
    return b ? td.decode(b) : '';
  }

  function fieldBigInt(fields, fn) {
    const f = fields && fields.find(x => x.fn === fn && x.wt === 0);
    return f ? f.val : null;
  }

  function safeAscii(bytes) {
    if (!bytes || !bytes.length) return '';
    const s = td.decode(bytes);
    return /^[\x20-\x7e]{1,80}$/.test(s) ? s : '';
  }

  function summarizeFields(fields, depth = 0) {
    if (!fields || depth > 2) return null;
    const out = [];
    for (const f of fields.slice(0, 24)) {
      if (f.wt === 0) out.push({ fn: f.fn, t: 'v', v: f.val.toString().slice(0, 24) });
      else if (f.wt === 2) {
        const asc = safeAscii(f.bytes);
        if (asc && (f.bytes.length <= 48)) out.push({ fn: f.fn, t: 's', l: f.bytes.length, s: asc });
        else out.push({ fn: f.fn, t: 'b', l: f.bytes.length });
      } else {
        out.push({ fn: f.fn, t: 'f' + f.wt, l: f.bytes.length });
      }
    }
    return out;
  }

  async function gunzip(bytes) {
    if (typeof DecompressionStream !== 'function') return null;
    const ds = new DecompressionStream('gzip');
    const stream = new Blob([bytes]).stream().pipeThrough(ds);
    const ab = await new Response(stream).arrayBuffer();
    return new Uint8Array(ab);
  }

  function pushRecord(rec) {
    if (!rec || !rec.message_id || state.seenIds.has(rec.message_id)) return;
    state.seenIds.add(rec.message_id);
    if (state.seenIds.size > 500) {
      const first = state.seenIds.values().next().value;
      state.seenIds.delete(first);
    }
    state.records.push(rec);
    if (state.records.length > MAX_RECORDS) state.records.splice(0, state.records.length - MAX_RECORDS);
  }

  function isGzip(bytes) {
    return bytes && bytes.length >= 2 && bytes[0] === 0x1f && bytes[1] === 0x8b;
  }

  // Recursively scan decoded Frontier IM Response protobuf for DM MessageBody shapes:
  // Known Douyin IM conversationId is "0:1:<uid1>:<uid2>" (four colon-separated numeric segments).
  function tryExtractDm(bytes, depth = 0) {
    if (!bytes || bytes.length < 16 || depth > 5) return;
    const fields = parseProto(bytes);
    if (!fields) return;

    // Look for a 4-segment numeric conversation_id ("0:1:<u1>:<u2>" or similar) in any string field
    let convId = '';
    for (const f of fields) {
      if (f.wt === 2 && f.bytes.length >= 9 && f.bytes.length <= 80) {
        const s = td.decode(f.bytes);
        if (/^\d+:\d+:\d{3,30}:\d{3,30}$/.test(s)) {
          convId = s;
          break;
        }
      }
    }

    if (convId) {
      const parts = convId.split(':');
      const u1 = parts[2];
      const u2 = parts[3];
      // Collect candidate numeric IDs (server_message_id ~18-20 digits, sender uid ~3-20 digits, create_time ms ~13 digits or s ~10 digits)
      let msgId = '';
      let msgIdFallback = '';
      let senderId = '';
      let tsMs = 0;
      let jsonText = '';
      let hasTextField = false;
      let mediaHints = [];
      const mediaOf = (obj) => {
        if (!obj || typeof obj !== 'object') return [];
        const awe = Number(obj.aweType);
        if (awe === 701) return [];
        if ([2702, 2703, 2704].includes(awe)) {
          const ru = obj.resource_url || {};
          const hasUrl = !!(ru && ((Array.isArray(ru.origin_url_list) && ru.origin_url_list.length) || (Array.isArray(ru.large_url_list) && ru.large_url_list.length) || (Array.isArray(ru.medium_url_list) && ru.medium_url_list.length)));
          const hasKey = typeof ru.skey === 'string' && ru.skey.length >= 32;
          return [{ kind: 'image', status: 'metadata-only', reason: (!hasUrl || !hasKey) ? 'media-url-or-key-missing' : 'media-fetch-unavailable' }];
        }
        if ([500, 501, 507, 508, 510, 514, 516].includes(awe)) {
          const hasUrl = !!(obj.url && Array.isArray(obj.url.url_list) && obj.url.url_list.length);
          return [{ kind: 'sticker', status: 'metadata-only', reason: hasUrl ? 'media-fetch-unavailable' : 'media-url-missing' }];
        }
        if (obj.resource_url && obj.duration) return [{ kind: 'voice', status: 'metadata-only', reason: 'media-fetch-unavailable' }];
        if (obj.video && obj.video.vid && obj.poster && ((obj.poster.origin_url_list || []).length || (obj.poster.url_list || []).length)) return [{ kind: 'video-cover', status: 'metadata-only', reason: 'media-fetch-unavailable' }];
        return [];
      };

      for (const f of fields) {
        if (f.wt === 0) {
          const s = f.val.toString();
          if (s.length >= 16 && s.length <= 21) {
            if (f.val >= 7000000000000000000n && !msgId) msgId = s;
            else if (!msgIdFallback) msgIdFallback = s;
          } else if ((s === u1 || s === u2) && !senderId) senderId = s;
          else if (f.val >= 1600000000000n && f.val <= 2500000000000n && !tsMs) tsMs = Number(f.val);
          else if (f.val >= 1600000000n && f.val <= 2500000000n && !tsMs) tsMs = Number(f.val) * 1000;
        } else if (f.wt === 2 && f.bytes.length >= 2 && f.bytes.length <= 16384) {
          const s = td.decode(f.bytes);
          if (!jsonText && s.startsWith('{') && s.endsWith('}')) {
            try {
              const obj = JSON.parse(s);
              if (obj && (typeof obj.text === 'string' || Number(obj.aweType) > 0)) {
                if (typeof obj.text === 'string') { jsonText = obj.text; hasTextField = true; }
                const hints = mediaOf(obj);
                if (hints.length) { mediaHints = hints; hasTextField = true; }
              }
            } catch (_) {}
          } else if (!senderId && (s === u1 || s === u2)) {
            senderId = s;
          } else if (!msgId && !msgIdFallback && /^\d{16,21}$/.test(s)) {
            msgIdFallback = s;
          }
        }
      }
      if (!msgId) msgId = msgIdFallback;

      if (msgId && senderId && hasTextField) {
        const peerUid = senderId === u1 ? u2 : u1;
        pushRecord({
          record: 'dm',
          conversation_id: peerUid,
          message_id: msgId,
          sender_id: senderId,
          sender_name: '',
          text: jsonText.trim().slice(0, 2000),
          ts_ms: tsMs || Date.now(),
          from_self: false, // inbound.js resolves real direction using selfUid
          via_phone: false,
          mentions: [],
          attachment_hints: mediaHints,
          _u1: u1,
          _u2: u2,
        });
        return;
      }
    }

    for (const f of fields) {
      if (f.wt === 2 && f.bytes.length >= 16 && f.bytes.length <= MAX_FRAME_BYTES) {
        tryExtractDm(f.bytes, depth + 1);
      }
    }
  }

  async function onBinaryFrame(rawBytes) {
    state.framesTotal++;
    state.lastFrameAt = Date.now();
    if (!rawBytes || rawBytes.length === 0 || rawBytes.length > MAX_FRAME_BYTES) {
      state.framesSkipped++;
      return;
    }
    try {
      const outer = parseProto(rawBytes);
      if (!outer) {
        state.framesSkipped++;
        return;
      }
      const encoding = fieldStr(outer, 6);
      const ptype = fieldStr(outer, 7);
      let payload = fieldBytes(outer, 8);
      if (!payload || !payload.length) {
        state.framesParsed++;
        return;
      }
      if (encoding === 'gzip' || isGzip(payload)) {
        try {
          payload = await gunzip(payload);
        } catch (e) {
          state.lastError = 'gunzip:' + String(e && e.message || e);
          return;
        }
      }
      state.framesParsed++;
      // Keep sanitized structural sample for initial live debugging (no body text)
      if (state.samples.length < MAX_SAMPLES && ptype !== 'hb') {
        const inner = parseProto(payload);
        state.samples.push({
          at: Date.now(),
          outerLen: rawBytes.length,
          encoding,
          ptype,
          outer: summarizeFields(outer, 0),
          innerLen: payload.length,
          inner: inner ? summarizeFields(inner, 0) : null,
        });
      }
      tryExtractDm(payload, 0);
    } catch (e) {
      state.lastError = String(e && e.message || e);
    }
  }

  const OrigWS = window.WebSocket;
  const ProxiedWS = new Proxy(OrigWS, {
    construct(target, args, newTarget) {
      const ws = Reflect.construct(target, args, newTarget);
      const urlStr = args && args[0];
      if (rememberHost(urlStr)) {
        state.wsCount++;
        ws.addEventListener('message', (ev) => {
          const d = ev && ev.data;
          if (!d) return;
          if (d instanceof ArrayBuffer) {
            onBinaryFrame(new Uint8Array(d.slice(0)));
          } else if (ArrayBuffer.isView(d)) {
            onBinaryFrame(new Uint8Array(d.buffer.slice(d.byteOffset, d.byteOffset + d.byteLength)));
          } else if (typeof Blob !== 'undefined' && d instanceof Blob) {
            d.arrayBuffer().then(ab => onBinaryFrame(new Uint8Array(ab))).catch(() => {});
          }
        });
      }
      return ws;
    },
  });

  window.WebSocket = ProxiedWS;
  window[KEY] = state;
})();
