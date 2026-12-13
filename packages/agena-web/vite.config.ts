import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'
import path from 'node:path'
import { remixiconTreeShaking } from './scripts/remixiconTreeShaking'

// https://vite.dev/config/
export default defineConfig(({ mode }) => {
  const isRustDebugBuild = mode === 'rust-debug'

  return {
    plugins: [remixiconTreeShaking(), vue()],
    resolve: {
      alias: {
        '@': path.resolve(__dirname, './src'),
      },
    },
    build: {
      // Monaco workers are intentionally large and lazy-loaded; keep build output noise low.
      chunkSizeWarningLimit: 8192,
      rolldownOptions: {
        checks: {
          // This timing heuristic changes with local machine load and does not
          // identify a source/build correctness issue.
          pluginTimings: false,
        },
      },
      outDir: isRustDebugBuild ? 'dist-rust-debug' : 'dist',
      minify: isRustDebugBuild ? false : 'oxc',
      cssMinify: isRustDebugBuild ? false : undefined,
      sourcemap: isRustDebugBuild ? true : false,
    },
    server: {
      // The SPA talks to the single agena server via same-origin paths; forward
      // the API/auth/health routes there (see src/lib/backend.ts).
      proxy: {
        '/api': 'http://127.0.0.1:3210',
        '/plugin-assets': 'http://127.0.0.1:3210',
        '/auth': 'http://127.0.0.1:3210',
        '/health': 'http://127.0.0.1:3210',
        '/_preview': { target: 'http://127.0.0.1:3210', ws: true },
      },
    },
  }
})
