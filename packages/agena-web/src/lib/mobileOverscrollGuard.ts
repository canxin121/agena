type Options = {
  enabled: boolean
}

const IGNORED_TARGET_SELECTOR = [
  'input[type="range"]',
  '[data-oc-text-editor-root="true"]',
  '.monaco-editor',
  '.monaco-diff-editor',
  '.xterm',
  '[data-image-viewer-viewport]',
].join(', ')

function resolveElement(target: EventTarget | null): Element | null {
  if (!target || typeof target !== 'object') return null
  if ('closest' in target && typeof (target as Element).closest === 'function') {
    return target as Element
  }
  const parent = (target as { parentElement?: Element | null }).parentElement
  return parent && typeof parent.closest === 'function' ? parent : null
}

function isScrollableOverflowY(value: string | undefined): boolean {
  return value === 'auto' || value === 'scroll' || value === 'overlay'
}

export function canElementScrollUp(el: Element): boolean {
  const htmlEl = el as HTMLElement
  if (typeof htmlEl.scrollTop !== 'number' || htmlEl.scrollTop <= 0) return false
  if (typeof htmlEl.scrollHeight !== 'number' || typeof htmlEl.clientHeight !== 'number') return false
  if (htmlEl.scrollHeight <= htmlEl.clientHeight + 1) return false
  const overflowY = window.getComputedStyle(htmlEl).overflowY
  return isScrollableOverflowY(overflowY)
}

export function canElementScrollDown(el: Element): boolean {
  const htmlEl = el as HTMLElement
  if (typeof htmlEl.scrollTop !== 'number') return false
  if (typeof htmlEl.scrollHeight !== 'number' || typeof htmlEl.clientHeight !== 'number') return false
  if (htmlEl.scrollHeight <= htmlEl.clientHeight + 1) return false
  if (htmlEl.scrollTop + htmlEl.clientHeight >= htmlEl.scrollHeight - 1) return false
  const overflowY = window.getComputedStyle(htmlEl).overflowY
  return isScrollableOverflowY(overflowY)
}

function hasAncestorThatCanScroll(start: EventTarget | null, direction: 'up' | 'down'): boolean {
  let node = resolveElement(start)
  while (node && node !== document.body && node !== document.documentElement) {
    if (direction === 'up' ? canElementScrollUp(node) : canElementScrollDown(node)) {
      return true
    }
    node = node.parentElement
  }
  return false
}

function shouldIgnoreTarget(start: EventTarget | null): boolean {
  const el = resolveElement(start)
  if (!el) return false
  return Boolean(el.closest(IGNORED_TARGET_SELECTOR))
}

// Prevent mobile browsers (especially iOS Safari / WKWebView / in-app WebViews where CSS
// `overscroll-behavior-y: none` can be bypassed on non-overflowing views or at `scrollTop === 0`)
// from turning ordinary downward swipes into a native pull-to-refresh page reload.
export function installMobileOverscrollGuard(options: Options): () => void {
  if (!options.enabled) return () => {}
  if (typeof window === 'undefined' || typeof document === 'undefined') return () => {}

  const root = document.documentElement
  const isTouchEnvironment = () =>
    root.classList.contains('device-mobile') ||
    root.classList.contains('mobile-pointer') ||
    root.classList.contains('touch-pointer')

  let tracking = false
  let startX = 0
  let startY = 0
  let lastY = 0
  let startTarget: EventTarget | null = null
  let startedAtTop = false
  let gestureState: 'undecided' | 'prevent-ptr' | 'native' = 'undecided'

  const reset = () => {
    tracking = false
    startTarget = null
    startedAtTop = false
    gestureState = 'undecided'
  }

  const onTouchStart = (event: TouchEvent) => {
    if (!isTouchEnvironment() || event.touches.length !== 1 || shouldIgnoreTarget(event.target)) {
      reset()
      return
    }
    const touch = event.touches[0]
    if (!touch) {
      reset()
      return
    }
    tracking = true
    startX = touch.clientX
    startY = touch.clientY
    lastY = touch.clientY
    startTarget = event.target
    startedAtTop = !hasAncestorThatCanScroll(event.target, 'up')
    gestureState = startedAtTop ? 'undecided' : 'native'
  }

  const onTouchMove = (event: TouchEvent) => {
    if (!tracking || event.defaultPrevented || !event.cancelable) return
    if (event.touches.length !== 1) {
      reset()
      return
    }
    const touch = event.touches[0]
    if (!touch) {
      reset()
      return
    }

    const dx = touch.clientX - startX
    const dy = touch.clientY - startY
    const stepY = touch.clientY - lastY
    lastY = touch.clientY

    if (gestureState === 'native') return

    if (gestureState === 'prevent-ptr') {
      if ((stepY >= 0 || dy > 0) && !hasAncestorThatCanScroll(startTarget, 'up')) {
        event.preventDefault()
      }
      return
    }

    if (dx === 0 && dy === 0) return

    // Let horizontal swipes (code blocks, tables, tabs) proceed natively.
    if (Math.abs(dx) > Math.abs(dy)) {
      gestureState = 'native'
      return
    }

    // Dragging finger upward scrolls content downward. Lock to native scroll only if a
    // scrollable container can actually scroll down; otherwise reset the vertical origin so
    // an up-then-down wiggle on a short view still prevents pull-to-refresh on reversal.
    if (dy < 0) {
      if (hasAncestorThatCanScroll(startTarget, 'down')) {
        gestureState = 'native'
      } else {
        startX = touch.clientX
        startY = touch.clientY
      }
      return
    }

    // Dragging finger downward while every scrollable ancestor is already at scrollTop === 0:
    // cancel default overscroll so mobile browsers do not trigger pull-to-refresh.
    if (startedAtTop && !hasAncestorThatCanScroll(startTarget, 'up')) {
      gestureState = 'prevent-ptr'
      event.preventDefault()
    } else {
      gestureState = 'native'
    }
  }

  document.addEventListener('touchstart', onTouchStart, { passive: true, capture: true })
  document.addEventListener('touchmove', onTouchMove, { passive: false })
  document.addEventListener('touchend', reset, { passive: true, capture: true })
  document.addEventListener('touchcancel', reset, { passive: true, capture: true })

  return () => {
    document.removeEventListener('touchstart', onTouchStart, true)
    document.removeEventListener('touchmove', onTouchMove)
    document.removeEventListener('touchend', reset, true)
    document.removeEventListener('touchcancel', reset, true)
    reset()
  }
}
