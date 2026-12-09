import { defineConfig } from 'vitest/config'
import react from '@vitejs/plugin-react'

// The memory service embeds `dist` and serves it from any address, so every
// built address is relative and nothing is inlined (the site's content security
// policy allows neither inline scripts nor data: images).
export default defineConfig({
  base: './',
  plugins: [react()],
  build: {
    target: 'es2022',
    sourcemap: false,
    assetsInlineLimit: 0,
    emptyOutDir: true,
  },
  test: {
    environment: 'jsdom',
    include: ['src/**/*.test.{ts,tsx}'],
    setupFiles: ['src/test-setup.ts'],
    restoreMocks: true,
  },
})
