import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';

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
      },
      '/proxy/ext/vr-garden': {
        target: 'http://127.0.0.1:19410',
        changeOrigin: true,
        rewrite: (p) => p.replace(/^\/proxy\/ext\/vr-garden/, ''),
      },
    },
  },
});
