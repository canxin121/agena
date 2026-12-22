<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, watch } from 'vue'
import { PopoverTrigger } from 'radix-vue'
import { useI18n } from 'vue-i18n'
import { RiCloseLine, RiListUnordered, RiLoader4Line, RiRefreshLine, RiSearchLine } from '@remixicon/vue'

import IconButton from '@/components/ui/IconButton.vue'
import PopoverSurface from '@/components/ui/PopoverSurface.vue'
import { isImeComposing } from '@/lib/imeKeyboard'
import {
  buildUserMessageHistoryItems,
  filterUserMessageHistoryItems,
  type UserMessageHistoryItem,
  type UserMessageHistoryTarget,
} from '@/pages/chat/userMessageHistory'
import { getLoadedParts, getSessionMessageIndex, type AgenaMessageIndexEntry, type AgenaPart } from '@/stores/chat/api'
import type { MessageEntry } from '@/types/chat'

const props = defineProps<{
  sessionId: string | null
  messages: MessageEntry[]
  historyExhausted: boolean
  serverUserMessageCount?: number | null
  currentOrdinal: number
  totalCount: number
  totalLabel: string
  showTimestamps: boolean
  formatTime: (ms?: number) => string
  isTouchPointer: boolean
  isCompactLayout: boolean
  loadingJump?: boolean
}>()

const emit = defineEmits<{
  (event: 'select', target: UserMessageHistoryTarget): void
}>()

const { t } = useI18n()

const open = ref(false)
const query = ref('')
const activeIndex = ref(0)
const listRef = ref<HTMLElement | null>(null)
const searchInputRef = ref<HTMLInputElement | null>(null)

const loadingIndex = ref(false)
const loadError = ref('')
const cachedSessionId = ref('')
const cachedTotalCount = ref(-1)
const indexEntries = ref<AgenaMessageIndexEntry[] | null>(null)
const remotePartsById = ref<Map<string, AgenaPart>>(new Map())

let fetchController: AbortController | null = null
let fetchGeneration = 0

function cancelFetch() {
  fetchGeneration += 1
  if (fetchController) {
    fetchController.abort()
    fetchController = null
  }
  loadingIndex.value = false
}

function resetCache() {
  cancelFetch()
  cachedSessionId.value = ''
  cachedTotalCount.value = -1
  indexEntries.value = null
  remotePartsById.value = new Map()
  loadError.value = ''
}

const allItems = computed<UserMessageHistoryItem[]>(() =>
  buildUserMessageHistoryItems({
    messages: props.messages,
    serverUserMessageCount: props.serverUserMessageCount,
    indexEntries: cachedSessionId.value === (props.sessionId || '') ? indexEntries.value : null,
    remotePartsById: cachedSessionId.value === (props.sessionId || '') ? remotePartsById.value : null,
  }),
)

const filteredItems = computed<UserMessageHistoryItem[]>(() =>
  filterUserMessageHistoryItems(allItems.value, query.value),
)

const displayCountLabel = computed(() => {
  const total = Math.max(props.totalCount, allItems.value.length)
  if (query.value.trim()) {
    return `${filteredItems.value.length} / ${total}`
  }
  return String(total)
})

function loadedMessageIdSet(): Set<string> {
  const ids = new Set<string>()
  for (const message of props.messages) {
    if (String(message?.info?.role || '') !== 'user') continue
    const id = typeof message?.info?.id === 'string' ? message.info.id.trim() : ''
    if (id) ids.add(id)
  }
  return ids
}

function needsRemoteHistory(): boolean {
  const sid = String(props.sessionId || '').trim()
  if (!sid) return false
  if (props.historyExhausted) return false
  const loadedCount = loadedMessageIdSet().size
  return loadedCount < props.totalCount || !props.historyExhausted
}

async function ensureFullHistory(force = false) {
  const sid = String(props.sessionId || '').trim()
  if (!sid) return
  if (!needsRemoteHistory()) return
  if (
    !force &&
    cachedSessionId.value === sid &&
    cachedTotalCount.value === props.totalCount &&
    indexEntries.value !== null &&
    !loadError.value
  ) {
    return
  }

  cancelFetch()
  const generation = ++fetchGeneration
  const controller = new AbortController()
  fetchController = controller
  loadingIndex.value = true
  loadError.value = ''

  try {
    const index = await getSessionMessageIndex(sid, controller.signal)
    if (generation !== fetchGeneration || controller.signal.aborted) return

    const userEntries = index.entries.filter((entry) => entry.role === 'user')
    const loadedIds = loadedMessageIdSet()
    const existingRemote = cachedSessionId.value === sid ? remotePartsById.value : new Map<string, AgenaPart>()
    const missingAnchorIds = userEntries
      .map((entry) => String(entry.anchor_part_id))
      .filter((id) => !loadedIds.has(id) && !existingRemote.has(id))

    const nextRemote = new Map(existingRemote)
    if (missingAnchorIds.length > 0) {
      const fetchedParts = await getLoadedParts(sid, missingAnchorIds)
      if (generation !== fetchGeneration || controller.signal.aborted) return
      for (const part of fetchedParts) {
        if (typeof part?.part_id === 'number') {
          nextRemote.set(String(part.part_id), part)
        }
      }
    }

    cachedSessionId.value = sid
    cachedTotalCount.value = props.totalCount
    indexEntries.value = index.entries
    remotePartsById.value = nextRemote
  } catch (err) {
    if (generation !== fetchGeneration || controller.signal.aborted) return
    loadError.value = err instanceof Error && err.message ? err.message : t('chat.page.nav.userMessageHistoryLoadError')
  } finally {
    if (generation === fetchGeneration) {
      loadingIndex.value = false
      fetchController = null
    }
  }
}

function syncActiveToCurrent(scrollBehavior: ScrollBehavior = 'auto') {
  const items = filteredItems.value
  if (!items.length) {
    activeIndex.value = 0
    return
  }
  const currentIdx = items.findIndex((item) => item.ordinal === props.currentOrdinal)
  activeIndex.value = currentIdx >= 0 ? currentIdx : items.length - 1
  void nextTick(() => scrollRowIntoView(activeIndex.value, scrollBehavior))
}

function scrollRowIntoView(index: number, behavior: ScrollBehavior = 'auto') {
  const container = listRef.value
  if (!container) return
  const row = container.querySelector<HTMLElement>(`[data-history-index="${index}"]`)
  row?.scrollIntoView({ block: 'nearest', behavior })
}

function selectItem(item: UserMessageHistoryItem) {
  open.value = false
  emit('select', { id: item.id, ordinal: item.ordinal })
}

function onPopoverKeydown(event: KeyboardEvent) {
  if (isImeComposing(event)) return
  const items = filteredItems.value
  if (!items.length) return
  if (event.key === 'ArrowDown') {
    event.preventDefault()
    activeIndex.value = (activeIndex.value + 1) % items.length
    scrollRowIntoView(activeIndex.value)
  } else if (event.key === 'ArrowUp') {
    event.preventDefault()
    activeIndex.value = (activeIndex.value - 1 + items.length) % items.length
    scrollRowIntoView(activeIndex.value)
  } else if (event.key === 'Home') {
    if (document.activeElement === searchInputRef.value) return
    event.preventDefault()
    activeIndex.value = 0
    scrollRowIntoView(0)
  } else if (event.key === 'End') {
    if (document.activeElement === searchInputRef.value) return
    event.preventDefault()
    activeIndex.value = items.length - 1
    scrollRowIntoView(activeIndex.value)
  } else if (event.key === 'Enter') {
    const selected = items[activeIndex.value]
    if (!selected) return
    event.preventDefault()
    selectItem(selected)
  }
}

watch(open, (isOpen) => {
  if (isOpen) {
    query.value = ''
    syncActiveToCurrent('auto')
    void ensureFullHistory()
  } else {
    cancelFetch()
  }
})

watch(query, () => {
  if (!open.value) return
  activeIndex.value = 0
  void nextTick(() => scrollRowIntoView(0))
})

watch(
  () => filteredItems.value.length,
  (len) => {
    if (!open.value) return
    if (activeIndex.value >= len) {
      activeIndex.value = Math.max(0, len - 1)
    }
  },
)

watch(
  () => props.sessionId,
  () => {
    open.value = false
    query.value = ''
    resetCache()
  },
)

onBeforeUnmount(() => {
  cancelFetch()
})
</script>

<template>
  <PopoverSurface
    v-model:open="open"
    :side="isCompactLayout ? 'top' : 'left'"
    align="end"
    :side-offset="8"
    :collision-padding="12"
    :initial-focus="isTouchPointer ? undefined : '[data-user-history-search]'"
    class="w-[min(22rem,calc(100vw-1.5rem))] overflow-hidden p-0"
    @keydown="onPopoverKeydown"
  >
    <template #trigger>
      <PopoverTrigger as-child>
        <button
          type="button"
          class="pointer-events-auto inline-flex items-center gap-1 rounded-full border border-border/60 bg-background/85 px-2 py-0.5 text-[10px] font-medium text-muted-foreground backdrop-blur transition-colors hover:border-border hover:bg-accent hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring select-none"
          :class="open ? 'border-primary/50 bg-accent text-foreground' : ''"
          :title="t('chat.page.nav.userMessageHistory')"
          :aria-label="t('chat.page.nav.userMessageHistory')"
          :aria-expanded="open"
          aria-haspopup="dialog"
          data-user-history-trigger="true"
        >
          <RiLoader4Line v-if="loadingJump" class="h-3 w-3 shrink-0 animate-spin" aria-hidden="true" />
          <RiListUnordered v-else class="h-3 w-3 shrink-0 opacity-75" aria-hidden="true" />
          <span>{{ currentOrdinal }} / {{ totalLabel }}</span>
        </button>
      </PopoverTrigger>
    </template>

    <div class="flex max-h-[min(26rem,65vh)] flex-col">
      <div class="flex items-center justify-between gap-2 border-b border-border/60 px-3 py-2">
        <div class="flex min-w-0 items-center gap-1.5">
          <span class="truncate text-xs font-semibold text-foreground">
            {{ t('chat.page.nav.userMessageHistory') }}
          </span>
          <span
            class="shrink-0 rounded-full bg-muted px-1.5 py-0.5 text-[10px] font-medium tabular-nums text-muted-foreground"
          >
            {{ displayCountLabel }}
          </span>
        </div>
        <IconButton
          variant="ghost"
          size="xs"
          class="h-6 w-6 shrink-0"
          :aria-label="t('chat.page.nav.userMessageHistoryClose')"
          :is-touch-pointer="isTouchPointer"
          @click="open = false"
        >
          <RiCloseLine class="h-3.5 w-3.5" />
        </IconButton>
      </div>

      <div class="border-b border-border/60 px-2.5 py-2">
        <div class="relative flex items-center">
          <RiSearchLine
            class="pointer-events-none absolute left-2.5 h-3.5 w-3.5 text-muted-foreground/75"
            aria-hidden="true"
          />
          <input
            ref="searchInputRef"
            v-model="query"
            type="text"
            data-user-history-search="true"
            class="h-7 w-full rounded-md border border-border/70 bg-background/70 pl-8 pr-7 text-xs text-foreground placeholder:text-muted-foreground/70 focus:border-primary/60 focus:outline-none focus:ring-1 focus:ring-ring"
            :placeholder="t('chat.page.nav.userMessageHistorySearch')"
            :aria-label="t('chat.page.nav.userMessageHistorySearch')"
          />
          <button
            v-if="query"
            type="button"
            class="absolute right-1.5 inline-flex h-5 w-5 items-center justify-center rounded text-muted-foreground hover:bg-accent hover:text-foreground"
            :aria-label="t('chat.page.nav.userMessageHistoryClose')"
            @click="query = ''"
          >
            <RiCloseLine class="h-3 w-3" />
          </button>
        </div>
      </div>

      <div
        v-if="loadingIndex"
        class="flex items-center gap-1.5 border-b border-border/50 bg-muted/25 px-3 py-1.5 text-[11px] text-muted-foreground"
      >
        <RiLoader4Line class="h-3 w-3 shrink-0 animate-spin" aria-hidden="true" />
        <span>{{ t('chat.page.nav.userMessageHistoryLoading') }}</span>
      </div>

      <div
        v-else-if="loadError"
        class="flex items-center justify-between gap-2 border-b border-border/50 bg-destructive/10 px-3 py-1.5 text-[11px] text-destructive"
      >
        <span class="min-w-0 truncate" :title="loadError">{{ t('chat.page.nav.userMessageHistoryLoadError') }}</span>
        <button
          type="button"
          class="inline-flex shrink-0 items-center gap-1 rounded px-1.5 py-0.5 text-[11px] font-medium hover:bg-destructive/15"
          @click="ensureFullHistory(true)"
        >
          <RiRefreshLine class="h-3 w-3" aria-hidden="true" />
          <span>{{ t('chat.page.nav.userMessageHistoryRetry') }}</span>
        </button>
      </div>

      <div ref="listRef" class="min-h-0 flex-1 overflow-y-auto p-1.5" role="listbox">
        <div v-if="!filteredItems.length" class="px-3 py-6 text-center text-xs text-muted-foreground">
          {{
            query.trim() ? t('chat.page.nav.userMessageHistoryNoMatches') : t('chat.page.nav.userMessageHistoryEmpty')
          }}
        </div>

        <button
          v-for="(item, idx) in filteredItems"
          :key="`${item.ordinal}:${item.id}`"
          type="button"
          role="option"
          :aria-selected="idx === activeIndex"
          :data-history-index="idx"
          :title="item.fullText || t('chat.page.nav.userMessageHistoryAttachmentOnly')"
          class="group flex w-full flex-col gap-0.5 rounded-lg px-2.5 py-2 text-left transition-colors focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring"
          :class="[
            idx === activeIndex ? 'bg-accent text-foreground' : 'hover:bg-accent/60 text-foreground/90',
            item.ordinal === currentOrdinal ? 'ring-1 ring-primary/35' : '',
          ]"
          @mouseenter="activeIndex = idx"
          @click="selectItem(item)"
        >
          <div class="flex items-center justify-between gap-2">
            <span
              class="inline-flex items-center rounded px-1.5 py-0.25 text-[10px] font-semibold tabular-nums"
              :class="
                item.ordinal === currentOrdinal
                  ? 'bg-primary/15 text-primary'
                  : 'bg-muted/80 text-muted-foreground group-hover:text-foreground'
              "
            >
              #{{ item.ordinal }}
            </span>
            <span
              v-if="showTimestamps && item.createdAt"
              class="shrink-0 text-[10px] tabular-nums text-muted-foreground/80"
            >
              {{ formatTime(item.createdAt) }}
            </span>
          </div>
          <p class="line-clamp-2 break-words text-xs leading-relaxed">
            {{ item.preview || t('chat.page.nav.userMessageHistoryAttachmentOnly') }}
          </p>
        </button>
      </div>
    </div>
  </PopoverSurface>
</template>
