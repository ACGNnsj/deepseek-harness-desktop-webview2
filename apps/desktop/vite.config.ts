import { fileURLToPath } from 'node:url'
import tailwindcss from '@tailwindcss/vite'
import react from '@vitejs/plugin-react'
import { defineConfig } from 'vite'

export default defineConfig({
  root: fileURLToPath(new URL('.', import.meta.url)),
  resolve: {
    alias: {
      '@': fileURLToPath(new URL('./src', import.meta.url)),
      'dsh-tauri/appearance': fileURLToPath(new URL('../../packages/builtin-plugin-tauri/src/shared/appearance.ts', import.meta.url)),
      'dsh-tauri/client/shortcuts': fileURLToPath(new URL('../../packages/builtin-plugin-tauri/src/client/register/shortcuts.ts', import.meta.url)),
      'dsh-tauri/client/tauri': fileURLToPath(new URL('../../packages/builtin-plugin-tauri/src/client/service/tauri.ts', import.meta.url)),
      'dsh-tauri-ui/client/path-value': fileURLToPath(new URL('../../packages/builtin-plugin-ui/src/client/components/path-value.tsx', import.meta.url)),
    },
  },
  plugins: [react(), tailwindcss()],
  build: {
    rollupOptions: {
      output: {
        manualChunks(id) {
          if (!id.includes('node_modules'))
            return
          if (id.includes('/@heroui/') || id.includes('/@react-aria/') || id.includes('/@react-stately/'))
            return 'ui'
          if (id.includes('/react/') || id.includes('/react-dom/') || id.includes('/scheduler/'))
            return 'react'
        },
      },
      input: {
        main: '/index.html',
      },
    },
  },
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    watch: {
      // Ignore Rust build artifacts under src-tauri during frontend watch.
      ignored: ['**/src-tauri/**'],
    },
  },
})
