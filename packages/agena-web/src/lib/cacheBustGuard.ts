import { readonly, ref } from 'vue'
import { i18n } from '@/i18n'
import { chooseAction } from '@/lib/appChoice'
import { isRunInFlight } from '@/lib/chatRunState'
import { lastSessionId } from '@/lib/lastSession'
import { localStorageKeys } from '@/lib/persistence/storageKeys'
import { formatUsageCount, formatUsagePercent } from '@/lib/usageFormatting'
import {
  compactSession as apiCompactSession,
  getSessionExecution,
  sendMessage as apiSendMessage,
  type AgenaExecutionState,
  type RunOptionsPayload,
} from '@/stores/chat/api'
import {
  sessionStateIsBusy,
  type ExternalAgent,
  type ExternalAgentCommand,
} from '@/types/chat'
import type { ChoiceDialogOption } from '@/components/ui/choiceDialog.types'
import type { MessageLike } from '@/components/chat/messageList.types'

export type CacheBustGuardPolicy = 'ask' | 'compact_first' | 'apply_directly'

export type CacheBustGuardPrefs = {
  policy: CacheBustGuardPolicy
  thresholdTokens: number
}

export type CacheBustMutationKind =
  | 'model'
  | 'profile'
  | 'prompts'
  | 'acp_option'
  | 'acp_directories'
  | 'acp_native_takeover'
  | 'rewind'

export type CacheBustRiskInput = {
  isExternalAgent: boolean
  hasCompletedTurn: boolean
  contextTokens: number | null
  estimatedContextTokens?: number | null
  lastCacheReadTokens?: number | null
  lastCacheHitRate?: number | null
  mutationKind: CacheBustMutationKind
  supportsCompaction: boolean
  thresholdTokens: number
}

export type CacheBustRiskAssessment = {
  atRisk: boolean
  effectiveTokens: number
  isEstimated: boolean
  lastCacheReadTokens: number | null
  lastCacheHitRate: number | null
  canCompactFirst: boolean
  mutationKind: CacheBustMutationKind
}

export type GuardOutcome = 'applied' | 'compacted_and_applied' | 'cancelled' | 'aborted'

export const DEFAULT_CACHE_BUST_THRESHOLD_TOKENS = 50_000
export const MIN_CACHE_BUST_THRESHOLD_TOKENS = 5_000
export const MAX_CACHE_BUST_THRESHOLD_TOKENS = 500_000
export const CACHE_BUST_THRESHOLD_PRESETS = [20_000, 50_000, 100_000, 200_000] as const
export const STALE_CACHE_IDLE_MS = 5 * 60 * 1000
export const ACP_NATIVE_COMPACT_COMMAND = '/agent:compact'

const DEFAULT_PREFS: CacheBustGuardPrefs = {
  policy: 'ask',
  thresholdTokens: DEFAULT_CACHE_BUST_THRESHOLD_TOKENS,
}

function normalizePolicy(value: unknown): CacheBustGuardPolicy {
  if (value === 'ask' || value === 'compact_first' || value === 'apply_directly') return value
  return DEFAULT_PREFS.policy
}

export function normalizeThresholdTokens(value: unknown): number {
  const num = Number(value)
  if (!Number.isFinite(num)) return DEFAULT_CACHE_BUST_THRESHOLD_TOKENS
  return Math.max(
    MIN_CACHE_BUST_THRESHOLD_TOKENS,
    Math.min(MAX_CACHE_BUST_THRESHOLD_TOKENS, Math.round(num)),
  )
}

function readPrefsFromStorage(): CacheBustGuardPrefs {
  if (typeof window === 'undefined' || !window.localStorage) return { ...DEFAULT_PREFS }
  try {
    const raw = window.localStorage.getItem(localStorageKeys.chat.cacheBustGuardPrefs)
    if (!raw) return { ...DEFAULT_PREFS }
    const parsed = JSON.parse(raw) as Partial<CacheBustGuardPrefs> | null
    if (!parsed || typeof parsed !== 'object') return { ...DEFAULT_PREFS }
    return {
      policy: normalizePolicy(parsed.policy),
      thresholdTokens: normalizeThresholdTokens(parsed.thresholdTokens),
    }
  } catch {
    return { ...DEFAULT_PREFS }
  }
}

const prefsState = ref<CacheBustGuardPrefs>(readPrefsFromStorage())

if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
  window.addEventListener('storage', (event) => {
    if (event.key === localStorageKeys.chat.cacheBustGuardPrefs) {
      prefsState.value = readPrefsFromStorage()
    }
  })
}

export function useCacheBustGuardPrefs() {
  return readonly(prefsState)
}

export function getCacheBustGuardPrefs(): CacheBustGuardPrefs {
  return { ...prefsState.value }
}

export function setCacheBustGuardPrefs(patch: Partial<CacheBustGuardPrefs>): CacheBustGuardPrefs {
  const next: CacheBustGuardPrefs = {
    policy: patch.policy !== undefined ? normalizePolicy(patch.policy) : prefsState.value.policy,
    thresholdTokens:
      patch.thresholdTokens !== undefined
        ? normalizeThresholdTokens(patch.thresholdTokens)
        : prefsState.value.thresholdTokens,
  }
  prefsState.value = next
  if (typeof window !== 'undefined' && window.localStorage) {
    try {
      window.localStorage.setItem(localStorageKeys.chat.cacheBustGuardPrefs, JSON.stringify(next))
    } catch {
      // Ignore quota / private-mode storage errors.
    }
  }
  return next
}

export function resetCacheBustGuardPrefsForTest() {
  prefsState.value = { ...DEFAULT_PREFS }
  if (typeof window !== 'undefined' && window.localStorage) {
    try {
      window.localStorage.removeItem(localStorageKeys.chat.cacheBustGuardPrefs)
    } catch {
      // Ignore storage errors.
    }
  }
}

function positiveFinite(value: unknown): number | null {
  const num = Number(value)
  return Number.isFinite(num) && num > 0 ? num : null
}

function validRate(value: unknown): number | null {
  const num = Number(value)
  return Number.isFinite(num) && num >= 0 && num <= 1 ? num : null
}

export function evaluateCacheBustRisk(input: CacheBustRiskInput): CacheBustRiskAssessment {
  const exactContext = positiveFinite(input.contextTokens)
  const lastCacheRead = positiveFinite(input.lastCacheReadTokens)
  const lastCacheHitRate = validRate(input.lastCacheHitRate)
  const estimatedContext = positiveFinite(input.estimatedContextTokens)
  const threshold = Math.max(1_000, normalizeThresholdTokens(input.thresholdTokens))

  const measuredMax = Math.max(exactContext ?? 0, lastCacheRead ?? 0)
  const effectiveTokens = measuredMax > 0 ? measuredMax : (estimatedContext ?? 0)
  const isEstimated = measuredMax === 0 && effectiveTokens > 0

  if (!input.hasCompletedTurn) {
    return {
      atRisk: false,
      effectiveTokens,
      isEstimated,
      lastCacheReadTokens: lastCacheRead,
      lastCacheHitRate,
      canCompactFirst: input.supportsCompaction,
      mutationKind: input.mutationKind,
    }
  }

  return {
    atRisk: effectiveTokens >= threshold,
    effectiveTokens,
    isEstimated,
    lastCacheReadTokens: lastCacheRead,
    lastCacheHitRate,
    canCompactFirst: input.supportsCompaction,
    mutationKind: input.mutationKind,
  }
}

export function acpSupportsNativeCompaction(
  agent: ExternalAgent | undefined | null,
  commands: readonly ExternalAgentCommand[] | undefined | null,
  nativeLinked: boolean,
): boolean {
  if (Array.isArray(commands) && commands.some((cmd) => String(cmd?.name || '').toLowerCase() === 'compact')) {
    return true
  }
  return nativeLinked && (agent === 'antigravity' || agent === 'claude-code')
}

export function hasCompletedAssistantTurn(messages: readonly MessageLike[] | undefined | null): boolean {
  if (!Array.isArray(messages) || messages.length === 0) return false
  return messages.some((message) => String(message?.info?.role || '') === 'assistant')
}

/**
 * Rough token estimate from loaded transcript text/reasoning/tool parts.
 * Used only as a fallback when an imported ACP session has not yet reported
 * exact `context_window` usage via `usage_update`.
 */
export function estimateTranscriptTokens(messages: readonly MessageLike[] | undefined | null): number {
  if (!Array.isArray(messages) || messages.length === 0) return 0
  let chars = 0
  for (const message of messages) {
    const parts = Array.isArray(message?.parts) ? message.parts : []
    for (const part of parts) {
      if (typeof part?.text === 'string') chars += part.text.length
      if (typeof part?.reasoning === 'string') chars += part.reasoning.length
      if (typeof part?.content === 'string') chars += part.content.length
      const state = part?.state as Record<string, unknown> | undefined
      if (state) {
        if (typeof state.output === 'string') chars += state.output.length
        if (typeof state.error === 'string') chars += state.error.length
      }
    }
  }
  return chars > 0 ? Math.round(chars / 3.5) : 0
}

export type ComposerCompactionChipState = {
  visible: boolean
  reason: 'acp_native_takeover' | 'stale_cache' | null
  effectiveTokens: number
  isEstimated: boolean
}

export function evaluateComposerCompactionChip(input: {
  isExternalAgent: boolean
  nativeTakeoverPending: boolean
  hasCompletedTurn: boolean
  supportsCompaction: boolean
  isReadOnly: boolean
  contextTokens: number | null
  estimatedContextTokens?: number | null
  lastCacheReadTokens?: number | null
  lastActivityAtMs?: number | null
  nowMs?: number
  thresholdTokens: number
}): ComposerCompactionChipState {
  const hidden: ComposerCompactionChipState = {
    visible: false,
    reason: null,
    effectiveTokens: 0,
    isEstimated: false,
  }
  if (!input.hasCompletedTurn || !input.supportsCompaction || input.isReadOnly) return hidden

  const exactContext = positiveFinite(input.contextTokens)
  const lastCacheRead = positiveFinite(input.lastCacheReadTokens)
  const estimatedContext = positiveFinite(input.estimatedContextTokens)
  const measuredMax = Math.max(exactContext ?? 0, lastCacheRead ?? 0)
  const effectiveTokens = measuredMax > 0 ? measuredMax : (estimatedContext ?? 0)
  const isEstimated = measuredMax === 0 && effectiveTokens > 0
  const threshold = normalizeThresholdTokens(input.thresholdTokens)

  if (input.isExternalAgent) {
    if (!input.nativeTakeoverPending || effectiveTokens < threshold) return hidden
    return {
      visible: true,
      reason: 'acp_native_takeover',
      effectiveTokens,
      isEstimated,
    }
  }

  // Regular Agena session: offer non-blocking compaction when returning to a
  // large conversation after the provider's prompt-cache TTL has likely cooled.
  const staleThreshold = Math.max(threshold, 80_000)
  const now = input.nowMs ?? Date.now()
  const lastAt = positiveFinite(input.lastActivityAtMs)
  if (effectiveTokens < staleThreshold || lastAt == null) return hidden
  if (now - lastAt < STALE_CACHE_IDLE_MS) return hidden
  return {
    visible: true,
    reason: 'stale_cache',
    effectiveTokens,
    isEstimated,
  }
}

export function formatContextSummaryLine(
  assessment: CacheBustRiskAssessment,
  changeSummary: string,
): string {
  const t = i18n.global.t
  const tokenText = `${assessment.isEstimated ? '~' : ''}${formatUsageCount(assessment.effectiveTokens)}`
  const parts: string[] = [String(t('chat.cacheGuard.summaryContext', { tokens: tokenText }))]
  if (assessment.lastCacheHitRate != null) {
    const rate = formatUsagePercent(assessment.lastCacheHitRate)
    const cached =
      assessment.lastCacheReadTokens != null ? ` (${formatUsageCount(assessment.lastCacheReadTokens)})` : ''
    parts.push(String(t('chat.cacheGuard.summaryCacheHit', { rate, cached })))
  }
  if (changeSummary.trim()) {
    parts.push(changeSummary.trim())
  }
  return parts.join(' · ')
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

export async function waitForSessionCompaction(
  sessionId: string,
  options?: {
    pollIntervalMs?: number
    timeoutMs?: number
    shouldContinue?: () => boolean
    fetchState?: (sid: string) => Promise<AgenaExecutionState>
  },
): Promise<{ ok: boolean; state?: AgenaExecutionState; reason?: string }> {
  const sid = String(sessionId || '').trim()
  if (!sid) return { ok: false, reason: 'missing_session' }
  const pollIntervalMs = options?.pollIntervalMs ?? 500
  const timeoutMs = options?.timeoutMs ?? 180_000
  const fetchState = options?.fetchState ?? ((id: string) => getSessionExecution(id))
  const deadline = Date.now() + timeoutMs

  await sleep(Math.min(350, pollIntervalMs))

  while (Date.now() < deadline) {
    if (options?.shouldContinue && !options.shouldContinue()) {
      return { ok: false, reason: 'cancelled' }
    }
    try {
      const state = await fetchState(sid)
      const kind = state.session?.state?.kind
      const compactionParts = Array.isArray(state.parts)
        ? state.parts.filter((part) => part.kind === 'compaction')
        : []
      const externalCompactions = Array.isArray(state.execution?.external_agent_details?.compactions)
        ? state.execution.external_agent_details.compactions
        : []
      const hasInFlightCompaction =
        compactionParts.some((part) => isRunInFlight(part.state)) ||
        externalCompactions.some((item) => isRunInFlight(item.status))
      if (!sessionStateIsBusy(state.session?.state) && !hasInFlightCompaction) {
        const latestCompactionState = String(compactionParts[compactionParts.length - 1]?.state || '').toLowerCase()
        const latestExternalCompactionState = String(
          externalCompactions[externalCompactions.length - 1]?.status || '',
        ).toLowerCase()
        const isFailureState = (value: string) =>
          value === 'failed' || value === 'error' || value === 'cancelled' || value === 'canceled'
        const latestCompactionFailed =
          isFailureState(latestCompactionState) ||
          (compactionParts.length === 0 && isFailureState(latestExternalCompactionState))
        if (kind === 'failed' || latestCompactionFailed) {
          const failureReason =
            kind === 'failed'
              ? 'failed'
              : isFailureState(latestCompactionState)
                ? latestCompactionState
                : latestExternalCompactionState
          return { ok: false, state, reason: failureReason }
        }
        return { ok: true, state }
      }
    } catch {
      // Transient polling failure; retry until deadline.
    }
    await sleep(pollIntervalMs)
  }
  return { ok: false, reason: 'timeout' }
}

export type GuardContextMutationOptions = {
  sessionId: string
  mutationKind: CacheBustMutationKind
  changeSummary: string
  isExternalAgent: boolean
  hasCompletedTurn: boolean
  contextTokens: number | null
  estimatedContextTokens?: number | null
  lastCacheReadTokens?: number | null
  lastCacheHitRate?: number | null
  supportsCompaction: boolean
  runCompactAndWait: () => Promise<boolean>
  applyMutation: () => Promise<void> | void
  notify?: (kind: 'info' | 'success' | 'error', message: string) => void
  /** Test seam to inject a decision without opening the UI dialog. */
  promptDecision?: (
    assessment: CacheBustRiskAssessment,
    summary: string,
  ) => Promise<{ choice: 'compact_first' | 'apply_directly'; remember: boolean } | null>
}

export async function guardContextMutation(opts: GuardContextMutationOptions): Promise<GuardOutcome> {
  const prefs = getCacheBustGuardPrefs()
  const assessment = evaluateCacheBustRisk({
    isExternalAgent: opts.isExternalAgent,
    hasCompletedTurn: opts.hasCompletedTurn,
    contextTokens: opts.contextTokens,
    estimatedContextTokens: opts.estimatedContextTokens,
    lastCacheReadTokens: opts.lastCacheReadTokens,
    lastCacheHitRate: opts.lastCacheHitRate,
    mutationKind: opts.mutationKind,
    supportsCompaction: opts.supportsCompaction,
    thresholdTokens: prefs.thresholdTokens,
  })

  if (!assessment.atRisk || prefs.policy === 'apply_directly') {
    await opts.applyMutation()
    return 'applied'
  }

  const t = i18n.global.t
  let action: 'compact_first' | 'apply_directly'

  if (prefs.policy === 'compact_first' && assessment.canCompactFirst) {
    action = 'compact_first'
  } else {
    const summary = formatContextSummaryLine(assessment, opts.changeSummary)
    let decision: { choice: string; remember: boolean } | null
    if (opts.promptDecision) {
      decision = await opts.promptDecision(assessment, summary)
    } else {
      const dialogOptions: ChoiceDialogOption[] = []
      if (assessment.canCompactFirst) {
        dialogOptions.push({
          id: 'compact_first',
          label: String(t('chat.cacheGuard.optionCompactFirst')),
          description: String(
            opts.isExternalAgent
              ? t('chat.cacheGuard.optionCompactFirstAcpDesc')
              : t('chat.cacheGuard.optionCompactFirstDesc'),
          ),
          badge: String(t('chat.cacheGuard.recommendedBadge')),
          recommended: true,
        })
      }
      dialogOptions.push({
        id: 'apply_directly',
        label: String(t('chat.cacheGuard.optionApplyDirectly')),
        description: String(t('chat.cacheGuard.optionApplyDirectlyDesc')),
      })

      decision = await chooseAction({
        title: String(t('chat.cacheGuard.dialogTitle')),
        description: String(t('chat.cacheGuard.dialogDescription')),
        summary,
        options: dialogOptions,
        cancelText: String(t('common.cancel')),
        rememberLabel: String(t('chat.cacheGuard.rememberChoice')),
      })
    }

    if (!decision) return 'cancelled'
    if (decision.choice !== 'compact_first' && decision.choice !== 'apply_directly') return 'cancelled'
    action = decision.choice
    if (decision.remember) {
      setCacheBustGuardPrefs({ policy: action })
    }
  }

  if (action === 'compact_first') {
    opts.notify?.('info', String(t('chat.cacheGuard.compactingBeforeApply')))
    const compacted = await opts.runCompactAndWait()
    if (!compacted) {
      opts.notify?.('error', String(t('chat.cacheGuard.compactionFailedAborted')))
      return 'aborted'
    }
    await opts.applyMutation()
    opts.notify?.('success', String(t('chat.cacheGuard.compactedAndApplied')))
    return 'compacted_and_applied'
  }

  await opts.applyMutation()
  return 'applied'
}

function runOptionsFromExecutionState(state: AgenaExecutionState): RunOptionsPayload {
  const exec = state.execution
  const options: RunOptionsPayload = {}
  if (exec?.model_provider_id && exec?.model_id) {
    options.model = {
      provider_id: exec.model_provider_id,
      ...(exec.model_adapter_id ? { adapter_id: exec.model_adapter_id } : {}),
      model_id: exec.model_id,
    }
  }
  if (exec?.model_thinking_mode) options.thinking_mode = exec.model_thinking_mode
  if (exec?.model_speed_mode) options.speed_mode = exec.model_speed_mode
  if (exec?.model_verbosity) options.verbosity = exec.model_verbosity
  return options
}

function extractSessionRiskSnapshot(state: AgenaExecutionState) {
  const isExternalAgent = Boolean(state.session?.external_agent)
  const isBusy = sessionStateIsBusy(state.session?.state)
  const contextTokens = positiveFinite(state.usage?.current_tokens)
  const lastCacheReadTokens = positiveFinite(state.usage?.last_cache_read_tokens)
  const lastCacheHitRate = validRate(state.usage?.last_cache_hit_rate)
  const hasCompletedTurn = Boolean(
    (contextTokens && contextTokens > 0) ||
      (lastCacheReadTokens && lastCacheReadTokens > 0) ||
      (Array.isArray(state.parts) && state.parts.some((part) => part.kind === 'text')),
  )
  const nativeLinked = Boolean(state.execution && !state.execution.external_agent_command_preview)
  const supportsCompaction =
    !isBusy &&
    (!isExternalAgent ||
      acpSupportsNativeCompaction(
        state.session?.external_agent,
        state.execution?.external_agent_commands,
        nativeLinked,
      ))
  return {
    isExternalAgent,
    isBusy,
    contextTokens,
    lastCacheReadTokens,
    lastCacheHitRate,
    hasCompletedTurn,
    supportsCompaction,
  }
}

/**
 * Guard helper for Settings panels (SystemPromptPanel, ModelSelectionSettings,
 * AgentProfilesPanel) that operate on a specific sessionId.
 */
export async function guardSessionMutationFromSettings(opts: {
  sessionId: string
  mutationKind: CacheBustMutationKind
  changeSummary: string
  /** Set true only if this setting actually affects external ACP agent sessions. */
  appliesToExternalAgent?: boolean
  applyMutation: () => Promise<void> | void
  notify?: (kind: 'info' | 'success' | 'error', message: string) => void
  fetchState?: (sid: string) => Promise<AgenaExecutionState>
  promptDecision?: GuardContextMutationOptions['promptDecision']
}): Promise<GuardOutcome> {
  const sid = String(opts.sessionId || '').trim()
  if (!sid) {
    await opts.applyMutation()
    return 'applied'
  }

  let state: AgenaExecutionState | null = null
  try {
    state = await (opts.fetchState ? opts.fetchState(sid) : getSessionExecution(sid))
  } catch {
    // If we cannot read execution state, do not block saving.
    await opts.applyMutation()
    return 'applied'
  }

  const snap = extractSessionRiskSnapshot(state)
  if (!opts.appliesToExternalAgent && snap.isExternalAgent) {
    await opts.applyMutation()
    return 'applied'
  }

  return guardContextMutation({
    sessionId: sid,
    mutationKind: opts.mutationKind,
    changeSummary: opts.changeSummary,
    isExternalAgent: snap.isExternalAgent,
    hasCompletedTurn: snap.hasCompletedTurn,
    contextTokens: snap.contextTokens,
    lastCacheReadTokens: snap.lastCacheReadTokens,
    lastCacheHitRate: snap.lastCacheHitRate,
    supportsCompaction: snap.supportsCompaction,
    notify: opts.notify,
    promptDecision: opts.promptDecision,
    runCompactAndWait: async () => {
      if (snap.isExternalAgent) {
        await apiSendMessage(sid, { document: [{ type: 'text', text: ACP_NATIVE_COMPACT_COMMAND }] })
      } else {
        await apiCompactSession(sid, runOptionsFromExecutionState(state!))
      }
      const waited = await waitForSessionCompaction(sid)
      return waited.ok
    },
    applyMutation: opts.applyMutation,
  })
}

/**
 * Guard helper for workspace/global Settings panels (system prompts, prompt
 * library, default model, active agent profile) that can invalidate the
 * currently active large Agena session's prompt cache on its next turn.
 */
export async function guardActiveSessionForSharedConfigChange(opts: {
  scope: 'global' | 'workspace'
  /** Owning workspace ID when editing a workspace-scoped setting. */
  workspaceId?: string | number | null
  /** Set true only if this shared setting actually affects external ACP sessions. */
  appliesToExternalAgent?: boolean
  mutationKind: CacheBustMutationKind
  changeSummary: string
  activeSessionId?: string | null
  affectsSession?: (state: AgenaExecutionState) => boolean
  applyMutation: () => Promise<void> | void
  notify?: (kind: 'info' | 'success' | 'error', message: string) => void
  fetchState?: (sid: string) => Promise<AgenaExecutionState>
  promptDecision?: GuardContextMutationOptions['promptDecision']
  runCompactAndWait?: (sid: string, state: AgenaExecutionState) => Promise<boolean>
}): Promise<GuardOutcome> {
  const sid = String(opts.activeSessionId || lastSessionId.value || '').trim()
  if (!sid) {
    await opts.applyMutation()
    return 'applied'
  }

  let state: AgenaExecutionState | null = null
  try {
    state = await (opts.fetchState ? opts.fetchState(sid) : getSessionExecution(sid))
  } catch {
    await opts.applyMutation()
    return 'applied'
  }

  // Agena shared model/profile/prompt settings do not rebuild an external ACP
  // agent's prompt prefix unless explicitly marked as applicable.
  if (!opts.appliesToExternalAgent && Boolean(state.session?.external_agent)) {
    await opts.applyMutation()
    return 'applied'
  }

  // Workspace-scoped edits do not affect a global (unscoped) session or a
  // session belonging to a different workspace.
  if (opts.scope === 'workspace') {
    if (state.session?.workspace_id == null) {
      await opts.applyMutation()
      return 'applied'
    }
    const targetWorkspace = opts.workspaceId != null ? String(opts.workspaceId).trim() : ''
    if (targetWorkspace && String(state.session.workspace_id) !== targetWorkspace) {
      await opts.applyMutation()
      return 'applied'
    }
  }

  if (opts.affectsSession && !opts.affectsSession(state)) {
    await opts.applyMutation()
    return 'applied'
  }

  const snap = extractSessionRiskSnapshot(state)
  const title = String(state.session?.title || '').trim()
  const t = i18n.global.t
  const summaryWithSession = title
    ? `${String(t('chat.cacheGuard.activeSessionPrefix', { title }))} · ${opts.changeSummary}`
    : opts.changeSummary

  return guardContextMutation({
    sessionId: sid,
    mutationKind: opts.mutationKind,
    changeSummary: summaryWithSession,
    isExternalAgent: snap.isExternalAgent,
    hasCompletedTurn: snap.hasCompletedTurn,
    contextTokens: snap.contextTokens,
    lastCacheReadTokens: snap.lastCacheReadTokens,
    lastCacheHitRate: snap.lastCacheHitRate,
    supportsCompaction: snap.supportsCompaction,
    notify: opts.notify,
    promptDecision: opts.promptDecision,
    runCompactAndWait: async () => {
      if (opts.runCompactAndWait) return opts.runCompactAndWait(sid, state!)
      if (snap.isExternalAgent) {
        await apiSendMessage(sid, { document: [{ type: 'text', text: ACP_NATIVE_COMPACT_COMMAND }] })
      } else {
        await apiCompactSession(sid, runOptionsFromExecutionState(state!))
      }
      const waited = await waitForSessionCompaction(sid)
      return waited.ok
    },
    applyMutation: opts.applyMutation,
  })
}

export type RewindCacheGuardOutcome = 'fork_instead' | 'rewind_in_place' | 'cancelled'

/**
 * When rewinding in-place past multiple turns on a large warm-cached session,
 * offer forking instead (which preserves the original session and its cache
 * while reusing the prefix cache up to the fork point in the new branch).
 */
export async function guardInPlaceRewind(opts: {
  isExternalAgent: boolean
  contextTokens: number | null
  estimatedContextTokens?: number | null
  lastCacheReadTokens?: number | null
  lastCacheHitRate?: number | null
  discardedTurns: number
  canFork: boolean
  promptDecision?: (summary: string) => Promise<'fork_instead' | 'rewind_in_place' | null>
}): Promise<RewindCacheGuardOutcome> {
  const prefs = getCacheBustGuardPrefs()
  if (prefs.policy === 'apply_directly' || !opts.canFork || opts.discardedTurns < 2) {
    return 'rewind_in_place'
  }

  const assessment = evaluateCacheBustRisk({
    isExternalAgent: opts.isExternalAgent,
    hasCompletedTurn: true,
    contextTokens: opts.contextTokens,
    estimatedContextTokens: opts.estimatedContextTokens,
    lastCacheReadTokens: opts.lastCacheReadTokens,
    lastCacheHitRate: opts.lastCacheHitRate,
    mutationKind: 'rewind',
    supportsCompaction: false,
    thresholdTokens: prefs.thresholdTokens,
  })

  if (!assessment.atRisk) return 'rewind_in_place'

  const t = i18n.global.t
  const changeSummary = String(t('chat.cacheGuard.rewindDiscardsTurns', { count: opts.discardedTurns }))
  const summary = formatContextSummaryLine(assessment, changeSummary)

  let choice: string | null = null
  if (opts.promptDecision) {
    choice = await opts.promptDecision(summary)
  } else {
    const decision = await chooseAction({
      title: String(t('chat.cacheGuard.rewindDialogTitle')),
      description: String(t('chat.cacheGuard.rewindDialogDescription')),
      summary,
      options: [
        {
          id: 'fork_instead',
          label: String(t('chat.cacheGuard.rewindOptionFork')),
          description: String(t('chat.cacheGuard.rewindOptionForkDesc')),
          badge: String(t('chat.cacheGuard.recommendedBadge')),
          recommended: true,
        },
        {
          id: 'rewind_in_place',
          label: String(t('chat.cacheGuard.rewindOptionInPlace')),
          description: String(t('chat.cacheGuard.rewindOptionInPlaceDesc')),
        },
      ],
      cancelText: String(t('common.cancel')),
    })
    choice = decision?.choice ?? null
  }

  if (choice === 'fork_instead') return 'fork_instead'
  if (choice === 'rewind_in_place') return 'rewind_in_place'
  return 'cancelled'
}
