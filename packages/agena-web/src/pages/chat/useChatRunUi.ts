import { computed, ref, watch, type ComputedRef, type Ref } from 'vue'
import type { AttachedFile, PendingAttachment } from './useChatAttachments'
import type { RenderBlock } from './useChatRenderBlocks'
import { i18n } from '@/i18n'
import { formatCurrencyUSD } from '@/i18n/intl'
import { isAssistantMessageStreaming } from '@/lib/chatRunState'
import { resolveComposerPrimaryActions } from './composerPrimaryActions'
import { formatUsageCount } from '@/lib/usageFormatting'
import { sessionContextUsage } from './contextUsage'
import type { SessionState } from '@/types/chat'
import type { RequestPerformance } from '@/types/usage'
import type { CancellationOutcome } from '@/stores/chat/api'

type ToastsStore = { push: (kind: 'success' | 'error' | 'info', message: string) => void }

/**
 * The runtime model metadata is an open key/value record, so the optional
 * context-window limit is narrowed at the read site instead of assumed.
 */
type ModelMetaLike = {
  limit?: unknown
  [key: string]: unknown
}

type ModelSelectionForUsage = {
  modelMetaFor: (providerID: string, modelID: string) => ModelMetaLike | null
  selectedProviderId: Ref<string>
  selectedModelId: Ref<string>
}

type DirectorySessionsRuntimeLike = {
  // Kept optional at the call site while the sidebar owns only canonical
  // SessionState snapshots. Run UI does not derive status from this store.
}

type Phase = 'idle' | 'busy' | 'cooldown'

type SessionUsage = {
  tokensValue?: number | null
  tokensLabel: string
  limitValue?: number | null
  remainingTokens?: number | null
  percentUsed: number | null
  percentLabel?: string
  capacityLabel?: string
  contextWindowTokens?: number | null
  reservedTokens?: number | null
  autoCompactionEnabled?: boolean | null
  autoCompactionThresholdTokens?: number | null
  autoCompactionThresholdPercent?: number | null
  compactionCount?: number | null
  costLabel: string
  modelLabel?: string
  /** Cache efficiency of the last provider request, from the same snapshot. */
  lastCacheReadTokens?: number | null
  lastCacheInputTokens?: number | null
  lastCacheHitRate?: number | null
  previousCacheReadTokens?: number | null
  cacheReuseDropTokens?: number | null
  lastPerformance?: RequestPerformance | null
}

type CanonicalSessionUsage = {
  current_tokens?: number
  projected_tokens?: number | null
  input_limit_tokens?: number | null
  limit_tokens?: number | null
  limit_basis?: string | null
  reserved_tokens?: number | null
  model_context_window_tokens?: number | null
  last_cache_read_tokens?: number | null
  last_cache_input_tokens?: number | null
  last_cache_hit_rate?: number | null
  previous_cache_read_tokens?: number | null
  cache_reuse_drop_tokens?: number | null
  last_performance?: RequestPerformance | null
  auto_compaction_enabled?: boolean | null
  auto_compaction_threshold_tokens?: number | null
  auto_compaction_threshold_percent?: number | null
  compaction_count?: number | null
}

type TokenUsageLike = {
  input?: number
  output?: number
  reasoning?: number
  cache?: { read?: number; write?: number } | null
  cache_read?: number
  cache_write?: number
  cacheRead?: number
  cacheWrite?: number
}

type MessagePartLike = {
  type?: string
  synthetic?: boolean
  ignored?: boolean
  text?: string
  content?: string
}

type MessageInfoLike = {
  role?: string
  id?: string
  cost?: number
  tokens?: TokenUsageLike | null
  providerID?: string
  modelID?: string
  finish?: string
  time?: { created?: number }
}

type MessageLike = {
  info?: MessageInfoLike
  parts?: MessagePartLike[]
}

type ChatLike = {
  selectedSessionId: string | null
  selectedSessionState?: SessionState | null
  selectedSessionUsage?: CanonicalSessionUsage | null
  messages: MessageLike[]
  selectedAttention?: { kind?: string } | null
  abortSession: (sid: string) => Promise<CancellationOutcome | null>
}

function numberOrZero(v: number | null | undefined): number {
  return typeof v === 'number' && Number.isFinite(v) ? v : 0
}

function totalTokensFromUsage(tokens: TokenUsageLike | null | undefined): number | null {
  if (!tokens) return null

  const input = numberOrZero(tokens.input)
  const output = numberOrZero(tokens.output)
  const reasoning = numberOrZero(tokens.reasoning)

  const cacheRead = numberOrZero(tokens.cache?.read ?? tokens.cache_read ?? tokens.cacheRead)
  const cacheWrite = numberOrZero(tokens.cache?.write ?? tokens.cache_write ?? tokens.cacheWrite)

  const total = input + output + reasoning + cacheRead + cacheWrite
  return total > 0 ? total : null
}

function textFromMessageParts(parts: MessagePartLike[]): string {
  return (parts || [])
    .filter((p) => p?.type === 'text' && !p?.synthetic && !p?.ignored)
    .map((p) => (typeof p?.text === 'string' ? p.text : typeof p?.content === 'string' ? p.content : ''))
    .join('\n')
    .trim()
}

export function useChatRunUi(opts: {
  chat: ChatLike
  directorySessions?: DirectorySessionsRuntimeLike
  toasts: ToastsStore
  modelSelection: ModelSelectionForUsage

  draft: Ref<string>
  attachedFiles: Ref<AttachedFile[]>
  pendingAttachments: Ref<PendingAttachment[]>
  sending: Ref<boolean>

  renderBlocks: ComputedRef<RenderBlock[]>

  onSend: () => Promise<void>
  onCancellation?: (outcome: CancellationOutcome, sessionId: string) => void | Promise<void>
  collapseAllActivities: () => void
  activityAutoCollapseOnIdle: ComputedRef<boolean>
  compacting?: ComputedRef<boolean>
  // External-agent sessions bypass the Agena model selection entirely, so the
  // composer must not require a provider/model just to enable Send.
  isExternalAgent?: ComputedRef<boolean>
  readOnly?: ComputedRef<boolean>
}) {
  const {
    chat,
    directorySessions: _directorySessions,
    toasts,
    modelSelection,
    draft,
    attachedFiles,
    pendingAttachments,
    sending,
    renderBlocks,
    onSend,
    onCancellation,
    collapseAllActivities,
    activityAutoCollapseOnIdle,
    compacting,
    isExternalAgent,
    readOnly,
  } = opts

  void _directorySessions

  const sessionState = computed<SessionState>(() => chat.selectedSessionState || { kind: 'ready', data: {} })
  const stateKind = computed(() => sessionState.value.kind)
  const canonicalRunActive = computed(() => stateKind.value === 'running' || stateKind.value === 'creating')

  const currentPhase = computed<Phase>(() => {
    const sid = String(chat.selectedSessionId || '').trim()
    if (!sid) return 'idle'

    // The tagged server state is authoritative. Local submit
    // flags describe request delivery only and must not manufacture a running
    // runtime phase before the server reports one.
    if (canonicalRunActive.value || compacting?.value) return 'busy'
    return 'idle'
  })

  watch(
    () => stateKind.value,
    (ty, prev) => {
      if (ty !== 'running' && ty !== 'creating') {
        // Auto-collapse activity once the assistant finishes, so the chat stays readable.
        if (prev === 'running' || prev === 'creating') {
          if (activityAutoCollapseOnIdle.value) collapseAllActivities()
        } else if (prev && activityAutoCollapseOnIdle.value) {
          collapseAllActivities()
        }
      }
    },
    { immediate: true },
  )

  const sessionUsage = computed<SessionUsage | null>(() => {
    const sid = chat.selectedSessionId
    if (!sid) return null

    // The server's usage projection is authoritative.  Reconstructing usage
    // from the currently paged transcript makes the chip shrink when older
    // parts are not loaded, which is precisely what the TUI does not do.
    const canonical = chat.selectedSessionUsage
    if (isExternalAgent?.value) {
      const hasExternalTelemetry = Boolean(
        canonical &&
          (canonical.limit_basis === 'context_window' ||
            (typeof canonical.current_tokens === 'number' && canonical.current_tokens > 0) ||
            (typeof canonical.model_context_window_tokens === 'number' &&
              canonical.model_context_window_tokens > 0) ||
            canonical.last_performance != null),
      )
      if (!hasExternalTelemetry) return null
    }
    if (canonical) {
      return {
        ...sessionContextUsage(canonical),
        costLabel: formatCurrencyUSD(0),
        // The chip's popover shows the same live snapshot as the percentage.
        lastCacheReadTokens: canonical.last_cache_read_tokens,
        lastCacheInputTokens: canonical.last_cache_input_tokens,
        lastCacheHitRate: canonical.last_cache_hit_rate,
        previousCacheReadTokens: canonical.previous_cache_read_tokens,
        cacheReuseDropTokens: canonical.cache_reuse_drop_tokens,
        lastPerformance: canonical.last_performance,
      }
    }

    const list = Array.isArray(chat.messages) ? chat.messages : []

    let costTotal = 0
    let sawCost = false
    for (const m of list) {
      const info = m?.info
      if (!info) continue
      const role = String(info.role || '')
      if (role !== 'assistant') continue
      const cost = typeof info.cost === 'number' && Number.isFinite(info.cost) ? info.cost : null
      if (cost != null) {
        costTotal += cost
        sawCost = true
      }
    }

    let tokenTotal: number | null = null
    let providerID = ''
    let modelID = ''
    for (let i = list.length - 1; i >= 0; i -= 1) {
      const m = list[i]
      const info = m?.info
      if (!info) continue
      if (String(info.role || '') !== 'assistant') continue
      const total = totalTokensFromUsage(info.tokens)
      if (total != null) {
        tokenTotal = total
        providerID = typeof info.providerID === 'string' ? info.providerID.trim() : ''
        modelID = typeof info.modelID === 'string' ? info.modelID.trim() : ''
        break
      }
    }

    if (tokenTotal == null && !sawCost) return null

    const costLabel = formatCurrencyUSD(costTotal)

    return {
      tokensValue: tokenTotal,
      tokensLabel: tokenTotal != null ? `${formatUsageCount(tokenTotal)} used` : '--',
      percentUsed: null,
      costLabel,
      modelLabel: providerID && modelID ? `${providerID}/${modelID}` : undefined,
      lastCacheReadTokens: null,
      lastCacheInputTokens: null,
      lastCacheHitRate: null,
      lastPerformance: null,
    }
  })

  const hasStreamingAssistantText = computed(() => {
    const sid = chat.selectedSessionId
    if (!sid) return false

    const list = Array.isArray(chat.messages) ? chat.messages : []
    for (let i = list.length - 1; i >= 0; i -= 1) {
      const m = list[i]
      const info = m?.info
      if (!info) continue
      if (!isAssistantMessageStreaming(info)) continue
      if (textFromMessageParts(Array.isArray(m.parts) ? m.parts : [])) return true
    }
    return false
  })

  const hasTailActivity = computed(() => {
    // If we already have visible activity rows at the end of the timeline, they are
    // a better "working" indicator than a separate loading indicator.
    const blocks = renderBlocks.value
    for (let i = blocks.length - 1; i >= 0; i -= 1) {
      const b = blocks[i]
      if (!b) continue
      return b.hasActivity && b.displayParts.length > 0
    }
    return false
  })

  const showRunLoading = computed(() => {
    if (!chat.selectedSessionId) return false
    if (chat.selectedAttention) return false
    // Don't show a second "working" indicator once we have streaming text.
    if (hasStreamingAssistantText.value) return false
    // If activity is visible, that *is* the working indicator.
    if (hasTailActivity.value) return false

    return canonicalRunActive.value
  })

  const sessionEnded = computed(() => {
    return (
      !canonicalRunActive.value && !compacting?.value && (stateKind.value === 'ready' || stateKind.value === 'failed')
    )
  })

  const aborting = ref(false)
  const canAbort = computed(() => {
    if (!chat.selectedSessionId) return false
    return (
      aborting.value === false &&
      (canonicalRunActive.value ||
        compacting?.value ||
        Boolean(sessionState.value.kind === 'awaiting_interaction' && sessionState.value.data.execution))
    )
  })

  async function abortRun() {
    const sid = chat.selectedSessionId
    if (!sid) return
    aborting.value = true
    try {
      const outcome = await chat.abortSession(sid)
      if (outcome) {
        if (outcome.result === 'not_found') {
          toasts.push('info', i18n.global.t('chat.toasts.noActiveRun'))
        } else {
          await onCancellation?.(outcome, sid)
          toasts.push('success', i18n.global.t('chat.toasts.abortedRun'))
        }
      } else {
        toasts.push('error', i18n.global.t('chat.toasts.failedToAbortRun'))
      }
    } catch (err) {
      toasts.push('error', err instanceof Error ? err.message : String(err))
    } finally {
      aborting.value = false
    }
  }

  const canSend = computed(() => {
    if (!chat.selectedSessionId) return false
    if (sending.value || readOnly?.value) return false
    if (!isExternalAgent?.value) {
      if (!String(modelSelection.selectedProviderId.value || '').trim()) return false
      if (!String(modelSelection.selectedModelId.value || '').trim()) return false
    }
    return Boolean(
      String(draft.value || '').trim() || attachedFiles.value.length > 0 || pendingAttachments.value.length > 0,
    )
  })

  const composerActions = computed(() =>
    resolveComposerPrimaryActions({
      canAbort: canAbort.value,
      aborting: aborting.value,
      canSend: canSend.value,
      sending: sending.value,
    }),
  )

  const showComposerStopAction = computed(() => composerActions.value.showStop)
  const composerStopDisabled = computed(() => composerActions.value.stopDisabled)
  const composerPrimaryDisabled = computed(() => composerActions.value.sendDisabled)

  async function handleComposerPrimaryAction() {
    if (composerPrimaryDisabled.value) return
    await onSend()
  }

  async function handleComposerStopAction() {
    if (composerStopDisabled.value) return
    await abortRun()
  }

  return {
    currentPhase,
    sessionUsage,
    showRunLoading,
    sessionEnded,
    aborting,
    canAbort,
    abortRun,
    showComposerStopAction,
    composerStopDisabled,
    composerPrimaryDisabled,
    handleComposerPrimaryAction,
    handleComposerStopAction,
  }
}
