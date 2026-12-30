/**
 * 安全存储工具：当 localStorage / sessionStorage / indexedDB 被浏览器禁用、
 * 处于受限 iframe 或隐私模式抛出 SecurityError 时，绝不抛出未捕获异常导致白屏。
 */

export function getLocalStorage() {
  try {
    const store = globalThis?.localStorage
    if (!store || typeof store.getItem !== 'function') return null
    return store
  } catch {
    return null
  }
}

export function getSessionStorage() {
  try {
    const store = globalThis?.sessionStorage
    if (!store || typeof store.getItem !== 'function') return null
    return store
  } catch {
    return null
  }
}

export function getIndexedDB() {
  try {
    const idb = globalThis?.indexedDB
    if (!idb || typeof idb.open !== 'function') return null
    return idb
  } catch {
    return null
  }
}

function resolveStorage(target) {
  if (target === 'local') return getLocalStorage()
  if (target === 'session') return getSessionStorage()
  if (target && typeof target.getItem === 'function') return target
  return null
}

/**
 * 安全读取字符串；存储不可用或抛异常时返回 fallback。
 * @param {'local'|'session'|Storage|null|undefined} target
 * @param {string} key
 * @param {string|null} fallback
 */
export function safeGetItem(target, key, fallback = null) {
  try {
    const store = resolveStorage(target)
    if (!store) return fallback
    const val = store.getItem(key)
    return val === null || val === undefined ? fallback : val
  } catch {
    return fallback
  }
}

/**
 * 安全写入字符串；成功返回 true，失败（禁用或配额已满）返回 false。
 * @param {'local'|'session'|Storage|null|undefined} target
 * @param {string} key
 * @param {string} value
 */
export function safeSetItem(target, key, value) {
  try {
    const store = resolveStorage(target)
    if (!store) return false
    store.setItem(key, String(value))
    return true
  } catch {
    return false
  }
}

/**
 * 安全删除键；成功返回 true，失败返回 false。
 * @param {'local'|'session'|Storage|null|undefined} target
 * @param {string} key
 */
export function safeRemoveItem(target, key) {
  try {
    const store = resolveStorage(target)
    if (!store) return false
    store.removeItem(key)
    return true
  } catch {
    return false
  }
}

export function safeGetJson(target, key, fallback = null) {
  const raw = safeGetItem(target, key, null)
  if (raw === null) return fallback
  try {
    return JSON.parse(raw)
  } catch {
    return fallback
  }
}

export function safeSetJson(target, key, value) {
  try {
    return safeSetItem(target, key, JSON.stringify(value))
  } catch {
    return false
  }
}

export function safeStorageAvailable(type = 'local') {
  const store = resolveStorage(type)
  if (!store) return false
  const probeKey = '__pa_storage_probe__'
  try {
    store.setItem(probeKey, '1')
    store.removeItem(probeKey)
    return true
  } catch {
    return false
  }
}
