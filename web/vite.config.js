import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'

const API_PROXY = process.env.VITE_API_PROXY || 'http://127.0.0.1:3000'

export default defineConfig({
  base: '/',
  plugins: [vue()],
  server: {
    host: '0.0.0.0',
    port: 5173,
    proxy: {
      '/api': { target: API_PROXY, changeOrigin: true, ws: true },
    },
  },
})
