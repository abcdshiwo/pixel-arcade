import { encode, renderSVG } from 'uqr'

// Minimal valid 1x1 transparent PNG fallback for headless/mock DOM environments
// where neither canvas.toBlob nor canvas.toDataURL produces image bytes.
const FALLBACK_PNG_BYTES = new Uint8Array([
  0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a,
  0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
  0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01,
  0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
  0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41,
  0x54, 0x78, 0x9c, 0x63, 0x00, 0x01, 0x00, 0x00,
  0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00,
  0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
  0x42, 0x60, 0x82,
])

export function buildShareUrl({ origin, mode = 'room', roomCode = '', romId = '' } = {}) {
  const baseOrigin = String(
    origin ?? (typeof window !== 'undefined' ? window.location?.origin : '') ?? '',
  ).replace(/\/+$/, '')
  const cleanCode = String(roomCode ?? '').trim().toUpperCase()
  if (mode === 'room' && cleanCode) {
    return `${baseOrigin}/join/${encodeURIComponent(cleanCode)}`
  }
  return `${baseOrigin}/play/${encodeURIComponent(String(romId ?? ''))}`
}

export function buildShareSlogan({
  mode = 'room',
  gameTitle = '',
  roomCode = '',
  hasPassword = false,
  shareUrl = '',
  siteTitle = '像素游戏厅',
} = {}) {
  const resolvedSiteTitle = String(siteTitle || '').trim() || '像素游戏厅'
  const cleanTitle = String(gameTitle || '').trim()
  const cleanCode = String(roomCode || '').trim().toUpperCase()

  if (mode === 'room') {
    return `【${resolvedSiteTitle}】我正在玩《${cleanTitle || '经典游戏'}》，来当 2P 一起玩！点链接免装客户端直接进房：${shareUrl} （房间码：${cleanCode}${hasPassword ? '，私聊拿密码' : ''}）`
  }
  return `【${resolvedSiteTitle}】一起来玩童年经典《${cleanTitle || '怀旧游戏'}》，打开浏览器就能直接玩：${shareUrl}`
}

export function generateQrSvg(url) {
  const target = String(url || '').trim() || 'https://pixel-arcade.local'
  return renderSVG(target, { ecc: 'M', border: 2 })
}

function roundedRectPath(ctx, x, y, w, h, r) {
  const radius = Math.max(0, Math.min(r, w / 2, h / 2))
  ctx.beginPath()
  ctx.moveTo(x + radius, y)
  ctx.arcTo(x + w, y, x + w, y + h, radius)
  ctx.arcTo(x + w, y + h, x, y + h, radius)
  ctx.arcTo(x, y + h, x, y, radius)
  ctx.arcTo(x, y, x + w, y, radius)
  ctx.closePath()
}

function hexToRgba(hex, alpha = 1) {
  const clean = String(hex || '').replace('#', '').trim()
  if (/^[0-9a-fA-F]{6}$/.test(clean)) {
    const r = parseInt(clean.slice(0, 2), 16)
    const g = parseInt(clean.slice(2, 4), 16)
    const b = parseInt(clean.slice(4, 6), 16)
    return `rgba(${r}, ${g}, ${b}, ${alpha})`
  }
  return `rgba(99, 102, 241, ${alpha})`
}

function truncateText(ctx, text, maxWidth) {
  const str = String(text || '')
  if (!str) return ''
  if (typeof ctx.measureText !== 'function') return str.slice(0, 22)
  if (ctx.measureText(str).width <= maxWidth) return str
  let out = str
  while (out.length > 1 && ctx.measureText(`${out}…`).width > maxWidth) {
    out = out.slice(0, -1)
  }
  return `${out}…`
}

function wrapTwoLines(ctx, text, maxWidth) {
  const str = String(text || '').trim()
  if (!str) return ['']
  if (typeof ctx.measureText !== 'function') {
    return str.length > 14 ? [str.slice(0, 14), `${str.slice(14, 27)}`] : [str]
  }
  if (ctx.measureText(str).width <= maxWidth) return [str]
  let splitIdx = 1
  while (splitIdx < str.length && ctx.measureText(str.slice(0, splitIdx + 1)).width <= maxWidth) {
    splitIdx += 1
  }
  const line1 = str.slice(0, splitIdx)
  const line2 = truncateText(ctx, str.slice(splitIdx).trim(), maxWidth)
  return line2 ? [line1, line2] : [line1]
}

function loadImageWithTimeout(src, timeoutMs = 800) {
  return new Promise((resolve) => {
    if (typeof Image === 'undefined' || !src) {
      resolve(null)
      return
    }
    let settled = false
    const img = new Image()
    const finish = (result) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      resolve(result)
    }
    const timer = setTimeout(() => finish(null), timeoutMs)
    img.crossOrigin = 'anonymous'
    img.onload = () => finish(img)
    img.onerror = () => finish(null)
    try {
      img.src = src
    } catch {
      finish(null)
    }
  })
}

async function resolveCoverDrawable(source) {
  if (!source) return null
  if (typeof Blob !== 'undefined' && source instanceof Blob) {
    if (typeof URL === 'undefined' || typeof URL.createObjectURL !== 'function') return null
    let objectUrl = ''
    try {
      objectUrl = URL.createObjectURL(source)
      return await loadImageWithTimeout(objectUrl)
    } catch {
      return null
    } finally {
      if (objectUrl && typeof URL.revokeObjectURL === 'function') {
        try { URL.revokeObjectURL(objectUrl) } catch {}
      }
    }
  }
  if (typeof source === 'string') {
    const trimmed = source.trim()
    if (!trimmed) return null
    return await loadImageWithTimeout(trimmed)
  }
  if (typeof source === 'object' && (Number(source.width) > 0 || Number(source.naturalWidth) > 0)) {
    return source
  }
  return null
}

function drawCoverPanel(ctx, drawable, { x, y, w, h, platformLabel, platformColor, gameTitle }) {
  ctx.save()
  roundedRectPath(ctx, x, y, w, h, 18)
  ctx.fillStyle = '#0B1120'
  ctx.fill()
  ctx.clip()

  const imgW = Number(drawable?.naturalWidth || drawable?.videoWidth || drawable?.width || 0)
  const imgH = Number(drawable?.naturalHeight || drawable?.videoHeight || drawable?.height || 0)

  let drawn = false
  if (drawable && imgW > 0 && imgH > 0 && typeof ctx.drawImage === 'function') {
    try {
      const scale = Math.max(w / imgW, h / imgH)
      const drawW = imgW * scale
      const drawH = imgH * scale
      const dx = x + (w - drawW) / 2
      const dy = y + (h - drawH) / 2
      ctx.drawImage(drawable, dx, dy, drawW, drawH)
      drawn = true
    } catch {
      drawn = false
    }
  }

  if (!drawn) {
    // Stylized arcade CRT screen fallback
    if (typeof ctx.createLinearGradient === 'function') {
      const grad = ctx.createLinearGradient(x, y, x + w, y + h)
      grad.addColorStop(0, '#0F172A')
      grad.addColorStop(0.5, hexToRgba(platformColor, 0.28))
      grad.addColorStop(1, '#090D16')
      ctx.fillStyle = grad
    } else {
      ctx.fillStyle = '#111827'
    }
    ctx.fillRect(x, y, w, h)

    // CRT scanlines
    ctx.fillStyle = 'rgba(255, 255, 255, 0.035)'
    for (let sy = y; sy < y + h; sy += 6) {
      ctx.fillRect(x, sy, w, 2)
    }

    // Stylized pixel D-pad & arcade buttons motif
    const cx = x + w / 2
    const cy = y + h / 2 - 22
    ctx.fillStyle = hexToRgba(platformColor, 0.22)
    roundedRectPath(ctx, cx - 64, cy - 44, 128, 88, 16)
    ctx.fill()

    // D-pad cross
    ctx.fillStyle = '#E2E8F0'
    ctx.fillRect(cx - 42, cy - 6, 30, 12)
    ctx.fillRect(cx - 33, cy - 15, 12, 30)

    // A / B arcade buttons
    ctx.fillStyle = platformColor || '#6366F1'
    ctx.beginPath()
    ctx.arc(cx + 18, cy + 6, 8, 0, Math.PI * 2)
    ctx.fill()
    ctx.fillStyle = '#22D3EE'
    ctx.beginPath()
    ctx.arc(cx + 38, cy - 6, 8, 0, Math.PI * 2)
    ctx.fill()

    ctx.fillStyle = '#94A3B8'
    ctx.font = '600 14px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace'
    ctx.textAlign = 'center'
    ctx.fillText(String(platformLabel || 'ARCADE').toUpperCase(), cx, cy + 72)

    ctx.fillStyle = '#F8FAFC'
    ctx.font = '700 18px "PingFang SC", "Microsoft YaHei", system-ui, sans-serif'
    ctx.fillText(truncateText(ctx, gameTitle || '像素游戏厅', w - 36), cx, cy + 102)
    ctx.textAlign = 'left'
  }

  ctx.restore()

  // Crisp inner border around cover frame
  ctx.save()
  roundedRectPath(ctx, x, y, w, h, 18)
  ctx.strokeStyle = 'rgba(148, 163, 184, 0.24)'
  ctx.lineWidth = 1.5
  ctx.stroke()
  ctx.restore()
}

function drawPill(ctx, { x, y, text, bgColor, textColor, borderColor = null }) {
  ctx.save()
  ctx.font = '600 14px "PingFang SC", "Microsoft YaHei", system-ui, sans-serif'
  const textW = typeof ctx.measureText === 'function' ? ctx.measureText(text).width : text.length * 14
  const pillW = Math.ceil(textW + 24)
  const pillH = 28
  roundedRectPath(ctx, x, y, pillW, pillH, 14)
  ctx.fillStyle = bgColor
  ctx.fill()
  if (borderColor) {
    ctx.strokeStyle = borderColor
    ctx.lineWidth = 1
    ctx.stroke()
  }
  ctx.fillStyle = textColor
  ctx.textBaseline = 'middle'
  ctx.fillText(text, x + 12, y + pillH / 2 + 0.5)
  ctx.restore()
  return pillW
}

function dataUrlToBlob(dataUrl) {
  const parts = String(dataUrl || '').split(',')
  if (parts.length < 2) return null
  const mimeMatch = parts[0].match(/:(.*?);/)
  const mime = mimeMatch ? mimeMatch[1] : 'image/png'
  const isBase64 = parts[0].includes(';base64')
  if (!isBase64) {
    return new Blob([decodeURIComponent(parts[1])], { type: mime })
  }
  const binary = typeof atob === 'function'
    ? atob(parts[1])
    : Buffer.from(parts[1], 'base64').toString('binary')
  const bytes = new Uint8Array(binary.length)
  for (let i = 0; i < binary.length; i += 1) {
    bytes[i] = binary.charCodeAt(i)
  }
  return new Blob([bytes], { type: mime })
}

async function exportCanvasPngBlob(canvas) {
  if (canvas && typeof canvas.toBlob === 'function') {
    const blob = await new Promise((resolve) => {
      let settled = false
      const finish = (val) => {
        if (settled) return
        settled = true
        clearTimeout(timer)
        resolve(val || null)
      }
      const timer = setTimeout(() => finish(null), 300)
      try {
        canvas.toBlob((b) => finish(b), 'image/png')
      } catch {
        finish(null)
      }
    })
    if (blob instanceof Blob && blob.size > 0) return blob
  }

  if (canvas && typeof canvas.toDataURL === 'function') {
    try {
      const dataUrl = canvas.toDataURL('image/png')
      if (typeof dataUrl === 'string' && dataUrl.startsWith('data:image/')) {
        const blob = dataUrlToBlob(dataUrl)
        if (blob && blob.size > 0) return blob
      }
    } catch {}
  }

  return new Blob([FALLBACK_PNG_BYTES], { type: 'image/png' })
}

export async function renderShareCardPngBlob({
  mode = 'room',
  siteTitle = '像素游戏厅',
  gameTitle = '',
  gameTitleEn = '',
  platformLabel = 'ARCADE',
  platformColor = '#6366F1',
  roomCode = '',
  hostUsername = '',
  hasVacantP2 = true,
  hasPassword = false,
  shareUrl = '',
  coverImageSource = null,
} = {}) {
  const WIDTH = 960
  const HEIGHT = 540
  const resolvedSiteTitle = String(siteTitle || '').trim() || '像素游戏厅'
  const resolvedTitle = String(gameTitle || '').trim() || (mode === 'room' ? '经典游戏' : '怀旧游戏')
  const cleanCode = String(roomCode || '').trim().toUpperCase()
  const resolvedUrl = String(shareUrl || '').trim() || buildShareUrl({ mode, roomCode: cleanCode })
  const qr = encode(resolvedUrl, { ecc: 'M', border: 2 })

  if (typeof document === 'undefined') {
    return new Blob([FALLBACK_PNG_BYTES], { type: 'image/png' })
  }

  const canvas = document.createElement('canvas')
  canvas.width = WIDTH
  canvas.height = HEIGHT
  const ctx = typeof canvas.getContext === 'function' ? canvas.getContext('2d') : null

  if (ctx) {
    // 1. Dark-slate gradient background
    if (typeof ctx.createLinearGradient === 'function') {
      const bg = ctx.createLinearGradient(0, 0, WIDTH, HEIGHT)
      bg.addColorStop(0, '#090D16')
      bg.addColorStop(0.55, '#111827')
      bg.addColorStop(1, '#0B1324')
      ctx.fillStyle = bg
    } else {
      ctx.fillStyle = '#0F172A'
    }
    ctx.fillRect(0, 0, WIDTH, HEIGHT)

    // Subtle pixel grid backdrop
    ctx.fillStyle = 'rgba(148, 163, 184, 0.03)'
    for (let gx = 0; gx < WIDTH; gx += 32) {
      ctx.fillRect(gx, 0, 1, HEIGHT)
    }
    for (let gy = 0; gy < HEIGHT; gy += 32) {
      ctx.fillRect(0, gy, WIDTH, 1)
    }

    // Soft ambient accent glow
    if (typeof ctx.createRadialGradient === 'function') {
      const glow = ctx.createRadialGradient(220, 90, 10, 220, 90, 360)
      glow.addColorStop(0, hexToRgba(platformColor, 0.22))
      glow.addColorStop(1, 'rgba(15, 23, 42, 0)')
      ctx.fillStyle = glow
      ctx.fillRect(0, 0, WIDTH, HEIGHT)
    }

    // 2. Glowing top accent bar
    if (typeof ctx.createLinearGradient === 'function') {
      const bar = ctx.createLinearGradient(0, 0, WIDTH, 0)
      bar.addColorStop(0, platformColor || '#6366F1')
      bar.addColorStop(0.5, '#6366F1')
      bar.addColorStop(1, '#22D3EE')
      ctx.fillStyle = bar
    } else {
      ctx.fillStyle = platformColor || '#6366F1'
    }
    ctx.fillRect(0, 0, WIDTH, 6)

    // 3. Cover / live screenshot on left
    const coverDrawable = await resolveCoverDrawable(coverImageSource)
    drawCoverPanel(ctx, coverDrawable, {
      x: 42,
      y: 52,
      w: 276,
      h: 436,
      platformLabel,
      platformColor,
      gameTitle: resolvedTitle,
    })

    // 4. Center metadata section
    const infoX = 348
    const infoMaxW = 346

    // Header tag
    ctx.fillStyle = '#818CF8'
    ctx.font = '600 15px "PingFang SC", "Microsoft YaHei", system-ui, sans-serif'
    const headerTag = mode === 'room' ? '联机邀请卡 · 一起来玩' : '游戏分享卡'
    ctx.fillText(`${headerTag}  ·  ${resolvedSiteTitle}`, infoX, 74)

    // Badges row: platform + co-op status (+ password)
    let pillX = infoX
    const pWidth = drawPill(ctx, {
      x: pillX,
      y: 96,
      text: String(platformLabel || 'ARCADE').toUpperCase(),
      bgColor: hexToRgba(platformColor, 0.2),
      textColor: '#E2E8F0',
      borderColor: hexToRgba(platformColor, 0.45),
    })
    pillX += pWidth + 8

    if (mode === 'room') {
      const statusLabel = hasVacantP2 ? '缺 2P · 来一起玩' : '可围观'
      const sWidth = drawPill(ctx, {
        x: pillX,
        y: 96,
        text: statusLabel,
        bgColor: hasVacantP2 ? 'rgba(16, 185, 129, 0.18)' : 'rgba(96, 165, 250, 0.18)',
        textColor: hasVacantP2 ? '#34D399' : '#93C5FD',
        borderColor: hasVacantP2 ? 'rgba(52, 211, 153, 0.36)' : 'rgba(147, 197, 253, 0.36)',
      })
      pillX += sWidth + 8

      if (hasPassword) {
        drawPill(ctx, {
          x: pillX,
          y: 96,
          text: '需密码',
          bgColor: 'rgba(245, 158, 11, 0.18)',
          textColor: '#FBBF24',
          borderColor: 'rgba(251, 191, 36, 0.36)',
        })
      }
    } else {
      drawPill(ctx, {
        x: pillX,
        y: 96,
        text: '免装客户端 · 即点即玩',
        bgColor: 'rgba(99, 102, 241, 0.18)',
        textColor: '#A5B4FC',
        borderColor: 'rgba(129, 140, 248, 0.36)',
      })
    }

    // Game title (up to 2 lines)
    ctx.fillStyle = '#F8FAFC'
    ctx.font = '700 32px "PingFang SC", "Microsoft YaHei", system-ui, sans-serif'
    const titleLines = wrapTwoLines(ctx, resolvedTitle, infoMaxW)
    let cursorY = 172
    for (const line of titleLines) {
      ctx.fillText(line, infoX, cursorY)
      cursorY += 42
    }

    // Optional English title
    const cleanEn = String(gameTitleEn || '').trim()
    if (cleanEn && cleanEn !== resolvedTitle) {
      ctx.fillStyle = '#94A3B8'
      ctx.font = '500 15px system-ui, -apple-system, sans-serif'
      ctx.fillText(truncateText(ctx, cleanEn, infoMaxW), infoX, cursorY - 10)
      cursorY += 24
    }

    // Host @username
    const cleanHost = String(hostUsername || '').trim()
    if (cleanHost) {
      ctx.fillStyle = '#CBD5E1'
      ctx.font = '500 17px "PingFang SC", "Microsoft YaHei", system-ui, sans-serif'
      ctx.fillText(`房主 @${truncateText(ctx, cleanHost, infoMaxW - 60)}`, infoX, cursorY + 4)
    }

    // Prominent Room Code badge or Instant Play banner
    const boxY = 360
    const boxH = 128
    ctx.save()
    roundedRectPath(ctx, infoX, boxY, infoMaxW, boxH, 16)
    ctx.fillStyle = 'rgba(30, 41, 59, 0.78)'
    ctx.fill()
    ctx.strokeStyle = 'rgba(129, 140, 248, 0.28)'
    ctx.lineWidth = 1.5
    ctx.stroke()
    ctx.restore()

    if (mode === 'room' && cleanCode) {
      ctx.fillStyle = '#94A3B8'
      ctx.font = '500 13px "PingFang SC", "Microsoft YaHei", system-ui, sans-serif'
      ctx.fillText('联机房间码 · 打开浏览器直接进房', infoX + 20, boxY + 32)

      ctx.fillStyle = '#F8FAFC'
      ctx.font = '700 40px ui-monospace, SFMono-Regular, "JetBrains Mono", Menlo, Consolas, monospace'
      ctx.fillText(cleanCode, infoX + 20, boxY + 84)

      ctx.fillStyle = '#34D399'
      ctx.font = '600 14px "PingFang SC", "Microsoft YaHei", system-ui, sans-serif'
      ctx.fillText('好友邀你一起玩', infoX + 20, boxY + 110)
    } else {
      ctx.fillStyle = '#A5B4FC'
      ctx.font = '600 15px "PingFang SC", "Microsoft YaHei", system-ui, sans-serif'
      ctx.fillText('网页在线怀旧游戏厅', infoX + 20, boxY + 42)

      ctx.fillStyle = '#F8FAFC'
      ctx.font = '700 22px "PingFang SC", "Microsoft YaHei", system-ui, sans-serif'
      ctx.fillText('免装客户端 · 打开即玩', infoX + 20, boxY + 78)

      ctx.fillStyle = '#94A3B8'
      ctx.font = '500 13px "PingFang SC", "Microsoft YaHei", system-ui, sans-serif'
      ctx.fillText('支持键盘 · 手柄 · 手机触屏虚拟按键', infoX + 20, boxY + 106)
    }

    // 5. Right column: crisp pixel-by-pixel QR matrix card + caption
    const qrPanelX = 720
    const qrPanelY = 82
    const qrPanelW = 198
    const qrPanelH = 264

    ctx.save()
    roundedRectPath(ctx, qrPanelX, qrPanelY, qrPanelW, qrPanelH, 18)
    ctx.fillStyle = 'rgba(30, 41, 59, 0.72)'
    ctx.fill()
    ctx.strokeStyle = 'rgba(148, 163, 184, 0.22)'
    ctx.lineWidth = 1
    ctx.stroke()
    ctx.restore()

    const qrWhiteBox = 166
    const qrWhiteX = qrPanelX + Math.floor((qrPanelW - qrWhiteBox) / 2)
    const qrWhiteY = qrPanelY + 16
    ctx.save()
    roundedRectPath(ctx, qrWhiteX, qrWhiteY, qrWhiteBox, qrWhiteBox, 12)
    ctx.fillStyle = '#FFFFFF'
    ctx.fill()
    ctx.restore()

    const matrixSize = qr.size || qr.data.length
    const modulePx = Math.max(2, Math.floor((qrWhiteBox - 16) / matrixSize))
    const renderedQrPx = modulePx * matrixSize
    const qrStartX = qrWhiteX + Math.floor((qrWhiteBox - renderedQrPx) / 2)
    const qrStartY = qrWhiteY + Math.floor((qrWhiteBox - renderedQrPx) / 2)

    ctx.fillStyle = '#0F172A'
    for (let row = 0; row < matrixSize; row += 1) {
      const rowData = qr.data[row]
      for (let col = 0; col < matrixSize; col += 1) {
        if (rowData[col]) {
          ctx.fillRect(
            qrStartX + col * modulePx,
            qrStartY + row * modulePx,
            modulePx,
            modulePx,
          )
        }
      }
    }

    ctx.save()
    ctx.textAlign = 'center'
    const qrCenterX = qrPanelX + qrPanelW / 2
    ctx.fillStyle = '#F8FAFC'
    ctx.font = '600 14px "PingFang SC", "Microsoft YaHei", system-ui, sans-serif'
    ctx.fillText(
      mode === 'room' ? '微信 / 手机扫码直接进房' : '微信 / 手机扫码直接开玩',
      qrCenterX,
      qrWhiteY + qrWhiteBox + 28,
    )
    ctx.fillStyle = '#94A3B8'
    ctx.font = '500 12px "PingFang SC", "Microsoft YaHei", system-ui, sans-serif'
    ctx.fillText(
      mode === 'room' ? '来当 2P 一起玩' : '扫码立即体验',
      qrCenterX,
      qrWhiteY + qrWhiteBox + 50,
    )
    ctx.restore()
  }

  return await exportCanvasPngBlob(canvas)
}
