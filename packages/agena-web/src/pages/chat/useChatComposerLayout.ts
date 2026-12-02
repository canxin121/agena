import { nextTick, onBeforeUnmount, onMounted, ref, watch, type Ref } from 'vue'
import { localStorageKeys } from '@/lib/persistence/storageKeys'
import { getComposerInput, type ComposerExpose } from './composerInput'
import { useWorkspacePaneContext } from '@/app/workspace/workspacePaneContext'

const fullscreenOwners = new Set<symbol>()

// Includes top clearance for the split-pane resize handle plus the upper half
// of Composer's border-straddling status chip row.
export const DEFAULT_COMPOSER_HEIGHT = 148
export const DEFAULT_MOBILE_COMPOSER_HEIGHT = 148
export const MIN_DESKTOP_COMPOSER_HEIGHT = 140
const MIN_DESKTOP_TRANSCRIPT_HEIGHT = 160

type UiLike = { isCompactLayout: boolean; isCompactTouch: boolean; isTouchPointer: boolean }

export function useChatComposerLayout(opts: {
  ui: UiLike

  // State owned by the page (used by other composables too).
  editorFullscreen: Ref<boolean>
  editorClosing: Ref<boolean>
  composerFullscreenActive: Ref<boolean>
  composerShellHeight: Ref<number>

  // Refs needed for sizing + observing.
  pageRef: Ref<HTMLElement | null>
  composerBarRef: Ref<HTMLElement | null>
  scrollEl: Ref<HTMLDivElement | null>
  composerRef: Ref<ComposerExpose | null>

  // Close pickers when entering fullscreen.
  commandOpen: Ref<boolean>
  composerPickerOpen: Ref<null | 'model' | 'thinking' | 'speed'>
  modelPickerQuery: Ref<string>

  // Scroll helper (used on entering fullscreen).
  scrollToBottom: (behavior?: ScrollBehavior) => void
}) {
  const {
    ui,
    editorFullscreen,
    editorClosing,
    composerFullscreenActive,
    composerShellHeight,
    pageRef,
    composerBarRef,
    composerRef,
    commandOpen,
    composerPickerOpen,
    modelPickerQuery,
    scrollToBottom,
  } = opts

  const pane = useWorkspacePaneContext()
  const visible = () => !pane || pane.isVisible.value
  const fullscreenOwner = Symbol('composer-fullscreen')
  let layoutFrame: number | undefined
  const root = typeof document !== 'undefined' ? document.documentElement : null
  function syncComposerFullscreenRootFlag() {
    if (!root) return
    if (composerFullscreenActive.value && visible()) fullscreenOwners.add(fullscreenOwner)
    else fullscreenOwners.delete(fullscreenOwner)
    if (fullscreenOwners.size) root.setAttribute('data-oc-composer-fullscreen', 'true')
    else root.removeAttribute('data-oc-composer-fullscreen')
  }

  const STORAGE_COMPOSER_USER_HEIGHT = localStorageKeys.chat.composerUserHeight

  // Height state
  const composerUserHeight = ref<number>(DEFAULT_COMPOSER_HEIGHT)
  const composerTargetHeight = ref<number>(DEFAULT_COMPOSER_HEIGHT)
  const composerMaxHeight = ref<number | undefined>(undefined)

  // Mobile fullscreen: keep the editor pinned to the top.
  //
  // On mobile browsers, dismissing the IME can briefly toggle toolbar/viewport metrics.
  // While the fullscreen composer is active we drive the split pane height from measurements,
  // which can momentarily become smaller than the container height. In the normal split layout
  // that reveals the top pane for a frame and makes the editor "jump" downward.
  //
  // Collapsing the top pane in fullscreen mode ensures the editor's top edge stays stable.
  const composerSplitTopCollapsed = ref(false)
  const SPLIT_TOP_COLLAPSE_DELAY_MS = 220
  let splitTopCollapseTimer: ReturnType<typeof setTimeout> | null = null

  const clearSplitTopCollapseTimer = () => {
    if (splitTopCollapseTimer === null) return
    try {
      clearTimeout(splitTopCollapseTimer)
    } catch {
      // ignore
    }
    splitTopCollapseTimer = null
  }

  const scheduleSplitTopCollapse = () => {
    clearSplitTopCollapseTimer()
    splitTopCollapseTimer = setTimeout(() => {
      splitTopCollapseTimer = null
      // Re-check conditions at execution time.
      if (!ui.isCompactTouch) return
      if (!editorFullscreen.value) return
      if (editorClosing.value) return
      composerSplitTopCollapsed.value = true
    }, SPLIT_TOP_COLLAPSE_DELAY_MS)
  }

  watch(
    () => [ui.isCompactTouch, editorFullscreen.value, editorClosing.value] as const,
    ([isCompactTouch, isFullscreen, isClosing]) => {
      clearSplitTopCollapseTimer()

      // Desktop/tablet: keep the normal split behavior.
      if (!isCompactTouch) {
        composerSplitTopCollapsed.value = false
        return
      }

      // Closing animation should reveal the message list again.
      if (!isFullscreen || isClosing) {
        composerSplitTopCollapsed.value = false
        return
      }

      // Delay collapse so the open transition still expands "up" from the bottom.
      composerSplitTopCollapsed.value = false
      scheduleSplitTopCollapse()
    },
    { immediate: true },
  )

  // Initialize from storage
  try {
    const raw = (localStorage.getItem(STORAGE_COMPOSER_USER_HEIGHT) || '').trim()
    const n = raw ? Number(raw) : NaN
    if (Number.isFinite(n) && n > 0) {
      composerUserHeight.value = Math.round(n)
      composerTargetHeight.value = Math.round(n)
    }
  } catch {
    // ignore
  }

  function pageHeight(): number {
    const el = pageRef.value
    const measured = el ? Math.round(el.getBoundingClientRect().height) : 0
    if (Number.isFinite(measured) && measured > 0) return measured
    if (typeof window === 'undefined') return 0
    return Math.max(0, Math.round(window.innerHeight || 0))
  }

  function regularComposerMaxHeight(): number | undefined {
    const height = pageHeight()
    if (!(height > 0)) return undefined
    return Math.max(MIN_DESKTOP_COMPOSER_HEIGHT, height - MIN_DESKTOP_TRANSCRIPT_HEIGHT)
  }

  function regularComposerTargetHeight(): number {
    const maxHeight = regularComposerMaxHeight()
    const preferred = Math.max(MIN_DESKTOP_COMPOSER_HEIGHT, composerUserHeight.value)
    return typeof maxHeight === 'number' ? Math.min(preferred, maxHeight) : preferred
  }

  function syncRegularComposerHeight() {
    if (!visible() || ui.isCompactLayout || editorFullscreen.value) return
    const maxHeight = regularComposerMaxHeight()
    composerMaxHeight.value = maxHeight
    composerTargetHeight.value = regularComposerTargetHeight()
  }

  // Compact mode uses a fixed, small editor while retaining the user's
  // persisted desktop preference for when the window becomes wide again.
  if (ui.isCompactLayout) composerTargetHeight.value = DEFAULT_MOBILE_COMPOSER_HEIGHT
  else syncRegularComposerHeight()

  watch(
    () => ui.isCompactLayout,
    (compact) => {
      if (editorFullscreen.value) return
      if (compact) {
        composerMaxHeight.value = undefined
        composerTargetHeight.value = DEFAULT_MOBILE_COMPOSER_HEIGHT
        return
      }
      syncRegularComposerHeight()
    },
  )

  function persistUserHeight(h: number) {
    if (!Number.isFinite(h) || h <= 0) return
    try {
      localStorage.setItem(STORAGE_COMPOSER_USER_HEIGHT, String(Math.round(h)))
    } catch {}
  }

  // Called when VerticalSplitPane updates the size (dragging)
  function handleComposerResize(newHeight: number) {
    if (ui.isCompactLayout || !Number.isFinite(newHeight)) return

    // If we are dragging, we update the target height immediately
    const maxHeight = regularComposerMaxHeight()
    const nextHeight = Math.max(
      MIN_DESKTOP_COMPOSER_HEIGHT,
      typeof maxHeight === 'number' ? Math.min(newHeight, maxHeight) : newHeight,
    )
    composerTargetHeight.value = nextHeight
    composerMaxHeight.value = maxHeight

    // If not in fullscreen (or if we decide dragging exits fullscreen/updates user pref), update user height
    if (!editorFullscreen.value) {
      composerUserHeight.value = nextHeight
      persistUserHeight(nextHeight)
    }
  }

  function resetComposerHeight() {
    if (ui.isCompactLayout || editorFullscreen.value) return
    composerUserHeight.value = DEFAULT_COMPOSER_HEIGHT
    composerTargetHeight.value = regularComposerTargetHeight()
    composerMaxHeight.value = regularComposerMaxHeight()
    persistUserHeight(DEFAULT_COMPOSER_HEIGHT)
  }

  function applyComposerUserHeight() {
    if (ui.isCompactLayout) return
    if (!editorFullscreen.value) {
      syncRegularComposerHeight()
    }
  }

  function syncFullscreenHeight() {
    if (!editorFullscreen.value || editorClosing.value) return

    const el = pageRef.value
    const h = el ? Math.round(el.getBoundingClientRect().height) : 0
    if (Number.isFinite(h) && h > 0) {
      composerTargetHeight.value = h
      return
    }

    composerTargetHeight.value = window.innerHeight
  }

  function openEditorFullscreen() {
    commandOpen.value = false
    composerPickerOpen.value = null
    modelPickerQuery.value = ''
    editorClosing.value = false
    editorFullscreen.value = true

    syncFullscreenHeight()

    void nextTick(() => {
      scrollToBottom('auto')

      // Mobile UX: don't auto-open the IME just because the user toggled fullscreen.
      if (!ui.isTouchPointer) {
        getComposerInput(composerRef.value)?.focus()
      }
    })
  }

  function closeEditorFullscreen() {
    if (!editorFullscreen.value && !editorClosing.value) return
    editorClosing.value = true

    // Mobile UX: collapsing the fullscreen editor should dismiss the IME.
    if (ui.isTouchPointer) {
      try {
        getComposerInput(composerRef.value)?.blur()
      } catch {
        // ignore
      }
    }

    // Animate/restore to the layout-appropriate regular height. A persisted
    // desktop preference must never overflow a newly compact/smaller window.
    composerTargetHeight.value = ui.isCompactLayout ? DEFAULT_MOBILE_COMPOSER_HEIGHT : regularComposerTargetHeight()
    composerMaxHeight.value = ui.isCompactLayout ? undefined : regularComposerMaxHeight()

    setTimeout(() => {
      editorFullscreen.value = false
      editorClosing.value = false

      // Keep desktop behavior (restore focus), but avoid reopening the keyboard on mobile.
      if (!ui.isTouchPointer) {
        getComposerInput(composerRef.value)?.focus()
      }
    }, 240) // Match transition duration
  }

  function toggleEditorFullscreen() {
    if (editorClosing.value) return
    if (editorFullscreen.value) {
      closeEditorFullscreen()
    } else {
      openEditorFullscreen()
    }
  }

  // Keep track of actual shell height for UI adjustments (like scroll nav position)
  let composerShellObserver: ResizeObserver | null = null
  let pageObserver: ResizeObserver | null = null

  const viewport = typeof window !== 'undefined' ? window.visualViewport : null

  onMounted(() => {
    syncComposerFullscreenRootFlag()

    // Keep app shell stable while the fullscreen composer is active.
    watch(() => [composerFullscreenActive.value, visible()], syncComposerFullscreenRootFlag, { immediate: true })
    if (pane) watch(pane.isVisible, () => handleWindowResize())

    if (typeof ResizeObserver !== 'undefined') {
      composerShellObserver = new ResizeObserver(handleWindowResize)

      const el = composerBarRef.value
      if (el) {
        composerShellObserver.observe(el)
        composerShellHeight.value = Math.round(el.getBoundingClientRect().height)
      }

      // Track chat page size changes that don't emit window.resize (iOS keyboard, dvh changes,
      // bottom-nav padding tweaks).
      pageObserver = new ResizeObserver(() => handleWindowResize())
      if (pageRef.value) {
        pageObserver.observe(pageRef.value)
      }
    }

    window.addEventListener('resize', handleWindowResize)
    viewport?.addEventListener('resize', handleWindowResize)
    viewport?.addEventListener('scroll', handleWindowResize)
  })

  function handleWindowResize() {
    if (!visible() || layoutFrame !== undefined) return
    layoutFrame = window.requestAnimationFrame(() => {
      layoutFrame = undefined
      if (!visible()) return
      const el = composerBarRef.value
      composerShellHeight.value = el ? Math.round(el.getBoundingClientRect().height) : 0
      measureLayout()
    })
  }
  function measureLayout() {
    if (editorFullscreen.value && !editorClosing.value) {
      syncFullscreenHeight()
      return
    }
    if (ui.isCompactLayout) {
      composerMaxHeight.value = undefined
      composerTargetHeight.value = DEFAULT_MOBILE_COMPOSER_HEIGHT
      return
    }
    syncRegularComposerHeight()
  }

  onBeforeUnmount(() => {
    // Ensure we don't leave the app shell in fullscreen state.
    try {
      fullscreenOwners.delete(fullscreenOwner)
      if (!fullscreenOwners.size) root?.removeAttribute('data-oc-composer-fullscreen')
      if (layoutFrame !== undefined) window.cancelAnimationFrame(layoutFrame)
    } catch {}

    if (composerShellObserver) {
      composerShellObserver.disconnect()
      composerShellObserver = null
    }
    if (pageObserver) {
      pageObserver.disconnect()
      pageObserver = null
    }
    window.removeEventListener('resize', handleWindowResize)
    viewport?.removeEventListener('resize', handleWindowResize)
    viewport?.removeEventListener('scroll', handleWindowResize)

    clearSplitTopCollapseTimer()
  })

  return {
    composerUserHeight,
    composerTargetHeight,
    composerMaxHeight,
    composerSplitTopCollapsed,
    applyComposerUserHeight,
    openEditorFullscreen,
    closeEditorFullscreen,
    toggleEditorFullscreen,
    handleComposerResize, // New export
    resetComposerHeight,
  }
}
