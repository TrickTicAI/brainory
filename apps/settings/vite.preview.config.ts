import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'

// The synthetic preview (preview/README.md): a dev server only, never built
// into `dist`. DEVGW_BASE puts it under the preview gateway's path.
export default defineConfig({
  root: 'preview',
  base: process.env.DEVGW_BASE ? `${process.env.DEVGW_BASE.replace(/\/$/, '')}/` : '/',
  publicDir: '../public',
  plugins: [react()],
  server: { fs: { allow: ['..'] }, host: '127.0.0.1', strictPort: true, allowedHosts: ['.ts.net'] },
})
