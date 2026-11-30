import type { NativeIndexCapabilities, NativeIndexedSession } from '@/features/sessions/api/nativeAgentSessions'
import { directoryEntryLabel } from '@/features/sessions/model/labels'
import type { DirectoryEntry } from '@/features/sessions/model/types'
import {
  sessionStateKind,
  sessionStateRequests,
  type AttentionEvent,
  type ExternalAgent,
  type SessionState,
} from '@/types/chat'

export type AcpDraftSession = {
  sessionId: string
  workspaceId: number
  agent: ExternalAgent
  title: string
  updatedAtMs: number
}

export type AcpConversationRow = {
  key: string
  kind: 'native' | 'draft'
  workspaceId: number
  agent: ExternalAgent
  nativeId: string | null
  sessionId: string | null
  title: string
  updatedAtMs: number
  state: string | null
  archived: boolean
  capabilities: NativeIndexCapabilities | null
}

export type AcpDirectoryActivityState = 'running' | 'attention' | 'mixed' | null

export function parseTimestampMs(value: string | null | undefined): number {
  if (!value) return 0
  const parsed = Date.parse(value)
  return Number.isFinite(parsed) ? parsed : 0
}

export type AcpLocalSessionState = {
  /** Whether the local session is currently loaded in this client's memory store. */
  known: boolean
  state: string | null
}

export function normalizeAcpRowState(state: string | null | undefined): string | null {
  const normalized = String(state || '')
    .trim()
    .toLowerCase()
  if (!normalized) return null
  if (
    normalized === 'running' ||
    normalized === 'in_progress' ||
    normalized === 'in-progress' ||
    normalized === 'busy' ||
    normalized === 'active'
  ) {
    return 'running'
  }
  if (normalized === 'needs_permission' || normalized === 'needs-permission') {
    return 'needs_permission'
  }
  if (normalized === 'needs_reply' || normalized === 'needs-reply') {
    return 'needs_reply'
  }
  if (
    normalized === 'requires_action' ||
    normalized === 'requires-action' ||
    normalized === 'awaiting_interaction' ||
    normalized === 'awaiting-interaction' ||
    normalized === 'waiting' ||
    normalized === 'needs_input' ||
    normalized === 'needs-input'
  ) {
    return 'requires_action'
  }
  if (normalized === 'failed' || normalized === 'error' || normalized === 'errored') {
    return 'failed'
  }
  if (
    normalized === 'idle' ||
    normalized === 'ready' ||
    normalized === 'open' ||
    normalized === 'unknown' ||
    normalized === 'completed' ||
    normalized === 'end_turn' ||
    normalized === 'cancelled'
  ) {
    return null
  }
  return null
}

export function isAcpRowBusyState(state: string | null | undefined): boolean {
  const normalized = normalizeAcpRowState(state)
  return (
    normalized === 'running' ||
    normalized === 'requires_action' ||
    normalized === 'needs_permission' ||
    normalized === 'needs_reply'
  )
}

export function deriveLocalAcpSessionState(params: {
  sessionState?: SessionState | null
  executionStatus?: string | null
  attention?: AttentionEvent | null
}): AcpLocalSessionState {
  const { sessionState, executionStatus, attention } = params
  const hasAny = Boolean(sessionState || executionStatus || attention)
  if (!hasAny) return { known: false, state: null }

  if (attention?.kind === 'permission') return { known: true, state: 'needs_permission' }
  if (attention?.kind === 'question' || attention?.kind === 'elicitation') return { known: true, state: 'needs_reply' }

  const kind = sessionState ? sessionStateKind(sessionState) : null
  if (kind === 'awaiting_interaction') {
    const requests = sessionStateRequests(sessionState)
    const first = requests[0]
    const requestKind =
      first && typeof first === 'object' && !Array.isArray(first) ? (first as Record<string, unknown>).kind : undefined
    return { known: true, state: requestKind === 'permission' ? 'needs_permission' : 'needs_reply' }
  }
  if (kind === 'failed') return { known: true, state: 'failed' }
  if (kind === 'running' || kind === 'creating') return { known: true, state: 'running' }

  const execNorm = String(executionStatus || '')
    .trim()
    .toLowerCase()
  if (execNorm === 'running' || execNorm === 'queued' || execNorm === 'in_progress') {
    return { known: true, state: 'running' }
  }
  if (execNorm === 'failed' || execNorm === 'error') {
    return { known: true, state: 'failed' }
  }
  return { known: true, state: null }
}

/**
 * Resolve the effective sidebar status for an ACP conversation row.
 * Priority:
 * 1. Remote ACP-reported active/error state (`state_source === 'acp'` or legacy ACP `state`)
 * 2. Live in-memory local Agena state (when the session is loaded in the client store,
 *    superseding an older `state_source === 'local'` SQLite snapshot)
 * 3. Stored Agena SQLite snapshot (`state_source === 'local'`)
 */
export function resolveAcpRowState(params: {
  remoteState: string | null | undefined
  stateSource?: string | null
  local?: AcpLocalSessionState | null
}): string | null {
  const normalizedRemote = normalizeAcpRowState(params.remoteState)
  const localKnown = Boolean(params.local?.known)
  const normalizedLocal = normalizeAcpRowState(params.local?.state)
  const fromLocalSnapshot = params.stateSource === 'local'

  if (!fromLocalSnapshot && normalizedRemote) {
    // Refine generic ACP `requires_action` when live local state knows permission vs reply.
    if (
      normalizedRemote === 'requires_action' &&
      (normalizedLocal === 'needs_permission' || normalizedLocal === 'needs_reply')
    ) {
      return normalizedLocal
    }
    return normalizedRemote
  }

  if (localKnown) {
    return normalizedLocal
  }

  return normalizedRemote
}

export function mergeProjectConversations(params: {
  workspaceId: number
  agent: ExternalAgent
  nativeSessions: readonly NativeIndexedSession[]
  capabilities: NativeIndexCapabilities | null
  drafts: readonly AcpDraftSession[]
  sessionIdByNativeId: ReadonlyMap<string, string>
  nativeIdBySessionId: ReadonlyMap<string, string>
  resolveLocalState?: (sessionId: string) => AcpLocalSessionState
  query?: string
}): AcpConversationRow[] {
  const {
    workspaceId,
    agent,
    nativeSessions,
    capabilities,
    drafts,
    sessionIdByNativeId,
    nativeIdBySessionId,
    resolveLocalState,
    query = '',
  } = params

  const nativeIds = new Set<string>()
  const linkedSessionIds = new Set<string>()
  const nativeRows: AcpConversationRow[] = nativeSessions.map((session) => {
    nativeIds.add(session.native_id)
    const mappedSessionId =
      sessionIdByNativeId.get(session.native_id) ??
      (session.session_id != null && Number.isFinite(Number(session.session_id)) ? String(session.session_id) : null)
    if (mappedSessionId) linkedSessionIds.add(mappedSessionId)
    const local = mappedSessionId && resolveLocalState ? resolveLocalState(mappedSessionId) : null
    return {
      key: `native:${session.native_id}`,
      kind: 'native',
      workspaceId,
      agent,
      nativeId: session.native_id,
      sessionId: mappedSessionId,
      title: session.title?.trim() || session.native_id,
      updatedAtMs: parseTimestampMs(session.updated_at || session.last_prompt_at),
      state: resolveAcpRowState({
        remoteState: session.state,
        stateSource: session.state_source,
        local,
      }),
      archived: session.archived === true,
      capabilities,
    }
  })

  const draftRows: AcpConversationRow[] = []
  for (const draft of drafts) {
    if (draft.workspaceId !== workspaceId || draft.agent !== agent) continue
    const linkedNative = nativeIdBySessionId.get(draft.sessionId)
    if (linkedNative && nativeIds.has(linkedNative)) continue
    if (linkedSessionIds.has(draft.sessionId)) continue
    const local = resolveLocalState ? resolveLocalState(draft.sessionId) : null
    draftRows.push({
      key: `draft:${draft.sessionId}`,
      kind: 'draft',
      workspaceId,
      agent,
      nativeId: linkedNative ?? null,
      sessionId: draft.sessionId,
      title: draft.title.trim() || `#${draft.sessionId}`,
      updatedAtMs: draft.updatedAtMs,
      state: resolveAcpRowState({
        remoteState: null,
        stateSource: 'local',
        local,
      }),
      archived: false,
      capabilities: null,
    })
  }

  draftRows.sort((a, b) => b.updatedAtMs - a.updatedAtMs)
  const merged = [...draftRows, ...nativeRows]

  const norm = query.trim().toLowerCase()
  if (!norm) return merged
  return merged.filter((row) =>
    [row.title, row.nativeId || '', row.sessionId || ''].some((value) => value.toLowerCase().includes(norm)),
  )
}

export function filterAcpDirectories(
  directories: readonly DirectoryEntry[],
  query: string,
  hasMatchingRows: (directoryId: string) => boolean,
): DirectoryEntry[] {
  const norm = query.trim().toLowerCase()
  if (!norm) return [...directories]
  return directories.filter((dir) => {
    const label = directoryEntryLabel(dir).toLowerCase()
    const path = (dir.path || '').toLowerCase()
    return label.includes(norm) || path.includes(norm) || hasMatchingRows(dir.id)
  })
}

export function acpSessionStatusDot(state: string | null): { dotClass: string; labelKey: string } {
  const normalized = normalizeAcpRowState(state)
  if (normalized === 'running') {
    return { dotClass: 'bg-primary animate-pulse', labelKey: 'chat.externalAgentDetails.states.running' }
  }
  if (normalized === 'needs_permission') {
    return { dotClass: 'bg-amber-500', labelKey: 'chat.sidebar.sessionRow.status.needsPermission' }
  }
  if (normalized === 'needs_reply') {
    return { dotClass: 'bg-sky-500', labelKey: 'chat.sidebar.sessionRow.status.needsReply' }
  }
  if (normalized === 'requires_action') {
    return { dotClass: 'bg-amber-500', labelKey: 'chat.externalAgentDetails.states.requires_action' }
  }
  if (normalized === 'failed') {
    return { dotClass: 'bg-destructive', labelKey: 'chat.externalAgentDetails.states.failed' }
  }
  return { dotClass: '', labelKey: 'chat.sidebar.sessionRow.status.idle' }
}

export const ACP_PROJECT_SESSIONS_PAGE_SIZE = 10

export type AcpPagedRows<T> = {
  items: T[]
  page: number
  pageCount: number
  total: number
}

function normalizePageSize(pageSize: number): number {
  if (!Number.isFinite(pageSize)) return ACP_PROJECT_SESSIONS_PAGE_SIZE
  return Math.max(1, Math.floor(pageSize))
}

export function acpPageCount(totalRows: number, pageSize = ACP_PROJECT_SESSIONS_PAGE_SIZE): number {
  const safeTotal = Number.isFinite(totalRows) ? Math.max(0, Math.floor(totalRows)) : 0
  return Math.max(1, Math.ceil(safeTotal / normalizePageSize(pageSize)))
}

export function clampAcpPage(page: number, totalRows: number, pageSize = ACP_PROJECT_SESSIONS_PAGE_SIZE): number {
  const maxPage = acpPageCount(totalRows, pageSize) - 1
  if (!Number.isFinite(page)) return 0
  return Math.max(0, Math.min(maxPage, Math.floor(page)))
}

export function paginateAcpRows<T>(
  rows: readonly T[],
  page: number,
  pageSize = ACP_PROJECT_SESSIONS_PAGE_SIZE,
): AcpPagedRows<T> {
  const size = normalizePageSize(pageSize)
  const total = rows.length
  const pageCount = acpPageCount(total, size)
  const clampedPage = clampAcpPage(page, total, size)
  const start = clampedPage * size
  return {
    items: rows.slice(start, start + size),
    page: clampedPage,
    pageCount,
    total,
  }
}

export function findAcpRowPage(
  rows: readonly AcpConversationRow[],
  matcher: (row: AcpConversationRow) => boolean,
  pageSize = ACP_PROJECT_SESSIONS_PAGE_SIZE,
): number | null {
  const index = rows.findIndex(matcher)
  if (index < 0) return null
  return Math.floor(index / normalizePageSize(pageSize))
}

export function shouldShowAcpLoadMore(params: {
  cursor: string | null | undefined
  page: number
  pageCount: number
  query?: string
}): boolean {
  if (!params.cursor) return false
  if (params.query?.trim()) return true
  const normalizedCount = Math.max(1, Math.floor(params.pageCount || 1))
  const normalizedPage = Math.max(0, Math.floor(params.page || 0))
  return normalizedPage >= normalizedCount - 1
}

export function acpDirectoryActivityState(rows: readonly AcpConversationRow[]): AcpDirectoryActivityState {
  let hasRunning = false
  let hasAttention = false
  for (const row of rows) {
    const normalized = normalizeAcpRowState(row.state)
    if (normalized === 'running') hasRunning = true
    else if (
      normalized === 'requires_action' ||
      normalized === 'needs_permission' ||
      normalized === 'needs_reply' ||
      normalized === 'failed'
    ) {
      hasAttention = true
    }
    if (hasRunning && hasAttention) return 'mixed'
  }
  if (hasAttention) return 'attention'
  if (hasRunning) return 'running'
  return null
}
