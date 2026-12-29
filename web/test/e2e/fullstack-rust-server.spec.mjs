import test from 'node:test'
import assert from 'node:assert/strict'
import { spawn, execFileSync } from 'node:child_process'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import net from 'node:net'
import { chromium } from 'playwright-core'

const REPO_ROOT = resolve(import.meta.dirname, '..', '..', '..')
const SERVER_BIN = join(
  REPO_ROOT,
  'target',
  'release',
  process.platform === 'win32' ? 'pixel-arcade.exe' : 'pixel-arcade',
)
const PSQL_BIN = process.platform === 'win32'
  ? 'C:\\Program Files\\PostgreSQL\\17\\bin\\psql.exe'
  : 'psql'
const PG_PORT = process.env.PG_TEST_PORT || '25432'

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

function findEdgeOrChrome() {
  const candidates = [
    process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH,
    'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe',
    'C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe',
    'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe',
  ].filter(Boolean)
  return candidates[0]
}

async function waitForHealth(baseUrl, timeoutMs = 25000) {
  const deadline = Date.now() + timeoutMs
  while (Date.now() < deadline) {
    try {
      const res = await fetch(`${baseUrl}/api/health`)
      if (res.ok) return
    } catch {}
    await new Promise((r) => setTimeout(r, 250))
  }
  throw new Error(`pixel-arcade server did not become healthy at ${baseUrl}`)
}

test('Full-stack Chromium E2E against release Rust pixel-arcade + PostgreSQL 17 + Vue 3 SPA', async (t) => {
  const dbName = `pa_e2e_${Date.now().toString(36)}`
  const tempStorage = mkdtempSync(join(tmpdir(), 'pa-e2e-'))
  const port = await getFreePort()
  const baseUrl = `http://127.0.0.1:${port}`

  execFileSync(PSQL_BIN, ['-h', '127.0.0.1', '-p', PG_PORT, '-U', 'postgres', '-d', 'postgres', '-c', `CREATE DATABASE ${dbName}`])

  const serverProc = spawn(SERVER_BIN, [], {
    cwd: REPO_ROOT,
    env: {
      ...process.env,
      HOST: '127.0.0.1',
      PORT: String(port),
      DATABASE_URL: `postgres://postgres@127.0.0.1:${PG_PORT}/${dbName}`,
      STORAGE_BACKEND: 'local',
      LIBRARY_ASSET_ROOT: join(tempStorage, 'assets'),
      SAVES_DIR: join(tempStorage, 'saves'),
      CORES_DIR: join(REPO_ROOT, 'data', 'cores'),
      BIOS_DIR: join(REPO_ROOT, 'data', 'bios'),
      WEB_DIST_DIR: join(REPO_ROOT, 'web', 'dist'),
      ADMIN_USERNAME: 'admin',
      ADMIN_PASSWORD: 'AdminStrongPassword123!',
      RATE_LIMIT_AUTH_PER_MIN: '120',
    },
    stdio: 'pipe',
  })

  t.after(async () => {
    serverProc.kill()
    await new Promise((r) => setTimeout(r, 400))
    try {
      execFileSync(PSQL_BIN, ['-h', '127.0.0.1', '-p', PG_PORT, '-U', 'postgres', '-d', 'postgres', '-c', `DROP DATABASE IF EXISTS ${dbName} WITH (FORCE)`])
    } catch {}
    try {
      rmSync(tempStorage, { recursive: true, force: true })
    } catch {}
  })

  await waitForHealth(baseUrl)

  const browser = await chromium.launch({
    headless: true,
    executablePath: findEdgeOrChrome(),
  })
  t.after(async () => {
    await browser.close()
  })

  const hostCtx = await browser.newContext()
  const hostPage = await hostCtx.newPage()

  // 1. Load SPA and verify Pixel Arcade branding
  await hostPage.goto(baseUrl, { waitUntil: 'networkidle' })
  const title = await hostPage.title()
  assert.match(title, /像素游戏厅/)
  const bodyText = await hostPage.textContent('body')
  assert.ok(bodyText.includes('像素游戏厅'), 'SPA renders 像素游戏厅 brand')
  assert.ok(!bodyText.includes('童年游戏厅'), 'Zero old brand strings in rendered SPA')

  // 2. Log in via real browser Auth form
  await hostPage.goto(`${baseUrl}/auth`, { waitUntil: 'networkidle' })
  const inputs = hostPage.locator('.auth-form input')
  await inputs.nth(0).fill('admin')
  await inputs.nth(1).fill('AdminStrongPassword123!')
  await hostPage.locator('.auth-form button.btn-submit').click()
  await hostPage.waitForURL((url) => !url.pathname.startsWith('/auth'), { timeout: 10000 })

  // 3. Upload a public NES ROM directly using authenticated browser session
  const uploadResult = await hostPage.evaluate(async () => {
    const fd = new FormData()
    const romBytes = new Uint8Array([0x4e, 0x45, 0x53, 0x1a, 1, 0, 0, 0, ...new Array(32).fill(0xaa)])
    fd.append('file', new File([romBytes], 'contra_e2e.nes', { type: 'application/octet-stream' }))
    fd.append('platform', 'nes')
    fd.append('title', '魂斗罗 E2E')
    fd.append('isPublic', 'true')
    const res = await fetch('/api/roms/upload', { method: 'POST', body: fd, credentials: 'include' })
    return { status: res.status, body: await res.json() }
  })
  assert.equal(uploadResult.status, 200)
  assert.equal(uploadResult.body.title, '魂斗罗 E2E')
  assert.equal(uploadResult.body.isPublic, true)
  const romId = uploadResult.body.id

  // 4. Reload Gallery and verify uploaded ROM card + Lobby Hero Banner appear
  await hostPage.goto(baseUrl, { waitUntil: 'networkidle' })
  await hostPage.waitForSelector('text=魂斗罗 E2E', { timeout: 10000 })
  await hostPage.waitForSelector('[data-testid="lobby-hero-banner"]', { timeout: 10000 })

  // 4b. Verify /robots.txt and /sitemap.xml list our newly published ROM
  const robotsRes = await fetch(`${baseUrl}/robots.txt`)
  assert.equal(robotsRes.status, 200)
  assert.match(await robotsRes.text(), /Sitemap:/)
  const sitemapRes = await fetch(`${baseUrl}/sitemap.xml`)
  assert.equal(sitemapRes.status, 200)
  assert.match(await sitemapRes.text(), new RegExp(`/play/${romId}</loc>`))

  // 5. Create a live netplay room & verify OG card, quick-match, /join/:code 0-click redirect, and two-player WS!
  const roomCreated = await hostPage.evaluate(async (id) => {
    const res = await fetch('/api/rooms', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      credentials: 'include',
      body: JSON.stringify({ name: '双人实测房', romId: id, isPublic: true, allowPlay: true }),
    })
    return { status: res.status, body: await res.json() }
  }, romId)
  assert.equal(roomCreated.status, 200)
  const roomCode = roomCreated.body.code

  // Verify dynamic server-side OG meta injection on /join/:code and 1200x630 PNG OG poster!
  const joinHtmlRes = await fetch(`${baseUrl}/join/${roomCode}`)
  assert.equal(joinHtmlRes.status, 200)
  const joinHtml = await joinHtmlRes.text()
  assert.match(joinHtml, /一起来玩《魂斗罗 E2E》/)
  assert.match(joinHtml, new RegExp(`/api/og/room/${roomCode}\\.png`))
  assert.ok(!joinHtml.includes('挑战书'), 'Friendly co-op wording only')

  const ogPngRes = await fetch(`${baseUrl}/api/og/room/${roomCode}.png`)
  assert.equal(ogPngRes.status, 200)
  assert.equal(ogPngRes.headers.get('content-type'), 'image/png')
  const ogBytes = Buffer.from(await ogPngRes.arrayBuffer())
  assert.deepEqual([...ogBytes.subarray(0, 8)], [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])
  assert.equal(ogBytes.readUInt32BE(16), 1200, 'OG poster width is 1200px')
  assert.equal(ogBytes.readUInt32BE(20), 630, 'OG poster height is 630px')

  // Verify POST /api/rooms/quick-match finds our vacant-2P room
  const qmRes = await fetch(`${baseUrl}/api/rooms/quick-match`, { method: 'POST' })
  assert.equal(qmRes.status, 200)
  const qmJson = await qmRes.json()
  assert.equal(qmJson.room.code, roomCode)
  assert.equal(qmJson.room.hasVacantP2, true)

  // Verify friend opening /join/:code in a second browser context 0-click auto-redirects to /play/:id?room=:code!
  const linkJoinCtx = await browser.newContext()
  const linkJoinPage = await linkJoinCtx.newPage()
  await linkJoinPage.goto(`${baseUrl}/join/${roomCode}`, { waitUntil: 'domcontentloaded' })
  await linkJoinPage.waitForURL(
    (url) => url.pathname === `/play/${romId}` && url.searchParams.get('room') === roomCode,
    { timeout: 10000 },
  )
  await linkJoinCtx.close()

  // Connect Host WS in hostPage and Guest WS in a second independent browser context!
  const guestCtx = await browser.newContext()
  const guestPage = await guestCtx.newPage()
  await guestPage.goto(`${baseUrl}/rooms`, { waitUntil: 'networkidle' })

  const [hostWelcome, guestWelcome] = await Promise.all([
    hostPage.evaluate((code) => new Promise((resolveWs, rejectWs) => {
      const ws = new WebSocket(`ws://${location.host}/api/rooms/${code}/ws?clientId=host-tab-1`)
      window.__testHostWs = ws
      ws.onmessage = (e) => {
        const msg = JSON.parse(e.data)
        if (msg.type === 'welcome') resolveWs(msg)
      }
      ws.onerror = () => rejectWs(new Error('host ws failed'))
    }), roomCode),
    guestPage.evaluate((code) => new Promise((resolveWs, rejectWs) => {
      const ws = new WebSocket(`ws://${location.host}/api/rooms/${code}/ws?clientId=guest-tab-2`)
      window.__testGuestWs = ws
      ws.onmessage = (e) => {
        const msg = JSON.parse(e.data)
        if (msg.type === 'welcome') resolveWs(msg)
      }
      ws.onerror = () => rejectWs(new Error('guest ws failed'))
    }), roomCode),
  ])

  assert.equal(hostWelcome.isHost, true)
  assert.equal(guestWelcome.isHost, false)
  assert.equal(guestWelcome.p2PeerId, guestWelcome.peerId, 'Guest automatically claims 2P seat')

  const roomsRes = await fetch(`${baseUrl}/api/rooms`)
  const roomsJson = await roomsRes.json()
  const liveRoom = roomsJson.rooms.find((r) => r.code === roomCode)
  assert.ok(liveRoom)
  assert.equal(liveRoom.hostOnline, true)
  assert.equal(liveRoom.onlineCount, 2)
})
