import { existsSync, readdirSync } from 'node:fs'
import { homedir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { chromium } from 'playwright-core'

export const WEB_ROOT = fileURLToPath(new URL('../../..', import.meta.url))

function candidateCacheRoots() {
  const roots = []
  if (process.env.PLAYWRIGHT_BROWSERS_PATH && process.env.PLAYWRIGHT_BROWSERS_PATH !== '0') {
    roots.push(process.env.PLAYWRIGHT_BROWSERS_PATH)
  }
  if (process.platform === 'win32') {
    const localAppData = process.env.LOCALAPPDATA || join(homedir(), 'AppData', 'Local')
    roots.push(join(localAppData, 'ms-playwright'))
  } else if (process.platform === 'darwin') {
    roots.push(join(homedir(), 'Library', 'Caches', 'ms-playwright'))
  } else {
    roots.push(join(process.env.XDG_CACHE_HOME || join(homedir(), '.cache'), 'ms-playwright'))
  }
  return roots
}

function scanCachedChromium() {
  const relativeCandidates = process.platform === 'win32'
    ? [
        join('chrome-headless-shell-win64', 'chrome-headless-shell.exe'),
        join('chrome-win64', 'chrome.exe'),
        join('chrome-win', 'chrome.exe'),
      ]
    : process.platform === 'darwin'
    ? [
        join('chrome-headless-shell-mac-arm64', 'chrome-headless-shell'),
        join('chrome-headless-shell-mac-x64', 'chrome-headless-shell'),
        join('chrome-mac-arm64', 'Google Chrome for Testing.app', 'Contents', 'MacOS', 'Google Chrome for Testing'),
        join('chrome-mac', 'Chromium.app', 'Contents', 'MacOS', 'Chromium'),
      ]
    : [
        join('chrome-headless-shell-linux64', 'chrome-headless-shell'),
        join('chrome-linux64', 'chrome'),
        join('chrome-linux', 'chrome'),
      ]

  for (const root of candidateCacheRoots()) {
    if (!existsSync(root)) continue
    let dirs = []
    try {
      dirs = readdirSync(root, { withFileTypes: true })
        .filter((d) => d.isDirectory() && /^chromium(?:_headless_shell)?-\d+$/.test(d.name))
        .map((d) => d.name)
        .sort((a, b) => b.localeCompare(a, undefined, { numeric: true }))
    } catch {
      continue
    }
    for (const dir of dirs) {
      for (const rel of relativeCandidates) {
        const candidate = join(root, dir, rel)
        if (existsSync(candidate)) return candidate
      }
    }
  }
  return null
}

export function resolveChromiumExecutable() {
  const envPath = process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH
  if (envPath && existsSync(envPath)) return envPath

  try {
    const defaultPath = chromium.executablePath()
    if (defaultPath && existsSync(defaultPath)) return defaultPath
  } catch {}

  return scanCachedChromium() || scanSystemBrowser()
}

function scanSystemBrowser() {
  const candidates = process.platform === 'win32'
    ? [
        'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe',
        'C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe',
        'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe',
      ]
    : process.platform === 'darwin'
    ? [
        '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
        '/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge',
      ]
    : [
        '/usr/bin/chromium',
        '/usr/bin/chromium-browser',
        '/usr/bin/google-chrome',
        '/usr/bin/microsoft-edge',
      ]
  return candidates.find((p) => existsSync(p)) || null
}

export async function launchChromium(options = {}) {
  const executablePath = resolveChromiumExecutable()
  return chromium.launch({
    headless: true,
    ...(executablePath ? { executablePath } : {}),
    ...options,
  })
}
