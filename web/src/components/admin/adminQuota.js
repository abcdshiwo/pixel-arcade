/**
 * 无损配额单位换算与校验工具（统一使用 KB/MB/GB，按 1024 进制计算）。
 * 保证任意字节数回显后再保存都不会被四舍五入为 0（无限配额）或静默丢失精度。
 */

export const QUOTA_UNITS = [
  { id: 'B', label: 'B', factor: 1 },
  { id: 'KB', label: 'KB', factor: 1024 },
  { id: 'MB', label: 'MB', factor: 1024 * 1024 },
  { id: 'GB', label: 'GB', factor: 1024 * 1024 * 1024 },
]

const UNIT_MAP = Object.fromEntries(QUOTA_UNITS.map((u) => [u.id, u.factor]))
const KB = 1024
const MB = 1024 * 1024

export function getUnitFactor(unit) {
  return UNIT_MAP[unit] || MB
}

function tryExactDecimal(bytes, factor, maxDecimals = 2) {
  const raw = bytes / factor
  const fixed = raw.toFixed(maxDecimals)
  const parsed = Number(fixed)
  if (Number.isFinite(parsed) && parsed > 0 && Math.round(parsed * factor) === bytes) {
    return String(parsed)
  }
  return null
}

/**
 * 将数据库中的 quotaBytes（null/undefined/0/正整数）无损转换为输入框草稿 `{ value, unit }`。
 * 保证回转字节数与原值完全一致，绝不把小于 0.5 MB 的正配额舍入成 "0"。
 */
export function bytesToQuotaDraft(bytes, { defaultUnit = 'MB', allowNull = false } = {}) {
  if (bytes === null || bytes === undefined) {
    return allowNull ? { value: '', unit: defaultUnit } : { value: '0', unit: defaultUnit }
  }
  const n = Number(bytes)
  if (!Number.isFinite(n) || n <= 0) {
    return { value: '0', unit: defaultUnit }
  }
  const intBytes = Math.round(n)
  if (intBytes >= MB) {
    const mbVal = tryExactDecimal(intBytes, MB, 2)
    if (mbVal !== null) return { value: mbVal, unit: 'MB' }
  }
  if (intBytes >= KB) {
    const kbVal = tryExactDecimal(intBytes, KB, 2)
    if (kbVal !== null) return { value: kbVal, unit: 'KB' }
  }
  return { value: String(intBytes), unit: 'B' }
}

/**
 * 校验并解析配额草稿为整数字节数（或 null 表示跟随默认）。
 */
export function parseQuotaDraft(rawValue, unit = 'MB', { allowEmpty = false } = {}) {
  const raw = String(rawValue ?? '').trim()
  if (raw === '') {
    if (allowEmpty) return { ok: true, bytes: null }
    return { ok: false, error: '请输入配额数值（0 表示不限）' }
  }
  if (!/^\d+(?:\.\d+)?$/.test(raw)) {
    return { ok: false, error: '请输入大于或等于 0 的有效数字' }
  }
  const num = Number(raw)
  if (!Number.isFinite(num) || num < 0) {
    return { ok: false, error: '请输入大于或等于 0 的有效数字' }
  }
  if (num === 0) {
    return { ok: true, bytes: 0 }
  }
  if (unit === 'B' && !Number.isInteger(num)) {
    return { ok: false, error: '使用字节（B）单位时请输入整数' }
  }
  const factor = getUnitFactor(unit)
  const bytes = Math.round(num * factor)
  if (bytes <= 0) {
    return { ok: false, error: '输入数值过小，请改用更小单位（如需不限请直接填 0）' }
  }
  if (!Number.isSafeInteger(bytes)) {
    return { ok: false, error: '配额数值超出允许范围' }
  }
  return { ok: true, bytes }
}

/**
 * 切换单位时按当前值等值换算，避免把小配额清零。
 */
export function convertQuotaUnit(rawValue, fromUnit, toUnit) {
  const raw = String(rawValue ?? '').trim()
  if (!raw || fromUnit === toUnit) return raw
  const parsed = parseQuotaDraft(raw, fromUnit, { allowEmpty: true })
  if (!parsed.ok || parsed.bytes === null) return raw
  if (parsed.bytes === 0) return '0'
  if (toUnit === 'B') return String(parsed.bytes)
  const factor = getUnitFactor(toUnit)
  const converted = parsed.bytes / factor
  return Number(converted.toFixed(6)).toString()
}
