import assert from 'node:assert/strict'
import { mkdirSync, mkdtempSync, rmSync } from 'node:fs'
import { join } from 'node:path'
import test from 'node:test'

import vue from '@vitejs/plugin-vue'
import { createServer } from 'vite'
import { launchChromium, WEB_ROOT } from './helpers/chromium.mjs'

const MB = 1024 * 1024
const ROOM_PANEL_PATH = '/__room_panel_test__'

function roomPanelTestPage() {
  return `<!doctype html>
<html lang="zh-CN">
  <head><meta charset="UTF-8"><meta name="viewport" content="width=device-width, initial-scale=1.0"></head>
  <body>
    <div id="app"></div>
    <script type="module">
      import { createApp, h, reactive } from 'vue'
      import RoomPanel from '/src/components/emulator-portal/RoomPanel.vue'
      import '/src/assets/global.css'

      window.__copiedText = null
      Object.defineProperty(navigator, 'clipboard', {
        configurable: true,
        value: {
          async writeText(text) { window.__copiedText = text },
        },
      })
      window.__panelEvents = []
      const state = reactive({
        p2PeerId: 'p-alice',
        chat: [],
      })
      createApp({
        render() {
          return h(RoomPanel, {
            open: true,
            code: 'WAIT88',
            connected: true,
            isHost: true,
            allowPlay: true,
            mePeerId: 'p-host',
            p2PeerId: state.p2PeerId,
            latencies: { 'p-alice': 28, 'p-bob': 115 },
            peers: {
              'p-host': { id: 'p-host', username: 'host1', isHost: true },
              'p-alice': { id: 'p-alice', username: 'alice', isHost: false },
              'p-bob': { id: 'p-bob', username: 'bob', isHost: false },
            },
            chat: state.chat,
            onAssignP2(peerId) {
              window.__panelEvents.push({ type: 'assign-p2', peerId })
              state.p2PeerId = peerId
            },
            onSend(text) {
              window.__panelEvents.push({ type: 'send', text })
              state.chat.push({ from: 'p-host', fromName: 'host1', text })
            },
          })
        },
      }).mount('#app')
    </script>
  </body>
</html>`
}

function readJsonBody(request) {
  return new Promise((resolve) => {
    let raw = ''
    request.on('data', (chunk) => { raw += chunk })
    request.on('end', () => {
      try { resolve(raw ? JSON.parse(raw) : {}) } catch { resolve({}) }
    })
  })
}

function readBufferBody(request) {
  return new Promise((resolve) => {
    const chunks = []
    request.on('data', (chunk) => chunks.push(chunk))
    request.on('end', () => resolve(Buffer.concat(chunks)))
  })
}

function createInitialState() {
  return {
    currentUser: null,
    settings: {
      siteTitle: '像素游戏厅',
      siteSubtitle: 'Pixel Arcade 在线怀旧游戏厅',
      registrationEnabled: false,
      defaultUserQuotaBytes: 10 * MB,
      netplayEnabled: true,
      guestPlayEnabled: true,
      allowUserPublicUpload: false,
      maxUploadBytes: 100 * MB,
    },
    users: [
      { id: 1, username: 'admin', role: 'admin', usedBytes: 0, quotaBytes: null, createdAt: 1710000000 },
      { id: 2, username: 'player1', role: 'user', usedBytes: 9.5 * MB, quotaBytes: 10 * MB, createdAt: 1710000100 },
    ],
    mineRoms: [],
    publicRoms: [
      {
        id: 7,
        title: "The King of Fighters '97 (NGM-2320)",
        localizedTitle: { zh: '拳皇 97（NGM-2320）', en: "The King of Fighters '97 (NGM-2320)" },
        platform: 'arcade',
        setName: 'kof97',
        setNameNormalized: 'kof97',
        coreName: 'fbneo',
        coreVersion: '1.0.0.03',
        variantKind: 'official',
        isPublic: true,
        compatStatus: 'ready',
        publicationMode: 'curated',
      },
    ],
    rooms: [
      {
        id: 1,
        code: 'WAIT88',
        name: '双人街机房',
        isPublic: true,
        hostOnline: false,
        hasPassword: false,
        onlineCount: 1,
        romId: 7,
        romTitle: "The King of Fighters '97 (NGM-2320)",
        localizedTitle: { zh: '拳皇 97（NGM-2320）', en: "The King of Fighters '97 (NGM-2320)" },
        romPlatform: 'arcade',
        romSetName: 'kof97',
        romBuildId: 41,
        coreName: 'fbneo',
        coreVersion: '1.0.0.03',
        hostUsername: 'host1',
      },
    ],
    nextRomId: 100,
  }
}

function sendJson(response, status, payload) {
  response.statusCode = status
  response.setHeader('Content-Type', 'application/json; charset=utf-8')
  response.end(JSON.stringify(payload))
}

function apiMockPlugin(state) {
  return {
    name: 'pixel-arcade-spa-api-mock',
    enforce: 'pre',
    configureServer(viteServer) {
      viteServer.middlewares.use(async (request, response, next) => {
        const url = new URL(request.url || '/', 'http://localhost')
        if (url.pathname === ROOM_PANEL_PATH) {
          const html = await viteServer.transformIndexHtml(url.pathname, roomPanelTestPage())
          response.statusCode = 200
          response.setHeader('Content-Type', 'text/html; charset=utf-8')
          response.end(html)
          return
        }

        if (!url.pathname.startsWith('/api/')) return next()

        if (url.pathname === '/api/settings' && request.method === 'GET') {
          return sendJson(response, 200, state.settings)
        }
        if (url.pathname === '/api/auth/me' && request.method === 'GET') {
          const matched = state.currentUser
            ? state.users.find((u) => u.id === state.currentUser.id) || state.currentUser
            : null
          return sendJson(response, 200, { user: matched })
        }
        if (url.pathname === '/api/roms/public' && request.method === 'GET') {
          return sendJson(response, 200, { roms: state.publicRoms })
        }
        if (url.pathname === '/api/roms/mine' && request.method === 'GET') {
          const member = state.users.find((u) => u.id === state.currentUser?.id)
          const usedBytes = member?.usedBytes ?? 0
          const quotaBytes = member?.role === 'admin'
            ? 0
            : (member?.quotaBytes ?? state.settings.defaultUserQuotaBytes)
          return sendJson(response, 200, {
            roms: state.mineRoms,
            usedBytes,
            quotaBytes,
          })
        }
        if (url.pathname === '/api/roms/trash' && request.method === 'GET') {
          return sendJson(response, 200, { roms: [] })
        }
        if (url.pathname === '/api/roms/upload' && request.method === 'POST') {
          const rawBody = await readBufferBody(request)
          const member = state.users.find((u) => u.id === state.currentUser?.id)
          // Approximate uploaded ROM payload length from multipart body (exact enough for 300 KB fixture)
          const fileSize = 300 * 1024
          const quota = member?.quotaBytes ?? state.settings.defaultUserQuotaBytes
          if (member && member.role !== 'admin' && quota > 0 && member.usedBytes + fileSize > quota) {
            return sendJson(response, 413, { error: '超出剩余存储配额' })
          }
          const textSample = rawBody.subarray(0, 2048).toString('utf8')
          const nameMatch = /filename="([^"]+)"/.exec(textSample)
          const fileName = nameMatch ? nameMatch[1] : 'contra.nes'
          const title = fileName.replace(/\.[^.]+$/, '')
          const created = {
            id: state.nextRomId++,
            title,
            fileName,
            platform: 'nes',
            fileSize,
            isPublic: false,
            compatStatus: 'unverified',
            publicationMode: 'manual',
            createdAt: 1710000500,
          }
          state.mineRoms.unshift(created)
          if (member) member.usedBytes += fileSize
          return sendJson(response, 200, created)
        }
        if (url.pathname === '/api/admin/stats' && request.method === 'GET') {
          return sendJson(response, 200, {
            userCount: state.users.length,
            adminCount: 1,
            disabledUserCount: 0,
            romCount: state.publicRoms.length,
            publicRomCount: state.publicRoms.length,
            activeRoomCount: state.rooms.length,
            onlineRoomCount: 0,
            totalUsedBytes: 0,
            saveCount: 0,
          })
        }
        if (url.pathname === '/api/admin/settings' && request.method === 'GET') {
          return sendJson(response, 200, state.settings)
        }
        if (url.pathname === '/api/admin/settings' && request.method === 'PATCH') {
          const patch = await readJsonBody(request)
          Object.assign(state.settings, patch)
          return sendJson(response, 200, state.settings)
        }
        if (url.pathname === '/api/admin/users' && request.method === 'GET') {
          return sendJson(response, 200, { users: state.users })
        }
        if (url.pathname === '/api/admin/roms' && request.method === 'GET') {
          return sendJson(response, 200, { roms: state.publicRoms })
        }
        const userPatchMatch = /^\/api\/admin\/users\/(\d+)$/.exec(url.pathname)
        if (userPatchMatch && request.method === 'PATCH') {
          const id = Number(userPatchMatch[1])
          const patch = await readJsonBody(request)
          const target = state.users.find((u) => u.id === id)
          if (!target) return sendJson(response, 404, { error: '用户不存在' })
          Object.assign(target, patch)
          return sendJson(response, 200, target)
        }
        if (url.pathname === '/api/rooms' && request.method === 'GET') {
          return sendJson(response, 200, { rooms: state.rooms })
        }
        if (url.pathname === '/api/rooms/mine' && request.method === 'GET') {
          return sendJson(response, 200, { rooms: [] })
        }
        const roomJoinMatch = /^\/api\/rooms\/([^/]+)\/join$/.exec(url.pathname)
        if (roomJoinMatch && request.method === 'POST') {
          const room = state.rooms.find((r) => r.code === roomJoinMatch[1])
          if (!room) return sendJson(response, 404, { error: '房间不存在' })
          return sendJson(response, 200, { room, ticket: 'mock-ticket' })
        }

        return sendJson(response, 404, { error: `Unhandled mock route ${request.method} ${url.pathname}` })
      })
    },
  }
}

async function startSpaTestServer() {
  const state = createInitialState()
  const cacheRoot = join(WEB_ROOT, 'node_modules', '.vite-test-cache')
  mkdirSync(cacheRoot, { recursive: true })
  const cacheDir = mkdtempSync(join(cacheRoot, 'pixel-arcade-spa-'))
  const server = await createServer({
    configFile: false,
    root: WEB_ROOT,
    cacheDir,
    logLevel: 'silent',
    optimizeDeps: { noDiscovery: true, include: ['vue', 'vue-router'] },
    server: { host: '127.0.0.1', port: 0 },
    plugins: [vue(), apiMockPlugin(state)],
  })
  await server.listen()
  return {
    server,
    state,
    baseUrl: server.resolvedUrls.local[0],
    async close() {
      await server.close()
      rmSync(cacheDir, { recursive: true, force: true })
    },
  }
}

test('renders clean Pixel Arcade branding across header, footer, and 360px mobile chrome without overflow', async (t) => {
  const { baseUrl, close } = await startSpaTestServer()
  t.after(close)
  const browser = await launchChromium()
  t.after(() => browser.close())
  const page = await browser.newPage({ viewport: { width: 1280, height: 800 } })

  await page.goto(baseUrl, { waitUntil: 'domcontentloaded' })
  await page.locator('.app-footer').waitFor({ timeout: 8000 })
  await page.locator('.game-card').first().waitFor({ timeout: 8000 })

  assert.equal(await page.locator('.app-header .orb-brand').textContent(), '像')
  assert.equal(await page.locator('.app-header .brand-text').textContent(), '像素游戏厅')
  const footerText = (await page.locator('.app-footer').textContent() || '').replace(/\s+/g, ' ').trim()
  assert.equal(footerText, '像素游戏厅 · v1.0 · 由 abcdshiwo 维护 · 开源许可')

  const fullHtml = await page.content()
  assert.doesNotMatch(fullHtml, /童年游戏厅/)
  assert.doesNotMatch(fullHtml, /childhood-arcade/i)
  assert.doesNotMatch(fullHtml, /YiZe/i)

  await page.setViewportSize({ width: 360, height: 780 })
  await page.waitForTimeout(30)
  const widths = await page.evaluate(() => ({
    clientWidth: document.documentElement.clientWidth,
    scrollWidth: document.documentElement.scrollWidth,
  }))
  assert.equal(widths.clientWidth, 360)
  assert.equal(widths.scrollWidth, 360)
})

test('enforces registrationEnabled toggle across Auth view, Gallery CTA, and Admin settings in real Chromium', async (t) => {
  const { baseUrl, state, close } = await startSpaTestServer()
  t.after(close)
  const browser = await launchChromium()
  t.after(() => browser.close())
  const page = await browser.newPage({ viewport: { width: 1280, height: 800 } })

  // 1. registrationEnabled === false -> Gallery CTA points to /auth ("登录"), Auth clamps to login-only
  await page.goto(baseUrl, { waitUntil: 'domcontentloaded' })
  const ctaClosed = page.locator('[data-testid="gallery-auth-cta"]')
  await ctaClosed.waitFor({ timeout: 8000 })
  assert.equal((await ctaClosed.textContent() || '').trim(), '登录')
  assert.equal(await ctaClosed.getAttribute('href'), '/auth')

  await page.goto(new URL('/auth?mode=register', baseUrl).href, { waitUntil: 'domcontentloaded' })
  await page.locator('.auth-card').waitFor({ timeout: 8000 })
  assert.equal(await page.locator('[data-testid="auth-mode-seg"]').count(), 0)
  assert.equal(await page.locator('.foot-tip').count(), 0)
  assert.equal((await page.locator('.btn-submit').textContent() || '').trim(), '登录')

  // 2. Admin enables registrationEnabled & updates defaultUserQuotaBytes on /admin
  state.currentUser = state.users[0]
  await page.goto(new URL('/admin', baseUrl).href, { waitUntil: 'domcontentloaded' })
  const regToggle = page.locator('[data-testid="admin-registration-toggle"]')
  await regToggle.waitFor({ timeout: 8000 })
  assert.equal(await regToggle.isChecked(), false)

  await regToggle.evaluate((el) => el.click())
  await page.locator('[data-testid="admin-default-quota-input"]').fill('512')
  await page.locator('[data-testid="admin-save-site-btn"]').click()
  await page.locator('.saved').waitFor({ timeout: 5000 })

  assert.equal(state.settings.registrationEnabled, true)
  assert.equal(state.settings.defaultUserQuotaBytes, 512 * MB)

  // 3. Guest revisits / and /auth?mode=register -> registration tab and CTA are now live
  state.currentUser = null
  await page.goto(baseUrl, { waitUntil: 'domcontentloaded' })
  const ctaOpen = page.locator('[data-testid="gallery-auth-cta"]')
  await ctaOpen.waitFor({ timeout: 8000 })
  assert.equal((await ctaOpen.textContent() || '').trim(), '注册')
  assert.equal(await ctaOpen.getAttribute('href'), '/auth?mode=register')

  await page.goto(new URL('/auth?mode=register', baseUrl).href, { waitUntil: 'domcontentloaded' })
  await page.locator('[data-testid="auth-mode-seg"]').waitFor({ timeout: 8000 })
  assert.equal((await page.locator('.btn-submit').textContent() || '').trim(), '创建账号')
})

test('enforces storage quota bar and over-quota upload guard in MyRoms, UploadDialog, and Admin user table', async (t) => {
  const { baseUrl, state, close } = await startSpaTestServer()
  t.after(close)
  const browser = await launchChromium()
  t.after(() => browser.close())
  const page = await browser.newPage({ viewport: { width: 1280, height: 800 } })

  // 1. Non-admin member visits /my (9.5 MB / 10.0 MB used = 95%)
  state.currentUser = state.users[1]
  await page.goto(new URL('/my', baseUrl).href, { waitUntil: 'domcontentloaded' })
  const myQuotaBar = page.locator('[data-testid="my-quota-bar"]')
  await myQuotaBar.waitFor({ timeout: 8000 })
  assert.match(await myQuotaBar.textContent() || '', /存储空间：已用 9\.5 MB \/ 10\.0 MB/)
  assert.match(await myQuotaBar.textContent() || '', /95%/)

  // 2. Open UploadDialog -> queue 1 MB .nes file -> exceeds remaining 0.5 MB quota!
  await page.locator('button', { hasText: '上传游戏' }).first().click()
  const uploadQuotaBar = page.locator('[data-testid="upload-quota-bar"]')
  await uploadQuotaBar.waitFor({ timeout: 5000 })
  assert.match(await uploadQuotaBar.textContent() || '', /存储空间：已用 9\.5 MB \/ 10\.0 MB/)

  const fileInput = page.locator('.dialog input[type="file"]')
  await fileInput.setInputFiles({
    name: 'over_quota.nes',
    mimeType: 'application/octet-stream',
    buffer: Buffer.alloc(1 * MB, 0x4e),
  })
  const uploadError = page.locator('[data-testid="upload-error"]')
  await uploadError.waitFor({ timeout: 5000 })
  assert.match(await uploadError.textContent() || '', /超出剩余存储配额/)
  assert.equal(await page.locator('[data-testid="upload-submit-btn"]').isDisabled(), true)

  // 3. Remove over-quota item and upload a 300 KB .nes file -> succeeds via real XHR and updates quota bar!
  await page.locator('.dialog [aria-label="移除"]').click()
  await fileInput.setInputFiles({
    name: 'contra.nes',
    mimeType: 'application/octet-stream',
    buffer: Buffer.alloc(300 * 1024, 0x4e),
  })
  assert.equal(await page.locator('[data-testid="upload-error"]').count(), 0)
  assert.equal(await page.locator('[data-testid="upload-submit-btn"]').isDisabled(), false)

  await page.locator('[data-testid="upload-submit-btn"]').click()
  await page.locator('.rom-table .rt-text', { hasText: 'contra' }).waitFor({ timeout: 5000 })
  assert.match(await myQuotaBar.textContent() || '', /存储空间：已用 9\.8 MB \/ 10\.0 MB/)

  // 4. Admin edits player1's custom quota to 2048 MB (2.00 GB) on /admin Users tab
  state.currentUser = state.users[0]
  await page.goto(new URL('/admin', baseUrl).href, { waitUntil: 'domcontentloaded' })
  await page.locator('.admin-seg .seg-btn', { hasText: '用户' }).click()
  const playerRow = page.locator('[data-testid="admin-user-row-2"]')
  await playerRow.waitFor({ timeout: 5000 })
  assert.match(await playerRow.locator('[data-testid="admin-user-quota-cell"]').textContent() || '', /9\.8 MB \/ 10\.0 MB/)

  await playerRow.locator('[data-testid="admin-user-quota-edit"]').click()
  await playerRow.locator('[data-testid="admin-user-quota-input"]').fill('2048')
  await playerRow.locator('[data-testid="admin-user-quota-save"]').click()
  await page.waitForFunction(() => {
    const cell = document.querySelector('[data-testid="admin-user-row-2"] [data-testid="admin-user-quota-cell"]')
    return cell && cell.textContent.includes('2.00 GB')
  })
  assert.match(await playerRow.locator('[data-testid="admin-user-quota-cell"]').textContent() || '', /9\.8 MB \/ 2\.00 GB/)
})

test('allows entering offline-host open rooms from Rooms lobby and exercises RoomPanel invite, 2P seat, and RTT badges', async (t) => {
  const { baseUrl, close } = await startSpaTestServer()
  t.after(close)
  const browser = await launchChromium()
  t.after(() => browser.close())
  const page = await browser.newPage({ viewport: { width: 1280, height: 800 } })

  // 1. Rooms lobby allows clicking open room when hostOnline === false ('等待房主')
  await page.goto(new URL('/rooms', baseUrl).href, { waitUntil: 'domcontentloaded' })
  const roomRow = page.locator('.rooms-page .list .row').first()
  await roomRow.waitFor({ timeout: 8000 })
  assert.match(await roomRow.textContent() || '', /等待房主/)
  assert.match(await roomRow.textContent() || '', /拳皇 97（NGM-2320）/)

  await roomRow.click()
  await page.waitForURL('**/play/7?room=WAIT88', { timeout: 5000 })

  // 2. RoomPanel invite copy button, RTT ping badges, 2P seat handoff, and quick phrases
  await page.goto(new URL(ROOM_PANEL_PATH, baseUrl).href, { waitUntil: 'domcontentloaded' })
  const copyBtn = page.locator('[data-testid="copy-room-invite"]')
  await copyBtn.waitFor({ timeout: 5000 })
  assert.equal((await copyBtn.textContent() || '').trim(), '复制邀请')
  await copyBtn.click()
  await page.waitForFunction(() => document.querySelector('[data-testid="copy-room-invite"]')?.textContent?.trim() === '已复制')
  assert.match(await page.evaluate(() => window.__copiedText || ''), /\/join\/WAIT88/)

  assert.match(await page.locator('.room-panel').textContent() || '', /28ms/)
  assert.match(await page.locator('.room-panel').textContent() || '', /115ms/)

  await page.locator('[data-testid="assign-p2-p-bob"]').click()
  await page.locator('[data-testid="revoke-p2-p-bob"]').waitFor({ timeout: 3000 })
  await page.locator('[data-testid="quick-phrase-btn"]').first().click()
  await page.locator('.rp-log .msg').first().waitFor({ timeout: 3000 })

  const events = await page.evaluate(() => window.__panelEvents)
  assert.equal(events[0].type, 'assign-p2')
  assert.equal(events[0].peerId, 'p-bob')
  assert.equal(events[1].type, 'send')
})
