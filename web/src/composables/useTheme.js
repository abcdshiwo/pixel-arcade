// Theme selection — 'light' | 'dark'. Default is light.
import { ref, watch } from 'vue'

const STORAGE_KEY = 'theme'

function readStoredTheme() {
  try {
    return typeof localStorage?.getItem === 'function'
      ? localStorage.getItem(STORAGE_KEY)
      : null
  } catch {
    return null
  }
}

function normalize(v) {
  return v === 'dark' ? 'dark' : 'light'
}

function apply(t) {
  if (typeof document !== 'undefined') {
    document.documentElement?.setAttribute('data-theme', t)
  }
}

const theme = ref(normalize(readStoredTheme()))

apply(theme.value)
watch(theme, (t) => {
  try {
    if (typeof localStorage?.setItem === 'function') {
      localStorage.setItem(STORAGE_KEY, t)
    }
  } catch {}
  apply(t)
})

export function useTheme() {
  function cycle() {
    theme.value = theme.value === 'light' ? 'dark' : 'light'
  }
  return { theme, cycle }
}
