/**
 * 统一的文件体积与时间格式化工具。
 */

const KB = 1024
const MB = 1024 * 1024
const GB = 1024 * 1024 * 1024

/**
 * 格式化字节数，数字与单位之间统一保留一个空格。
 * 小于 1 MB 显示 KB，避免出现“0 MB”。
 */
export function fmtSize(bytes) {
  const n = Number(bytes)
  if (!Number.isFinite(n) || n <= 0) return '0 B'
  if (n < KB) return `${Math.round(n)} B`
  if (n < MB) return `${(n / KB).toFixed(n < 10 * KB ? 1 : 0)} KB`
  if (n < GB) return `${(n / MB).toFixed(1)} MB`
  return `${(n / GB).toFixed(2)} GB`
}

function toDate(ts) {
  if (ts === null || ts === undefined || ts === '') return null
  if (ts instanceof Date) return Number.isNaN(ts.getTime()) ? null : ts
  if (typeof ts === 'number') {
    const ms = ts < 1e12 ? ts * 1000 : ts
    const d = new Date(ms)
    return Number.isNaN(d.getTime()) ? null : d
  }
  const num = Number(ts)
  if (Number.isFinite(num) && String(ts).trim() !== '') {
    const ms = num < 1e12 ? num * 1000 : num
    const d = new Date(ms)
    return Number.isNaN(d.getTime()) ? null : d
  }
  const d = new Date(ts)
  return Number.isNaN(d.getTime()) ? null : d
}

function pad2(v) {
  return String(v).padStart(2, '0')
}

/**
 * 格式化时间戳（支持秒、毫秒、ISO 字符串与 Date）。
 */
export function fmtTime(ts, { withSeconds = false, showYear = 'auto' } = {}) {
  const d = toDate(ts)
  if (!d) return '—'
  const nowYear = new Date().getFullYear()
  const includeYear = showYear === true || (showYear === 'auto' && d.getFullYear() !== nowYear)
  const datePart = includeYear
    ? `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())}`
    : `${pad2(d.getMonth() + 1)}-${pad2(d.getDate())}`
  const timePart = withSeconds
    ? `${pad2(d.getHours())}:${pad2(d.getMinutes())}:${pad2(d.getSeconds())}`
    : `${pad2(d.getHours())}:${pad2(d.getMinutes())}`
  return `${datePart} ${timePart}`
}

/**
 * 判断游戏封面地址是否带有内容哈希或版本号，避免盲拼无参 URL 产生 404。
 */
export function hasVersionedThumbnail(url) {
  const s = String(url || '').trim()
  if (!s) return false
  return /[?&]v=[^&]+/.test(s) || /\/thumbnail\/[^/?#]+/.test(s)
}
