/**
 * 剪贴板写入工具：优先 Clipboard API，拒绝权限或非 HTTPS 环境下回退到 execCommand('copy')。
 * 两者均失败时返回 false，由调用方提供可手动选中的文本兜底，绝不谎报「已复制」。
 */
export async function writeClipboardText(text) {
  const value = String(text ?? '')
  try {
    if (typeof navigator !== 'undefined' && typeof navigator.clipboard?.writeText === 'function') {
      await navigator.clipboard.writeText(value)
      return true
    }
  } catch {
    // 浏览器拒绝剪贴板权限或非安全上下文，继续尝试 execCommand 兜底
  }
  if (typeof document !== 'undefined') {
    let ta = null
    try {
      ta = document.createElement('textarea')
      ta.value = value
      ta.setAttribute('readonly', '')
      ta.style.position = 'fixed'
      ta.style.top = '-9999px'
      ta.style.left = '-9999px'
      ta.style.opacity = '0'
      document.body.appendChild(ta)
      ta.select()
      if (typeof ta.setSelectionRange === 'function') {
        ta.setSelectionRange(0, value.length)
      }
      const ok = typeof document.execCommand === 'function' ? document.execCommand('copy') : false
      return Boolean(ok)
    } catch {
      return false
    } finally {
      if (ta && ta.parentNode) ta.parentNode.removeChild(ta)
    }
  }
  return false
}
