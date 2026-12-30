import { onBeforeUnmount, unref, watch } from 'vue'

const FOCUSABLE_SELECTOR = [
  'a[href]',
  'button:not([disabled])',
  'input:not([disabled]):not([type="hidden"])',
  'select:not([disabled])',
  'textarea:not([disabled])',
  '[tabindex]:not([tabindex="-1"])',
].join(', ')

function getFocusableElements(container) {
  if (!container || typeof container.querySelectorAll !== 'function') return []
  return Array.from(container.querySelectorAll(FOCUSABLE_SELECTOR)).filter((el) => {
    if (!(el instanceof HTMLElement)) return false
    if (el.getAttribute('aria-hidden') === 'true') return false
    if (el.closest('[inert]')) return false
    const style = globalThis.getComputedStyle ? globalThis.getComputedStyle(el) : null
    if (style && (style.display === 'none' || style.visibility === 'hidden')) return false
    return true
  })
}

function focusElement(el) {
  if (el && typeof el.focus === 'function') {
    try {
      el.focus({ preventScroll: true })
    } catch {
      try { el.focus() } catch {}
    }
  }
}

/**
 * 弹窗焦点管理组合式函数（符合 CONTRACT §9）。
 *
 * 用法：
 * ```js
 * const dialogRef = ref(null)
 * useFocusTrap(dialogRef, {
 *   onEscape: () => emit('close'),
 *   // 可选：enabled: isOpenRef,
 *   // 可选：initialFocus: () => inputRef.value || '.btn-primary',
 * })
 * ```
 *
 * 行为：
 * 1. 激活时记录打开前的焦点元素，并将焦点移入容器内首个可聚焦元素（或容器本身）。
 * 2. 拦截 Tab / Shift+Tab，使焦点在容器内循环，不泄漏到遮罩层后面。
 * 3. 按下 Esc 时调用 onEscape(event)。
 * 4. 失活或卸载时将焦点归还给打开前的元素。
 *
 * @param {import('vue').Ref<HTMLElement|null>} containerRef
 * @param {{
 *   onEscape?: (event: KeyboardEvent) => void,
 *   enabled?: import('vue').Ref<boolean>|boolean,
 *   initialFocus?: string|HTMLElement|import('vue').Ref<HTMLElement|null>|(() => HTMLElement|string|null|undefined),
 *   restoreFocus?: boolean,
 * }} [options]
 */
export function useFocusTrap(containerRef, options = {}) {
  const {
    onEscape,
    enabled = true,
    initialFocus,
    restoreFocus = true,
  } = options

  let previousActive = null
  let active = false
  let boundContainer = null
  let rafId = null

  function resolveInitialTarget(container) {
    if (initialFocus) {
      const candidate = typeof initialFocus === 'function' ? initialFocus() : unref(initialFocus)
      if (typeof candidate === 'string') {
        const found = container.querySelector(candidate)
        if (found instanceof HTMLElement) return found
      } else if (candidate instanceof HTMLElement && container.contains(candidate)) {
        return candidate
      }
    }
    const autofocus = container.querySelector('[autofocus], [data-autofocus]')
    if (autofocus instanceof HTMLElement && !autofocus.hasAttribute('disabled')) {
      return autofocus
    }
    const focusables = getFocusableElements(container)
    if (focusables.length > 0) return focusables[0]
    if (!container.hasAttribute('tabindex')) {
      container.setAttribute('tabindex', '-1')
    }
    return container
  }

  function onKeyDown(event) {
    if (!active || !boundContainer) return
    if (event.key === 'Escape') {
      if (typeof onEscape === 'function') {
        event.preventDefault()
        event.stopPropagation()
        onEscape(event)
      }
      return
    }
    if (event.key !== 'Tab') return

    const focusables = getFocusableElements(boundContainer)
    if (focusables.length === 0) {
      event.preventDefault()
      focusElement(boundContainer)
      return
    }

    const first = focusables[0]
    const last = focusables[focusables.length - 1]
    const current = document.activeElement
    const inside = boundContainer.contains(current)

    if (event.shiftKey) {
      if (!inside || current === first || current === boundContainer) {
        event.preventDefault()
        focusElement(last)
      }
    } else if (!inside || current === last) {
      event.preventDefault()
      focusElement(first)
    }
  }

  function activate(container) {
    if (typeof document === 'undefined' || !container) return
    if (active && boundContainer === container) return
    if (active) deactivate({ restore: false })

    previousActive = document.activeElement instanceof HTMLElement ? document.activeElement : null
    boundContainer = container
    active = true
    document.addEventListener('keydown', onKeyDown, true)

    const runFocus = () => {
      if (!active || boundContainer !== container) return
      if (!container.contains(document.activeElement)) {
        focusElement(resolveInitialTarget(container))
      }
    }

    if (typeof requestAnimationFrame === 'function') {
      rafId = requestAnimationFrame(() => {
        rafId = null
        runFocus()
      })
    }
    runFocus()
  }

  function deactivate({ restore = restoreFocus } = {}) {
    if (rafId !== null && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(rafId)
      rafId = null
    }
    if (typeof document !== 'undefined') {
      document.removeEventListener('keydown', onKeyDown, true)
    }
    const targetToRestore = previousActive
    previousActive = null
    boundContainer = null
    active = false

    if (restore && targetToRestore && targetToRestore.isConnected) {
      focusElement(targetToRestore)
    }
  }

  const stopWatch = watch(
    () => [unref(containerRef), Boolean(unref(enabled))],
    ([container, isEnabled]) => {
      if (container && isEnabled) {
        activate(container)
      } else if (active) {
        deactivate()
      }
    },
    { immediate: true, flush: 'post' },
  )

  onBeforeUnmount(() => {
    stopWatch()
    deactivate()
  })

  return {
    activate: () => activate(unref(containerRef)),
    deactivate: () => deactivate(),
  }
}
