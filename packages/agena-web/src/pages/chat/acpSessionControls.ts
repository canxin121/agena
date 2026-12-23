import type { NativeSessionStatus } from '@/features/sessions/api/nativeAgentSessions'
import { isAcpSessionId } from '@/lib/acpSession'
import type { ExternalAgent, ExternalAgentOptions, ExternalAgentSuggestion } from '@/types/chat'

export const MAX_ACP_ADDITIONAL_DIRECTORIES = 16

export type AcpSessionReadOnlyMeta = {
  id?: string | number | null
  parent_id?: string | number | null
  parent_session_id?: string | number | null
  relation_kind?: string | null
  is_subagent?: boolean | null
  external_agent?: ExternalAgent | null
  external_agent_mirrored?: boolean | null
  read_only?: boolean | null
  readonly?: boolean | null
}

export type AcpReadOnlyReason = 'mirrored_subagent' | 'explicit' | 'history' | null

export function acpSessionParentId(session: AcpSessionReadOnlyMeta | null | undefined): string | null {
  const raw = session?.parent_id ?? session?.parent_session_id
  const numeric = Number(raw)
  return Number.isSafeInteger(numeric) && numeric > 0 ? String(numeric) : null
}

export function acpIsMirroredSubagentSession(session: AcpSessionReadOnlyMeta | null | undefined): boolean {
  if (!session) return false
  if (session.external_agent_mirrored === false) return false
  if (session.external_agent_mirrored === true) return true
  const hasExternalOrAcp = Boolean(session.external_agent) || (session.id != null && isAcpSessionId(session.id))
  if (!hasExternalOrAcp) return false
  if (!acpSessionParentId(session)) return false
  return session.relation_kind === 'subagent' || session.is_subagent === true
}

export function acpReadOnlyReason(
  status: NativeSessionStatus | null,
  session?: AcpSessionReadOnlyMeta | null,
): AcpReadOnlyReason {
  if (acpIsMirroredSubagentSession(session)) return 'mirrored_subagent'
  if (session?.read_only === true || session?.readonly === true) return 'explicit'
  if (status?.capabilities.continue_conversation === false) return 'history'
  return null
}

export function acpForkPointIds(status: NativeSessionStatus | null): Set<string> {
  if (!status?.capabilities.fork_before_message) return new Set()
  return new Set((status.fork_points ?? []).map((point) => String(point.message_id)))
}

export function acpRewindPointIds(status: NativeSessionStatus | null): Set<string> {
  if (!status?.capabilities.rewind_before_message) return new Set()
  return new Set((status.rewind_points ?? []).map((point) => String(point.message_id)))
}

export function acpCanForkMessage(status: NativeSessionStatus | null, messageId: string): boolean {
  const id = String(messageId || '').trim()
  if (!id || !status?.capabilities.fork_before_message) return false
  return (status.fork_points ?? []).some((point) => String(point.message_id) === id)
}

export function acpCanRewindMessage(status: NativeSessionStatus | null, messageId: string): boolean {
  const id = String(messageId || '').trim()
  if (!id || !status?.capabilities.rewind_before_message) return false
  return (status.rewind_points ?? []).some((point) => String(point.message_id) === id)
}

export function acpIsReadOnlyHistory(
  status: NativeSessionStatus | null,
  session?: AcpSessionReadOnlyMeta | null,
): boolean {
  return acpReadOnlyReason(status, session) !== null
}

export function acpCanForkSession(
  status: NativeSessionStatus | null,
  session?: AcpSessionReadOnlyMeta | null,
): boolean {
  if (acpIsMirroredSubagentSession(session)) return false
  return Boolean(status?.session && status.capabilities.fork)
}

export function acpSupportsAdditionalDirectories(status: NativeSessionStatus | null): boolean {
  return Boolean(status?.capabilities.additional_directories)
}

export function acpSupportsSystemPrompt(status: NativeSessionStatus | null): boolean {
  return Boolean(status?.capabilities.system_prompt)
}

export function normalizeAdditionalDirectories(directories: readonly string[]): string[] {
  const unique: string[] = []
  const seen = new Set<string>()
  for (const raw of directories) {
    const trimmed = String(raw || '').trim()
    if (!trimmed || seen.has(trimmed)) continue
    seen.add(trimmed)
    unique.push(trimmed)
    if (unique.length >= MAX_ACP_ADDITIONAL_DIRECTORIES) break
  }
  return unique
}

export function externalAgentSuggestionLabel(suggestion: ExternalAgentSuggestion): string {
  const parts: string[] = []
  for (const block of suggestion.prompt ?? []) {
    if (block.type === 'text') {
      const normalized = block.text.replace(/\s+/g, ' ').trim()
      if (normalized) parts.push(normalized)
    } else if (block.name || block.uri) {
      parts.push(block.name || block.uri)
    }
  }
  return parts.join(' ').trim()
}

function extraAcpOptionRank(category: string | undefined): number {
  if (category === 'model_config') return 0
  if (category === 'speed') return 1
  return 2
}

/**
 * Orders ACP options beyond `model`, `thought_level`, and `mode` so semantic
 * categories (`model_config`, `speed`) appear near the model controls while
 * preserving the agent's advertised order within each tier.
 */
export function orderExtraAcpOptions<T extends { category?: string }>(rows: readonly T[]): T[] {
  return rows
    .map((row, index) => ({ row, index, rank: extraAcpOptionRank(row.category) }))
    .sort((a, b) => a.rank - b.rank || a.index - b.index)
    .map((entry) => entry.row)
}

/**
 * Preserves ACP `SessionConfigSelectGroup` sections when any choice carries a
 * `group` label, falling back to a single ungrouped bucket otherwise.
 */
export function groupAcpOptionChoices<T extends { group?: string }>(
  choices: readonly T[],
): { group: string | null; choices: T[] }[] {
  if (!choices.length) return []
  const hasGroup = choices.some((choice) => Boolean(choice.group?.trim()))
  if (!hasGroup) return [{ group: null, choices: [...choices] }]
  const buckets = new Map<string, { group: string | null; choices: T[] }>()
  for (const choice of choices) {
    const label = choice.group?.trim() || null
    const key = label ?? '__ungrouped__'
    let bucket = buckets.get(key)
    if (!bucket) {
      bucket = { group: label, choices: [] }
      buckets.set(key, bucket)
    }
    bucket.choices.push(choice)
  }
  return [...buckets.values()]
}

export function hasAcpModelOption(options: readonly ExternalAgentOptions['options'][number][] | undefined): boolean {
  return Boolean(options?.some((option) => option.kind === 'model' && option.choices.length > 0))
}

/**
 * Merges incoming live ACP options without allowing a degraded update that
 * dropped the model catalog to wipe previously known `model` / `thought_level`
 * controls from the composer.
 */
export function mergeLiveAcpOptions(
  current: ExternalAgentOptions | undefined,
  incoming: ExternalAgentOptions | undefined,
): ExternalAgentOptions | undefined {
  if (!incoming) return current
  if (!current || !hasAcpModelOption(current.options) || hasAcpModelOption(incoming.options)) {
    return incoming
  }
  if (!incoming.options.length) {
    return {
      ...incoming,
      options: current.options,
    }
  }
  const preserved = current.options.filter(
    (option) =>
      (option.kind === 'model' || option.kind === 'thought_level') &&
      !incoming.options.some((next) => next.kind === option.kind),
  )
  return {
    ...incoming,
    options: [...preserved, ...incoming.options],
  }
}

export function shouldRefreshAcpOptionsForMenu(
  options: ExternalAgentOptions | undefined,
  kind: string,
): { load: boolean; refresh: boolean } {
  if (!options?.options.length) {
    return { load: true, refresh: false }
  }
  if (kind === 'model' && !hasAcpModelOption(options.options)) {
    return { load: true, refresh: true }
  }
  return { load: false, refresh: false }
}

export function shouldAutoRefreshMissingModel(
  agent: ExternalAgent | undefined,
  options: ExternalAgentOptions | undefined,
): boolean {
  return agent === 'antigravity' && Boolean(options?.options.length) && !hasAcpModelOption(options?.options)
}

/**
 * Antigravity exposes native CLI mode values (e.g. `acceptEdits`, `auto`,
 * `default`) that overlap with Agena's own session permission policy and are
 * normalized by the runtime, so the composer hides its `mode` chip.
 */
export function shouldHideAcpComposerOption(agent: ExternalAgent | undefined, kind: string): boolean {
  return agent === 'antigravity' && kind === 'mode'
}

export type AcpComposerAction =
  | 'option_change'
  | 'command_palette'
  | 'attachments'
  | 'footer_picker'
  | 'steer'
  | 'working_directories'

/**
 * Guards interactive composer controls (option chips, command palette,
 * attachments, footer pickers, steering, and working directory mutations) so
 * read-only ACP sessions (such as mirrored subagents) cannot trigger mutations.
 */
export function canPerformAcpComposerAction(
  isReadOnly: boolean | null | undefined,
  _action?: AcpComposerAction,
): boolean {
  return !isReadOnly
}

/**
 * Decides whether `ExternalAgentComposerChips` should issue an automatic
 * `POST /agent-options` fetch. Disabled (read-only) chips never auto-fetch.
 */
export function shouldAutoFetchAcpOptions(params: {
  sessionId?: string | null
  executionReady?: boolean
  disabled?: boolean
  options?: ExternalAgentOptions
  liveOptions?: ExternalAgentOptions
  agent?: ExternalAgent
  autoRefreshedSession?: string
}): { load: boolean; refresh: boolean } {
  if (params.disabled || !params.sessionId || !params.executionReady) {
    return { load: false, refresh: false }
  }
  if (!params.options?.options?.length && !params.liveOptions?.options?.length) {
    return { load: true, refresh: false }
  }
  if (
    shouldAutoRefreshMissingModel(params.agent, params.options) &&
    params.autoRefreshedSession !== params.sessionId
  ) {
    return { load: true, refresh: true }
  }
  return { load: false, refresh: false }
}
