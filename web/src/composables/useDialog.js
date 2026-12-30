import { computed, reactive, readonly } from 'vue'

/**
 * 全局对话框与轻提示组合式函数（符合 CONTRACT §9）。
 * 禁止使用浏览器原生 alert / confirm / prompt，统一使用本模块。
 *
 * 用法：
 * ```js
 * import { useDialog, useToast } from '../composables/useDialog.js'
 *
 * const dialog = useDialog()
 * const ok = await dialog.confirm({
 *   title: '删除游戏',
 *   message: '删除后将移至回收站，可随时恢复。',
 *   confirmText: '移至回收站',
 *   danger: true,
 * })
 * await dialog.alert({ title: '提示', message: '操作已完成' })
 * const name = await dialog.prompt({
 *   title: '重命名游戏',
 *   message: '请输入新名称',
 *   defaultValue: rom.title,
 *   placeholder: '游戏名称',
 *   confirmText: '保存',
 *   validate: (val) => (val.trim() ? '' : '名称不能为空'),
 * })
 *
 * const toast = useToast()
 * toast.success('已保存')
 * toast.error('操作失败，请重试')
 * toast.info('已复制房间码')
 * ```
 */

let nextDialogId = 1
const dialogQueue = reactive([])

let nextToastId = 1
const toastItems = reactive([])
const toastTimers = new Map()

const MAX_TOASTS = 5

export const activeDialog = computed(() => dialogQueue[0] || null)
export const activeToasts = readonly(toastItems)

function enqueueDialog(type, options = {}) {
  const opts = typeof options === 'string' ? { message: options } : (options || {})
  return new Promise((resolve) => {
    const entry = {
      id: nextDialogId++,
      type,
      title: opts.title || (type === 'alert' ? '提示' : type === 'confirm' ? '请确认' : '请输入'),
      message: opts.message || '',
      confirmText: opts.confirmText || (type === 'alert' ? '知道了' : '确定'),
      confirmValue: 'confirmValue' in opts ? opts.confirmValue : undefined,
      cancelText: opts.cancelText || '取消',
      cancelValue: 'cancelValue' in opts ? opts.cancelValue : undefined,
      secondaryText: opts.secondaryText || '',
      secondaryValue: 'secondaryValue' in opts ? opts.secondaryValue : 'secondary',
      secondaryDanger: Boolean(opts.secondaryDanger),
      defaultFocus: opts.defaultFocus || '',
      danger: Boolean(opts.danger),
      placeholder: opts.placeholder || '',
      defaultValue: opts.defaultValue ?? '',
      inputType: opts.inputType || 'text',
      validate: typeof opts.validate === 'function' ? opts.validate : null,
      resolve,
    }
    dialogQueue.push(entry)
  })
}

export function resolveActiveDialog(value) {
  const current = dialogQueue.shift()
  if (!current) return
  current.resolve(value)
}

export function resetDialogsForTest() {
  while (dialogQueue.length > 0) {
    const entry = dialogQueue.shift()
    if (entry.type === 'confirm') entry.resolve(entry.cancelValue !== undefined ? entry.cancelValue : false)
    else if (entry.type === 'prompt') entry.resolve(null)
    else entry.resolve(undefined)
  }
}

export function useDialog() {
  return {
    /**
     * 确认对话框，默认确认返回 true，取消/Esc 返回 false。
     * 可选传 secondaryText 提供第三个按钮，并通过 confirmValue/cancelValue/secondaryValue 自定义返回值，
     * defaultFocus 可设为 'cancel' | 'secondary' | 'confirm'。
     * @param {{ title?: string, message?: string, confirmText?: string, confirmValue?: any, cancelText?: string, cancelValue?: any, secondaryText?: string, secondaryValue?: any, secondaryDanger?: boolean, defaultFocus?: 'cancel'|'secondary'|'confirm', danger?: boolean }|string} options
     * @returns {Promise<any>}
     */
    confirm: (options) => enqueueDialog('confirm', options),

    /**
     * 提示对话框，用户关闭后 resolve。
     * @param {{ title?: string, message?: string, confirmText?: string }|string} options
     * @returns {Promise<void>}
     */
    alert: (options) => enqueueDialog('alert', options).then(() => undefined),

    /**
     * 输入对话框，确认返回输入字符串，取消/Esc 返回 null。
     * @param {{ title?: string, message?: string, placeholder?: string, defaultValue?: string, confirmText?: string, cancelText?: string, inputType?: string, validate?: (value: string) => string }} options
     * @returns {Promise<string|null>}
     */
    prompt: (options) => enqueueDialog('prompt', options),
  }
}

function clearToastTimer(id) {
  const timer = toastTimers.get(id)
  if (timer !== undefined) {
    clearTimeout(timer)
    toastTimers.delete(id)
  }
}

export function dismissToast(id) {
  clearToastTimer(id)
  const idx = toastItems.findIndex((t) => t.id === id)
  if (idx !== -1) toastItems.splice(idx, 1)
}

export function clearAllToasts() {
  for (const id of Array.from(toastTimers.keys())) {
    clearToastTimer(id)
  }
  toastItems.splice(0, toastItems.length)
}

function pushToast(type, message, opts = {}) {
  const text = String(message || '').trim()
  if (!text) return null

  const normalizedOpts = typeof opts === 'number' ? { duration: opts } : (opts || {})
  const defaultDuration = type === 'error' ? 4500 : 3200
  const duration = normalizedOpts.duration ?? defaultDuration
  const dedupeKey = normalizedOpts.key || `${type}:${text}`

  const existing = toastItems.find((t) => t.key === dedupeKey)
  if (existing) {
    existing.message = text
    existing.count = (existing.count || 1) + 1
    clearToastTimer(existing.id)
    if (duration > 0) {
      toastTimers.set(existing.id, setTimeout(() => dismissToast(existing.id), duration))
    }
    return existing.id
  }

  while (toastItems.length >= MAX_TOASTS) {
    const oldest = toastItems[0]
    if (!oldest) break
    dismissToast(oldest.id)
  }

  const id = nextToastId++
  toastItems.push({
    id,
    type,
    message: text,
    key: dedupeKey,
    count: 1,
  })

  if (duration > 0) {
    toastTimers.set(id, setTimeout(() => dismissToast(id), duration))
  }
  return id
}

export function useToast() {
  return {
    success: (message, opts) => pushToast('success', message, opts),
    error: (message, opts) => pushToast('error', message, opts),
    info: (message, opts) => pushToast('info', message, opts),
    dismiss: dismissToast,
    toasts: activeToasts,
  }
}
