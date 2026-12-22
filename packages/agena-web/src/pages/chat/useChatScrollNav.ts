import { computed, nextTick, onScopeDispose, ref, watch, type Ref } from 'vue'

import { usePinnedScroll } from '@/composables/chat/usePinnedScroll'
import { useWorkspacePaneContext } from '@/app/workspace/workspacePaneContext'

import { timelineCurrentOrdinal, timelineTotal, type NavigableMessage } from './timelineOrdinal'
import { isQueueOnlyMessage } from './conversationMessages'
import type { MessageLike } from '@/components/chat/messageList.types'
import type { ListMessagesOptions } from '@/stores/chat/api'

type UiLike = { isCompactLayout: boolean; isCompactTouch: boolean }
type ChatPartValue = unknown
type ChatMessageLike = {
  info?: { role?: string; id?: string; userMessageOrdinal?: number }
  parts?: ChatPartValue[]
}

type ChatLike = {
  selectedSessionId: string | null
  messages: ChatMessageLike[]
  messagesLoading: boolean
  selectedHistory: { loading: boolean; exhausted: boolean; userMessageCount?: number | null }
  loadOlderMessages: (sid: string, options?: ListMessagesOptions) => Promise<boolean>
}

export const NAV_TARGET_TOP_OFFSET_PX = 72
const MAX_NAV_PREV_PAGES = 3
const MAX_NAV_JUMP_PAGES = 32

export function useChatScrollNav(opts: {
  chat: ChatLike
  ui: UiLike
  composerFullscreenActive: Ref<boolean>
  composerShellHeight: Ref<number>
  composerDividerHitPx: number
}) {
  const { chat, ui, composerFullscreenActive, composerShellHeight, composerDividerHitPx } = opts
  const pane = useWorkspacePaneContext()

  const loadingOlder = computed(() => chat.selectedHistory.loading)

  function hasUserTextPart(part: ChatPartValue): boolean {
    if (!part || typeof part !== 'object') return false
    const maybe = part as {
      type?: ChatPartValue
      synthetic?: ChatPartValue
      ignored?: ChatPartValue
      text?: ChatPartValue
    }
    return (
      maybe.type === 'text' &&
      maybe.synthetic !== true &&
      maybe.ignored !== true &&
      typeof maybe.text === 'string' &&
      maybe.text.trim().length > 0
    )
  }

  // Navigable user messages carrying their server-assigned absolute ordinal.
  // The ordinal is what lets the counter show a true conversation position
  // even though only the newest pages are loaded into `chat.messages`.
  const navigableMessages = computed<NavigableMessage[]>(() => {
    const out: NavigableMessage[] = []
    for (const m of chat.messages) {
      const role = String(m?.info?.role || '')
      // Only navigate between user messages.
      if (role !== 'user' || isQueueOnlyMessage(m as MessageLike)) continue
      const id = typeof m?.info?.id === 'string' ? m.info.id.trim() : ''
      if (!id) continue
      const hasText = Array.isArray(m?.parts) ? m.parts.some((p: ChatPartValue) => hasUserTextPart(p)) : false
      if (!hasText) continue
      const ordinalRaw = (m?.info as { userMessageOrdinal?: unknown } | undefined)?.userMessageOrdinal
      out.push({
        id,
        ordinal:
          typeof ordinalRaw === 'number' && Number.isFinite(ordinalRaw) && ordinalRaw > 0
            ? Math.floor(ordinalRaw)
            : null,
      })
    }
    return out
  })

  const navigableMessageIds = computed<string[]>(() => navigableMessages.value.map((entry) => entry.id))

  const navIndex = ref(0)
  let navRaf: number | null = null
  let navRequestGeneration = 0
  let navPrevInFlight = false

  function messageElId(messageId: string) {
    return `${pane?.windowId.value || 'page'}-msg-${messageId}`
  }

  function resolveMessageElement(messageId: string): HTMLElement | null {
    if (typeof document !== 'undefined') {
      const byId = document.getElementById(messageElId(messageId))
      if (byId) return byId
    }
    const scroller = scrollEl.value
    if (scroller) {
      const escaped =
        typeof CSS !== 'undefined' && typeof CSS.escape === 'function'
          ? CSS.escape(messageId)
          : messageId.replace(/\\/g, '\\\\').replace(/"/g, '\\"')
      return scroller.querySelector<HTMLElement>(`[data-message-id="${escaped}"]`)
    }
    return null
  }

  function updateNavIndexFromScroll(el: HTMLElement | null) {
    if (navRaf !== null) return
    navRaf = window.requestAnimationFrame(() => {
      navRaf = null
      if (viewportMode.value === 'navigating_to_target' || navPrevInFlight) return
      if (!el) return
      const ids = navigableMessageIds.value
      if (!ids.length) return

      // Compare message tops against the deterministic navigation landing line
      // (`viewportTop + NAV_TARGET_TOP_OFFSET_PX`) so jumping to a target never
      // flips the index on the first subsequent scroll frame.
      const targetY = el.getBoundingClientRect().top + NAV_TARGET_TOP_OFFSET_PX
      const topOf = (i: number) => {
        const node = resolveMessageElement(ids[i]!)
        if (!node) return Infinity
        return node.getBoundingClientRect().top
      }
      // User anchors follow transcript order. Read O(log N) rectangles rather
      // than forcing every retained message to lay out on each scroll frame.
      let low = 0
      let high = ids.length - 1
      while (low < high) {
        const middle = (low + high) >>> 1
        if (topOf(middle) < targetY) low = middle + 1
        else high = middle
      }
      navIndex.value = low > 0 && Math.abs(topOf(low - 1) - targetY) < Math.abs(topOf(low) - targetY) ? low - 1 : low
    })
  }

  let pendingOlderOptions: ListMessagesOptions | undefined

  const pinned = usePinnedScroll({
    bottomThresholdPx: 140,
    isVisible: () => !pane || pane.isVisible.value,
    sessionId: () => chat.selectedSessionId,
    onScroll: () => {
      // scrollEl ref is provided by the composable, but we only need its current element.
      updateNavIndexFromScroll(scrollEl.value)
    },
    canLoadOlder: () => {
      const sid = chat.selectedSessionId
      if (!sid) return false
      if (loadingOlder.value) return false
      if (chat.messages.length === 0) return false
      return !chat.selectedHistory.exhausted
    },
    loadOlder: async () => {
      const sid = chat.selectedSessionId
      if (!sid) return false
      const options = pendingOlderOptions
      pendingOlderOptions = undefined
      return options ? await chat.loadOlderMessages(sid, options) : await chat.loadOlderMessages(sid)
    },
  })

  const {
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
  } = pinned

  function scrollToMessageId(messageId: string): boolean {
    return navigateToTarget(() => resolveMessageElement(messageId), {
      topOffsetPx: NAV_TARGET_TOP_OFFSET_PX,
    })
  }

  const navBottomOffset = computed(() => {
    const base = ui.isCompactTouch ? 96 : 112
    const divider = !composerFullscreenActive.value && !ui.isCompactLayout ? composerDividerHitPx : 0
    const height = composerShellHeight.value + divider
    if (!height) return `${base}px`
    return `${Math.max(base, height + 12)}px`
  })

  const navTotal = computed(() => timelineTotal(navigableMessages.value, chat.selectedHistory.userMessageCount))

  const navTotalLabel = computed(() => String(navTotal.value))

  /**
   * Absolute 1-based position of the user message aligned with the viewport
   * reading line. `navIndex` is only a position inside the loaded window, which
   * is the newest suffix of the conversation; the server ordinal is what turns
   * it into a true conversation index. When an ordinal has not arrived yet the
   * same value is derived from the authoritative total instead.
   */
  const navCurrentOrdinal = computed(() =>
    timelineCurrentOrdinal(navigableMessages.value, navIndex.value, navTotal.value),
  )

  function navPrev(): Promise<void> {
    return (async () => {
      const ids = navigableMessageIds.value
      if (!ids.length) return

      const sid = String(chat.selectedSessionId || '').trim()
      if (!sid) return

      const generation = ++navRequestGeneration

      // At the beginning of the loaded window: target the previous user message
      // ordinal in a single request when available, with a bounded fallback loop
      // if ordinal metadata is missing or the server hit its per-request run cap.
      if (navIndex.value <= 0) {
        if (chat.selectedHistory.exhausted || chat.selectedHistory.loading || navPrevInFlight) return

        const currentEntry = navigableMessages.value[0]
        const currentId = currentEntry?.id || ''
        if (!currentId) return

        const targetOrdinal =
          typeof currentEntry?.ordinal === 'number' && currentEntry.ordinal > 1 ? currentEntry.ordinal - 1 : null
        const targetOptions: ListMessagesOptions | undefined =
          targetOrdinal !== null ? { untilUserMessageOrdinal: targetOrdinal } : undefined

        navPrevInFlight = true
        try {
          for (let page = 0; page < MAX_NAV_PREV_PAGES; page += 1) {
            if (generation !== navRequestGeneration || String(chat.selectedSessionId || '').trim() !== sid) return

            pendingOlderOptions = targetOptions
            let ok = false
            try {
              ok = await loadOlderAndPreserveViewport({ bypassThrottle: true })
            } finally {
              pendingOlderOptions = undefined
            }
            await nextTick()

            if (generation !== navRequestGeneration || String(chat.selectedSessionId || '').trim() !== sid) return

            const updatedIds = navigableMessageIds.value
            const anchorIdx = updatedIds.indexOf(currentId)
            if (anchorIdx > 0) {
              const targetId = updatedIds[anchorIdx - 1]
              if (targetId) {
                navIndex.value = anchorIdx - 1
                scrollToMessageId(targetId)
              }
              return
            }

            if (!ok || chat.selectedHistory.exhausted) return
          }
        } finally {
          navPrevInFlight = false
        }
        return
      }

      const nextIdx = Math.max(0, navIndex.value - 1)
      const id = ids[nextIdx]
      if (!id) return
      navIndex.value = nextIdx
      scrollToMessageId(id)
    })()
  }

  function navNext() {
    navRequestGeneration += 1
    const ids = navigableMessageIds.value
    if (!ids.length) return
    const nextIdx = Math.min(ids.length - 1, navIndex.value + 1)
    navIndex.value = nextIdx
    const id = ids[nextIdx]
    if (!id) return
    scrollToMessageId(id)
  }

  function findNavigableIndex(target: { id?: string; ordinal?: number | null }): number {
    const entries = navigableMessages.value
    const targetId = typeof target.id === 'string' ? target.id.trim() : ''
    if (targetId) {
      const byId = entries.findIndex((entry) => entry.id === targetId)
      if (byId >= 0) return byId
    }
    const targetOrdinal =
      typeof target.ordinal === 'number' && Number.isFinite(target.ordinal) && target.ordinal > 0
        ? Math.floor(target.ordinal)
        : null
    if (targetOrdinal !== null) {
      const byOrdinal = entries.findIndex((entry) => entry.ordinal === targetOrdinal)
      if (byOrdinal >= 0) return byOrdinal
      const total = navTotal.value
      for (let i = 0; i < entries.length; i += 1) {
        if (timelineCurrentOrdinal(entries, i, total) === targetOrdinal) return i
      }
    }
    return -1
  }

  function navToMessage(target: { id?: string; ordinal?: number | null }): Promise<void> {
    return (async () => {
      const sid = String(chat.selectedSessionId || '').trim()
      if (!sid) return

      const generation = ++navRequestGeneration
      const existingIdx = findNavigableIndex(target)
      if (existingIdx >= 0) {
        const id = navigableMessageIds.value[existingIdx]
        if (!id) return
        navIndex.value = existingIdx
        scrollToMessageId(id)
        return
      }

      const targetOrdinal =
        typeof target.ordinal === 'number' && Number.isFinite(target.ordinal) && target.ordinal > 0
          ? Math.floor(target.ordinal)
          : null
      if (chat.selectedHistory.exhausted || chat.selectedHistory.loading || navPrevInFlight) return

      const targetOptions: ListMessagesOptions | undefined =
        targetOrdinal !== null ? { untilUserMessageOrdinal: targetOrdinal } : undefined

      navPrevInFlight = true
      try {
        for (let page = 0; page < MAX_NAV_JUMP_PAGES; page += 1) {
          if (generation !== navRequestGeneration || String(chat.selectedSessionId || '').trim() !== sid) return

          pendingOlderOptions = targetOptions
          let ok = false
          try {
            ok = await loadOlderAndPreserveViewport({ bypassThrottle: true })
          } finally {
            pendingOlderOptions = undefined
          }
          await nextTick()

          if (generation !== navRequestGeneration || String(chat.selectedSessionId || '').trim() !== sid) return

          const foundIdx = findNavigableIndex(target)
          if (foundIdx >= 0) {
            const foundId = navigableMessageIds.value[foundIdx]
            if (foundId) {
              navIndex.value = foundIdx
              scrollToMessageId(foundId)
            }
            return
          }

          if (!ok || chat.selectedHistory.exhausted) return
        }
      } finally {
        navPrevInFlight = false
      }
    })()
  }

  watch(
    () => chat.selectedSessionId,
    () => {
      navRequestGeneration += 1
    },
  )

  onScopeDispose(() => {
    navRequestGeneration += 1
    if (navRaf !== null) {
      window.cancelAnimationFrame(navRaf)
      navRaf = null
    }
  })

  return {
    loadingOlder,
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
    navigableMessageIds,
    navIndex,
    navBottomOffset,
    navTotal,
    navTotalLabel,
    navCurrentOrdinal,
    navPrev,
    navNext,
    navToMessage,
  }
}
