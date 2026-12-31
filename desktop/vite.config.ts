import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

// Browser-only development preview may read Git from its own local Vite origin.
// Keep the credential exclusively in the server process; never inject it into client JS.
const previewRoot = process.env.CONSOLE_DATA_ROOT || fileURLToPath(new URL('../local/data', import.meta.url));
const previewOrigins = new Set(['http://127.0.0.1:1420', 'http://localhost:1420']);


export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: {
    host: '127.0.0.1',
    port: 1420,
    strictPort: true,
    proxy: {
      '/proxy/control': {
        target: 'http://127.0.0.1:19395',
        changeOrigin: true,
        rewrite: (p) => p.replace(/^\/proxy\/control/, ''),
      },
      '/proxy/office': {
        target: 'http://127.0.0.1:8787',
        changeOrigin: true,
        rewrite: (p) => p.replace(/^\/proxy\/office/, ''),
      },
      '/proxy/memory': {
        target: 'http://127.0.0.1:19391',
        changeOrigin: true,
        rewrite: (p) => p.replace(/^\/proxy\/memory/, ''),
      },
      '/proxy/bili': {
        target: 'http://127.0.0.1:19394',
        changeOrigin: true,
        rewrite: (p) => p.replace(/^\/proxy\/bili/, ''),
      },
      '/proxy/douyin': {
        target: 'http://127.0.0.1:19396',
        changeOrigin: true,
        rewrite: (p) => p.replace(/^\/proxy\/douyin/, ''),
      },
      '/proxy/git': {
        target: 'http://127.0.0.1:19398',
        changeOrigin: true,
        rewrite: (p) => p.replace(/^\/proxy\/git/, ''),
        configure(proxy) {
          proxy.on('proxyReq', (proxyReq, req) => {
            proxyReq.removeHeader('x-console-internal');
            const origin = req.headers.origin;
            const hostOrigin = 'http://' + (req.headers.host ?? '');
            const trusted = previewOrigins.has(hostOrigin)
              && (!origin || origin === hostOrigin)
              && req.headers['sec-fetch-site'] === 'same-origin';
            // Preview is read-only. Writes continue to require the native UC client.
            if (!trusted || !['GET', 'HEAD'].includes(req.method ?? '')) return;
            try {
              const token = readFileSync(resolve(previewRoot, 'control', 'internal.token'), 'utf8').trim();
              if (token) proxyReq.setHeader('x-console-internal', token);
            } catch {
              // Backend fails closed when the credential is unavailable.
            }
          });
        },
      },
      '/proxy/ext/vr-garden': {
        target: 'http://127.0.0.1:19410',
        changeOrigin: true,
        rewrite: (p) => p.replace(/^\/proxy\/ext\/vr-garden/, ''),
      },
    },
  },
});
