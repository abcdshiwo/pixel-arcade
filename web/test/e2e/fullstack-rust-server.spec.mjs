import test from 'node:test'
import assert from 'node:assert/strict'
import { spawn, spawnSync, execFileSync } from 'node:child_process'
import { existsSync, mkdtempSync, readdirSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import net from 'node:net'

import { launchChromium } from '../browser/helpers/chromium.mjs'
import { buildHomebrewNesBytes } from './helpers/make-nes.mjs'

const REPO_ROOT = resolve(import.meta.dirname, '..', '..', '..')
const SERVER_BIN = join(
  REPO_ROOT,
  'target',
  'release',
  process.platform === 'win32' ? 'pixel-arcade.exe' : 'pixel-arcade',
)
const PG_HOST = process.env.PG_TEST_HOST || '127.0.0.1'
const PG_PORT = process.env.PG_TEST_PORT || '25432'
const PG_USER = process.env.PG_TEST_USER || 'postgres'
const ADMIN_USERNAME = 'admin'
const ADMIN_PASSWORD = 'AdminStrongPassword123!'

function resolvePsqlBin() {
  if (process.env.PSQL_BIN && existsSync(process.env.PSQL_BIN)) return process.env.PSQL_BIN
  const probe = spawnSync('psql', ['--version'], { stdio: 'ignore' })
  if (probe.status === 0) return 'psql'
  if (process.platform === 'win32') {
    const pgRoot = 'C:\\Program Files\\PostgreSQL'
    if (existsSync(pgRoot)) {
      const versions = readdirSync(pgRoot)
        .filter((d) => /^\d+$/.test(d))
        .sort((a, b) => Number(b) - Number(a))
      for (const ver of versions) {
        const candidate = join(pgRoot, ver, 'bin', 'psql.exe')
        if (existsSync(candidate)) return candidate
      }
    }
  }
  return 'psql'
}

const PSQL_BIN = resolvePsqlBin()

function runPsqlSql(sql) {
  execFileSync(
    PSQL_BIN,
    ['-h', PG_HOST, '-p', PG_PORT, '-U', PG_USER, '-d', 'postgres', '-v', 'ON_ERROR_STOP=1', '-c', sql],
    {
      env: process.env,
      stdio: ['ignore', 'pipe', 'pipe'],
    },
  )
}

function getFreePort() {
  return new Promise((resolvePort, reject) => {
    const srv = net.createServer()
    srv.listen(0, '127.0.0.1', () => {
      const { port } = srv.address()
      srv.close(() => resolvePort(port))
    })
    srv.on('error', reject)
  })
}

async function stopServerProcess(proc) {
  if (!proc || proc.exitCode !== null || proc.killed) return
  const exited = new Promise((resolveExit) => {
    proc.once('exit', resolveExit)
    proc.once('close', resolveExit)
  })
  try { proc.kill('SIGTERM') } catch {}
  const settled = await Promise.race([
    exited.then(() => true),
    new Promise((r) => setTimeout(() => r(false), 3000)),
  ])
  if (!settled && proc.exitCode === null) {
    if (process.platform === 'win32' && proc.pid) {
      try {
        spawnSync('taskkill', ['/PID', String(proc.pid), '/T', '/F'], { stdio: 'ignore' })
      } catch {}
    } else {
      try { proc.kill('SIGKILL') } catch {}
    }
    await Promise.race([exited, new Promise((r) => setTimeout(r, 2000))])
  }
}

async function waitForHealth(baseUrl, logs, timeoutMs = 25000) {
  const deadline = Date.now() + timeoutMs
  while (Date.now() < deadline) {
    try {
      const res = await fetch(`${baseUrl}/api/ready`)
      if (res.ok) return
    } catch {}
    await new Promise((r) => setTimeout(r, 250))
  }
  throw new Error(`pixel-arcade server did not become ready at ${baseUrl}\n${logs.join('')}`)
}

async function sampleCanvasCenterRgb(page) {
  const meta = await page.evaluate(() => {
    const canvas = document.querySelector('canvas.portal-canvas') || document.querySelector('canvas')
    if (!canvas || canvas.width === 0 || canvas.height === 0) return null
    const r = canvas.getBoundingClientRect()
    if (r.width < 16 || r.height < 16) return null
    return {
      width: canvas.width,
      height: canvas.height,
      clip: {
        x: Math.max(0, Math.round(r.x + r.width / 2) - 2),
        y: Math.max(0, Math.round(r.y + r.height / 2) - 2),
        width: 4,
        height: 4,
      },
    }
  })
  if (!meta) return null
  const pngBuf = await page.screenshot({ type: 'png', clip: meta.clip })
  const rgba = await page.evaluate(async (b64) => {
    const bin = atob(b64)
    const bytes = new Uint8Array(bin.length)
    for (let i = 0; i < bin.length; i += 1) bytes[i] = bin.charCodeAt(i)
    const bmp = await createImageBitmap(new Blob([bytes], { type: 'image/png' }))
    const off = document.createElement('canvas')
    off.width = bmp.width
    off.height = bmp.height
    const ctx = off.getContext('2d')
    ctx.drawImage(bmp, 0, 0)
    const d = ctx.getImageData(Math.floor(bmp.width / 2), Math.floor(bmp.height / 2), 1, 1).data
    bmp.close?.()
    return { r: d[0], g: d[1], b: d[2], a: d[3] }
  }, pngBuf.toString('base64'))
  return { ...rgba, width: meta.width, height: meta.height }
}

async function sampleVideoCenterRgb(page) {
  return page.evaluate(() => {
    const video = document.querySelector('video.remote-video')
    if (!video || video.readyState < 2 || video.videoWidth === 0 || video.videoHeight === 0) return null
    const off = document.createElement('canvas')
    off.width = 16
    off.height = 16
    const ctx = off.getContext('2d')
    ctx.drawImage(video, 0, 0, 16, 16)
    const d = ctx.getImageData(8, 8, 1, 1).data
    return {
      r: d[0],
      g: d[1],
      b: d[2],
      a: d[3],
      width: video.videoWidth,
      height: video.videoHeight,
      currentTime: video.currentTime,
    }
  })
}

function isBlueDominant(rgb) {
  return Boolean(rgb && rgb.a > 200 && rgb.b > 90 && rgb.b > rgb.r + 35 && rgb.b > rgb.g + 20)
}

function isGreenDominant(rgb) {
  return Boolean(rgb && rgb.a > 200 && rgb.g > 90 && rgb.g > rgb.r + 30 && rgb.g > rgb.b + 20)
}

function isRedDominant(rgb) {
  return Boolean(rgb && rgb.a > 200 && rgb.r > 90 && rgb.r > rgb.g + 35 && rgb.r > rgb.b + 35)
}

async function waitForRgb(page, sampler, predicate, label, timeoutMs = 15000) {
  const deadline = Date.now() + timeoutMs
  let last = null
  while (Date.now() < deadline) {
    last = await sampler(page).catch(() => null)
    if (predicate(last)) return last
    await page.waitForTimeout(120)
  }
  throw new Error(`Timed out waiting for ${label}; last sample=${JSON.stringify(last)}`)
}

async function loginViaForm(page, baseUrl, username, password) {
  if (!page.url().includes('/auth')) {
    await page.goto(`${baseUrl}/auth`, { waitUntil: 'networkidle' })
  }
  await page.locator('#auth-username').fill(username)
  await page.locator('#auth-password').fill(password)
  await page.locator('.auth-form button.btn-submit').click()
  await page.waitForURL((url) => !url.pathname.startsWith('/auth'), { timeout: 10000 })
}

test('Full-stack Chromium E2E against release Rust pixel-arcade + PostgreSQL 17 + Vue 3 SPA', async (t) => {
  const dbName = `pa_e2e_${Date.now().toString(36)}`
  const tempStorage = mkdtempSync(join(tmpdir(), 'pa-e2e-'))
  const port = await getFreePort()
  const baseUrl = `http://127.0.0.1:${port}`
  const serverLogs = []

  assert.ok(existsSync(SERVER_BIN), `Missing release binary: ${SERVER_BIN}`)
  assert.ok(existsSync(join(REPO_ROOT, 'web', 'dist', 'index.html')), 'Missing web/dist/index.html')

  runPsqlSql(`CREATE DATABASE ${dbName}`)

  const serverProc = spawn(SERVER_BIN, [], {
    cwd: REPO_ROOT,
    env: {
      ...process.env,
      HOST: '127.0.0.1',
      PORT: String(port),
      DATABASE_URL: `postgres://${PG_USER}@${PG_HOST}:${PG_PORT}/${dbName}`,
      STORAGE_BACKEND: 'local',
      LIBRARY_ASSET_ROOT: join(tempStorage, 'assets'),
      SAVES_DIR: join(tempStorage, 'saves'),
      CORES_DIR: join(REPO_ROOT, 'data', 'cores'),
      BIOS_DIR: join(REPO_ROOT, 'data', 'bios'),
      WEB_DIST_DIR: join(REPO_ROOT, 'web', 'dist'),
      ADMIN_USERNAME,
      ADMIN_PASSWORD,
      EXPERIMENTAL_UNVERIFIED_ENABLED: '1',
      RATE_LIMIT_AUTH_PER_MIN: '120',
      RATE_LIMIT_UPLOAD_PER_MIN: '60',
    },
    stdio: 'pipe',
  })

  const captureLog = (chunk) => {
    serverLogs.push(chunk.toString())
    if (serverLogs.length > 200) serverLogs.shift()
  }
  serverProc.stdout.on('data', captureLog)
  serverProc.stderr.on('data', captureLog)

  t.after(async () => {
    await stopServerProcess(serverProc)
    try {
      runPsqlSql(`DROP DATABASE IF EXISTS ${dbName} WITH (FORCE)`)
    } catch {}
    try {
      rmSync(tempStorage, { recursive: true, force: true })
    } catch {}
  })

  await waitForHealth(baseUrl, serverLogs)

  const browser = await launchChromium({
    args: [
      '--use-gl=angle',
      '--use-angle=swiftshader',
      '--enable-webgl',
      '--enable-unsafe-swiftshader',
      '--disable-gpu-sandbox',
      '--autoplay-policy=no-user-gesture-required',
      '--ignore-gpu-blocklist',
    ],
  })
  t.after(async () => {
    await browser.close()
  })

  const adminCtx = await browser.newContext({ viewport: { width: 1280, height: 800 } })
  const adminPage = await adminCtx.newPage()
  const hostCtx = await browser.newContext({ viewport: { width: 1280, height: 800 } })
  const hostPage = await hostCtx.newPage()
  const guestCtx = await browser.newContext({ viewport: { width: 1280, height: 800 } })
  const guestPage = await guestCtx.newPage()

  const hostConsole = []
  const guestConsole = []
  hostPage.on('pageerror', (e) => hostConsole.push(`pageerror: ${e.message}`))
  hostPage.on('console', (m) => { if (m.type() === 'error' || m.type() === 'warning') hostConsole.push(`console.${m.type()}: ${m.text()}`) })
  guestPage.on('pageerror', (e) => guestConsole.push(`pageerror: ${e.message}`))
  guestPage.on('console', (m) => { if (m.type() === 'error' || m.type() === 'warning') guestConsole.push(`console.${m.type()}: ${m.text()}`) })

  const hostWsUrls = []
  const guestWsUrls = []
  hostPage.on('websocket', (ws) => hostWsUrls.push(ws.url()))
  guestPage.on('websocket', (ws) => guestWsUrls.push(ws.url()))

  // 1. Load SPA and verify Pixel Arcade branding
  await adminPage.goto(baseUrl, { waitUntil: 'networkidle' })
  assert.match(await adminPage.title(), /像素游戏厅/)
  const homeText = await adminPage.textContent('body')
  assert.ok(homeText.includes('像素游戏厅'), 'SPA renders 像素游戏厅 brand')
  assert.ok(!homeText.includes('童年游戏厅'), 'Zero old brand strings in rendered SPA')

  // 2. Admin logs in and enables registration + user public upload (keep guest play OFF first)
  await loginViaForm(adminPage, baseUrl, ADMIN_USERNAME, ADMIN_PASSWORD)
  await adminPage.goto(`${baseUrl}/admin`, { waitUntil: 'networkidle' })
  await adminPage.locator('#admin-registration-toggle').waitFor({ timeout: 10000 })
  if (!(await adminPage.locator('#admin-registration-toggle').isChecked())) {
    await adminPage.locator('label[for="admin-registration-toggle"]').click()
  }
  if (!(await adminPage.locator('#admin-public-upload-toggle').isChecked())) {
    await adminPage.locator('label[for="admin-public-upload-toggle"]').click()
  }
  if (await adminPage.locator('#admin-guest-play-toggle').isChecked()) {
    await adminPage.locator('label[for="admin-guest-play-toggle"]').click()
  }
  await adminPage.locator('[data-testid="admin-save-site-btn"]').click()
  await adminPage.locator('.saved').waitFor({ timeout: 5000 })

  // 3. Player registers via real Auth form
  await hostPage.goto(`${baseUrl}/auth?mode=register`, { waitUntil: 'networkidle' })
  await hostPage.locator('#auth-username').fill('alice_e2e')
  await hostPage.locator('#auth-password').fill('AlicePass123!')
  await hostPage.locator('.auth-form button.btn-submit').click()
  await hostPage.waitForURL((url) => !url.pathname.startsWith('/auth'), { timeout: 10000 })

  // 4. Upload a real runnable homebrew NES game as public via MyRoms UploadDialog UI
  await hostPage.addInitScript(() => {
    window.__uploadFieldOrder = []
    const origOpen = XMLHttpRequest.prototype.open
    const origSend = XMLHttpRequest.prototype.send
    XMLHttpRequest.prototype.open = function patchedOpen(method, url, ...rest) {
      this.__paUrl = String(url || '')
      return origOpen.call(this, method, url, ...rest)
    }
    XMLHttpRequest.prototype.send = function patchedSend(body) {
      if (this.__paUrl?.includes('/api/roms/upload') && body instanceof FormData) {
        window.__uploadFieldOrder.push([...body.keys()])
      }
      return origSend.call(this, body)
    }
  })
  await hostPage.goto(`${baseUrl}/my`, { waitUntil: 'networkidle' })
  await hostPage.locator('button', { hasText: '上传游戏' }).first().click()
  const dialog = hostPage.locator('.dialog')
  await dialog.waitFor({ timeout: 5000 })
  await dialog.locator('input[type="file"]').setInputFiles({
    name: 'pixel_coop_e2e.nes',
    mimeType: 'application/octet-stream',
    buffer: buildHomebrewNesBytes({ index: 1, defaultColor: 0x02 }),
  })
  await dialog.locator('#upload-single-title').fill('像素双人测试 NES')
  const pubCheckbox = dialog.locator('input[type="checkbox"]').first()
  if (await pubCheckbox.count() > 0 && !(await pubCheckbox.isChecked())) {
    await dialog.locator('label.pub-row, label.toggle-row').first().click().catch(async () => {
      await pubCheckbox.check({ force: true })
    })
  }
  const uploadRespPromise = hostPage.waitForResponse(
    (res) => res.url().includes('/api/roms/upload') && res.request().method() === 'POST',
    { timeout: 15000 },
  )
  await dialog.locator('[data-testid="upload-submit-btn"]').click()
  const uploadResp = await uploadRespPromise
  assert.equal(uploadResp.status(), 200, 'Upload succeeded')
  const uploadedRom = await uploadResp.json()
  assert.equal(uploadedRom.isPublic, true, 'Uploaded game is public')
  const uploadFieldOrder = await hostPage.evaluate(() => window.__uploadFieldOrder || [])
  assert.ok(uploadFieldOrder.length > 0, 'Captured multipart upload fields')
  const lastKeys = uploadFieldOrder[uploadFieldOrder.length - 1]
  assert.ok(
    lastKeys.indexOf('onConflict') !== -1 && lastKeys.indexOf('file') !== -1 && lastKeys.indexOf('onConflict') < lastKeys.indexOf('file'),
    `onConflict must appear before file in multipart upload, got: ${JSON.stringify(lastKeys)}`,
  )
  const romId = uploadedRom.id

  await hostPage.locator('.rom-table .rt-text, .rom-card .rt-text', { hasText: '像素双人测试 NES' }).first().waitFor({ timeout: 10000 })

  // 5. Verify SEO endpoints list the published game
  const robotsRes = await fetch(`${baseUrl}/robots.txt`)
  assert.equal(robotsRes.status, 200)
  assert.match(await robotsRes.text(), /Sitemap:/)
  const sitemapRes = await fetch(`${baseUrl}/sitemap.xml`)
  assert.equal(sitemapRes.status, 200)
  assert.match(await sitemapRes.text(), new RegExp(`/play/${romId}</loc>`))

  // 6. Logout via AppHeader user menu and verify guest login guidance dialog on Gallery
  await hostPage.locator('.app-header .user-btn, .app-header button[aria-haspopup="menu"]').first().click()
  await hostPage.locator('[role="menuitem"]', { hasText: '退出登录' }).click()
  await hostPage.waitForURL((url) => url.pathname === '/auth', { timeout: 10000 })
  await hostPage.goto(baseUrl, { waitUntil: 'networkidle' })
  await hostPage.locator('[data-testid="gallery-auth-cta"]').waitFor({ timeout: 10000 })
  await hostPage.locator(`.game-card[data-rom-id="${romId}"]`).click()
  const guestDialog = hostPage.locator('[data-testid="global-dialog"]')
  await guestDialog.waitFor({ timeout: 5000 })
  assert.match(await guestDialog.textContent() || '', /登录/)
  await hostPage.locator('[data-testid="global-dialog-confirm"]').click()
  await hostPage.waitForURL((url) => url.pathname === '/auth' && url.searchParams.get('redirect') === `/play/${romId}`, {
    timeout: 10000,
  })

  // 7. Log back in from redirected /auth page -> lands directly on /play/:romId and renders real NES pixels
  await loginViaForm(hostPage, baseUrl, 'alice_e2e', 'AlicePass123!')
  await hostPage.waitForURL((url) => url.pathname === `/play/${romId}`, { timeout: 10000 })
  await hostPage.waitForFunction(() => (
    document.querySelector('[data-testid="player-status-led"]')?.textContent?.includes('运行中')
  ), null, { timeout: 30000 })

  // Dismiss first-time keymap hint if present
  const closeHint = hostPage.locator('[data-testid="dismiss-keymap-hint"]')
  if (await closeHint.count() > 0 && await closeHint.first().isVisible()) {
    await closeHint.first().click()
  }

  let hostBlue
  try {
    hostBlue = await waitForRgb(hostPage, sampleCanvasCenterRgb, isBlueDominant, 'host NES blue screen', 20000)
  } catch (err) {
    const dbg = await hostPage.evaluate(() => {
      const canvases = [...document.querySelectorAll('canvas')].map((c) => {
        const r = c.getBoundingClientRect()
        let ctxType = 'none'
        try {
          if (c.getContext('webgl2')) ctxType = 'webgl2'
          else if (c.getContext('webgl')) ctxType = 'webgl'
          else if (c.getContext('2d')) ctxType = '2d'
        } catch {}
        return { cls: c.className, w: c.width, h: c.height, rect: { x: Math.round(r.x), y: Math.round(r.y), w: Math.round(r.width), h: Math.round(r.height) }, ctxType }
      })
      return {
        url: location.href,
        led: document.querySelector('[data-testid="player-status-led"]')?.textContent?.trim(),
        canvases,
        body: document.body.innerText.slice(0, 300),
      }
    })
    const pngBuf = await hostPage.locator('canvas.portal-canvas').screenshot().catch(() => null)
    throw new Error(`${err.message}\nhostConsole=${JSON.stringify(hostConsole.slice(-15))}\ndbg=${JSON.stringify(dbg)}\npngLen=${pngBuf?.length || 0}`)
  }
  assert.ok(hostBlue.width > 0 && hostBlue.height > 0, 'NES canvas rendered real dimensions')

  // Verify P1 A key ('k') really turns the homebrew NES screen green
  await hostPage.locator('canvas.portal-canvas').click({ position: { x: 40, y: 40 } })
  await hostPage.keyboard.down('k')
  try {
    await waitForRgb(hostPage, sampleCanvasCenterRgb, isGreenDominant, 'host NES green on P1 A hold', 8000)
  } finally {
    await hostPage.keyboard.up('k')
  }
  await waitForRgb(hostPage, sampleCanvasCenterRgb, isBlueDominant, 'host NES back to blue after P1 A release', 8000)

  // 8. Save state via real SaveDrawer UI, reload page, and read back from cloud
  await hostPage.locator('[data-testid="save-drawer-button"]').click()
  const slot1Save = hostPage.locator('[data-testid="save-btn-1"]')
  await slot1Save.waitFor({ timeout: 5000 })
  await slot1Save.click()
  await hostPage.waitForFunction(() => (
    document.querySelector('[data-testid="save-slot-card-1"]')?.textContent?.includes('云端')
  ), null, { timeout: 15000 })

  await hostPage.reload({ waitUntil: 'domcontentloaded' })
  await hostPage.waitForFunction(() => (
    document.querySelector('[data-testid="player-status-led"]')?.textContent?.includes('运行中')
  ), null, { timeout: 30000 })
  await hostPage.locator('[data-testid="save-drawer-button"]').click()
  const slot1AfterReload = hostPage.locator('[data-testid="save-slot-card-1"]')
  await slot1AfterReload.waitFor({ timeout: 5000 })
  await hostPage.waitForFunction(() => (
    document.querySelector('[data-testid="save-slot-card-1"]')?.textContent?.includes('云端')
  ), null, { timeout: 15000 })
  await hostPage.locator('[data-testid="load-btn-1"]').click()
  await hostPage.waitForFunction(() => (
    document.body.textContent?.includes('已读取槽位 1')
  ), null, { timeout: 10000 })
  // Close save drawer
  await hostPage.keyboard.press('Escape')
  await waitForRgb(hostPage, sampleCanvasCenterRgb, isBlueDominant, 'host canvas live after load state', 10000)

  // 9. Host enables guest play via Admin so friend can join via /join/:code without logging in
  await adminPage.locator('label[for="admin-guest-play-toggle"]').click()
  await adminPage.locator('[data-testid="admin-save-site-btn"]').click()
  await adminPage.locator('.saved').waitFor({ timeout: 5000 })

  // 10. Host clicks "邀好友" to create a public room in-place (keeping game running!)
  await hostPage.locator('[data-testid="solo-to-room-btn"]').click()
  await hostPage.waitForURL((url) => url.pathname === `/play/${romId}` && Boolean(url.searchParams.get('room')), {
    timeout: 15000,
  })
  const roomCode = new URL(hostPage.url()).searchParams.get('room')
  assert.ok(roomCode && roomCode.length >= 4, `Expected room code in URL, got ${hostPage.url()}`)

  // Close share card dialog after reading it
  const shareDialog = hostPage.locator('[role="dialog"]', { hasText: roomCode }).first()
  await shareDialog.waitFor({ timeout: 8000 })
  assert.match(await shareDialog.textContent() || '', new RegExp(`/join/${roomCode}`))
  await hostPage.keyboard.press('Escape')

  // Verify OG HTML & PNG poster
  const joinHtmlRes = await fetch(`${baseUrl}/join/${roomCode}`)
  assert.equal(joinHtmlRes.status, 200)
  const joinHtml = await joinHtmlRes.text()
  assert.match(joinHtml, /一起来玩《像素双人测试 NES》/)
  assert.match(joinHtml, new RegExp(`/api/og/room/${roomCode}\\.png`))
  assert.ok(!joinHtml.includes('挑战书'), 'Friendly co-op wording only')

  const ogPngRes = await fetch(`${baseUrl}/api/og/room/${roomCode}.png`)
  assert.equal(ogPngRes.status, 200)
  assert.equal(ogPngRes.headers.get('content-type'), 'image/png')
  const ogBytes = Buffer.from(await ogPngRes.arrayBuffer())
  assert.deepEqual([...ogBytes.subarray(0, 8)], [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])
  assert.equal(ogBytes.readUInt32BE(16), 1200)
  assert.equal(ogBytes.readUInt32BE(20), 630)

  // 11. Friend opens /join/:code in a separate browser context (ticket handoff, zero ticket in URL)
  await guestPage.goto(`${baseUrl}/join/${roomCode}`, { waitUntil: 'domcontentloaded' })
  await guestPage.waitForURL(
    (url) => url.pathname === `/play/${romId}` && url.searchParams.get('room') === roomCode,
    { timeout: 15000 },
  )
  const guestUrl = new URL(guestPage.url())
  assert.equal(guestUrl.searchParams.has('ticket'), false, 'Ticket must not appear in URL')
  assert.equal(guestUrl.searchParams.has('password'), false, 'Password must not appear in URL')

  // Verify guest actually receives decoded WebRTC video frames showing the host's blue NES screen
  const guestBlue = await waitForRgb(guestPage, sampleVideoCenterRgb, isBlueDominant, 'guest remote video blue frame', 25000)
  assert.ok(guestBlue.width > 0 && guestBlue.height > 0 && guestBlue.currentTime >= 0, 'Guest video has decoded frames')

  // Confirm WS used ticket flow and never leaked password in query string
  assert.ok(hostWsUrls.length > 0, 'Host opened room WebSocket')
  assert.ok(guestWsUrls.length > 0, 'Guest opened room WebSocket')
  assert.ok(guestWsUrls.every((u) => u.includes('ticket=') && !u.includes('password=')), `Guest WS URLs must use ticket only: ${guestWsUrls.join(', ')}`)

  // The open room panel must sit beside the game, never on top of it
  for (const [name, page, stage] of [['host', hostPage, 'canvas.portal-canvas'], ['guest', guestPage, 'video.remote-video']]) {
    const panel = page.locator('.room-panel')
    await panel.waitFor({ state: 'visible', timeout: 5000 })
    const [panelBox, stageBox] = [await panel.boundingBox(), await page.locator(stage).boundingBox()]
    assert.ok(stageBox.x + stageBox.width <= panelBox.x, `${name} room panel covers the game`)
  }

  // 12. Guest presses 2P A key ('k') -> reaches host emulator and turns host canvas RED!
  await guestPage.locator('video.remote-video').click({ position: { x: 40, y: 40 } })
  await guestPage.keyboard.down('k')
  try {
    await waitForRgb(hostPage, sampleCanvasCenterRgb, isRedDominant, 'host canvas turns RED on guest 2P A hold', 10000)
    await waitForRgb(guestPage, sampleVideoCenterRgb, isRedDominant, 'guest remote video shows RED frame', 10000)
  } finally {
    await guestPage.keyboard.up('k')
  }
  await waitForRgb(hostPage, sampleCanvasCenterRgb, isBlueDominant, 'host canvas returns to BLUE after guest release', 10000)

  // 13. Host leaves via real Back button click -> new 3-option dialog
  // 13a. Verify affected friend count, 10-min auto-close, default focus on 取消, and Escape cancels cleanly
  // Hold animation frames: the focus trap repairs a stolen focus one frame later and would hide the theft
  await hostPage.evaluate(() => {
    const original = window.requestAnimationFrame
    const held = []
    window.requestAnimationFrame = (callback) => held.push(callback)
    window.__releaseFrames = () => {
      window.requestAnimationFrame = original
      held.forEach((callback) => original.call(window, callback))
    }
  })
  await hostPage.locator('[data-testid="back-button"], .player-bar button[aria-label="返回"]').first().click()
  const leaveDialog = hostPage.locator('[data-testid="global-dialog"]')
  await leaveDialog.waitFor({ timeout: 5000 })
  const leaveDialogText = (await leaveDialog.textContent()) || ''
  assert.match(leaveDialogText, /1 位朋友/, 'Leave dialog shows affected friend count')
  assert.match(leaveDialogText, /10 分钟/, 'Leave dialog mentions 10-minute auto-close')
  assert.match(leaveDialogText, /我当房主的房间/, 'Leave dialog tells host where to resume')
  assert.equal(
    await hostPage.locator('[data-testid="global-dialog-cancel"]').evaluate((el) => document.activeElement === el),
    true,
    'Default focus must be on 取消',
  )
  await hostPage.evaluate(() => window.__releaseFrames())
  await hostPage.keyboard.press('Escape')
  await leaveDialog.waitFor({ state: 'hidden', timeout: 5000 })
  assert.equal(new URL(hostPage.url()).searchParams.get('room'), roomCode, 'Escape keeps host in room')

  // 13b. Host chooses "暂时离开" -> room kept, guest sees host-left notice
  await hostPage.locator('[data-testid="back-button"], .player-bar button[aria-label="返回"]').first().click()
  await leaveDialog.waitFor({ timeout: 5000 })
  await hostPage.locator('[data-testid="global-dialog-confirm"]').click()
  await hostPage.waitForURL((url) => url.pathname === '/rooms', { timeout: 10000 })
  await hostPage.waitForFunction((code) => document.body.textContent?.includes(code), roomCode, { timeout: 10000 })
  await guestPage.waitForFunction(() => (
    document.body.textContent?.includes('房主已离开')
  ), null, { timeout: 10000 })
  assert.match(await guestPage.locator('[data-testid="player-status-led"]').textContent() || '', /等待房主/)

  // 14. Verify quick-match reserves a vacant 2P seat and returns ticket + reserveToken on a fresh public room
  const qmHostRoomRes = await hostPage.evaluate(async (id) => {
    const res = await fetch('/api/rooms', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ name: '速配测试房', romId: id, isPublic: true, allowPlay: true }),
    })
    return { status: res.status, data: await res.json() }
  }, romId)
  assert.equal(qmHostRoomRes.status, 200)
  const qmCode = qmHostRoomRes.data.code
  await hostPage.goto(`${baseUrl}/play/${romId}?room=${encodeURIComponent(qmCode)}`, { waitUntil: 'domcontentloaded' })
  await hostPage.waitForFunction(() => (
    document.querySelector('[data-testid="player-status-led"]')?.textContent?.includes('运行中')
  ), null, { timeout: 30000 })
  await hostPage.waitForFunction(() => (
    document.body.textContent?.includes('房主在线')
  ), null, { timeout: 10000 })
  const qmRes = await fetch(`${baseUrl}/api/rooms/quick-match`, { method: 'POST' })
  assert.equal(qmRes.status, 200)
  const qmJson = await qmRes.json()
  assert.equal(qmJson.room.code, qmCode)
  assert.equal(qmJson.room.hasVacantP2, true)
  assert.ok(qmJson.ticket && qmJson.reserveToken)

  // 15. Guest joins the new room and host chooses "关闭房间" -> guest immediately sees room-closed notice
  await guestPage.goto(`${baseUrl}/join/${qmCode}`, { waitUntil: 'domcontentloaded' })
  await guestPage.waitForURL(
    (url) => url.pathname === `/play/${romId}` && url.searchParams.get('room') === qmCode,
    { timeout: 15000 },
  )
  await hostPage.waitForFunction(() => (
    document.querySelector('.room-chip .chip-count')?.textContent?.trim() === '2'
  ), null, { timeout: 15000 })
  await hostPage.locator('[data-testid="back-button"], .player-bar button[aria-label="返回"]').first().click()
  const closeDialog = hostPage.locator('[data-testid="global-dialog"]')
  await closeDialog.waitFor({ timeout: 5000 })
  assert.match((await closeDialog.textContent()) || '', /1 位朋友/, 'Close dialog shows affected friend count')
  await hostPage.locator('[data-testid="global-dialog-secondary"]').click()
  await hostPage.waitForURL((url) => url.pathname === '/rooms', { timeout: 10000 })
  await guestPage.waitForFunction(() => (
    document.body.textContent?.includes('这个房间已经结束啦')
    || document.body.textContent?.includes('房间已关闭')
  ), null, { timeout: 10000 })
})
