import { createApp } from 'vue'
import router, { attemptChunkReload } from './router'
import App from './App.vue'
import './assets/global.css'

// Suppress benign ResizeObserver loop error
window.addEventListener('error', (e) => {
  if (e.message?.includes('ResizeObserver')) e.stopImmediatePropagation()
})

// Recover once when a lazy chunk becomes stale after a new deployment
window.addEventListener('vite:preloadError', (event) => {
  event.preventDefault()
  attemptChunkReload()
})

const app = createApp(App)
app.use(router)
app.mount('#app')
