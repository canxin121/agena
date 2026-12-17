import { nextTick, onScopeDispose, ref, shallowRef, watch } from 'vue'
import {
  captureTranscriptScrollAnchor,
  compensateTranscriptScrollAnchor,
  resolveSemanticAnchorElement,
  type TranscriptScrollAnchor,
} from './transcriptScrollAnchor'

// ChatPage scroll management:
// - Explicit viewport mode state machine:
//   - 'follow_tail': pin to bottom on content/container resize
//   - 'anchored_reading': continuously compensate scrollTop via ResizeObserver so
//     the locked semantic anchor never jumps when content above grows/shrinks
//   - 'navigating_to_target': pin a navigation target at a deterministic top offset
//     across async layout shifts until 2 quiet frames, then settle into 'anchored_reading'
// - Programmatic initial bottom landing on session switch with quiet-frame stabilization
// - Optional progressive "load older" when user scrolls near the top

export type ScrollViewportMode = 'follow_tail' | 'anchored_reading' | 'navigating_to_target'

const DEFAULT_NAV_TARGET_TOP_OFFSET_PX = 72
const INITIAL_SCROLL_MAX_WAIT_MS = 120
const NAV_STABILIZE_MAX_FRAMES = 60

export function shouldAutoLoadOlder(opts: {
  canLoadOlder: boolean
  suppressed: boolean
  scrollTop: number
  autoLoadUnlocked: boolean
  atBottom: boolean
  viewportMode?: ScrollViewportMode
}) {
  if (!opts.canLoadOlder) return false
  if (opts.suppressed) return false
  if (opts.viewportMode && opts.viewportMode !== 'anchored_reading') return false
  if (!opts.autoLoadUnlocked) return false
  if (opts.atBottom) return false
  return opts.scrollTop <= 240
}

export function isScrollableY(el: Pick<HTMLElement, 'scrollHeight' | 'clientHeight'> | null | undefined): boolean {
  if (!el) return false
  return el.scrollHeight - el.clientHeight > 1
}

export function clampScrollTop(
  el: Pick<HTMLElement, 'scrollHeight' | 'clientHeight'>,
  desiredTop: number,
): number {
  const maxScroll = Math.max(0, el.scrollHeight - el.clientHeight)
  if (!Number.isFinite(desiredTop)) return 0
  return Math.max(0, Math.min(maxScroll, desiredTop))
}

function nextAnimationFrame(): Promise<void> {
  return new Promise((resolve) => {
    window.requestAnimationFrame(() => resolve())
  })
}

export function usePinnedScroll(opts: {
  bottomThresholdPx?: number
  // Called on every user-relevant scroll update (used for nav index updates).
  onScroll?: () => void
  canLoadOlder?: () => boolean
  // Should prepend older messages; returns true if any were loaded.
  loadOlder?: () => Promise<boolean>
  isVisible?: () => boolean
  sessionId?: () => string | null
}) {
  const scrollEl = shallowRef<HTMLDivElement | null>(null)
  const contentEl = shallowRef<HTMLDivElement | null>(null)
  const bottomEl = shallowRef<HTMLDivElement | null>(null)

  const bottomThreshold = typeof opts.bottomThresholdPx === 'number' ? opts.bottomThresholdPx : 140

  const viewportMode = ref<ScrollViewportMode>('follow_tail')
  const isAtBottom = ref(true)

  function setViewportMode(mode: ScrollViewportMode) {
    viewportMode.value = mode
    isAtBottom.value = mode === 'follow_tail'
  }

  function remainingToBottomPx(): number {
    const el = scrollEl.value
    if (!el) return Number.POSITIVE_INFINITY
    return el.scrollHeight - el.scrollTop - el.clientHeight
  }

  function isNearBottomNow(extraThresholdPx = 0): boolean {
    const threshold = Math.max(0, bottomThreshold + Math.max(0, Math.floor(extraThresholdPx)))
    return remainingToBottomPx() < threshold
  }

  // Used by the page to temporarily hide the list while performing a stable bottom landing.
  const pendingInitialScrollSessionId = ref<string | null>(null)
  let initialScrollNonce = 0

  // Throttle passive auto-load-older and guard against concurrent fetches.
  let lastLoadOlderAt = 0
  let historyLoadInFlight = false
  let historyLoadGeneration = 0
  const autoLoadOlderUnlocked = ref(false)

  // Live semantic anchor maintained continuously while in 'anchored_reading' mode.
  let liveAnchor: TranscriptScrollAnchor | null = null
  let anchorLockDepth = 0

  // Track programmatic scrollTop writes so the resulting async browser 'scroll'
  // event is not misclassified as user scrolling.
  let programmaticScrollTarget: number | null = null
  let programmaticScrollClearRaf: number | null = null

  function markProgrammaticScroll(targetTop: number) {
    programmaticScrollTarget = targetTop
    if (programmaticScrollClearRaf !== null) {
      window.cancelAnimationFrame(programmaticScrollClearRaf)
    }
    programmaticScrollClearRaf = window.requestAnimationFrame(() => {
      programmaticScrollClearRaf = null
      programmaticScrollTarget = null
    })
  }

  function applyProgrammaticScrollTop(scroller: HTMLElement, desiredTop: number) {
    const clamped = clampScrollTop(scroller, desiredTop)
    if (Math.abs(scroller.scrollTop - clamped) <= 0.5) return
    markProgrammaticScroll(clamped)
    scroller.scrollTop = clamped
  }

  // Batch auto-scroll work to at most once per frame while streaming.
  let scrollRaf: number | null = null

  // Deterministic target navigation state ('navigating_to_target').
  let navGeneration = 0
  let navRaf: number | null = null
  let navTargetResolver: (() => HTMLElement | null) | null = null
  let navTargetTopOffsetPx = DEFAULT_NAV_TARGET_TOP_OFFSET_PX
  let navStableFrames = 0
  let navLastScrollHeight = 0

  function cancelTargetNavigation() {
    navGeneration += 1
    navTargetResolver = null
    navStableFrames = 0
    if (navRaf !== null) {
      window.cancelAnimationFrame(navRaf)
      navRaf = null
    }
  }

  function computeTargetDesiredScrollTop(scroller: HTMLElement, target: HTMLElement, topOffsetPx: number): number {
    const targetTop = target.getBoundingClientRect().top
    const scrollerTop = scroller.getBoundingClientRect().top
    return clampScrollTop(scroller, scroller.scrollTop + (targetTop - scrollerTop) - topOffsetPx)
  }

  function pinNavigationTargetNow(): HTMLElement | null {
    const scroller = scrollEl.value
    const resolve = navTargetResolver
    if (!scroller || !resolve) return null
    const target = resolve()
    if (!target || !scroller.contains(target)) return null
    const desiredTop = computeTargetDesiredScrollTop(scroller, target, navTargetTopOffsetPx)
    applyProgrammaticScrollTop(scroller, desiredTop)
    return target
  }

  function navigateToTarget(
    resolveTarget: () => HTMLElement | null,
    options?: { topOffsetPx?: number },
  ): boolean {
    if (!isVisible()) return false
    const scroller = scrollEl.value
    if (!scroller) return false
    const initialTarget = resolveTarget()
    if (!initialTarget || !scroller.contains(initialTarget)) return false

    cancelTargetNavigation()
    const generation = ++navGeneration
    navTargetResolver = resolveTarget
    navTargetTopOffsetPx =
      typeof options?.topOffsetPx === 'number' && Number.isFinite(options.topOffsetPx)
        ? options.topOffsetPx
        : DEFAULT_NAV_TARGET_TOP_OFFSET_PX
    navStableFrames = 0
    liveAnchor = null
    setViewportMode('navigating_to_target')

    pinNavigationTargetNow()
    navLastScrollHeight = scroller.scrollHeight

    let frames = 0
    const step = () => {
      navRaf = null
      if (generation !== navGeneration || !isVisible() || viewportMode.value !== 'navigating_to_target') return
      const currentScroller = scrollEl.value
      if (!currentScroller) return

      const target = navTargetResolver?.() ?? null
      if (!target || !currentScroller.contains(target)) {
        cancelTargetNavigation()
        setViewportMode('anchored_reading')
        liveAnchor = captureTranscriptScrollAnchor(currentScroller)
        return
      }

      const desiredTop = computeTargetDesiredScrollTop(currentScroller, target, navTargetTopOffsetPx)
      const positionDrifted = Math.abs(desiredTop - currentScroller.scrollTop) > 1
      const heightDrifted = Math.abs(currentScroller.scrollHeight - navLastScrollHeight) > 1

      if (positionDrifted || heightDrifted) {
        applyProgrammaticScrollTop(currentScroller, desiredTop)
        navLastScrollHeight = currentScroller.scrollHeight
        navStableFrames = 0
      } else {
        navStableFrames += 1
      }

      frames += 1
      if (navStableFrames >= 2 || frames >= NAV_STABILIZE_MAX_FRAMES) {
        cancelTargetNavigation()
        setViewportMode('anchored_reading')
        liveAnchor = captureTranscriptScrollAnchor(currentScroller, target)
        return
      }

      navRaf = window.requestAnimationFrame(step)
    }

    navRaf = window.requestAnimationFrame(step)
    return true
  }

  // Continuous ResizeObserver:
  // - 'follow_tail': pin to bottom
  // - 'anchored_reading': synchronously compensate scrollTop before paint
  // - 'navigating_to_target': re-pin target and reset stability counter
  let layoutResizeObserver: ResizeObserver | null = null
  const isVisible = () => opts.isVisible?.() ?? true
  let visibilityGeneration = 0
  let pausedPosition: {
    sessionId: string | null
    top: number
    transcriptKey: string | null
    partId: string | null
    messageId: string | null
    offset: number
    pinned: boolean
  } | null = null

  function handleLayoutResize() {
    if (!isVisible()) return
    const scroller = scrollEl.value
    if (!scroller) return

    const mode = viewportMode.value
    if (mode === 'follow_tail') {
      applyProgrammaticScrollTop(scroller, Math.max(0, scroller.scrollHeight - scroller.clientHeight))
      return
    }

    if (mode === 'navigating_to_target') {
      navStableFrames = 0
      pinNavigationTargetNow()
      navLastScrollHeight = scroller.scrollHeight
      return
    }

    // mode === 'anchored_reading'
    if (!liveAnchor) {
      liveAnchor = captureTranscriptScrollAnchor(scroller)
      return
    }
    const delta = compensateTranscriptScrollAnchor(scroller, liveAnchor)
    if (delta !== 0) {
      markProgrammaticScroll(scroller.scrollTop)
    }
  }

  function syncLayoutResizeObserver() {
    layoutResizeObserver?.disconnect()
    layoutResizeObserver = null

    const scroller = scrollEl.value
    const content = contentEl.value
    if (!isVisible() || !scroller || !content) return
    if (typeof ResizeObserver === 'undefined') return

    layoutResizeObserver = new ResizeObserver(() => {
      handleLayoutResize()
    })
    layoutResizeObserver.observe(scroller)
    layoutResizeObserver.observe(content)
  }

  watch(() => [scrollEl.value, contentEl.value] as const, syncLayoutResizeObserver, { flush: 'post', immediate: true })

  // Interrupt target navigation immediately on direct user pointer/touch gestures.
  function handleUserScrollIntent() {
    if (!isVisible()) return
    programmaticScrollTarget = null
    if (viewportMode.value === 'navigating_to_target') {
      cancelTargetNavigation()
      const scroller = scrollEl.value
      setViewportMode('anchored_reading')
      liveAnchor = scroller ? captureTranscriptScrollAnchor(scroller) : null
    }
  }

  let detachUserIntentListeners: (() => void) | null = null
  watch(
    () => scrollEl.value,
    (el) => {
      detachUserIntentListeners?.()
      detachUserIntentListeners = null
      if (!el || typeof el.addEventListener !== 'function') return
      const onIntent = () => handleUserScrollIntent()
      el.addEventListener('touchstart', onIntent, { passive: true })
      el.addEventListener('pointerdown', onIntent, { passive: true })
      detachUserIntentListeners = () => {
        el.removeEventListener('touchstart', onIntent)
        el.removeEventListener('pointerdown', onIntent)
      }
    },
    { flush: 'post', immediate: true },
  )

  function requestInitialScroll(sessionId: string | null | undefined) {
    cancelTargetNavigation()
    historyLoadGeneration += 1
    historyLoadInFlight = false
    lastLoadOlderAt = 0
    liveAnchor = null
    const sid = typeof sessionId === 'string' ? sessionId.trim() : ''
    pendingInitialScrollSessionId.value = sid || null
    if (!sid) return
    // Session switches / initial entry should feel chat-like: land at bottom.
    setViewportMode('follow_tail')
    autoLoadOlderUnlocked.value = false
  }

  function scrollToBottom(behavior: ScrollBehavior = 'auto') {
    if (!isVisible()) return
    const scroller = scrollEl.value
    if (!scroller) return
    cancelTargetNavigation()
    liveAnchor = null
    setViewportMode('follow_tail')
    const maxTop = Math.max(0, scroller.scrollHeight - scroller.clientHeight)
    if (behavior === 'smooth' && typeof scroller.scrollTo === 'function') {
      markProgrammaticScroll(maxTop)
      scroller.scrollTo({ top: scroller.scrollHeight, behavior: 'smooth' })
      return
    }
    applyProgrammaticScrollTop(scroller, maxTop)
  }

  function scheduleScrollToBottom() {
    if (!isVisible() || scrollRaf !== null) return
    if (viewportMode.value !== 'follow_tail') return
    scrollRaf = window.requestAnimationFrame(async () => {
      scrollRaf = null
      if (!isVisible() || viewportMode.value !== 'follow_tail') return
      await nextTick()
      if (!isVisible() || viewportMode.value !== 'follow_tail') return
      scrollToBottom('auto')
    })
  }

  function enterAnchoredReading(preferredAnchorEl?: HTMLElement | null) {
    cancelTargetNavigation()
    setViewportMode('anchored_reading')
    const scroller = scrollEl.value
    liveAnchor = scroller ? captureTranscriptScrollAnchor(scroller, preferredAnchorEl ?? undefined) : null
  }

  /**
   * Lock the current (or preferred) semantic anchor across an async DOM mutation
   * (e.g., prepending older messages or expanding a folded activity block) and
   * remain in `'anchored_reading'` so subsequent async growth is compensated by
   * the ResizeObserver.
   */
  async function runWithAnchorLock<T>(
    fn: () => Promise<T> | T,
    preferredAnchorEl?: HTMLElement | null,
  ): Promise<T> {
    const scroller = scrollEl.value
    cancelTargetNavigation()
    const anchor = scroller ? captureTranscriptScrollAnchor(scroller, preferredAnchorEl ?? undefined) : null
    liveAnchor = anchor
    setViewportMode('anchored_reading')
    anchorLockDepth += 1
    try {
      const result = await fn()
      await nextTick()
      if (
        scroller &&
        anchor &&
        isVisible() &&
        scrollEl.value === scroller &&
        viewportMode.value === 'anchored_reading'
      ) {
        const delta = compensateTranscriptScrollAnchor(scroller, anchor, { includeInFlightScrollDelta: true })
        if (delta !== 0) {
          markProgrammaticScroll(scroller.scrollTop)
        }
        liveAnchor = anchor
      }
      return result
    } finally {
      anchorLockDepth = Math.max(0, anchorLockDepth - 1)
    }
  }

  watch(
    isVisible,
    async (visible, previous) => {
      const generation = ++visibilityGeneration
      const scroller = scrollEl.value
      if (!visible) {
        // Capture before Vue removes the hidden pane's message subtree. Keep
        // only its semantic keys/coordinates so a paused tab retains no detached DOM.
        if (previous && scroller) {
          const anchor = captureTranscriptScrollAnchor(scroller)
          pausedPosition = {
            sessionId: opts.sessionId?.() ?? null,
            top: scroller.scrollTop,
            transcriptKey: anchor.transcriptKey,
            partId: anchor.partId,
            messageId: anchor.messageId,
            offset: anchor.viewportOffsetTop,
            pinned: viewportMode.value === 'follow_tail',
          }
        }
        cancelTargetNavigation()
        liveAnchor = null
        initialScrollNonce++
        historyLoadGeneration++
        historyLoadInFlight = false
        if (scrollRaf !== null) window.cancelAnimationFrame(scrollRaf)
        scrollRaf = null
        if (programmaticScrollClearRaf !== null) window.cancelAnimationFrame(programmaticScrollClearRaf)
        programmaticScrollClearRaf = null
        programmaticScrollTarget = null
        syncLayoutResizeObserver()
        return
      }
      await nextTick()
      if (generation !== visibilityGeneration || !isVisible() || scrollEl.value !== scroller) return
      const saved = pausedPosition
      pausedPosition = null
      if (
        scroller &&
        saved &&
        saved.sessionId === (opts.sessionId?.() ?? null) &&
        !pendingInitialScrollSessionId.value
      ) {
        if (saved.pinned) {
          scrollToBottom('auto')
        } else {
          setViewportMode('anchored_reading')
          applyProgrammaticScrollTop(scroller, saved.top)
          const restoredEl = resolveSemanticAnchorElement(scroller, {
            element: null,
            transcriptKey: saved.transcriptKey,
            partId: saved.partId,
            messageId: saved.messageId,
          })
          if (restoredEl) {
            const delta = restoredEl.getBoundingClientRect().top - scroller.getBoundingClientRect().top - saved.offset
            if (Math.abs(delta) > 0.5) {
              applyProgrammaticScrollTop(scroller, scroller.scrollTop + delta)
            }
          }
          liveAnchor = captureTranscriptScrollAnchor(scroller, restoredEl)
        }
      }
      syncLayoutResizeObserver()
      if (pendingInitialScrollSessionId.value) void scrollToBottomOnceAfterLoad(pendingInitialScrollSessionId.value)
    },
    { flush: 'sync' },
  )

  async function loadOlderAndPreserveViewport(options?: { bypassThrottle?: boolean }): Promise<boolean> {
    if (!isVisible()) return false
    const el = scrollEl.value
    if (!el) return false
    if (!opts.loadOlder) return false
    if (!opts.canLoadOlder?.()) return false

    const now = Date.now()
    if (historyLoadInFlight) return false
    if (!options?.bypassThrottle && now - lastLoadOlderAt < 250) return false
    lastLoadOlderAt = now

    const generation = historyLoadGeneration
    historyLoadInFlight = true
    try {
      const ok = await runWithAnchorLock(async () => {
        const loaded = await opts.loadOlder!()
        if (!loaded || !isVisible() || generation !== historyLoadGeneration || scrollEl.value !== el) {
          return false
        }
        return true
      })
      return ok
    } finally {
      if (generation === historyLoadGeneration) historyLoadInFlight = false
    }
  }

  async function maybeLoadOlder() {
    const el = scrollEl.value
    if (!el) return
    const canLoadOlder = !!opts.canLoadOlder?.()
    const suppressed =
      historyLoadInFlight ||
      anchorLockDepth > 0 ||
      Boolean(pendingInitialScrollSessionId.value) ||
      viewportMode.value !== 'anchored_reading'
    const shouldAutoLoad = shouldAutoLoadOlder({
      canLoadOlder,
      suppressed,
      scrollTop: el.scrollTop,
      autoLoadUnlocked: autoLoadOlderUnlocked.value,
      atBottom: isAtBottom.value,
      viewportMode: viewportMode.value,
    })
    if (!shouldAutoLoad) return

    void loadOlderAndPreserveViewport()
  }

  // A wheel-up gesture is explicit user intent even when the recent page is
  // shorter than the viewport and the browser cannot emit a meaningful
  // scrollTop change at the boundary.
  function handleWheel(event: WheelEvent) {
    if (!isVisible()) return
    handleUserScrollIntent()
    if (event.deltaY >= 0) return
    autoLoadOlderUnlocked.value = true
    const el = scrollEl.value
    if (!el || !opts.canLoadOlder?.()) return
    if (historyLoadInFlight || anchorLockDepth > 0 || pendingInitialScrollSessionId.value) return
    if (el.scrollTop > 240 && isScrollableY(el)) return
    void loadOlderAndPreserveViewport()
  }

  function handleScroll() {
    const el = scrollEl.value
    if (!isVisible() || !el) return

    // Ignore scroll events triggered by our own programmatic scrollTop adjustments.
    if (programmaticScrollTarget !== null && Math.abs(el.scrollTop - programmaticScrollTarget) <= 1.5) {
      programmaticScrollTarget = null
      if (viewportMode.value !== 'navigating_to_target') {
        opts.onScroll?.()
      }
      return
    }
    programmaticScrollTarget = null

    if (viewportMode.value === 'navigating_to_target') {
      cancelTargetNavigation()
    }

    const atBottom = isNearBottomNow()
    if (atBottom) {
      setViewportMode('follow_tail')
      liveAnchor = null
    } else {
      setViewportMode('anchored_reading')
      if (!autoLoadOlderUnlocked.value) {
        autoLoadOlderUnlocked.value = true
      }
      liveAnchor = captureTranscriptScrollAnchor(el)
    }

    opts.onScroll?.()
    void maybeLoadOlder()
  }

  async function scrollToBottomOnceAfterLoad(sessionId: string) {
    if (!isVisible()) return
    const sid = (sessionId || '').trim()
    if (!sid) return
    if (pendingInitialScrollSessionId.value !== sid) return
    if (!scrollEl.value) return

    const nonce = ++initialScrollNonce
    // Keep FOLLOW_TAIL active while hidden and wait briefly for 2 quiet frames
    // (capped at INITIAL_SCROLL_MAX_WAIT_MS) so immediate async layout settles
    // before revealing the list.
    setViewportMode('follow_tail')
    await nextTick()
    if (!isVisible() || nonce !== initialScrollNonce || !scrollEl.value) return
    scrollToBottom('auto')

    const startedAt = Date.now()
    let lastHeight = scrollEl.value.scrollHeight
    let quietFrames = 0
    while (quietFrames < 2 && Date.now() - startedAt < INITIAL_SCROLL_MAX_WAIT_MS) {
      await nextAnimationFrame()
      if (!isVisible() || nonce !== initialScrollNonce || !scrollEl.value) return
      const currentHeight = scrollEl.value.scrollHeight
      if (Math.abs(currentHeight - lastHeight) > 1) {
        lastHeight = currentHeight
        quietFrames = 0
      } else {
        quietFrames += 1
      }
      scrollToBottom('auto')
    }

    if (pendingInitialScrollSessionId.value !== sid) return

    setViewportMode('follow_tail')
    pendingInitialScrollSessionId.value = null
  }

  onScopeDispose(() => {
    visibilityGeneration++
    initialScrollNonce++
    cancelTargetNavigation()
    pausedPosition = null
    liveAnchor = null
    detachUserIntentListeners?.()
    detachUserIntentListeners = null
    if (scrollRaf !== null) {
      window.cancelAnimationFrame(scrollRaf)
      scrollRaf = null
    }
    if (programmaticScrollClearRaf !== null) {
      window.cancelAnimationFrame(programmaticScrollClearRaf)
      programmaticScrollClearRaf = null
    }
    if (layoutResizeObserver) {
      layoutResizeObserver.disconnect()
      layoutResizeObserver = null
    }
  })

  return {
    scrollEl,
    contentEl,
    bottomEl,
    viewportMode,
    isAtBottom,
    pendingInitialScrollSessionId,
    requestInitialScroll,
    scrollToBottom,
    scheduleScrollToBottom,
    scrollToBottomOnceAfterLoad,
    loadOlderAndPreserveViewport,
    runWithAnchorLock,
    enterAnchoredReading,
    navigateToTarget,
    handleUserScrollIntent,
    handleScroll,
    handleWheel,
  }
}
