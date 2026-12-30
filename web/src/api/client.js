/**
 * 统一 API 客户端：
 * - 统一错误对象：{ message, status, code, data }
 * - 支持 AbortSignal 与请求超时
 * - 英文内部错误与网络/超时错误统一转中文
 * - 收到会话失效 401 时通知全局登录态清理（排除登录/房间密码等非会话 401）
 */

const DEFAULT_TIMEOUT_MS = 30_000
const UPLOAD_TIMEOUT_MS = 120_000

const authExpiredListeners = new Set()

/**
 * 监听全局 401 会话失效事件。返回取消订阅函数。
 * @param {(info: { path: string, method: string, isWrite: boolean, error: Error }) => void} listener
 */
export function onAuthExpired(listener) {
  if (typeof listener !== 'function') return () => {}
  authExpiredListeners.add(listener)
  return () => authExpiredListeners.delete(listener)
}

function emitAuthExpired(info) {
  for (const listener of Array.from(authExpiredListeners)) {
    try { listener(info) } catch {}
  }
  if (typeof window !== 'undefined' && typeof window.dispatchEvent === 'function' && typeof CustomEvent === 'function') {
    try {
      window.dispatchEvent(new CustomEvent('pa:auth-expired', { detail: info }))
    } catch {}
  }
}

export function defaultCodeForStatus(status) {
  switch (status) {
    case 400: return 'bad_request'
    case 401: return 'unauthorized'
    case 403: return 'forbidden'
    case 404: return 'not_found'
    case 408: return 'timeout'
    case 409: return 'conflict'
    case 410: return 'gone'
    case 413: return 'payload_too_large'
    case 429: return 'rate_limited'
    case 502:
    case 503:
    case 504:
      return 'unavailable'
    default:
      return status >= 500 ? 'internal' : 'request_failed'
  }
}

const CODE_FALLBACK_MESSAGES = {
  unauthorized: '请先登录',
  forbidden: '无权执行该操作',
  not_found: '未找到请求的资源',
  conflict: '操作冲突，请刷新后重试',
  rate_limited: '请求过于频繁，请稍后再试',
  payload_too_large: '上传内容超过大小限制',
  bad_request: '请求参数有误',
  bad_origin: '请求来源不受信任，请刷新页面后重试',
  internal: '服务器内部错误，请稍后重试',
  unavailable: '服务暂时不可用，请稍后重试',
  timeout: '请求超时，请检查网络后重试',
  network_error: '网络连接失败，请检查网络后重试',
  guest_play_disabled: '请先登录后再操作',
  netplay_disabled: '管理员已关闭联机功能',
  no_vacant_room: '暂无空位公开房间',
  room_not_found: '未找到该房间，请核对房间码',
  room_closed: '这个房间已经结束啦',
  room_password_required: '此房间需要密码',
  bad_room_password: '房间密码不正确，请重试',
  too_many_rooms: '你创建的房间已达上限，请先关闭旧房间',
  too_many_connections: '当前连接数已达上限，请稍后再试',
  room_full: '房间已满（最多 8 人），请稍后再试',
  private_rom_public_room: '私密游戏不能创建公开房间',
  rom_exists: '已存在同名在架游戏',
  removed_by_admin: '该游戏已被管理员下架，无法恢复',
  save_conflict: '存档在云端有更新版本，请先选择保留哪一份',
}

export const API_ERROR_MESSAGES = CODE_FALLBACK_MESSAGES

const EXACT_ENGLISH_MESSAGES = {
  unauthorized: '请先登录',
  forbidden: '无权执行该操作',
  'not found': '未找到请求的资源',
  'bad request': '请求参数有误',
  'internal server error': '服务器内部错误，请稍后重试',
  'bad gateway': '服务暂时不可用，请稍后重试',
  'service unavailable': '服务暂时不可用，请稍后重试',
  'gateway timeout': '请求超时，请稍后重试',
  'too many requests': '请求过于频繁，请稍后再试',
  'payload too large': '上传内容超过大小限制',
  'invalid utf-8': '表单内容编码无效',
}

const CJK_RE = /[\u4e00-\u9fff]/
const INTERNAL_ERROR_RE = /^expected .+ got |^fetch\s+\S+|sqlx|database error|postgres|panicked/i
const GENERIC_MSG_RE = /^(?:操作失败|请求失败(?:\s*\(\d+\))?)$/

export function localizeApiError(status, rawMessage, code) {
  const msg = typeof rawMessage === 'string' ? rawMessage.trim() : ''
  if (msg) {
    const mapped = EXACT_ENGLISH_MESSAGES[msg.toLowerCase()]
    if (mapped) return mapped
    if (INTERNAL_ERROR_RE.test(msg)) {
      return CODE_FALLBACK_MESSAGES[code] || CODE_FALLBACK_MESSAGES[defaultCodeForStatus(status)] || `请求失败 (${status})`
    }
    if (!CJK_RE.test(msg)) {
      return CODE_FALLBACK_MESSAGES[code] || CODE_FALLBACK_MESSAGES[defaultCodeForStatus(status)] || `请求失败 (${status})`
    }
    return msg
  }
  const resolvedCode = code || defaultCodeForStatus(status)
  return CODE_FALLBACK_MESSAGES[resolvedCode] || `请求失败 (${status})`
}

/**
 * 统一的业务错误文案格式化：按 err.code 匹配中文提示，保留后端中文报错，
 * 过滤英文内部错误、fetch URL 与堆栈信息。
 */
export function formatApiError(err, fallback = '操作失败，请稍后重试', overrides = null) {
  if (!err) return fallback
  const code = err.code || err.data?.code || ''
  const msg = typeof err.message === 'string' ? err.message.trim() : ''
  const hasSpecificChinese = CJK_RE.test(msg) && !INTERNAL_ERROR_RE.test(msg) && !GENERIC_MSG_RE.test(msg)
  if (hasSpecificChinese) return msg
  const overrideMsg = code && overrides ? overrides[code] : ''
  if (overrideMsg) return overrideMsg
  if (code && CODE_FALLBACK_MESSAGES[code]) return CODE_FALLBACK_MESSAGES[code]
  if (Number(err.status) > 0) return localizeApiError(Number(err.status), null, code)
  return fallback
}

function createApiError({ message, status = 0, code, data = null, aborted = false, cause } = {}) {
  const resolvedCode = code || (status > 0 ? defaultCodeForStatus(status) : 'request_failed')
  const err = new Error(message || localizeApiError(status, null, resolvedCode))
  err.status = status
  err.code = resolvedCode
  err.data = data
  if (aborted) err.aborted = true
  if (cause !== undefined) err.cause = cause
  return err
}

function shouldSkipAuthExpired(path, data) {
  const pathname = String(path || '').split('?')[0]
  if (
    pathname === '/api/auth/login' ||
    pathname === '/api/auth/register' ||
    pathname === '/api/auth/password' ||
    pathname === '/api/auth/logout' ||
    pathname === '/api/auth/me'
  ) {
    return true
  }
  if (/^\/api\/rooms\/[^/]+\/join$/.test(pathname)) return true
  const code = data?.code
  if (
    code === 'bad_room_password' ||
    code === 'room_password_required' ||
    code === 'guest_play_disabled'
  ) {
    return true
  }
  return false
}

export function buildQuery(params = {}) {
  if (!params || typeof params !== 'object') return ''
  const sp = new URLSearchParams()
  for (const [key, value] of Object.entries(params)) {
    if (value === undefined || value === null || value === '') continue
    if (Array.isArray(value)) {
      if (value.length === 0) continue
      sp.set(key, value.join(','))
    } else if (typeof value === 'boolean') {
      if (value) sp.set(key, '1')
    } else {
      sp.set(key, String(value))
    }
  }
  const qs = sp.toString()
  return qs ? `?${qs}` : ''
}

function combineSignal(callerSignal, timeoutMs) {
  const hasTimeout = typeof timeoutMs === 'number' && timeoutMs > 0
  if (!hasTimeout && !callerSignal) {
    return { signal: undefined, didTimeout: () => false, cleanup: () => {} }
  }
  const controller = new AbortController()
  let timedOut = false
  let timer = null

  const onCallerAbort = () => {
    controller.abort(callerSignal?.reason)
  }

  if (callerSignal) {
    if (callerSignal.aborted) {
      controller.abort(callerSignal.reason)
    } else {
      callerSignal.addEventListener('abort', onCallerAbort, { once: true })
    }
  }

  if (hasTimeout) {
    timer = setTimeout(() => {
      timedOut = true
      controller.abort()
    }, timeoutMs)
  }

  return {
    signal: controller.signal,
    didTimeout: () => timedOut,
    cleanup: () => {
      if (timer !== null) clearTimeout(timer)
      if (callerSignal) callerSignal.removeEventListener('abort', onCallerAbort)
    },
  }
}

async function parseResponseBody(res) {
  const ct = res.headers?.get?.('content-type') || ''
  if (ct.includes('application/json')) {
    return await res.json().catch(() => null)
  }
  return null
}

async function fetchWithHandling(path, {
  method = 'GET',
  body,
  rawBody,
  formData,
  headers = {},
  signal: callerSignal,
  timeout = DEFAULT_TIMEOUT_MS,
  responseType = 'json',
  nullOn404 = false,
  skipAuthExpired = false,
} = {}) {
  const normalizedMethod = String(method || 'GET').toUpperCase()
  const reqHeaders = { ...headers }
  if (responseType === 'json' && !('Accept' in reqHeaders)) {
    reqHeaders.Accept = 'application/json'
  }

  const opts = {
    method: normalizedMethod,
    headers: reqHeaders,
    credentials: 'include',
  }

  if (formData !== undefined) {
    opts.body = formData
  } else if (rawBody !== undefined) {
    opts.body = rawBody
  } else if (body !== undefined) {
    if (!('Content-Type' in opts.headers)) {
      opts.headers['Content-Type'] = 'application/json'
    }
    opts.body = JSON.stringify(body)
  }

  const { signal, didTimeout, cleanup } = combineSignal(callerSignal, timeout)
  if (signal) opts.signal = signal

  let res
  try {
    res = await fetch(path, opts)
  } catch (cause) {
    cleanup()
    if (didTimeout()) {
      throw createApiError({
        status: 0,
        code: 'timeout',
        message: '请求超时，请检查网络后重试',
        cause,
      })
    }
    if (callerSignal?.aborted || cause?.name === 'AbortError') {
      throw createApiError({
        status: 0,
        code: 'aborted',
        message: '请求已取消',
        aborted: true,
        cause,
      })
    }
    throw createApiError({
      status: 0,
      code: 'network_error',
      message: '网络连接失败，请检查网络后重试',
      cause,
    })
  }

  try {
    if (nullOn404 && res.status === 404) {
      return null
    }
    if (!res.ok) {
      const data = await parseResponseBody(res)
      const code = data?.code || defaultCodeForStatus(res.status)
      const err = createApiError({
        status: res.status,
        code,
        data,
        message: localizeApiError(res.status, data?.error, code),
      })
      if (res.status === 401 && !skipAuthExpired && !shouldSkipAuthExpired(path, data)) {
        emitAuthExpired({
          path,
          method: normalizedMethod,
          isWrite: normalizedMethod !== 'GET' && normalizedMethod !== 'HEAD',
          error: err,
        })
      }
      throw err
    }
    if (responseType === 'blob') {
      return await res.blob()
    }
    if (responseType === 'response') {
      return res
    }
    if (res.status === 204) return null
    return await parseResponseBody(res)
  } finally {
    cleanup()
  }
}

async function request(path, options = {}) {
  return fetchWithHandling(path, options)
}

function buildRomUploadFormData(fd, onConflict) {
  if (!onConflict || typeof FormData === 'undefined' || !(fd instanceof FormData)) {
    return fd
  }
  const ordered = new FormData()
  ordered.append('onConflict', onConflict)
  for (const [k, v] of fd.entries()) {
    if (k === 'onConflict') continue
    ordered.append(k, v)
  }
  return ordered
}

export const api = {
  get: (p, opts) => request(p, { ...opts, method: 'GET' }),
  post: (p, body, opts) => request(p, { ...opts, method: 'POST', body }),
  patch: (p, body, opts) => request(p, { ...opts, method: 'PATCH', body }),
  del: (p, opts) => request(p, { ...opts, method: 'DELETE' }),
  upload: (p, formData, opts) => request(p, { timeout: UPLOAD_TIMEOUT_MS, ...opts, method: 'POST', formData }),

  // auth
  me: (opts) => request('/api/auth/me', opts),
  login: (username, password, opts) =>
    request('/api/auth/login', { ...opts, method: 'POST', body: { username, password }, skipAuthExpired: true }),
  register: (username, password, opts) =>
    request('/api/auth/register', { ...opts, method: 'POST', body: { username, password }, skipAuthExpired: true }),
  logout: (opts) =>
    request('/api/auth/logout', { ...opts, method: 'POST', skipAuthExpired: true }),
  changePassword: (currentPassword, newPassword, opts) =>
    request('/api/auth/password', { ...opts, method: 'POST', body: { currentPassword, newPassword }, skipAuthExpired: true }),

  // health
  health: (opts) => request('/api/health', opts),
  ready: (opts) => request('/api/ready', opts),

  // roms (CONTRACT §2 & §3)
  romsMine: (params = {}, opts) =>
    request(`/api/roms/mine${buildQuery(params)}`, opts),
  romsPublic: (params = {}, opts) =>
    request(`/api/roms/public${buildQuery(params)}`, opts),
  romsFavorites: (params = {}, opts) =>
    request(`/api/roms/favorites${buildQuery(params)}`, opts),
  romsTrash: (params = {}, opts) =>
    request(`/api/roms/trash${buildQuery(params)}`, opts),
  romDetail: (id, opts) =>
    request(`/api/roms/${encodeURIComponent(id)}`, opts),
  romUpload: (fd, opts = {}) => {
    const { onConflict, ...rest } = opts || {}
    return request('/api/roms/upload', {
      timeout: UPLOAD_TIMEOUT_MS,
      ...rest,
      method: 'POST',
      formData: buildRomUploadFormData(fd, onConflict),
    })
  },
  romUploadThumbnail: (id, blobOrFile, opts) =>
    fetchWithHandling(`/api/roms/${encodeURIComponent(id)}/thumbnail`, {
      timeout: UPLOAD_TIMEOUT_MS,
      ...opts,
      method: 'POST',
      headers: {
        'Content-Type': blobOrFile?.type || 'image/png',
        ...(opts?.headers || {}),
      },
      rawBody: blobOrFile,
    }),
  romUpdate: (id, patch, opts) =>
    request(`/api/roms/${encodeURIComponent(id)}`, { ...opts, method: 'PATCH', body: patch }),
  romDelete: (id, { permanent = false } = {}, opts) =>
    request(`/api/roms/${encodeURIComponent(id)}${permanent ? '?permanent=1' : ''}`, { ...opts, method: 'DELETE' }),
  romRestore: (id, opts) =>
    request(`/api/roms/${encodeURIComponent(id)}/restore`, { ...opts, method: 'POST' }),
  romFavorite: (id, opts) =>
    request(`/api/roms/${encodeURIComponent(id)}/favorite`, { ...opts, method: 'POST' }),
  romUnfavorite: (id, opts) =>
    request(`/api/roms/${encodeURIComponent(id)}/favorite`, { ...opts, method: 'DELETE' }),
  romVersions: (id, opts) =>
    request(`/api/roms/${encodeURIComponent(id)}/versions`, opts),
  romBuild: (buildId, opts) =>
    request(`/api/rom-builds/${encodeURIComponent(buildId)}`, opts),
  romBuildFileUrl: (buildId, name, rootBuildId = buildId) =>
    `/api/rom-builds/${encodeURIComponent(buildId)}/file/${encodeURIComponent(name)}?forBuild=${encodeURIComponent(rootBuildId)}`,

  // saves (CONTRACT §7)
  savesMine: (params = {}, opts) =>
    request(`/api/saves/mine${buildQuery(params)}`, opts),
  saveSlots: (romId, buildId, opts) =>
    request(`/api/saves/${encodeURIComponent(romId)}/slots${buildQuery({ buildId })}`, opts),
  saveLoad: (romId, buildId, slot = 0, opts) =>
    fetchWithHandling(`/api/saves/${encodeURIComponent(romId)}${buildQuery({ buildId, slot })}`, {
      timeout: UPLOAD_TIMEOUT_MS,
      ...opts,
      method: 'GET',
      responseType: 'blob',
      nullOn404: true,
    }),
  saveUpload: (romId, buildId, blob, slot = 0, options = {}) => {
    const { baseRevision, force, thumbnail, multipart, ...rest } = options || {}
    const qs = buildQuery({
      buildId,
      slot,
      baseRevision: baseRevision !== undefined && baseRevision !== null ? baseRevision : undefined,
      force: force ? '1' : undefined,
    })
    const url = `/api/saves/${encodeURIComponent(romId)}${qs}`

    if (typeof FormData !== 'undefined' && blob instanceof FormData) {
      return fetchWithHandling(url, {
        timeout: UPLOAD_TIMEOUT_MS,
        ...rest,
        method: 'POST',
        formData: blob,
      })
    }

    if (thumbnail || multipart) {
      const fd = new FormData()
      fd.append('state', blob, 'state.bin')
      if (thumbnail) fd.append('thumbnail', thumbnail, 'thumbnail.png')
      return fetchWithHandling(url, {
        timeout: UPLOAD_TIMEOUT_MS,
        ...rest,
        method: 'POST',
        formData: fd,
      })
    }

    return fetchWithHandling(url, {
      timeout: UPLOAD_TIMEOUT_MS,
      ...rest,
      method: 'POST',
      headers: {
        'Content-Type': 'application/octet-stream',
        ...(rest?.headers || {}),
      },
      rawBody: blob,
    })
  },
  saveUploadMultipart: (romId, buildId, { state, thumbnail, slot = 0, baseRevision = 0, force = false, ...rest } = {}) => {
    const fd = new FormData()
    fd.append('state', state, 'state.bin')
    if (thumbnail) fd.append('thumbnail', thumbnail, 'thumbnail.png')
    const qs = buildQuery({
      buildId,
      slot,
      baseRevision,
      force: force ? '1' : undefined,
    })
    return fetchWithHandling(`/api/saves/${encodeURIComponent(romId)}${qs}`, {
      timeout: UPLOAD_TIMEOUT_MS,
      ...rest,
      method: 'POST',
      formData: fd,
    })
  },
  saveThumbnailUpload: (romId, buildId, slot, blob, opts) =>
    fetchWithHandling(`/api/saves/${encodeURIComponent(romId)}/thumbnail${buildQuery({ buildId, slot })}`, {
      timeout: UPLOAD_TIMEOUT_MS,
      ...opts,
      method: 'PUT',
      headers: {
        'Content-Type': blob?.type || 'image/png',
        ...(opts?.headers || {}),
      },
      rawBody: blob,
    }),
  saveThumbnailUrl: (romId, buildId, slot, version = Date.now()) =>
    `/api/saves/${encodeURIComponent(romId)}/thumbnail${buildQuery({ buildId, slot, v: version })}`,
  saveDelete: (romId, buildId, slot = 0, opts = {}) => {
    const { baseRevision, force, ...rest } = opts || {}
    return request(
      `/api/saves/${encodeURIComponent(romId)}${buildQuery({
        buildId,
        slot,
        baseRevision,
        force: force ? '1' : undefined,
      })}`,
      { ...rest, method: 'DELETE' },
    )
  },

  // rooms (CONTRACT §6)
  roomsPublic: (params = {}, opts) =>
    request(`/api/rooms${buildQuery(params)}`, opts),
  roomsMine: (params = {}, opts) =>
    request(`/api/rooms/mine${buildQuery(params)}`, opts),
  roomCreate: (body, opts) =>
    request('/api/rooms', { ...opts, method: 'POST', body }),
  roomJoin: (code, password, opts = {}) => {
    const { reserveToken, ...rest } = opts || {}
    const payload = { password: password || '' }
    if (reserveToken) payload.reserveToken = reserveToken
    return request(`/api/rooms/${encodeURIComponent(code)}/join`, {
      ...rest,
      method: 'POST',
      body: payload,
      skipAuthExpired: true,
    })
  },
  roomQuickMatch: (body = {}, opts) =>
    request('/api/rooms/quick-match', { ...opts, method: 'POST', body }),
  roomUpdate: (code, patch, opts) =>
    request(`/api/rooms/${encodeURIComponent(code)}`, { ...opts, method: 'PATCH', body: patch }),
  roomClose: (code, opts) =>
    request(`/api/rooms/${encodeURIComponent(code)}`, { ...opts, method: 'DELETE' }),

  // settings
  settings: (opts) => request('/api/settings', opts),
  adminSettings: (opts) => request('/api/admin/settings', opts),
  adminUpdateSettings: (patch, opts) =>
    request('/api/admin/settings', { ...opts, method: 'PATCH', body: patch }),

  // admin (CONTRACT §2 & §5)
  adminStats: (opts) => request('/api/admin/stats', opts),
  adminUsers: (params = {}, opts) =>
    request(`/api/admin/users${buildQuery(params)}`, opts),
  adminRoms: (params = {}, opts) =>
    request(`/api/admin/roms${buildQuery(params)}`, opts),
  adminUpdateUser: (id, patch, opts) =>
    request(`/api/admin/users/${encodeURIComponent(id)}`, { ...opts, method: 'PATCH', body: patch }),
  adminResetUserPassword: (id, opts) =>
    request(`/api/admin/users/${encodeURIComponent(id)}/reset-password`, { ...opts, method: 'POST' }),
  adminDeleteUser: (id, opts) =>
    request(`/api/admin/users/${encodeURIComponent(id)}`, { ...opts, method: 'DELETE' }),
  adminRooms: (params = {}, opts) =>
    request(`/api/admin/rooms${buildQuery(params)}`, opts),
  adminCloseRoom: (code, opts) =>
    request(`/api/admin/rooms/${encodeURIComponent(code)}`, { ...opts, method: 'DELETE' }),
}
