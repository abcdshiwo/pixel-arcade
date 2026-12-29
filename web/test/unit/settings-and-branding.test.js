import assert from 'node:assert/strict'
import { readdirSync, readFileSync, statSync } from 'node:fs'
import { join, resolve } from 'node:path'
import test from 'node:test'

import { DEFAULTS, normalizeSettings } from '../../src/composables/useSettings.js'

const WEB_ROOT = resolve(import.meta.dirname, '../..')

function collectFiles(dir, out = []) {
  for (const entry of readdirSync(dir)) {
    if (entry === 'node_modules' || entry === 'dist') continue
    const full = join(dir, entry)
    const st = statSync(full)
    if (st.isDirectory()) collectFiles(full, out)
    else out.push(full)
  }
  return out
}

test('useSettings defaults to Pixel Arcade branding and normalizes registrationEnabled & defaultUserQuotaBytes', () => {
  assert.equal(DEFAULTS.siteTitle, '像素游戏厅')
  assert.equal(DEFAULTS.siteSubtitle, 'Pixel Arcade 在线怀旧游戏厅')
  assert.equal(DEFAULTS.registrationEnabled, true)
  assert.equal(DEFAULTS.defaultUserQuotaBytes, 0)

  const fromStrings = normalizeSettings({
    registrationEnabled: '0',
    defaultUserQuotaBytes: '536870912',
    netplayEnabled: '0',
    guestPlayEnabled: '1',
    allowUserPublicUpload: '1',
  })
  assert.equal(fromStrings.registrationEnabled, false)
  assert.equal(fromStrings.defaultUserQuotaBytes, 536870912)
  assert.equal(fromStrings.netplayEnabled, false)
  assert.equal(fromStrings.guestPlayEnabled, true)
  assert.equal(fromStrings.allowUserPublicUpload, true)

  const fromBools = normalizeSettings({
    registrationEnabled: true,
    defaultUserQuotaBytes: 0,
  })
  assert.equal(fromBools.registrationEnabled, true)
  assert.equal(fromBools.defaultUserQuotaBytes, 0)

  const invalidQuota = normalizeSettings({
    registrationEnabled: '1',
    defaultUserQuotaBytes: -100,
  })
  assert.equal(invalidQuota.registrationEnabled, true)
  assert.equal(invalidQuota.defaultUserQuotaBytes, 0)
})

test('web package contains zero legacy Childhood Arcade or YiZe branding and proxies /api via VITE_API_PROXY', () => {
  const indexHtml = readFileSync(join(WEB_ROOT, 'index.html'), 'utf8')
  assert.match(indexHtml, /<title>像素游戏厅 · Pixel Arcade<\/title>/)

  const blobCache = readFileSync(join(WEB_ROOT, 'src/composables/useBlobCache.js'), 'utf8')
  assert.match(blobCache, /const DB_NAME = 'pixel-arcade'/)

  const viteConfig = readFileSync(join(WEB_ROOT, 'vite.config.js'), 'utf8')
  assert.match(viteConfig, /process\.env\.VITE_API_PROXY \|\| 'http:\/\/127\.0\.0\.1:3000'/)
  assert.match(viteConfig, /changeOrigin:\s*true/)
  assert.match(viteConfig, /ws:\s*true/)

  const pkg = JSON.parse(readFileSync(join(WEB_ROOT, 'package.json'), 'utf8'))
  assert.equal(pkg.name, 'pixel-arcade-web')
  assert.equal(pkg.version, '1.0.0')
  for (const forbidden of [
    'hono',
    '@hono/node-server',
    '@hono/node-ws',
    'better-sqlite3',
    'bcryptjs',
    'drizzle-orm',
    'drizzle-kit',
  ]) {
    assert.equal(pkg.dependencies?.[forbidden], undefined, `unexpected dependency ${forbidden}`)
    assert.equal(pkg.devDependencies?.[forbidden], undefined, `unexpected devDependency ${forbidden}`)
  }

  const srcFiles = collectFiles(join(WEB_ROOT, 'src'))
  for (const filePath of srcFiles) {
    if (filePath.endsWith('arcade-title-catalog.js')) continue
    const content = readFileSync(filePath, 'utf8')
    assert.doesNotMatch(content, /童年游戏厅/, `legacy Chinese brand found in ${filePath}`)
    assert.doesNotMatch(content, /childhood-arcade/i, `legacy English slug found in ${filePath}`)
    assert.doesNotMatch(content, /YiZe/i, `legacy author string found in ${filePath}`)
  }
})
