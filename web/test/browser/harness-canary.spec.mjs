import assert from 'node:assert/strict'
import { existsSync } from 'node:fs'
import { createRequire } from 'node:module'
import test from 'node:test'
import { chromium } from 'playwright-core'
import { resolveChromiumExecutable } from './helpers/chromium.mjs'

const require = createRequire(import.meta.url)
const { version } = require('playwright-core/package.json')

test('browser harness discovers the pinned Playwright core and local Chromium binary offline', () => {
  assert.equal(version, '1.58.2')
  assert.equal(typeof chromium.launch, 'function')
  const executable = resolveChromiumExecutable()
  assert.ok(executable && existsSync(executable), `expected local Chromium binary, got ${executable}`)
})
