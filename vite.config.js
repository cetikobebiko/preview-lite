import { defineConfig } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';
import tailwindcss from '@tailwindcss/vite';
import { fileURLToPath } from 'node:url';

export default defineConfig(async () => ({
  plugins: [
    svelte(),
    tailwindcss()
  ],
  resolve: {
    alias: {
      $lib: fileURLToPath(new URL('./src/lib', import.meta.url)),
    },
  },
  build: {
    rollupOptions: {
      output: {
        manualChunks(id) {
          const normalized = id.replace(/\\/g, '/');
          if (normalized.includes('/node_modules/')) {
            if (normalized.includes('/node_modules/@lucide/svelte/')) {
              return 'vendor-icons';
            }
            if (normalized.includes('/node_modules/@tauri-apps/')) {
              return 'vendor-tauri';
            }
            return 'vendor';
          }
          if (normalized.includes('/src/lib/components/ui/')) {
            return 'ui-primitives';
          }
          if (
            normalized.includes('/src/services/') ||
            normalized.includes('/src/features/') ||
            normalized.includes('/src/stores/') ||
            normalized.includes('/src/utils/') ||
            (/\/src\/[^/]+\.js$/.test(normalized) && !normalized.endsWith('/src/main.js'))
          ) {
            return 'app-runtime';
          }
          return undefined;
        },
      },
    },
  },
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    watch: {
      ignored: ["**/src-tauri/**"],
    },
  },
}));