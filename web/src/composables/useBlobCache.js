// Persistent Blob cache backed by IndexedDB — one object store, URL → Blob.
// On fetch, check IDB first; if not present, download from network and store.
// All IndexedDB failures (disabled, quota, evicted, private mode) gracefully
// degrade to direct network fetches so gameplay is never blocked.

import { defaultCodeForStatus, localizeApiError } from '../api/client.js'
import { getIndexedDB } from '../utils/safeStorage.js'

const DB_NAME = 'pixel-arcade'
const STORE = 'blobs'

let dbPromise = null

function openDb() {
  if (dbPromise) return dbPromise
  const idb = getIndexedDB()
  if (!idb) return Promise.resolve(null)

  dbPromise = new Promise((resolve) => {
    let settled = false
    const finish = (db) => {
      if (settled) return
      settled = true
      if (!db) dbPromise = null
      resolve(db)
    }

    try {
      const req = idb.open(DB_NAME, 1)
      req.onupgradeneeded = () => {
        try {
          const db = req.result
          if (!db.objectStoreNames.contains(STORE)) db.createObjectStore(STORE)
        } catch {}
      }
      req.onsuccess = () => {
        const db = req.result
        if (db && typeof db.onversionchange !== 'undefined') {
          db.onversionchange = () => {
            try { db.close() } catch {}
            dbPromise = null
          }
        }
        finish(db || null)
      }
      req.onerror = () => finish(null)
      req.onblocked = () => finish(null)
    } catch {
      finish(null)
    }
  })
  return dbPromise
}

function idbOp(mode, fn) {
  return openDb().then((db) => {
    if (!db) return null
    return new Promise((resolve) => {
      try {
        const tx = db.transaction(STORE, mode)
        const store = tx.objectStore(STORE)
        const r = fn(store)
        tx.oncomplete = () => resolve(r?.result ?? null)
        tx.onerror = () => resolve(null)
        tx.onabort = () => resolve(null)
      } catch {
        resolve(null)
      }
    })
  }).catch(() => null)
}

function getCached(url) {
  return idbOp('readonly', (s) => s.get(url))
}

function putCached(url, blob) {
  return idbOp('readwrite', (s) => s.put(blob, url))
}

export async function clearCache() {
  await idbOp('readwrite', (s) => s.clear())
}

export async function stats() {
  const db = await openDb()
  if (!db) return { count: 0, bytes: 0 }
  return new Promise((resolve) => {
    try {
      const tx = db.transaction(STORE, 'readonly')
      const cursor = tx.objectStore(STORE).openCursor()
      let count = 0
      let bytes = 0
      cursor.onsuccess = () => {
        const c = cursor.result
        if (c) { count++; bytes += c.value?.size || 0; c.continue() }
        else resolve({ count, bytes })
      }
      cursor.onerror = () => resolve({ count, bytes })
      tx.onabort = () => resolve({ count, bytes })
    } catch {
      resolve({ count: 0, bytes: 0 })
    }
  })
}

function createFetchError({ message, status = 0, code, data = null, url = '', aborted = false, cause } = {}) {
  const resolvedCode = code || (status > 0 ? defaultCodeForStatus(status) : 'network_error')
  const err = new Error(message || localizeApiError(status, data?.error, resolvedCode))
  err.status = status
  err.code = resolvedCode
  err.data = data
  err.url = url
  if (aborted) err.aborted = true
  if (cause !== undefined) err.cause = cause
  return err
}

async function parseErrorResponse(res) {
  const ct = res.headers?.get?.('content-type') || ''
  if (ct.includes('application/json')) {
    try {
      return await res.json()
    } catch {
      return null
    }
  }
  return null
}

// Fetch a URL as a Blob, using IndexedDB as the persistent cache.
// Supports optional `{ signal, onProgress }` without breaking single-arg callers.
export async function cachedFetch(url, options = {}) {
  const signal = options?.signal
  const onProgress = typeof options?.onProgress === 'function' ? options.onProgress : null

  if (signal?.aborted) {
    throw createFetchError({ status: 0, code: 'aborted', message: '下载已取消', url, aborted: true })
  }

  const hit = await getCached(url)
  if (hit) {
    if (onProgress) {
      const size = Number(hit?.size) || 0
      onProgress({ loaded: size, total: size, percent: 100, url, cached: true })
    }
    return hit
  }

  let res
  try {
    res = await fetch(url, { signal, credentials: 'same-origin' })
  } catch (cause) {
    if (signal?.aborted || cause?.name === 'AbortError') {
      throw createFetchError({ status: 0, code: 'aborted', message: '下载已取消', url, aborted: true, cause })
    }
    throw createFetchError({
      status: 0,
      code: 'network_error',
      message: '网络连接失败，请检查网络后重试',
      url,
      cause,
    })
  }

  if (!res.ok) {
    const data = await parseErrorResponse(res)
    const code = data?.code || defaultCodeForStatus(res.status)
    const message = localizeApiError(res.status, data?.error, code)
    throw createFetchError({ status: res.status, code, data, message, url })
  }

  const contentType = res.headers?.get?.('content-type') || 'application/octet-stream'
  let blob
  if (onProgress && res.body && typeof res.body.getReader === 'function') {
    const encoding = (res.headers?.get?.('content-encoding') || '').trim().toLowerCase()
    const rawLen = Number(res.headers?.get?.('content-length') || 0)
    // When Content-Encoding is gzip/br, Content-Length reflects compressed wire
    // bytes while reader.read() yields decompressed bytes.
    const knownTotal = !encoding && Number.isFinite(rawLen) && rawLen > 0 ? rawLen : 0
    onProgress({ loaded: 0, total: knownTotal, percent: knownTotal > 0 ? 0 : null, url, cached: false })
    const reader = res.body.getReader()
    const chunks = []
    let loaded = 0
    try {
      while (true) {
        if (signal?.aborted) {
          try { await reader.cancel() } catch {}
          throw createFetchError({ status: 0, code: 'aborted', message: '下载已取消', url, aborted: true })
        }
        const { done, value } = await reader.read()
        if (done) break
        if (value) {
          chunks.push(value)
          loaded += value.byteLength || value.length || 0
          const validTotal = knownTotal > 0 && loaded <= knownTotal ? knownTotal : 0
          const percent = validTotal > 0 ? Math.min(99, Math.round((loaded / validTotal) * 100)) : null
          onProgress({ loaded, total: validTotal, percent, url, cached: false })
        }
      }
    } catch (cause) {
      if (cause?.aborted) throw cause
      if (signal?.aborted || cause?.name === 'AbortError') {
        throw createFetchError({ status: 0, code: 'aborted', message: '下载已取消', url, aborted: true, cause })
      }
      throw createFetchError({
        status: 0,
        code: 'network_error',
        message: '下载中断，请检查网络后重试',
        url,
        cause,
      })
    }
    blob = new Blob(chunks, { type: contentType })
    onProgress({ loaded, total: loaded, percent: 100, url, cached: false })
  } else {
    try {
      blob = await res.blob()
    } catch (cause) {
      if (signal?.aborted || cause?.name === 'AbortError') {
        throw createFetchError({ status: 0, code: 'aborted', message: '下载已取消', url, aborted: true, cause })
      }
      throw createFetchError({
        status: 0,
        code: 'network_error',
        message: '下载中断，请检查网络后重试',
        url,
        cause,
      })
    }
    if (onProgress) {
      const size = Number(blob?.size) || 0
      onProgress({ loaded: size, total: size, percent: 100, url, cached: false })
    }
  }

  if (signal?.aborted) {
    throw createFetchError({ status: 0, code: 'aborted', message: '下载已取消', url, aborted: true })
  }

  await putCached(url, blob)
  return blob
}
