<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import {
  RiArrowDownLine,
  RiArrowDownSLine,
  RiCloseLine,
  RiHistoryLine,
  RiLoader4Line,
  RiQuestionLine,
  RiRefreshLine,
} from '@remixicon/vue'

import MessageList from '@/components/chat/MessageList.vue'
import type { MessageLike, TranscriptDisplayPart } from '@/components/chat/messageList.types'
import Button from '@/components/ui/Button.vue'
import IconButton from '@/components/ui/IconButton.vue'
import { replyTextForCopy } from '@/features/inlineUi/copy'
import { formatTimeHM } from '@/i18n/intl'
import { isAssistantMessageStreaming, isRunInFlight } from '@/lib/chatRunState'
import { copyTextToClipboard } from '@/lib/clipboard'
import { activityInitiallyExpandedForPart as resolveActivityInitiallyExpanded } from '@/pages/chat/transcriptExpansion'
import { useChatRenderBlocks } from '@/pages/chat/useChatRenderBlocks'
import { useBtwStore } from '@/stores/btw'
import { useChatStoreUnscoped } from '@/stores/chat'
import { compareChatIds } from '@/stores/chat/messageIndex'
import { useSettingsStore } from '@/stores/settings'
import { useToastsStore } from '@/stores/toasts'
import { useUiStore } from '@/stores/ui'
import type { MessageEntry, MessageFold } from '@/types/chat'

const props = defineProps<{
  sessionId: string
  portalTarget?: HTMLElement | null
}>()
const { t } = useI18n()
const btw = useBtwStore()
const chat = useChatStoreUnscoped()
const settings = useSettingsStore()
const toasts = useToastsStore()
const ui = useUiStore()

const state = computed(() => btw.sessions.get(props.sessionId))
const childSessionId = computed(() => state.value?.childSessionId ?? null)

const allChildMessages = computed<MessageEntry[]>(() =>
  childSessionId.value ? chat.getMessagesForSession(childSessionId.value) : [],
)

const btwOnlyMessages = computed<MessageEntry[]>(() => {
  const forkHead = state.value?.forkHeadPartId
  if (!forkHead) return allChildMessages.value
  return allChildMessages.value.filter((entry) => compareChatIds(String(entry.info.id), forkHead) > 0)
})

const visibleMessages = computed<MessageEntry[]>(() =>
  state.value?.showInheritedContext ? allChildMessages.value : btwOnlyMessages.value,
)

const btwTurnCount = computed(
  () => btwOnlyMessages.value.filter((entry) => entry.info.role === 'user').length,
)

const execution = computed(() => (childSessionId.value ? chat.getSessionExecution(childSessionId.value) : null))
const currentPhase = computed(() => execution.value?.phase || 'idle')
const isRunning = computed(() =>
  Boolean(
    state.value?.creating ||
      state.value?.submitting ||
      (childSessionId.value && (chat.sessionIsBusy(childSessionId.value) || isRunInFlight(currentPhase.value))),
  ),
)

const pendingAttention = computed(() =>
  childSessionId.value ? chat.getSessionAttention(childSessionId.value) : null,
)
const childHistory = computed(() =>
  childSessionId.value ? chat.getSessionHistory(childSessionId.value) : null,
)
const loadingOlder = ref(false)

const showThinking = computed(() => Boolean(settings.data?.showThinking ?? true))
const showTimestamps = computed(() => Boolean(settings.data?.showTimestamps ?? false))

const chatProjectionSource = {
  get messages() {
    return visibleMessages.value as unknown as MessageLike[]
  },
}

const renderBlocksApi = useChatRenderBlocks({
  chat: chatProjectionSource,
  settings,
  showThinking,
  formatTime: formatTimeHM,
})

const { renderBlocks, getTextParts, activityCollapseSignal } = renderBlocksApi

function isPartExpanded(part: TranscriptDisplayPart): boolean {
  const initiallyExpanded = resolveActivityInitiallyExpanded(part, {
    showThinking: showThinking.value,
    defaultExpanded: 'auto',
  })
  return renderBlocksApi.transcriptPartExpanded(part, initiallyExpanded)
}

function handlePartToggle(part: TranscriptDisplayPart, expanded: boolean) {
  renderBlocksApi.setActivityExpanded(part.key, expanded)
}

async function handleFoldExpand(fold: MessageFold, all: boolean) {
  if (!childSessionId.value) return
  await chat.loadFoldedActivity(childSessionId.value, fold, all)
}

function isStreamingAssistantMessage(message: MessageLike): boolean {
  return isAssistantMessageStreaming(message?.info)
}

const showRunLoading = computed(() => {
  if (!isRunning.value) return false
  const last = renderBlocks.value[renderBlocks.value.length - 1]
  if (last?.kind === 'message' && isStreamingAssistantMessage(last.message)) return false
  return true
})

const copiedMessageId = ref('')
let copyResetTimer: ReturnType<typeof setTimeout> | undefined

async function handleCopyMessage(message: MessageLike) {
  const id = typeof message?.info?.id === 'string' ? message.info.id : ''
  try {
    const text = await replyTextForCopy(
      Array.isArray(message?.parts) ? message.parts : [],
      (part) =>
        getTextParts([part])
          .map((p) => (typeof p?.text === 'string' ? p.text : ''))
          .join('\n\n'),
      childSessionId.value,
      message?.info?.role === 'assistant',
    )
    if (!text) return
    await copyTextToClipboard(text)
    copiedMessageId.value = id
    clearTimeout(copyResetTimer)
    copyResetTimer = setTimeout(() => {
      if (copiedMessageId.value === id) copiedMessageId.value = ''
    }, 1500)
  } catch {
    toasts.push('error', t('common.copyFailed'))
  }
}

async function handleLoadOlder() {
  if (!childSessionId.value || loadingOlder.value) return
  loadingOlder.value = true
  try {
    await chat.loadOlderMessages(childSessionId.value)
  } finally {
    loadingOlder.value = false
  }
}

// Auto-scroll management inside the floating popup transcript.
const scrollEl = ref<HTMLElement | null>(null)
const inputEl = ref<HTMLTextAreaElement | null>(null)
const isAtBottom = ref(true)

function updateAtBottom() {
  const el = scrollEl.value
  if (!el) return
  const distance = el.scrollHeight - el.scrollTop - el.clientHeight
  isAtBottom.value = distance <= 48
}

function scrollToBottom(behavior: ScrollBehavior = 'auto') {
  const el = scrollEl.value
  if (!el) return
  el.scrollTo({ top: el.scrollHeight, behavior })
  isAtBottom.value = true
}

watch(
  () => [
    renderBlocks.value.length,
    visibleMessages.value.reduce((acc, m) => acc + (m.parts?.length ?? 0), 0),
    visibleMessages.value[visibleMessages.value.length - 1]?.parts
      ?.map((p) => (typeof p.text === 'string' ? p.text.length : 0))
      .reduce((a, b) => a + b, 0) ?? 0,
  ],
  async () => {
    if (!state.value?.expanded || !isAtBottom.value) return
    await nextTick()
    scrollToBottom('auto')
  },
)

watch(
  () => state.value?.expanded,
  async (expanded) => {
    if (!expanded) return
    await nextTick()
    scrollToBottom('auto')
    inputEl.value?.focus({ preventScroll: true })
  },
  { immediate: true },
)

watch(
  () => state.value?.focusRequest,
  async (request) => {
    if (!request) return
    const sessionId = props.sessionId
    await nextTick()
    if (sessionId === props.sessionId && state.value?.focusRequest === request) {
      state.value.focusRequest = 0
      inputEl.value?.focus({ preventScroll: true })
    }
  },
  { immediate: true },
)

function handleComposerKeydown(event: KeyboardEvent) {
  if (event.key === 'Escape') {
    event.preventDefault()
    btw.minimize(props.sessionId)
    return
  }
  if (event.key === 'Enter' && !event.shiftKey && !event.isComposing) {
    event.preventDefault()
    void btw.submit(props.sessionId)
  }
}

const dialogRef = ref<HTMLElement | null>(null)

function handleWindowKeydown(event: KeyboardEvent) {
  if (event.key !== 'Escape' || !state.value?.expanded) return
  const container = dialogRef.value || props.portalTarget
  const target = event.target instanceof Node ? event.target : null
  const active = document.activeElement instanceof Node ? document.activeElement : null
  if (container && !container.contains(target) && !container.contains(active)) return
  event.preventDefault()
  btw.minimize(props.sessionId)
}

onMounted(() => {
  window.addEventListener('keydown', handleWindowKeydown)
})

onBeforeUnmount(() => {
  window.removeEventListener('keydown', handleWindowKeydown)
  clearTimeout(copyResetTimer)
})
</script>

<template>
  <button
    v-if="state"
    type="button"
    class="inline-flex h-7 items-center gap-1.5 rounded-md border px-2 text-xs font-medium transition-colors"
    :class="
      state.expanded
        ? 'border-primary/40 bg-primary/10 text-primary'
        : 'border-border/70 bg-background/80 text-muted-foreground hover:bg-muted/60 hover:text-foreground'
    "
    :title="t('chat.btw.inlineHint')"
    :aria-label="t('chat.btw.sectionTitle')"
    :aria-expanded="state.expanded"
    @click="state.expanded = !state.expanded"
  >
    <RiLoader4Line v-if="isRunning" class="h-3.5 w-3.5 shrink-0 animate-spin text-primary" />
    <RiQuestionLine v-else class="h-3.5 w-3.5 shrink-0" />
    <span>{{ t('chat.btw.sectionTitle') }}</span>
    <span
      v-if="btwTurnCount > 0"
      class="inline-flex h-4 min-w-4 items-center justify-center rounded-full bg-muted px-1 text-[10px] font-semibold text-foreground"
    >
      {{ btwTurnCount }}
    </span>
  </button>

  <Teleport v-if="portalTarget" :to="portalTarget">
    <div
      v-if="state && state.expanded"
      ref="dialogRef"
      tabindex="-1"
      class="absolute inset-0 z-30 flex items-center justify-center bg-background/50 p-2 backdrop-blur-[2px] outline-none sm:p-4"
      role="dialog"
      aria-modal="false"
      :aria-label="t('chat.btw.title')"
      @mousedown.self="btw.minimize(sessionId)"
    >
      <section
        class="flex h-[min(86%,780px)] w-full max-w-[880px] flex-col overflow-hidden rounded-xl border border-border bg-background shadow-2xl"
      >
        <!-- Header -->
        <header class="flex shrink-0 items-center justify-between gap-2 border-b border-border/80 bg-muted/25 px-3.5 py-2.5 sm:px-4">
          <div class="flex min-w-0 items-center gap-2">
            <RiLoader4Line v-if="isRunning" class="h-4 w-4 shrink-0 animate-spin text-primary" />
            <RiQuestionLine v-else class="h-4 w-4 shrink-0 text-primary" />
            <div class="min-w-0">
              <div class="flex items-center gap-2">
                <h2 class="truncate text-sm font-semibold text-foreground">{{ t('chat.btw.title') }}</h2>
              </div>
              <p class="hidden truncate text-xs text-muted-foreground sm:block">{{ t('chat.btw.description') }}</p>
            </div>
          </div>

          <div class="flex shrink-0 items-center gap-1">
            <IconButton
              v-if="state.forkHeadPartId"
              class="h-7 w-7"
              :class="state.showInheritedContext ? 'bg-primary/12 text-primary' : ''"
              :tooltip="state.showInheritedContext ? t('chat.btw.hideContext') : t('chat.btw.showContext')"
              :aria-label="state.showInheritedContext ? t('chat.btw.hideContext') : t('chat.btw.showContext')"
              :aria-pressed="state.showInheritedContext"
              @click="btw.toggleInheritedContext(sessionId)"
            >
              <RiHistoryLine class="h-3.5 w-3.5" />
            </IconButton>

            <IconButton
              v-if="childSessionId"
              class="h-7 w-7"
              :tooltip="t('chat.btw.reset')"
              :aria-label="t('chat.btw.reset')"
              @click="btw.reset(sessionId)"
            >
              <RiRefreshLine class="h-3.5 w-3.5" />
            </IconButton>

            <IconButton
              class="h-7 w-7"
              :tooltip="t('chat.btw.minimize')"
              :aria-label="t('chat.btw.minimize')"
              @click="btw.minimize(sessionId)"
            >
              <RiArrowDownSLine class="h-4 w-4" />
            </IconButton>

            <IconButton
              class="h-7 w-7"
              :tooltip="t('chat.btw.clear')"
              :aria-label="t('chat.btw.clear')"
              @click="btw.clear(sessionId)"
            >
              <RiCloseLine class="h-4 w-4" />
            </IconButton>
          </div>
        </header>

        <!-- Real Session Transcript Area -->
        <div class="relative min-h-0 flex-1 overflow-hidden">
          <div
            ref="scrollEl"
            class="h-full overflow-y-auto overscroll-contain px-3 py-3 sm:px-5 sm:py-4"
            @scroll.passive="updateAtBottom"
          >
            <div v-if="state.showInheritedContext && childHistory?.hasMore" class="mb-3 flex justify-center">
              <Button size="sm" variant="outline" :disabled="loadingOlder" @click="handleLoadOlder">
                {{ loadingOlder ? t('chat.btw.loading') : t('chat.btw.showContext') }}
              </Button>
            </div>

            <div
              v-if="!childSessionId && !state.creating && !state.error"
              class="flex h-full min-h-[200px] flex-col items-center justify-center px-4 text-center text-muted-foreground"
            >
              <RiQuestionLine class="mb-2.5 h-8 w-8 opacity-60" />
              <p class="text-sm font-medium text-foreground">{{ t('chat.btw.title') }}</p>
              <p class="mt-1 max-w-md text-xs leading-relaxed">{{ t('chat.btw.description') }}</p>
            </div>

            <MessageList
              v-else
              :is-compact-layout="ui.isCompactLayout"
              :is-compact-touch="ui.isCompactTouch"
              :selected-session-id="childSessionId || sessionId"
              :messages-loading="state.creating || (Boolean(childSessionId) && !renderBlocks.length && isRunning)"
              :messages-error="state.error || null"
              :render-blocks="renderBlocks"
              :pending-initial-scroll-session-id="null"
              :loading-older="loadingOlder"
              :activity-page-size="chat.transcriptPartPageSize"
              :fold-loading-by-key="chat.foldLoadingByKey"
              :fold-error-by-key="chat.foldErrorByKey"
              :show-timestamps="showTimestamps"
              :format-time="formatTimeHM"
              :copied-message-id="copiedMessageId"
              :revert-busy-message-id="''"
              :is-streaming-assistant-message="isStreamingAssistantMessage"
              :show-run-loading="showRunLoading"
              :session-ended="false"
              :current-phase="currentPhase"
              :activity-collapse-signal="activityCollapseSignal"
              :is-part-expanded="isPartExpanded"
              :pending-attention="pendingAttention"
              :can-fork-message="() => false"
              :can-revert-message="() => false"
              @copy="handleCopyMessage"
              @part-toggle="handlePartToggle"
              @fold-expand="handleFoldExpand"
              @set-activity-page-size="chat.setTranscriptPartPageSize"
            />
          </div>

          <!-- Jump to bottom -->
          <div v-if="!isAtBottom && renderBlocks.length" class="pointer-events-none absolute bottom-3 right-4 z-10">
            <IconButton
              class="pointer-events-auto h-8 w-8 rounded-full border border-border bg-background/95 shadow-md"
              :aria-label="t('chat.btw.minimize')"
              @click="scrollToBottom('smooth')"
            >
              <RiArrowDownLine class="h-4 w-4" />
            </IconButton>
          </div>
        </div>

        <!-- Composer Footer -->
        <footer class="shrink-0 border-t border-border/80 bg-muted/15 px-3 py-2.5 sm:px-4">
          <p v-if="state.error && renderBlocks.length" role="alert" class="mb-2 text-xs text-destructive">
            {{ state.error }}
          </p>
          <form class="flex items-end gap-2" @submit.prevent="btw.submit(sessionId)">
            <textarea
              ref="inputEl"
              v-model="state.draft"
              :placeholder="t('chat.btw.placeholder')"
              :aria-label="t('chat.btw.placeholder')"
              rows="2"
              maxlength="16000"
              class="max-h-40 min-h-[44px] min-w-0 flex-1 resize-y rounded-lg border border-input bg-background px-3 py-2 text-sm leading-relaxed outline-none focus:ring-1 focus:ring-ring"
              @keydown="handleComposerKeydown"
            />
            <Button v-if="isRunning" type="button" size="sm" variant="outline" @click="btw.stop(sessionId)">
              {{ t('chat.btw.stop') }}
            </Button>
            <Button
              v-else
              type="submit"
              size="sm"
              variant="default"
              :disabled="!state.draft.trim() || state.creating || state.submitting"
            >
              {{ t('chat.btw.send') }}
            </Button>
          </form>
        </footer>
      </section>
    </div>
  </Teleport>
</template>
