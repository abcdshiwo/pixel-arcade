import assert from 'node:assert/strict'
import { mkdirSync, mkdtempSync, rmSync } from 'node:fs'
import { join } from 'node:path'
import test from 'node:test'

import vue from '@vitejs/plugin-vue'
import { createServer } from 'vite'
import { launchChromium, WEB_ROOT } from './helpers/chromium.mjs'

const TEST_PATH = '/__gallery_test__'
const THUMBNAIL_PATH = '/__gallery_thumbnail__/'
const CARD_COUNT = 620
const IMAGE_BYTES = Buffer.from(
  'R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==',
  'base64',
)

function galleryTestPage() {
  return `<!doctype html>
<html lang="zh-CN">
  <head><meta charset="UTF-8"><meta name="viewport" content="width=device-width, initial-scale=1.0"></head>
  <body>
    <div id="app"></div>
    <script type="module">
      import { createApp, h } from 'vue'
      import Gallery from '/src/views/Gallery.vue'
      import '/src/assets/global.css'

      const RouterLink = {
        props: ['to'],
        setup(props, { slots }) {
          return () => h('a', { href: typeof props.to === 'string' ? props.to : '#' }, slots.default?.())
        },
      }
      createApp({ render: () => h(Gallery) })
        .component('RouterLink', RouterLink)
        .mount('#app')
    </script>
  </body>
</html>`
}

function browserHarnessPlugin(requestedThumbnails) {
  const virtualModules = new Map([
    ['test:router', `
      export function useRoute() {
        return { path: '/', fullPath: '/', query: {} }
      }
      export function useRouter() {
        return {
          push(path) { window.__galleryRoute = path; return Promise.resolve() },
          replace(loc) { window.__galleryRoute = typeof loc === 'string' ? loc : loc?.path || '/'; return Promise.resolve() },
        }
      }
    `],
    ['test:auth', `
      import { ref } from 'vue'
      const user = ref(null)
      const isAuthed = ref(false)
      export function useAuth() { return { user, isAuthed, isAdmin: ref(false), ready: ref(true), loading: ref(false) } }
    `],
    ['test:settings', `
      import { ref } from 'vue'
      const settings = ref({
        siteTitle: '像素游戏厅',
        siteSubtitle: 'Pixel Arcade 在线怀旧游戏厅',
        registrationEnabled: true,
        guestPlayEnabled: true,
      })
      export function useSettings() { return { settings } }
    `],
    ['test:api', `
      const hash = 'a'.repeat(64)
      const kinds = ['official', 'hack', 'bootleg']
      const matches = ['exact', 'alias', 'parent', 'source_reference']
      const roms = Array.from({ length: ${CARD_COUNT} }, (_, index) => {
        const id = index + 1
        const matchKind = matches[index % matches.length]
        const clone = id % 5 === 0
        return {
          id,
          title: id === 1
            ? "The King of Fighters '97 (NGM-2320)"
            : id % 10 === 0
            ? '超级街机收藏版 游戏 ' + id + ' 长标题测试'
            : '街机游戏 ' + id,
          localizedTitle: id === 1
            ? { zh: '拳皇 97（NGM-2320）', en: "The King of Fighters '97 (NGM-2320)" }
            : null,
          platform: 'arcade',
          hardwareFamily: id % 2 === 0 ? 'Neo Geo MVS' : 'CPS-2',
          setName: id === 1 ? 'kof97' : 'bulk_' + id,
          setNameNormalized: id === 1 ? 'kof97' : 'bulk_' + id,
          variantKind: kinds[index % kinds.length],
          datParentSetName: clone ? 'bulk_' + (id - 1) : null,
          parentRomId: clone ? id - 1 : null,
          versionLabel: clone ? 'Clone ' + id : 'Revision ' + id,
          coreName: id % 2 === 0 ? 'mame2003_plus' : 'fbneo',
          coreVersion: id % 2 === 0 ? '62c7089' : '1.0.0.03',
          archiveLayout: clone ? 'split' : 'standalone',
          thumbnailUrl: '${THUMBNAIL_PATH}' + id + '?v=' + hash,
          thumbnailMatchKind: matchKind,
          thumbnailSourceSetName: matchKind === 'exact' ? 'bulk_' + id : 'source_' + id,
          isPublic: true,
          isFavorite: false,
        }
      })
      function matchesQuery(rom, rawQ) {
        const q = String(rawQ || '').trim().toLowerCase()
        if (!q) return true
        const hay = [
          rom.title,
          rom.localizedTitle?.zh,
          rom.localizedTitle?.en,
          rom.setName,
          rom.platform,
          rom.hardwareFamily,
          rom.versionLabel,
          rom.coreName,
          rom.variantKind,
        ].filter(Boolean).join(' ').toLowerCase()
        if (hay.includes(q)) return true
        return hay.replace(/\\s+/g, '').includes(q.replace(/\\s+/g, ''))
      }
      export const api = {
        romsPublic: async (params = {}) => {
          const page = Math.max(1, Number(params.page || 1))
          const limit = Math.min(100, Math.max(1, Number(params.limit || 24)))
          let list = roms.filter((r) => matchesQuery(r, params.q))
          const facetPlatforms = new Map()
          const facetCores = new Map()
          for (const r of list) {
            facetPlatforms.set(r.platform, (facetPlatforms.get(r.platform) || 0) + 1)
            facetCores.set(r.coreName, (facetCores.get(r.coreName) || 0) + 1)
          }
          if (params.platform) list = list.filter((r) => r.platform === params.platform)
          if (params.core) list = list.filter((r) => r.coreName === params.core)
          if (params.sort === 'name') {
            list = [...list].sort((a, b) => a.title.localeCompare(b.title))
          }
          const total = list.length
          const start = (page - 1) * limit
          const slice = list.slice(start, start + limit)
          return {
            roms: slice,
            total,
            page,
            limit,
            hasMore: start + slice.length < total,
            ...(params.facets ? {
              facets: {
                platforms: [...facetPlatforms.entries()].map(([id, count]) => ({ id, count })),
                cores: [...facetCores.entries()].map(([name, count]) => ({ name, count })),
              },
            } : {}),
          }
        },
        romsFavorites: async () => ({ roms: [], total: 0, page: 1, limit: 1, hasMore: false }),
        roomsPublic: async () => ({ rooms: [], total: 0, page: 1, limit: 20, hasMore: false }),
        romFavorite: async () => ({ ok: true }),
        romUnfavorite: async () => ({ ok: true }),
      }
      export function formatApiError(err, fallback = '操作失败，请稍后重试') {
        return err?.message || fallback
      }
    `],
  ])

  return {
    name: 'gallery-browser-harness',
    enforce: 'pre',
    resolveId(source) {
      if (source === 'vue-router') return '\0test:router'
      if (source.endsWith('/api/client.js')) return '\0test:api'
      if (source.endsWith('/composables/useAuth.js') || source === './useAuth.js') return '\0test:auth'
      if (source.endsWith('/composables/useSettings.js') || source === './useSettings.js') return '\0test:settings'
      return null
    },
    load(id) {
      if (!id.startsWith('\0')) return null
      return virtualModules.get(id.slice(1)) || null
    },
    configureServer(viteServer) {
      viteServer.middlewares.use((request, response, next) => {
        const url = new URL(request.url || '/', 'http://localhost')
        if (url.pathname.startsWith(THUMBNAIL_PATH)) {
          requestedThumbnails.add(Number(url.pathname.slice(THUMBNAIL_PATH.length)))
          response.statusCode = 200
          response.setHeader('Content-Type', 'image/gif')
          response.setHeader('Cache-Control', 'public, max-age=31536000, immutable')
          response.end(IMAGE_BYTES)
          return
        }
        if (url.pathname !== TEST_PATH) return next()
        viteServer.transformIndexHtml(request.url || TEST_PATH, galleryTestPage()).then((html) => {
          response.statusCode = 200
          response.setHeader('Content-Type', 'text/html; charset=utf-8')
          response.end(html)
        }, next)
      })
    },
  }
}

async function startTestServer() {
  const requestedThumbnails = new Set()
  const cacheRoot = join(WEB_ROOT, 'node_modules', '.vite-test-cache')
  mkdirSync(cacheRoot, { recursive: true })
  const cacheDir = mkdtempSync(join(cacheRoot, 'gallery-'))
  const server = await createServer({
    configFile: false,
    root: WEB_ROOT,
    cacheDir,
    logLevel: 'silent',
    optimizeDeps: { noDiscovery: true, include: ['vue'] },
    server: { host: '127.0.0.1', port: 0 },
    plugins: [vue(), browserHarnessPlugin(requestedThumbnails)],
  })
  await server.listen()
  return {
    server,
    requestedThumbnails,
    async close() {
      await server.close()
      rmSync(cacheDir, { recursive: true, force: true })
    },
  }
}

async function openGallery(page, server) {
  const diagnostics = []
  page.__diagnostics = diagnostics
  page.on('console', (message) => diagnostics.push(`console.${message.type()}: ${message.text()}`))
  page.on('pageerror', (error) => diagnostics.push(`pageerror: ${error.stack || error.message}`))
  const url = new URL(TEST_PATH, server.resolvedUrls.local[0]).href
  await page.goto(url, { waitUntil: 'domcontentloaded' })
  try {
    await page.locator('.game-card').first().waitFor({ timeout: 8000 })
  } catch (error) {
    const body = await page.locator('body').innerHTML().catch(() => '<body unavailable>')
    throw new Error(`${error.message}\n${diagnostics.join('\n')}\nbody: ${body}`)
  }
}

function seconds(value) {
  const first = value.split(',')[0].trim()
  if (first.endsWith('ms')) return Number.parseFloat(first) / 1000
  return Number.parseFloat(first) || 0
}

test('desktop renders server-paginated cards (620 total) with load-more and stable lazy 4:3 frames', async (t) => {
  const { server, requestedThumbnails, close } = await startTestServer()
  t.after(close)
  const browser = await launchChromium()
  t.after(() => browser.close())
  const page = await browser.newPage({ viewport: { width: 1440, height: 900 } })
  await openGallery(page, server)

  const cards = page.locator('.game-card')
  assert.equal(await cards.count(), 24)
  assert.match(await page.locator('[data-testid="gallery-count"]').textContent() || '', /24\s*\/\s*620/)
  const localizedCard = page.locator('.game-card[data-rom-id="1"]')
  assert.equal(await localizedCard.locator('.game-title').textContent(), '拳皇 97（NGM-2320）')
  assert.equal(
    await localizedCard.locator('.game-title-en').textContent(),
    "The King of Fighters '97 (NGM-2320)",
  )
  const subtitleLayout = await localizedCard.locator('.game-title-en').evaluate((element) => {
    const card = element.closest('.game-card').getBoundingClientRect()
    const bounds = element.getBoundingClientRect()
    const lineHeight = Number.parseFloat(getComputedStyle(element).lineHeight)
    return {
      contained: bounds.left >= card.left && bounds.right <= card.right,
      singleLine: bounds.height < lineHeight * 1.6,
      verticallyClipped: element.scrollHeight > element.clientHeight + 1,
    }
  })
  assert.equal(subtitleLayout.contained, true)
  assert.equal(subtitleLayout.singleLine, true)
  assert.equal(subtitleLayout.verticallyClipped, false)
  const imageAttributes = await page.locator('.game-card img').evaluateAll((images) => (
    images.map((image) => ({ loading: image.loading, decoding: image.decoding }))
  ))
  assert.equal(imageAttributes.length, 24)
  assert.ok(imageAttributes.every(({ loading, decoding }) => loading === 'lazy' && decoding === 'async'))

  const layout = await page.locator('.game-card').evaluateAll((elements) => {
    const firstTwenty = elements.slice(0, 20)
    const columns = new Set(firstTwenty.map((element) => Math.round(element.getBoundingClientRect().left)))
    return {
      columns: columns.size,
      frames: firstTwenty.map((element) => {
        const frame = element.querySelector('.thumbnail-frame')
        const image = frame.querySelector('img')
        const bounds = frame.getBoundingClientRect()
        return {
          width: bounds.width,
          height: bounds.height,
          aspectRatio: getComputedStyle(frame).aspectRatio,
          objectFit: getComputedStyle(image).objectFit,
        }
      }),
    }
  })
  assert.ok(layout.columns >= 4, `expected a multi-column desktop grid, got ${layout.columns} columns`)
  for (const frame of layout.frames) {
    assert.equal(frame.aspectRatio, '4 / 3')
    assert.ok(Math.abs((frame.width / frame.height) - (4 / 3)) < 0.02)
    assert.equal(frame.objectFit, 'contain')
  }

  await page.waitForTimeout(250)
  assert.ok(requestedThumbnails.size > 0)
  assert.ok(
    requestedThumbnails.size < CARD_COUNT,
    `native lazy loading fetched all ${CARD_COUNT} thumbnails immediately`,
  )

  const loadMoreBtn = page.locator('[data-testid="load-more-btn"]')
  assert.equal(await loadMoreBtn.isVisible(), true)
  assert.match(await loadMoreBtn.textContent() || '', /596/)
  // Scrolling the sentinel/load-more bar into view triggers IntersectionObserver pagination.
  await loadMoreBtn.scrollIntoViewIfNeeded()
  try {
    await page.waitForFunction(() => document.querySelectorAll('.game-card').length === 48, null, { timeout: 5000 })
  } catch (err) {
    const snap = await page.evaluate(() => ({
      cards: document.querySelectorAll('.game-card').length,
      countText: document.querySelector('[data-testid="gallery-count"]')?.textContent || '',
      hasMoreBtn: Boolean(document.querySelector('[data-testid="load-more-btn"]')),
      loadMoreErr: document.querySelector('.load-more-error')?.textContent || '',
    }))
    throw new Error(`${err.message} snap=${JSON.stringify(snap)}`)
  }
  assert.match(await page.locator('[data-testid="gallery-count"]').textContent() || '', /48\s*\/\s*620/)
})

test('keyboard focus is visible, activates direct play, and reduced motion is respected', async (t) => {
  const { server, close } = await startTestServer()
  t.after(close)
  const browser = await launchChromium()
  t.after(() => browser.close())
  const page = await browser.newPage({ viewport: { width: 1024, height: 768 } })
  await page.emulateMedia({ reducedMotion: 'reduce' })
  await openGallery(page, server)

  for (let index = 0; index < 30; index += 1) {
    await page.keyboard.press('Tab')
    if (await page.evaluate(() => document.activeElement?.classList.contains('game-card'))) break
  }
  assert.equal(await page.evaluate(() => document.activeElement?.classList.contains('game-card')), true)

  const focusStyle = await page.evaluate(() => {
    const style = getComputedStyle(document.activeElement)
    return {
      outlineStyle: style.outlineStyle,
      outlineWidth: style.outlineWidth,
      boxShadow: style.boxShadow,
      transitionDuration: style.transitionDuration,
      scrollBehavior: getComputedStyle(document.documentElement).scrollBehavior,
    }
  })
  assert.ok(
    focusStyle.outlineStyle !== 'none' || focusStyle.boxShadow !== 'none',
    'focused cards need a visible focus treatment',
  )
  assert.ok(focusStyle.outlineWidth !== '0px' || focusStyle.boxShadow !== 'none')
  assert.ok(seconds(focusStyle.transitionDuration) <= 0.001)
  assert.equal(focusStyle.scrollBehavior, 'auto')

  await page.keyboard.press('Enter')
  assert.equal(await page.evaluate(() => window.__galleryRoute), '/play/1')

  await page.locator('.game-card[data-rom-id="2"]').focus()
  await page.keyboard.press('Space')
  assert.equal(await page.evaluate(() => window.__galleryRoute), '/play/2')
})

test('browser search and advanced core/variant filters operate with server pagination', async (t) => {
  const { server, close } = await startTestServer()
  t.after(close)
  const browser = await launchChromium()
  t.after(() => browser.close())
  const page = await browser.newPage({ viewport: { width: 1280, height: 800 } })
  await openGallery(page, server)

  const search = page.locator('input[aria-label="搜索游戏"]')
  const assertSearchTotal = async (term, total, expectedCards = Math.min(24, total)) => {
    await search.fill(term)
    try {
      await page.waitForFunction(
        ({ expectedTotal, expectedLen }) => {
          const text = document.querySelector('[data-testid="gallery-count"]')?.textContent || ''
          return document.querySelectorAll('.game-card').length === expectedLen
            && new RegExp(`/\\s*${expectedTotal}\\b`).test(text)
        },
        { expectedTotal: total, expectedLen: expectedCards },
        { timeout: 5000 },
      )
    } catch (err) {
      const snap = await page.evaluate(() => ({
        countText: document.querySelector('[data-testid="gallery-count"]')?.textContent || '',
        cards: document.querySelectorAll('.game-card').length,
        searchVal: document.querySelector('input[aria-label="搜索游戏"]')?.value || '',
        route: window.__galleryRoute,
        bodyErr: document.querySelector('[data-testid="gallery-error"]')?.textContent || '',
      }))
      throw new Error(`${err.message} (term=${term}, expected=${expectedCards}/${total}, snap=${JSON.stringify(snap)}, diag=${JSON.stringify(page.__diagnostics)})`)
    }
    assert.equal(await page.locator('.game-card').count(), expectedCards, `search: ${term}`)
  }

  await assertSearchTotal('bulk_620', 1)
  assert.equal(await page.locator('.game-card').getAttribute('data-rom-id'), '620')
  await assertSearchTotal('超级街机收藏版', 62, 24)
  await assertSearchTotal('Revision 619', 1)
  await assertSearchTotal('mame2003_plus', 310, 24)
  await assertSearchTotal('Neo Geo MVS', 310, 24)
  await assertSearchTotal('arcade', CARD_COUNT, 24)
  await assertSearchTotal('hack', 207, 24)
  await assertSearchTotal('拳皇 97', 1)
  await assertSearchTotal('拳皇97', 1)
  await assertSearchTotal('kof97', 1)
  await assertSearchTotal("The King of Fighters '97", 1)

  await search.fill('')
  await page.waitForFunction(() => (
    document.querySelector('[data-testid="gallery-count"]')?.textContent?.includes('620')
  ))
  await page.locator('[data-testid="advanced-filters-toggle"]').click()
  await page.locator('[data-testid="core-filter"]').selectOption('mame2003_plus')
  await page.waitForFunction(() => (
    document.querySelector('[data-testid="gallery-count"]')?.textContent?.includes('310')
  ))
  await page.locator('[data-testid="core-filter"]').selectOption('all')
  await page.waitForFunction(() => (
    document.querySelector('[data-testid="gallery-count"]')?.textContent?.includes('620')
  ))
  // The variant filter applies to loaded cards (first page: 8 hack, 4 clone). The shortened list can
  // bring the infinite-scroll sentinel into view and append more matches, so only a lower bound holds.
  for (const [variant, firstPageMatches] of [['hack', 8], ['clone', 4]]) {
    await page.locator('[data-testid="variant-filter"]').selectOption(variant)
    await page.waitForFunction(({ badge, minimum }) => {
      const cards = [...document.querySelectorAll('.game-card')]
      return cards.length >= minimum && cards.every((card) => card.querySelector(badge))
    }, { badge: `.variant-${variant}`, minimum: firstPageMatches })
  }
})

test('phone layouts show two contained columns without overflow and a full game row on the first screen', async (t) => {
  const { server, close } = await startTestServer()
  t.after(close)
  const browser = await launchChromium()
  t.after(() => browser.close())
  const page = await browser.newPage({ viewport: { width: 375, height: 667 } })
  await openGallery(page, server)
  const firstRowBottom = await page.locator('.game-card').first().evaluate((card) => card.getBoundingClientRect().bottom)
  assert.ok(firstRowBottom <= 667, `first game row ends at ${firstRowBottom}px on a 667px tall phone`)

  for (const width of [360, 320]) {
    await page.setViewportSize({ width, height: 780 })
    await page.waitForTimeout(20)
    const layout = await page.evaluate(() => {
      const cards = [...document.querySelectorAll('.game-card')].slice(0, 20)
      const first = cards[0].getBoundingClientRect()
      const second = cards[1].getBoundingClientRect()
      const contained = cards.every((card) => {
        const cardBounds = card.getBoundingClientRect()
        return [...card.querySelectorAll('.game-title, .game-title-en, .game-metadata, .thumbnail-frame')].every((child) => {
          const bounds = child.getBoundingClientRect()
          return bounds.left >= cardBounds.left - 0.5 && bounds.right <= cardBounds.right + 0.5
        })
      })
      return {
        clientWidth: document.documentElement.clientWidth,
        scrollWidth: document.documentElement.scrollWidth,
        cardWidth: first.width,
        twoColumns: Math.abs(first.top - second.top) < 1 && second.left >= first.right,
        contained,
        searchWidth: document.querySelector('.search-box').getBoundingClientRect().width,
        filterWidths: [...document.querySelectorAll('.filter-control')]
          .map((element) => element.getBoundingClientRect().width),
      }
    })

    assert.equal(layout.clientWidth, width)
    assert.equal(layout.scrollWidth, layout.clientWidth)
    assert.equal(layout.twoColumns, true)
    assert.equal(layout.contained, true)
    assert.ok(layout.cardWidth <= width - 24)
    assert.ok(layout.searchWidth <= width - 24)
    assert.ok(layout.filterWidths.every((filterWidth) => filterWidth <= width - 24))
  }
})
