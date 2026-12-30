import assert from 'node:assert/strict'
import test from 'node:test'

import {
  api,
  buildQuery,
  defaultCodeForStatus,
  localizeApiError,
  onAuthExpired,
} from '../../src/api/client.js'
import { fmtSize, fmtTime } from '../../src/utils/format.js'
import {
  getIndexedDB,
  getLocalStorage,
  getSessionStorage,
  safeGetItem,
  safeGetJson,
  safeRemoveItem,
  safeSetItem,
  safeSetJson,
  safeStorageAvailable,
} from '../../src/utils/safeStorage.js'

function mockJsonResponse(status, body, contentType = 'application/json') {
  return new Response(body === null ? null : JSON.stringify(body), {
    status,
    headers: { 'content-type': contentType },
  })
}

async function withMockFetch(fn, impl) {
  const prev = globalThis.fetch
  globalThis.fetch = impl
  try {
    return await fn()
  } finally {
    globalThis.fetch = prev
  }
}

test('buildQuery skips empty values, joins arrays, and maps booleans', () => {
  assert.equal(buildQuery({}), '')
  assert.equal(
    buildQuery({
      q: '拳皇',
      platform: '',
      core: null,
      sort: 'name',
      ids: [3, 1, 2],
      facets: true,
      skip: false,
      page: 2,
      limit: 60,
    }),
    '?q=%E6%8B%B3%E7%9A%87&sort=name&ids=3%2C1%2C2&facets=1&page=2&limit=60',
  )
})

test('localizeApiError and defaultCodeForStatus return friendly Chinese messages', () => {
  assert.equal(defaultCodeForStatus(401), 'unauthorized')
  assert.equal(defaultCodeForStatus(403), 'forbidden')
  assert.equal(defaultCodeForStatus(404), 'not_found')
  assert.equal(defaultCodeForStatus(409), 'conflict')
  assert.equal(defaultCodeForStatus(429), 'rate_limited')
  assert.equal(defaultCodeForStatus(413), 'payload_too_large')
  assert.equal(defaultCodeForStatus(503), 'unavailable')
  assert.equal(defaultCodeForStatus(500), 'internal')

  assert.equal(localizeApiError(401, 'unauthorized'), '请先登录')
  assert.equal(localizeApiError(403, 'forbidden'), '无权执行该操作')
  assert.equal(localizeApiError(404, 'not found'), '未找到请求的资源')
  assert.equal(localizeApiError(500, 'sqlx database error: boom'), '服务器内部错误，请稍后重试')
  assert.equal(localizeApiError(409, 'expected abc got def'), '操作冲突，请刷新后重试')
  assert.equal(localizeApiError(400, '自定义中文报错'), '自定义中文报错')
})

test('api client supports new CONTRACT endpoints and query parameters', async () => {
  const calls = []
  await withMockFetch(
    async () => {
      await api.romsPublic({
        q: 'sf2',
        platform: 'arcade',
        core: 'fbneo',
        sort: 'new',
        ids: [9, 5],
        facets: true,
        page: 2,
        limit: 40,
      })
      await api.romDetail(42)
      await api.adminUsers({ q: 'ali', status: 'disabled', page: 1, limit: 20 })
      await api.adminResetUserPassword(7)
      await api.adminRooms({ status: 'open', page: 1, limit: 30 })
      await api.adminCloseRoom('ABC123')
      await api.roomJoin('ABC123', 'pw', { reserveToken: 'tok-1' })
      await api.savesMine({ q: 'contra', platform: 'nes', page: 1, limit: 50 })
      await api.saveDelete(4, 9, 2, { baseRevision: 5 })

      const fd = new FormData()
      fd.append('file', new Blob(['romdata']), 'test.nes')
      fd.append('platform', 'nes')
      await api.romUpload(fd, { onConflict: 'overwrite' })

      const stateBlob = new Blob(['state'])
      const thumbBlob = new Blob(['thumb'], { type: 'image/png' })
      await api.saveUpload(4, 9, stateBlob, 1, { baseRevision: 3, force: true, thumbnail: thumbBlob })
    },
    async (url, opts = {}) => {
      calls.push({ url: String(url), method: opts.method || 'GET', body: opts.body, headers: opts.headers })
      return mockJsonResponse(200, { ok: true })
    },
  )

  assert.equal(
    calls[0].url,
    '/api/roms/public?q=sf2&platform=arcade&core=fbneo&sort=new&ids=9%2C5&facets=1&page=2&limit=40',
  )
  assert.equal(calls[1].url, '/api/roms/42')
  assert.equal(calls[2].url, '/api/admin/users?q=ali&status=disabled&page=1&limit=20')
  assert.equal(calls[3].url, '/api/admin/users/7/reset-password')
  assert.equal(calls[3].method, 'POST')
  assert.equal(calls[4].url, '/api/admin/rooms?status=open&page=1&limit=30')
  assert.equal(calls[5].url, '/api/admin/rooms/ABC123')
  assert.equal(calls[5].method, 'DELETE')
  assert.equal(calls[6].url, '/api/rooms/ABC123/join')
  assert.deepEqual(JSON.parse(calls[6].body), { password: 'pw', reserveToken: 'tok-1' })
  assert.equal(calls[7].url, '/api/saves/mine?q=contra&platform=nes&page=1&limit=50')
  assert.equal(calls[8].url, '/api/saves/4?buildId=9&slot=2&baseRevision=5')

  // Verify onConflict was placed BEFORE file field
  const uploadKeys = Array.from(calls[9].body.keys())
  assert.equal(uploadKeys[0], 'onConflict')
  assert.equal(calls[9].body.get('onConflict'), 'overwrite')
  assert.equal(uploadKeys.indexOf('onConflict') < uploadKeys.indexOf('file'), true)

  // Verify atomic multipart saveUpload with baseRevision & force
  assert.equal(calls[10].url, '/api/saves/4?buildId=9&slot=1&baseRevision=3&force=1')
  assert.equal(calls[10].body instanceof FormData, true)
  assert.equal(calls[10].body.has('state'), true)
  assert.equal(calls[10].body.has('thumbnail'), true)
})

test('binary upload/download helpers return unified error objects with status/code/data', async () => {
  await withMockFetch(
    async () => {
      await assert.rejects(
        () => api.romUploadThumbnail(1, new Blob(['x'], { type: 'image/png' })),
        (err) => err.status === 413 && err.code === 'payload_too_large' && err.data?.code === 'payload_too_large',
      )
      await assert.rejects(
        () => api.saveUpload(1, 2, new Blob(['s']), 1, { baseRevision: 0 }),
        (err) => err.status === 409 && err.code === 'save_conflict' && err.data?.current?.revision === 4,
      )
      await assert.rejects(
        () => api.saveLoad(1, 2, 3),
        (err) => err.status === 403 && err.code === 'forbidden' && err.message === '无权执行该操作',
      )
      await assert.rejects(
        () => api.saveThumbnailUpload(1, 2, 1, new Blob(['t'], { type: 'image/png' })),
        (err) => err.status === 400 && err.code === 'bad_request',
      )
    },
    async (url) => {
      if (String(url).includes('/roms/1/thumbnail')) {
        return mockJsonResponse(413, { error: '封面超过限制', code: 'payload_too_large' })
      }
      if (String(url).includes('/saves/1/thumbnail')) {
        return mockJsonResponse(400, { error: '图片无效', code: 'bad_request' })
      }
      if (String(url).includes('/saves/1?buildId=2&slot=1')) {
        return mockJsonResponse(409, {
          error: '存档已被其他设备更新',
          code: 'save_conflict',
          current: { revision: 4 },
        })
      }
      return mockJsonResponse(403, { error: 'forbidden' })
    },
  )

  // Wait: ensure saveLoad got 403 (test individually)
  await withMockFetch(
    async () => {
      const missing = await api.saveLoad(1, 2, 9)
      assert.equal(missing, null)
    },
    async () => mockJsonResponse(404, { error: 'not found' }),
  )
})

test('onAuthExpired fires for session 401 and skips login/room-join/guest_play_disabled', async () => {
  const events = []
  const unsub = onAuthExpired((ev) => events.push(ev))
  try {
    await withMockFetch(
      async () => {
        await api.login('u', 'p').catch(() => {})
        await api.roomJoin('ABC123', 'wrong').catch(() => {})
        await api.roomsPublic().catch(() => {})
        await api.romsMine().catch(() => {})
        await api.romDelete(5).catch(() => {})
      },
      async (url) => {
        if (String(url) === '/api/rooms') {
          return mockJsonResponse(401, { error: '请先登录', code: 'guest_play_disabled' })
        }
        return mockJsonResponse(401, { error: 'unauthorized' })
      },
    )
    assert.equal(events.length, 2)
    assert.equal(events[0].path, '/api/roms/mine')
    assert.equal(events[0].isWrite, false)
    assert.equal(events[1].path, '/api/roms/5')
    assert.equal(events[1].isWrite, true)
  } finally {
    unsub()
  }
})

test('api client converts timeout, abort, and network errors into localized errors', async () => {
  await withMockFetch(
    async () => {
      await assert.rejects(
        () => api.romsPublic({}, { timeout: 25 }),
        (err) => err.code === 'timeout' && err.message.includes('超时'),
      )
    },
    async (_url, opts) =>
      new Promise((resolve, reject) => {
        opts.signal.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')))
      }),
  )

  const controller = new AbortController()
  controller.abort()
  await withMockFetch(
    async () => {
      await assert.rejects(
        () => api.romsPublic({}, { signal: controller.signal }),
        (err) => err.aborted === true && err.code === 'aborted',
      )
    },
    async () => {
      throw new DOMException('aborted', 'AbortError')
    },
  )

  await withMockFetch(
    async () => {
      await assert.rejects(
        () => api.romsPublic(),
        (err) => err.code === 'network_error' && err.message.includes('网络连接失败'),
      )
    },
    async () => {
      throw new TypeError('Failed to fetch')
    },
  )
})

test('safeStorage never throws when storage getters or methods throw SecurityError', () => {
  const prevLocal = Object.getOwnPropertyDescriptor(globalThis, 'localStorage')
  const prevSession = Object.getOwnPropertyDescriptor(globalThis, 'sessionStorage')
  const prevIdb = Object.getOwnPropertyDescriptor(globalThis, 'indexedDB')

  Object.defineProperty(globalThis, 'localStorage', {
    configurable: true,
    get() { throw new Error('SecurityError') },
  })
  Object.defineProperty(globalThis, 'sessionStorage', {
    configurable: true,
    get() { throw new Error('SecurityError') },
  })
  Object.defineProperty(globalThis, 'indexedDB', {
    configurable: true,
    get() { throw new Error('SecurityError') },
  })

  try {
    assert.equal(getLocalStorage(), null)
    assert.equal(getSessionStorage(), null)
    assert.equal(getIndexedDB(), null)
    assert.equal(safeGetItem('local', 'k', 'fb'), 'fb')
    assert.equal(safeSetItem('local', 'k', 'v'), false)
    assert.equal(safeRemoveItem('local', 'k'), false)
    assert.deepEqual(safeGetJson('local', 'k', { a: 1 }), { a: 1 })
    assert.equal(safeSetJson('local', 'k', { a: 1 }), false)
    assert.equal(safeStorageAvailable('local'), false)
  } finally {
    if (prevLocal) Object.defineProperty(globalThis, 'localStorage', prevLocal)
    if (prevSession) Object.defineProperty(globalThis, 'sessionStorage', prevSession)
    if (prevIdb) Object.defineProperty(globalThis, 'indexedDB', prevIdb)
  }
})

test('fmtSize avoids "0 MB" for small caches and fmtTime handles seconds/ms/ISO', () => {
  assert.equal(fmtSize(0), '0 B')
  assert.equal(fmtSize(512), '512 B')
  assert.equal(fmtSize(24 * 1024), '24 KB')
  assert.equal(fmtSize(2.5 * 1024), '2.5 KB')
  assert.equal(fmtSize(1.5 * 1024 * 1024), '1.5 MB')
  assert.equal(fmtSize(2 * 1024 * 1024 * 1024), '2.00 GB')

  assert.equal(fmtTime(null), '—')
  assert.match(fmtTime(1710000000), /^\d{4}-\d{2}-\d{2} \d{2}:\d{2}$|^\d{2}-\d{2} \d{2}:\d{2}$/)
  assert.match(fmtTime(1710000000000, { withSeconds: true, showYear: true }), /^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$/)
  assert.match(fmtTime('2025-05-01T12:30:45Z', { withSeconds: true, showYear: true }), /^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$/)
})
