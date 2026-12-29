<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, reactive, ref, watch } from 'vue'
import {
  RiArrowGoBackLine,
  RiCheckLine,
  RiClipboardLine,
  RiDeleteBin6Line,
  RiGitBranchLine,
  RiLoader4Line,
} from '@remixicon/vue'

import AgenaTranscriptPart from '@/components/chat/AgenaTranscriptPart.vue'
import Button from '@/components/ui/Button.vue'
import ConfirmPopover from '@/components/ui/ConfirmPopover.vue'
import IconButton from '@/components/ui/IconButton.vue'
import ToolbarChipButton from '@/components/ui/ToolbarChipButton.vue'
import TruncatedNotice from '@/components/ui/TruncatedNotice.vue'
import PartLoadingIndicator from '@/components/chat/PartLoadingIndicator.vue'
import BrailleSpinner from '@/components/ui/BrailleSpinner.vue'
import type { MessageLike, TranscriptDisplayPart } from '@/components/chat/messageList.types'
import type { MessageFold } from '@/types/chat'
import {
  foldTranscriptReply,
  nextActivityWindowCount,
  transcriptActivityRunKey,
  type ActivityVisibility,
} from '@/pages/chat/transcriptActivityFolding'
import { transcriptPartNavigationText } from '@/pages/chat/transcriptNavigation'
import {
  partPendingInteractionRequestIds,
  userInputOrder,
} from '@/pages/chat/transcriptProjection'
import { focusTranscriptPartControl } from '@/pages/chat/transcriptControls'
import { partStatusPresentation } from '@/pages/chat/transcriptPartPresentation'
import { DEFAULT_TRANSCRIPT_PART_PAGE_SIZE, normalizeTranscriptPartPageSize } from '@/pages/chat/transcriptPartPaging'
import { useI18n } from 'vue-i18n'
import { transcriptFoldKey } from '@/stores/chat/transcriptFolds'
import { useWorkspacePaneContext } from '@/app/workspace/workspacePaneContext'
import { useNearViewport } from '@/composables/useNearViewport'
import { afterPaint } from '@/lib/afterPaint'
import { messageSenderLabel, messageSenderDetails } from '@/lib/messageIdentity'
import {
  fetchSessionCheckpointDiff,
  fetchSessionCheckpoints,
  type SessionCheckpointDiffResponse,
} from '@/stores/chat/api'

const props = defineProps<{
  message: MessageLike
  displayParts: TranscriptDisplayPart[]
  showTimestamps: boolean
  formatTime: (ms?: number) => string
  copiedMessageId: string
  revertBusyMessageId: string
  isStreaming: boolean
  collapseSignal: number
  activityPageSize: number
  activityVisibility?: ActivityVisibility
  foldLoadingByKey?: Record<string, boolean>
  foldErrorByKey?: Record<string, string>
  isCompactTouch: boolean
  isPartExpanded: (part: TranscriptDisplayPart) => boolean
  isNodeSelected?: (key: string) => boolean
  isNodeSearchMatch?: (key: string) => boolean
  sessionId?: string | null
  canForkMessage?: (messageId: string) => boolean
  canRevertMessage?: (messageId: string) => boolean
  revertInPlaceOnly?: boolean
}>()

const emit = defineEmits<{
  (event: 'fork', messageId: string): void
  (event: 'revert', messageId: string, mode: 'fork' | 'in_place', restoreFiles?: boolean): void
  (event: 'copy', message: MessageLike): void
  (event: 'partToggle', part: TranscriptDisplayPart, expanded: boolean): void
  (event: 'foldExpand', fold: MessageFold, all: boolean): void
  (event: 'nodeSelect', key: string): void
  (event: 'setActivityPageSize', size: number): void
  (event: 'revealParts'): void
}>()

const { t } = useI18n()
const pane = useWorkspacePaneContext()
const articleRef = ref<HTMLElement | null>(null)
const nearViewport = useNearViewport(articleRef)
// Closed action popovers contain several components each. Mount them when
// their message approaches the viewport, then retain them so an open menu or
// keyboard focus is never lost while scrolling.
const actionsMounted = ref(nearViewport.value)
let cancelActionsMount: (() => void) | undefined
watch(nearViewport, (near) => {
  cancelActionsMount?.()
  cancelActionsMount = undefined
  if (near && !actionsMounted.value) {
    cancelActionsMount = afterPaint(() => {
      actionsMounted.value = true
      cancelActionsMount = undefined
    })
  }
})
onBeforeUnmount(() => cancelActionsMount?.())
const role = computed(() => String(props.message.info.role || 'assistant'))
const senderLabel = computed(() => messageSenderLabel(props.message.info))
const senderDetails = computed(() => messageSenderDetails(props.message.info))
const messageId = computed(() => String(props.message.info.id || ''))
const showForkAction = computed(
  () => role.value === 'user' && (props.canForkMessage ? props.canForkMessage(messageId.value) : true),
)
const showRevertAction = computed(
  () => role.value === 'user' && (props.canRevertMessage ? props.canRevertMessage(messageId.value) : true),
)
const messageNodeKey = computed(() => `msg:${messageId.value}`)
const foldNodeKey = computed(() => `fold:${messageId.value}`)
function partNodeKey(part: TranscriptDisplayPart): string {
  return `part:${part.id || part.key}`
}
function rowTranscriptKey(row: TranscriptRow): string {
  return row.kind === 'part' ? partNodeKey(row.part) : foldNodeKey.value
}
const runStatus = computed(() =>
  partStatusPresentation(String(props.message.info.runState || props.message.info.finish || '')),
)
const sourcePath = computed(() => {
  for (const part of props.message.parts || []) {
    const candidate = String(part.serverPath || '').trim()
    if (candidate) return candidate
  }
  return ''
})
const localVisibility = reactive<ActivityVisibility>({ ids: [] })
const visibility = computed(() => props.activityVisibility ?? localVisibility)
const activityPageSize = computed(() => normalizeTranscriptPartPageSize(props.activityPageSize))
const summaryKey = computed(() => transcriptActivityRunKey(messageId.value, [], 0))
const requestedFoldKey = ref('')
// Rewind has two outcomes, so its popover stays open until the user picks one.
const revertOpen = ref(false)
const restoreFiles = ref(false)
const checkpointAvailable = ref(false)
const checkpointLoading = ref(false)
const checkpointDiffOpen = ref(false)
const checkpointDiffLoading = ref(false)
const checkpointDiff = ref<SessionCheckpointDiffResponse | null>(null)
const checkpointError = ref('')
let checkpointRequestSeq = 0

function resetCheckpointState() {
  restoreFiles.value = false
  checkpointDiffOpen.value = false
  checkpointDiffLoading.value = false
  checkpointDiff.value = null
  checkpointError.value = ''
}

watch(revertOpen, async (open) => {
  if (!open) {
    checkpointRequestSeq += 1
    resetCheckpointState()
    return
  }
  resetCheckpointState()
  checkpointAvailable.value = false
  const sid = props.sessionId
  const entryId = Number(messageId.value)
  if (!sid || role.value !== 'user' || !Number.isSafeInteger(entryId) || entryId <= 0) return
  const seq = ++checkpointRequestSeq
  checkpointLoading.value = true
  try {
    const checkpoints = await fetchSessionCheckpoints(sid)
    if (seq !== checkpointRequestSeq || !revertOpen.value) return
    checkpointAvailable.value = checkpoints.some((item) => item.entry_id === entryId)
  } catch {
    if (seq === checkpointRequestSeq) checkpointAvailable.value = false
  } finally {
    if (seq === checkpointRequestSeq) checkpointLoading.value = false
  }
})

async function toggleCheckpointDiff() {
  if (checkpointDiffOpen.value) {
    checkpointDiffOpen.value = false
    return
  }
  const sid = props.sessionId
  const entryId = Number(messageId.value)
  if (!sid || !Number.isSafeInteger(entryId) || entryId <= 0) return
  checkpointDiffOpen.value = true
  if (checkpointDiff.value && checkpointDiff.value.entry_id === entryId) return
  checkpointDiffLoading.value = true
  checkpointError.value = ''
  try {
    checkpointDiff.value = await fetchSessionCheckpointDiff(sid, entryId)
  } catch (err) {
    checkpointError.value = err instanceof Error ? err.message : String(err)
  } finally {
    checkpointDiffLoading.value = false
  }
}

function chooseRevert(mode: 'fork' | 'in_place') {
  const shouldRestoreFiles = checkpointAvailable.value && restoreFiles.value
  revertOpen.value = false
  emit('revert', messageId.value, mode, shouldRestoreFiles)
}

const pendingParts = computed(() => {
  const pending = new Map<TranscriptDisplayPart, string[]>()
  for (const part of props.displayParts) {
    const ids = partPendingInteractionRequestIds(part.source)
    if (ids.length) pending.set(part, ids)
  }
  return pending
})

// A message that follows its newest parts keeps following them: while nothing
// has been revealed the window stays collapsed and every new part pushes the
// oldest visible one back into the collapsed prefix. Only the message's own load
// controls pin rows (`nextActivityWindowCount` keeps a revealed window visible).
const budgetParts = computed(() =>
  props.displayParts.filter((part) => part.kind !== 'lifecycle' && !pendingParts.value.has(part)),
)
watch(
  () => budgetParts.value.map((part) => part.id),
  (next) => {
    const state = visibility.value
    state.count = nextActivityWindowCount(state, next)
    state.ids = next
  },
  { flush: 'sync', immediate: true },
)
watch(
  () => props.collapseSignal,
  () => {
    if (!visibility.value.keepOpen) visibility.value.count = undefined
  },
)

const canCollapseParts = computed(
  () => (visibility.value.count ?? DEFAULT_TRANSCRIPT_PART_PAGE_SIZE) > DEFAULT_TRANSCRIPT_PART_PAGE_SIZE,
)

watch(
  pendingParts,
  (parts) => {
    const seen = new Set(visibility.value.pendingRequestIds || [])
    visibility.value.pendingRequestIds = [...parts.values()].flat()
    for (const [part, ids] of parts) {
      if (ids.some((id) => !seen.has(id)) && !props.isPartExpanded(part)) emit('partToggle', part, true)
    }
  },
  { immediate: true, flush: 'sync' },
)

type TranscriptRow =
  | { kind: 'part'; key: string; part: TranscriptDisplayPart; ordinal?: number }
  | { kind: 'summary'; key: string; hiddenCount: number; fold: MessageFold | null }

const transcriptRows = computed<TranscriptRow[]>(() => {
  if (role.value !== 'assistant') {
    // A user message submits its attachments as their own parts and keeps their
    // positions in the text, so render those parts together above that text.
    // Their 1-based position in this message is the same number the submitted
    // text carries (`[#2 image.png]`), which is what tells several same-named
    // attachments apart.
    let attachmentOrdinal = 0
    return userInputOrder(props.displayParts).map((part) => ({
      kind: 'part' as const,
      key: part.key,
      part,
      ordinal: part.kind === 'resource' ? ++attachmentOrdinal : undefined,
    }))
  }
  const rows: TranscriptRow[] = []
  const key = summaryKey.value
  // The remote prefix belongs to the reply, even when its first visible part
  // is filtered out by the reasoning preference. Keep its control independent
  // of individual presentation rows.
  const visibleCount = visibility.value.count ?? DEFAULT_TRANSCRIPT_PART_PAGE_SIZE
  const folded = foldTranscriptReply(props.displayParts, props.message.folds || [], visibleCount, (part) =>
    pendingParts.value.has(part),
  )
  if (folded.hiddenCount || canCollapseParts.value || foldLoading(folded.fold))
    rows.push({ kind: 'summary', key, hiddenCount: folded.hiddenCount, fold: folded.fold })
  for (const part of folded.visibleParts) rows.push({ kind: 'part', key: part.key, part })
  return rows
})

function foldLoading(fold: MessageFold | null): boolean {
  const key = fold ? transcriptFoldKey(props.sessionId || '', fold) : requestedFoldKey.value
  return Boolean(key && props.foldLoadingByKey?.[key])
}

function foldError(fold: MessageFold | null): string {
  const key = fold ? transcriptFoldKey(props.sessionId || '', fold) : requestedFoldKey.value
  return (key && props.foldErrorByKey?.[key]) || ''
}

function searchMatch(key: string): boolean {
  return props.isNodeSearchMatch?.(key) === true
}

function selectMessageNode(event: PointerEvent) {
  const target = event.target
  // Part rows own their selection. Letting this article-level handler run
  // after a part handler rewrites the active key to `message:<id>`, whose
  // first text entry may be the synthetic folded-activity summary. That
  // causes the custom transcript cursor to jump to "expand more" before the
  // browser's release position restores the real character.
  if (target instanceof Element && target.closest('[data-transcript-node="part"]')) return
  emit('nodeSelect', messageNodeKey.value)
}

// Expanding one part body is not a list-level reveal: the message keeps
// following its newest parts unless its own load controls asked for more.
function togglePart(part: TranscriptDisplayPart) {
  emit('revealParts')
  emit('nodeSelect', partNodeKey(part))
  emit('partToggle', part, !props.isPartExpanded(part))
}

function revealActivitySummary(
  row: Extract<TranscriptRow, { kind: 'summary' }>,
  all = false,
  requestRemote = true,
  pageSize?: number,
) {
  if (foldLoading(row.fold)) return
  restoreSummaryControlFocusAfterUpdate()
  emit('revealParts')
  visibility.value.keepOpen = true
  const current = visibility.value.count ?? DEFAULT_TRANSCRIPT_PART_PAGE_SIZE
  const step = Math.max(1, Math.min(pageSize ?? activityPageSize.value, row.hiddenCount))
  const next = all ? Number.MAX_SAFE_INTEGER : current + step
  visibility.value.count = next
  const cachedCount = budgetParts.value.length
  if (row.fold && requestRemote && (all || next > cachedCount)) {
    requestedFoldKey.value = transcriptFoldKey(props.sessionId || '', row.fold)
    emit('foldExpand', row.fold, all)
  }
  emit('nodeSelect', rowTranscriptKey(row))
}

function revealSummary(row: Extract<TranscriptRow, { kind: 'summary' }>, all = false) {
  revealActivitySummary(row, all)
}

function handleSummaryPageSizeInput(event: Event) {
  const input = event.target
  if (input instanceof HTMLInputElement) {
    emit('setActivityPageSize', normalizeTranscriptPartPageSize(input.value))
  }
}

// The inline page-size input must page the fold with the value the user sees in
// the same interaction; waiting for the parent prop round-trip would page with
// the previous size.
function inlinePageSize(scope: Element | null): number | null {
  const input = scope instanceof HTMLInputElement ? scope : scope?.querySelector('input[data-part-page-size="true"]')
  return input instanceof HTMLInputElement ? normalizeTranscriptPartPageSize(input.value) : null
}

function revealSummaryFromChip(event: Event, row: Extract<TranscriptRow, { kind: 'summary' }>) {
  const size = inlinePageSize(
    event.currentTarget instanceof Element ? event.currentTarget.closest('[data-part-expand-next]') : null,
  )
  if (size !== null) emit('setActivityPageSize', size)
  revealActivitySummary(row, false, true, size ?? activityPageSize.value)
}

function revealSummaryFromPageSizeInput(event: Event, row: Extract<TranscriptRow, { kind: 'summary' }>) {
  const size = inlinePageSize(event.target instanceof Element ? event.target : null)
  if (size === null) {
    revealSummary(row)
    return
  }
  emit('setActivityPageSize', size)
  revealActivitySummary(row, false, true, size)
}

function partNavigationText(part: TranscriptDisplayPart): string {
  return transcriptPartNavigationText(part, props.isPartExpanded(part))
}

function collapseParts() {
  restoreSummaryControlFocusAfterUpdate()
  emit('revealParts')
  visibility.value.count = undefined
  visibility.value.keepOpen = false
  emit('nodeSelect', foldNodeKey.value)
}

function restoreSummaryControlFocusAfterUpdate() {
  if (!articleRef.value) return
  const focused = document.activeElement
  if (
    !(focused instanceof HTMLElement) ||
    !articleRef.value?.contains(focused) ||
    !focused.closest('[data-part-controls="true"]')
  )
    return
  nextTick(() => {
    if (focused.isConnected && !focused.matches(':disabled')) return
    const row = articleRef.value?.querySelector<HTMLElement>('[data-part-controls="true"]')
    if (row) focusTranscriptPartControl(row, 1)
  })
}

function selectPartRow(row: TranscriptRow) {
  // Selecting a row is not a list-level reveal. Only the message's own load
  // controls change the part window, so a tap on the reply text (or on an
  // already expanded part) can no longer pin every later part visible.
  emit('revealParts')
  emit('nodeSelect', rowTranscriptKey(row))
}

function handlePartControlsKeydown(event: KeyboardEvent) {
  if (event.ctrlKey || event.metaKey || event.altKey || event.shiftKey || event.isComposing) return
  const root = event.currentTarget
  if (!(root instanceof HTMLElement)) return
  if (event.key === 'ArrowLeft' || event.key === 'ArrowRight') {
    if (
      focusTranscriptPartControl(
        root,
        event.key === 'ArrowRight' ? 1 : -1,
        event.target instanceof Element ? event.target : null,
      )
    ) {
      event.preventDefault()
      event.stopPropagation()
    }
  } else if (event.key === 'Escape') {
    root.closest<HTMLElement>('[data-transcript-node="part"]')?.focus({ preventScroll: true })
    event.preventDefault()
    event.stopPropagation()
  }
}
</script>

<template>
  <article
    ref="articleRef"
    :id="`${pane?.windowId.value || 'page'}-msg-${messageId}`"
    class="group/message relative min-w-0 scroll-mt-16 rounded-lg px-1 py-1 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
    :class="[searchMatch(messageNodeKey) ? 'ring-1 ring-inset ring-amber-400/55' : '']"
    data-transcript-node="message"
    :data-transcript-key="messageNodeKey"
    :data-message-id="messageId"
    :data-chat-message-anchor="role === 'user' ? 'true' : undefined"
    :data-role="role"
    :data-near-viewport="nearViewport ? 'true' : 'false'"
    tabindex="-1"
    @pointerdown="selectMessageNode"
    @focus="$emit('nodeSelect', messageNodeKey)"
  >
    <header class="flex min-h-6 items-center gap-2 px-1 text-[11px] text-muted-foreground">
      <span
        class="min-w-0 max-w-[60%] truncate font-semibold"
        :title="senderDetails || undefined"
        :class="{
          'text-primary': role === 'user',
          'text-emerald-700 dark:text-emerald-300': role === 'assistant',
          'text-amber-700 dark:text-amber-300': role === 'system' || role === 'runtime',
        }"
        >{{ senderLabel }}</span
      >
      <span
        v-if="runStatus.label && runStatus.tone !== 'success'"
        class="inline-flex h-3 w-3 shrink-0 items-center justify-center font-mono"
        :class="{
          'text-primary': runStatus.tone === 'pending',
          'text-amber-600 dark:text-amber-400': runStatus.tone === 'warning',
          'text-rose-600 dark:text-rose-400': runStatus.tone === 'danger',
        }"
        :title="runStatus.label"
      >
        <BrailleSpinner v-if="runStatus.spinning" />
        <template v-else>{{ runStatus.icon }}</template>
      </span>
      <span v-if="showTimestamps">{{ formatTime(message.info.time?.created) }}</span>
      <span v-if="message.info.providerID || message.info.modelID" class="min-w-0 truncate font-mono text-[10px]">
        {{ [message.info.providerID, message.info.adapterID, message.info.modelID].filter(Boolean).join('/') }}
      </span>

      <span class="flex-1" />

      <div
        v-if="role === 'user' || role === 'assistant'"
        class="oc-hover-actions flex h-6 shrink-0 items-center gap-0.5 opacity-0 transition-opacity focus-within:opacity-100 group-hover/message:opacity-100"
        data-transcript-chrome="true"
      >
        <template v-if="actionsMounted">
          <ConfirmPopover
            v-if="showForkAction"
            :title="t('chat.messageItem.fork.confirmTitle')"
            :description="t('chat.messageItem.fork.confirmDescription')"
            :confirm-text="t('chat.messageItem.fork.confirmAction')"
            :cancel-text="t('common.cancel')"
            :anchor-to-cursor="false"
            @confirm="$emit('fork', messageId)"
          >
            <IconButton
              variant="ghost"
              class="h-6 w-6"
              :tooltip="t('chat.messageItem.fork.actionTitle')"
              :aria-label="t('chat.messageItem.fork.actionTitle')"
            >
              <RiGitBranchLine class="h-3.5 w-3.5" />
            </IconButton>
          </ConfirmPopover>

          <ConfirmPopover
            v-if="showRevertAction && revertInPlaceOnly"
            :title="t('chat.nativeAgent.rewindBeforeMessage')"
            :description="t('chat.nativeAgent.nativeRewindDescription')"
            :confirm-text="t('chat.messageItem.revert.confirmAction')"
            :cancel-text="t('common.cancel')"
            variant="destructive"
            :anchor-to-cursor="false"
            @confirm="chooseRevert('in_place')"
          >
            <IconButton
              variant="ghost"
              class="h-6 w-6"
              :tooltip="t('chat.messageItem.revert.actionTitle')"
              :aria-label="t('chat.messageItem.revert.actionTitle')"
              :disabled="revertBusyMessageId === messageId"
            >
              <RiLoader4Line v-if="revertBusyMessageId === messageId" class="h-3.5 w-3.5 animate-spin" />
              <RiArrowGoBackLine v-else class="h-3.5 w-3.5" />
            </IconButton>
          </ConfirmPopover>

          <ConfirmPopover
            v-else-if="showRevertAction"
            :open="revertOpen"
            :title="t('chat.messageItem.revert.confirmTitle')"
            :description="t('chat.messageItem.revert.confirmDescription')"
            :show-default-actions="false"
            :anchor-to-cursor="false"
            @update:open="revertOpen = $event"
          >
            <template #actions>
              <div
                v-if="checkpointAvailable"
                class="mb-1.5 w-full space-y-1.5 rounded-md border border-border/70 bg-secondary/30 p-2 text-left"
              >
                <label class="flex cursor-pointer items-start gap-2 text-xs">
                  <input
                    v-model="restoreFiles"
                    type="checkbox"
                    class="mt-0.5 h-3.5 w-3.5 shrink-0 rounded border-border accent-primary"
                  />
                  <span class="min-w-0">
                    <span class="block font-medium">{{ t('chat.messageItem.revert.restoreFilesLabel') }}</span>
                    <span class="block text-[11px] text-muted-foreground">{{
                      t('chat.messageItem.revert.restoreFilesHint')
                    }}</span>
                  </span>
                </label>
                <div class="flex items-center justify-between gap-2">
                  <button
                    type="button"
                    class="text-[11px] font-medium text-primary hover:underline"
                    :disabled="checkpointDiffLoading"
                    @click="toggleCheckpointDiff"
                  >
                    {{
                      t(
                        checkpointDiffOpen
                          ? 'chat.messageItem.revert.hideCheckpointDiff'
                          : 'chat.messageItem.revert.previewCheckpointDiff',
                      )
                    }}
                  </button>
                  <span
                    v-if="checkpointDiff && checkpointDiff.files_changed > 0"
                    class="font-mono text-[10px] text-muted-foreground"
                  >
                    {{
                      t('chat.messageItem.revert.checkpointDiffSummary', {
                        files: checkpointDiff.files_changed,
                        insertions: checkpointDiff.insertions,
                        deletions: checkpointDiff.deletions,
                      })
                    }}
                  </span>
                </div>
                <div v-if="checkpointDiffOpen" class="space-y-1">
                  <TruncatedNotice v-if="checkpointDiff?.truncated" :message="t('completeness.diffPatch')" />
                  <p v-if="checkpointDiffLoading" class="text-[11px] text-muted-foreground">
                    {{ t('common.loading') }}
                  </p>
                  <p v-else-if="checkpointError" role="alert" class="break-words text-[11px] text-destructive">
                    {{ checkpointError }}
                  </p>
                  <p
                    v-else-if="checkpointDiff && checkpointDiff.files_changed === 0"
                    class="text-[11px] text-muted-foreground"
                  >
                    {{ t('chat.messageItem.revert.checkpointClean') }}
                  </p>
                  <pre
                    v-else-if="checkpointDiff?.diff"
                    class="max-h-40 overflow-auto rounded bg-background/90 p-1.5 font-mono text-[10px] leading-snug text-foreground"
                    >{{ checkpointDiff.diff }}</pre
                  >
                </div>
              </div>
              <Button
                data-keyboard-option
                variant="ghost"
                size="sm"
                class="h-auto w-full justify-start gap-2 whitespace-normal py-2 text-left"
                :disabled="revertBusyMessageId === messageId"
                @click="chooseRevert('fork')"
              >
                <RiGitBranchLine class="h-4 w-4" />
                <span class="min-w-0">
                  <span class="block text-xs font-medium">{{ t('chat.messageItem.revert.forkLabel') }}</span>
                  <span class="block text-[11px] text-muted-foreground">{{
                    t('chat.messageItem.revert.forkDetail')
                  }}</span>
                </span>
              </Button>
              <Button
                data-keyboard-option
                variant="ghost-destructive"
                size="sm"
                class="h-auto w-full justify-start gap-2 whitespace-normal py-2 text-left"
                :disabled="revertBusyMessageId === messageId"
                @click="chooseRevert('in_place')"
              >
                <RiDeleteBin6Line class="h-4 w-4" />
                <span class="min-w-0">
                  <span class="block text-xs font-medium">{{ t('chat.messageItem.revert.inPlaceLabel') }}</span>
                  <span class="block text-[11px] opacity-80">{{ t('chat.messageItem.revert.inPlaceDetail') }}</span>
                </span>
              </Button>
            </template>
            <IconButton
              variant="ghost"
              class="h-6 w-6"
              :tooltip="t('chat.messageItem.revert.actionTitle')"
              :aria-label="t('chat.messageItem.revert.actionTitle')"
              :disabled="revertBusyMessageId === messageId"
            >
              <RiLoader4Line v-if="revertBusyMessageId === messageId" class="h-3.5 w-3.5 animate-spin" />
              <RiArrowGoBackLine v-else class="h-3.5 w-3.5" />
            </IconButton>
          </ConfirmPopover>

          <IconButton
            variant="ghost"
            class="h-6 w-6"
            :tooltip="t('chat.messageItem.copy.actionTitle')"
            :aria-label="t('chat.messageItem.copy.actionTitle')"
            @click="$emit('copy', message)"
          >
            <RiCheckLine v-if="copiedMessageId === messageId" class="h-3.5 w-3.5 text-emerald-500" />
            <RiClipboardLine v-else class="h-3.5 w-3.5" />
          </IconButton>
        </template>
      </div>
    </header>

    <div class="min-w-0" data-transcript-copy-root="true">
      <div
        v-for="row in transcriptRows"
        :key="row.key"
        class="min-w-0 scroll-mt-20 rounded-md px-1"
        :class="[searchMatch(rowTranscriptKey(row)) ? 'ring-1 ring-inset ring-amber-400/55' : '']"
        data-transcript-node="part"
        :data-transcript-key="rowTranscriptKey(row)"
        :data-message-id="messageId"
        :data-part-id="row.kind === 'part' ? row.part.id : undefined"
        :data-part-kind="row.kind === 'part' ? row.part.kind : 'activity_summary'"
        :data-toggleable="row.kind === 'summary' || row.part.toggleable ? 'true' : 'false'"
        :data-copy-text="
          row.kind === 'summary'
            ? row.hiddenCount > 0
              ? t('chat.messages.activity.moreCount', { count: row.hiddenCount })
              : t('chat.messages.controls.collapseParts')
            : partNavigationText(row.part)
        "
        tabindex="-1"
        @pointerdown="selectPartRow(row)"
        @focus="$emit('nodeSelect', rowTranscriptKey(row))"
      >
        <div
          v-if="row.kind === 'summary'"
          class="flex min-w-0 flex-wrap items-center gap-1 py-0.5"
          data-part-controls="true"
          :aria-busy="foldLoading(row.fold)"
          @keydown="handlePartControlsKeydown"
        >
          <span v-if="row.hiddenCount > 0" class="inline-flex min-w-0 items-center" data-part-expand-next="true">
            <span
              class="inline-flex h-7 min-w-0 items-center gap-1 rounded-md px-1.5 text-[11px] text-muted-foreground sm:h-8 sm:px-2"
            >
              <button
                tabindex="0"
                type="button"
                class="h-full min-w-0 rounded px-1 transition-colors outline-none hover:bg-secondary/40 hover:text-foreground focus-visible:ring-1 focus-visible:ring-ring/50"
                :aria-label="t('chat.messages.controls.expandNextCount', { count: activityPageSize })"
                :title="t('chat.messages.controls.expandNextCount', { count: activityPageSize })"
                data-transcript-toggle="true"
                data-part-control="true"
                :disabled="foldLoading(row.fold)"
                @click.stop="revealSummaryFromChip($event, row)"
              >
                {{ t('chat.messages.controls.expandNextLead') }}
              </button>
              <input
                :value="activityPageSize"
                type="number"
                min="1"
                max="50"
                step="1"
                class="h-5 w-9 rounded border border-border/60 bg-background/70 px-0 text-center font-mono text-[10px] outline-none focus:border-primary/60 sm:h-6"
                :aria-label="t('chat.messages.controls.pageSizeInputLabel')"
                :title="t('chat.messages.controls.pageSizeInputLabel')"
                data-part-page-size="true"
                data-part-control="true"
                @click.stop
                @change="handleSummaryPageSizeInput"
                @keydown.enter.prevent="revealSummaryFromPageSizeInput($event, row)"
              />
              <span class="min-w-0 truncate">{{ t('chat.messages.controls.expandNextTail') }}</span>
            </span>
          </span>
          <ToolbarChipButton
            v-if="row.hiddenCount > 0"
            :tooltip="t('chat.messages.controls.collectAll')"
            :title="t('chat.messages.controls.collectAll')"
            :is-compact-touch="isCompactTouch"
            :disabled="row.hiddenCount <= 0 || foldLoading(row.fold)"
            data-part-collect-all="true"
            data-part-control="true"
            @click.stop="revealSummary(row, true)"
          >
            {{ t('chat.messages.controls.collectAll') }}
          </ToolbarChipButton>
          <ToolbarChipButton
            v-if="canCollapseParts"
            :tooltip="t('chat.messages.controls.collapsePartsHint')"
            :is-compact-touch="isCompactTouch"
            data-part-collapse="true"
            data-part-control="true"
            :data-transcript-toggle="row.hiddenCount === 0 ? 'true' : undefined"
            @click.stop="collapseParts"
          >
            {{ t('chat.messages.controls.collapseParts') }}
          </ToolbarChipButton>
          <PartLoadingIndicator v-if="foldLoading(row.fold)" class="px-1" />
          <span v-if="row.hiddenCount > 0" class="min-w-0 px-1 font-mono text-[11px] text-muted-foreground">
            {{ t('chat.messages.activity.moreCount', { count: row.hiddenCount }) }}
          </span>
          <span v-if="foldError(row.fold)" role="alert" class="basis-full text-xs text-destructive">
            {{ foldError(row.fold) }}
          </span>
        </div>
        <AgenaTranscriptPart
          v-else
          :part="row.part"
          :expanded="isPartExpanded(row.part)"
          :collapse-signal="collapseSignal"
          :streaming="isStreaming && row.part.kind === 'answer'"
          :source-path="sourcePath"
          :session-id="sessionId"
          :ordinal="row.ordinal"
          @toggle="togglePart(row.part)"
          @select="$emit('nodeSelect', rowTranscriptKey(row))"
        />
      </div>
    </div>
  </article>
</template>
