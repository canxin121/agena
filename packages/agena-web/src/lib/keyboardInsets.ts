type Options = {
  enabled: boolean
}

// Best-effort mobile keyboard + safe-area CSS variables.
// This behavior is enough to prevent "jumping" layouts.
export function installKeyboardInsets(options: Options) {
  if (!options.enabled) return () => {}
  if (typeof window === 'undefined' || typeof document === 'undefined') return () => {}

  const root = document.documentElement

  const shouldTrackSoftKeyboard = () => root.classList.contains('device-mobile')

  let keyboardInset = 0
  let keyboardAvoidTarget: HTMLElement | null = null
  let keyboardAvoidOffset = 0

  // When the page uses modern "dynamic viewport" units (dvh) or browsers that resize the
  // layout viewport on keyboard open (Android Chrome), `documentElement.clientHeight` can
  // shrink along with `visualViewport.height`. In that case, computing insets as
  // (layoutHeight - visualViewportHeight) returns ~0 and we fail to detect the keyboard.
  //
  // Track a per-orientation "max visible height" baseline and measure shrink from that.
  // This stays stable across keyboard open, but resets when orientation changes.
  let maxViewportHeight = 0
  let lastOrientationKey = ''

  const getOrientationKey = () => {
    try {
      // matchMedia is supported broadly; keep it simple.
      return window.matchMedia('(orientation: portrait)').matches ? 'portrait' : 'landscape'
    } catch {
      return window.innerWidth >= window.innerHeight ? 'landscape' : 'portrait'
    }
  }

  const clearKeyboardAvoid = () => {
    if (!keyboardAvoidTarget) return
    keyboardAvoidOffset = 0
    keyboardAvoidTarget.style.setProperty('--oc-keyboard-avoid-offset', '0px')
    keyboardAvoidTarget.removeAttribute('data-keyboard-avoid-active')
    keyboardAvoidTarget = null
  }

  const resolveAvoidTarget = (active: HTMLElement | null) => {
    if (!active) return null
    const marked = active.closest('[data-keyboard-avoid]') as HTMLElement | null
    return marked || active
  }

  const update = () => {
    const viewport = window.visualViewport
    const height = viewport ? Math.round(viewport.height) : window.innerHeight
    const offsetTop = viewport ? Math.max(0, Math.round(viewport.offsetTop)) : 0
    root.style.setProperty('--oc-visual-viewport-offset-top', `${offsetTop}px`)

    if (!shouldTrackSoftKeyboard()) {
      const orientationKey = getOrientationKey()
      lastOrientationKey = orientationKey
      maxViewportHeight = height

      keyboardInset = 0
      root.style.setProperty('--oc-keyboard-inset', '0px')
      root.style.setProperty('--oc-keyboard-home-indicator', '0px')
      root.removeAttribute('data-oc-keyboard-open')
      clearKeyboardAvoid()
      return
    }

    const orientationKey = getOrientationKey()
    if (orientationKey !== lastOrientationKey) {
      lastOrientationKey = orientationKey
      maxViewportHeight = height
    }

    const active = document.activeElement as HTMLElement | null
    const tag = active?.tagName
    const isInput = tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT'
    const isTextTarget = Boolean(isInput || active?.isContentEditable)

    // Update baseline only when we're not actively typing (keyboard likely closed).
    // Keep max for transient toolbar animations, but reset on large persistent viewport drops
    // (desktop window resize, tablet split-screen changes, etc.) to avoid stale keyboard insets.
    if (!isTextTarget) {
      if (maxViewportHeight - height >= 160) {
        maxViewportHeight = height
      } else {
        maxViewportHeight = Math.max(maxViewportHeight, height)
      }
    }

    const rawInset = Math.max(0, maxViewportHeight - height)
    const threshold = isTextTarget ? 120 : 180
    const measured = rawInset >= threshold ? rawInset : 0

    const prevKeyboardInset = keyboardInset
    keyboardInset = isTextTarget ? measured : 0
    root.style.setProperty('--oc-keyboard-inset', `${keyboardInset}px`)

    // Used by layout/CSS to hide bottom navigation on mobile while the keyboard is open.
    if (keyboardInset > 0) root.setAttribute('data-oc-keyboard-open', 'true')
    else root.removeAttribute('data-oc-keyboard-open')

    // When the soft keyboard is open, the physical home indicator sits beneath
    // the keyboard rather than between the keyboard and the composer.
    root.style.setProperty('--oc-keyboard-home-indicator', '0px')

    const avoidTarget = isTextTarget ? resolveAvoidTarget(active) : null
    if (!avoidTarget || !active) {
      clearKeyboardAvoid()
      return
    }

    if (avoidTarget !== keyboardAvoidTarget) {
      clearKeyboardAvoid()
      keyboardAvoidTarget = avoidTarget
    }

    const viewportBottom = offsetTop + height

    // For chat-like UIs we want the whole composer bar to stay visible (model/modes/send
    // controls included), not only the focused textarea.
    //
    // Note: the avoid target is shifted via `top: -offset`. Use the last applied offset to
    // compute overlap against the target's *natural* (unshifted) position to avoid oscillation.
    const rect = keyboardAvoidTarget.getBoundingClientRect()
    const naturalBottom = rect.bottom + keyboardAvoidOffset
    const overlap = naturalBottom - viewportBottom
    const clearance = 8
    const avoidOffset = overlap > clearance && keyboardInset > 0 ? Math.min(overlap, keyboardInset) : 0

    const prevAvoidOffset = keyboardAvoidOffset
    keyboardAvoidOffset = avoidOffset
    if (avoidOffset > 0) {
      keyboardAvoidTarget.style.setProperty('--oc-keyboard-avoid-offset', `${avoidOffset}px`)
      keyboardAvoidTarget.setAttribute('data-keyboard-avoid-active', 'true')
    } else {
      keyboardAvoidTarget.style.setProperty('--oc-keyboard-avoid-offset', '0px')
      keyboardAvoidTarget.removeAttribute('data-keyboard-avoid-active')
    }

    // Mobile browsers (especially Android Chrome with 100dvh) can settle layout
    // height 1-2 frames after visualViewport.resize / focusin without emitting
    // another viewport event. Re-check on the next animation frame so a transient
    // shift offset never leaves the composer floating above the keyboard.
    if (
      (avoidOffset !== prevAvoidOffset || keyboardInset !== prevKeyboardInset) &&
      (avoidOffset > 0 || keyboardInset > 0) &&
      settleRaf === null
    ) {
      settleRaf = window.requestAnimationFrame(() => {
        settleRaf = null
        update()
      })
    }
  }

  let settleRaf: number | null = null
  const scheduleUpdate = () => {
    update()
  }

  let layoutObserver: ResizeObserver | null = null
  if (typeof ResizeObserver !== 'undefined') {
    layoutObserver = new ResizeObserver(() => {
      if (keyboardAvoidOffset > 0 || keyboardInset > 0) {
        update()
      }
    })
    layoutObserver.observe(root)
    if (document.body) layoutObserver.observe(document.body)
  }

  update()
  const viewport = window.visualViewport
  viewport?.addEventListener('resize', scheduleUpdate)
  viewport?.addEventListener('scroll', scheduleUpdate)
  window.addEventListener('resize', scheduleUpdate)
  window.addEventListener('orientationchange', scheduleUpdate)
  document.addEventListener('focusin', scheduleUpdate, true)
  document.addEventListener('focusout', scheduleUpdate, true)

  return () => {
    if (settleRaf !== null) {
      window.cancelAnimationFrame(settleRaf)
      settleRaf = null
    }
    layoutObserver?.disconnect()
    layoutObserver = null
    viewport?.removeEventListener('resize', scheduleUpdate)
    viewport?.removeEventListener('scroll', scheduleUpdate)
    window.removeEventListener('resize', scheduleUpdate)
    window.removeEventListener('orientationchange', scheduleUpdate)
    document.removeEventListener('focusin', scheduleUpdate, true)
    document.removeEventListener('focusout', scheduleUpdate, true)
    clearKeyboardAvoid()
  }
}
