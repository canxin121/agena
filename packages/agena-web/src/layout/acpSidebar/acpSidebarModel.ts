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

export type AcpChildBadgeKind = 'running' | 'completed' | 'failed' | 'cancelled' | 'attention' | null

export type AcpChildSessionInput = {
  id: string
  parentId: string
  workspaceId: number
  agent: ExternalAgent
  title: string
  updatedAtMs: number
  state?: string | null
  executionStatus?: string | null
  isSubagent?: boolean
}

export type AcpConversationRow = {
  key: string
  kind: 'native' | 'draft' | 'child'
  workspaceId: number
  agent: ExternalAgent
  nativeId: string | null
  sessionId: string | null
  parentId: string | null
  depth: number
  hasChildren: boolean
  childCount: number
  isExpanded: boolean
  isSubagent: boolean
  badgeKind: AcpChildBadgeKind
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

export function deriveAcpChildBadgeKind(params: {
  state?: string | null
  executionStatus?: string | null
  local?: AcpLocalSessionState | null
}): AcpChildBadgeKind {
  const effective = resolveAcpRowState({
    remoteState: params.state,
    stateSource: 'local',
    local: params.local,
  })
  if (effective === 'running') return 'running'
  if (effective === 'needs_permission' || effective === 'needs_reply' || effective === 'requires_action') {
    return 'attention'
  }
  if (effective === 'failed') return 'failed'

  const rawCandidates = [params.executionStatus, params.state]
  for (const raw of rawCandidates) {
    const normalized = String(raw || '')
      .trim()
      .toLowerCase()
    if (!normalized) continue
    if (
      normalized === 'cancelled' ||
      normalized === 'canceled' ||
      normalized === 'aborted' ||
      normalized === 'stopped'
    ) {
      return 'cancelled'
    }
    if (normalized === 'failed' || normalized === 'error' || normalized === 'errored') {
      return 'failed'
    }
    if (
      normalized === 'running' ||
      normalized === 'creating' ||
      normalized === 'queued' ||
      normalized === 'in_progress' ||
      normalized === 'in-progress' ||
      normalized === 'busy' ||
      normalized === 'active'
    ) {
      return 'running'
    }
    if (
      normalized === 'completed' ||
      normalized === 'end_turn' ||
      normalized === 'finished' ||
      normalized === 'done' ||
      normalized === 'ready' ||
      normalized === 'idle' ||
      normalized === 'open'
    ) {
      return 'completed'
    }
  }
  return 'completed'
}

export function acpChildStatusBadge(badgeKind: AcpChildBadgeKind): {
  labelKey: string
} {
  if (badgeKind === 'running') {
    return { labelKey: 'chat.externalAgentDetails.states.running' }
  }
  if (badgeKind === 'attention') {
    return { labelKey: 'chat.externalAgentDetails.states.requires_action' }
  }
  if (badgeKind === 'failed') {
    return { labelKey: 'chat.externalAgentDetails.states.failed' }
  }
  if (badgeKind === 'cancelled') {
    return { labelKey: 'chat.nativeAgent.childStatus.cancelled' }
  }
  return { labelKey: 'chat.nativeAgent.childStatus.completed' }
}

type InternalTreeNode = {
  row: AcpConversationRow
  children: InternalTreeNode[]
  matchesSelf: boolean
  hasMatchingDescendant: boolean
  hasActiveDescendant: boolean
  hasRunningDescendant: boolean
}

export function mergeProjectConversations(params: {
  workspaceId: number
  agent: ExternalAgent
  nativeSessions: readonly NativeIndexedSession[]
  capabilities: NativeIndexCapabilities | null
  drafts: readonly AcpDraftSession[]
  childSessions?: readonly AcpChildSessionInput[]
  sessionIdByNativeId: ReadonlyMap<string, string>
  nativeIdBySessionId: ReadonlyMap<string, string>
  resolveLocalState?: (sessionId: string) => AcpLocalSessionState
  expandedParentKeys?: ReadonlySet<string>
  collapsedParentKeys?: ReadonlySet<string>
  activeSessionId?: string | null
  query?: string
}): AcpConversationRow[] {
  const {
    workspaceId,
    agent,
    nativeSessions,
    capabilities,
    drafts,
    childSessions = [],
    sessionIdByNativeId,
    nativeIdBySessionId,
    resolveLocalState,
    expandedParentKeys,
    collapsedParentKeys,
    activeSessionId = null,
    query = '',
  } = params

  const childById = new Map<string, AcpChildSessionInput>()
  for (const child of childSessions) {
    if (child.workspaceId !== workspaceId || child.agent !== agent) continue
    const id = String(child.id || '').trim()
    if (!id) continue
    const existing = childById.get(id)
    if (!existing || child.updatedAtMs >= existing.updatedAtMs) {
      childById.set(id, child)
    }
  }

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
      parentId: null,
      depth: 0,
      hasChildren: false,
      childCount: 0,
      isExpanded: false,
      isSubagent: false,
      badgeKind: null,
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
    if (childById.has(draft.sessionId)) continue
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
      parentId: null,
      depth: 0,
      hasChildren: false,
      childCount: 0,
      isExpanded: false,
      isSubagent: false,
      badgeKind: null,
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
  const topLevelRows: AcpConversationRow[] = [...draftRows, ...nativeRows]

  const norm = query.trim().toLowerCase()
  const matchesQuery = (row: AcpConversationRow): boolean => {
    if (!norm) return true
    return [row.title, row.nativeId || '', row.sessionId || ''].some((value) => value.toLowerCase().includes(norm))
  }

  if (childById.size === 0) {
    if (!norm) return topLevelRows
    return topLevelRows.filter(matchesQuery)
  }

  const nodeBySessionId = new Map<string, InternalTreeNode>()
  const rootNodes: InternalTreeNode[] = topLevelRows.map((row) => {
    const node: InternalTreeNode = {
      row,
      children: [],
      matchesSelf: matchesQuery(row),
      hasMatchingDescendant: false,
      hasActiveDescendant: false,
      hasRunningDescendant: false,
    }
    if (row.sessionId) {
      nodeBySessionId.set(row.sessionId, node)
    }
    return node
  })

  const sortedChildren = [...childById.values()].sort((a, b) => b.updatedAtMs - a.updatedAtMs)
  const childNodes: InternalTreeNode[] = []
  for (const child of sortedChildren) {
    if (nodeBySessionId.has(child.id)) continue
    const local = resolveLocalState ? resolveLocalState(child.id) : null
    const rowState = resolveAcpRowState({
      remoteState: child.state,
      stateSource: 'local',
      local,
    })
    const badgeKind = deriveAcpChildBadgeKind({
      state: child.state,
      executionStatus: child.executionStatus,
      local,
    })
    const row: AcpConversationRow = {
      key: `child:${child.id}`,
      kind: 'child',
      workspaceId,
      agent,
      nativeId: null,
      sessionId: child.id,
      parentId: child.parentId || null,
      depth: 0,
      hasChildren: false,
      childCount: 0,
      isExpanded: false,
      isSubagent: child.isSubagent !== false,
      badgeKind,
      title: child.title.trim() || `#${child.id}`,
      updatedAtMs: child.updatedAtMs,
      state: rowState,
      archived: false,
      capabilities: null,
    }
    const node: InternalTreeNode = {
      row,
      children: [],
      matchesSelf: matchesQuery(row),
      hasMatchingDescendant: false,
      hasActiveDescendant: false,
      hasRunningDescendant: false,
    }
    childNodes.push(node)
    nodeBySessionId.set(child.id, node)
  }

  // Attach children to their parent node; gracefully fall back to top-level when parent is missing.
  const orphanChildNodes: InternalTreeNode[] = []
  for (const node of childNodes) {
    const parentId = node.row.parentId
    const parentNode = parentId && parentId !== node.row.sessionId ? nodeBySessionId.get(parentId) : undefined
    if (parentNode) {
      parentNode.children.push(node)
    } else {
      orphanChildNodes.push(node)
    }
  }

  const allRoots = [...rootNodes, ...orphanChildNodes]

  const activeSid = activeSessionId ? String(activeSessionId) : ''
  const annotate = (node: InternalTreeNode, stack: Set<string>): {
    anyMatch: boolean
    anyActive: boolean
    anyRunning: boolean
  } => {
    if (stack.has(node.row.key)) {
      return { anyMatch: false, anyActive: false, anyRunning: false }
    }
    stack.add(node.row.key)
    let hasMatchingDescendant = false
    let hasActiveDescendant = false
    let hasRunningDescendant = false
    for (const child of node.children) {
      const sub = annotate(child, stack)
      if (sub.anyMatch) hasMatchingDescendant = true
      if (sub.anyActive) hasActiveDescendant = true
      if (sub.anyRunning) hasRunningDescendant = true
    }
    stack.delete(node.row.key)

    node.hasMatchingDescendant = hasMatchingDescendant
    node.hasActiveDescendant = hasActiveDescendant
    node.hasRunningDescendant = hasRunningDescendant

    const selfActive = Boolean(activeSid && node.row.sessionId === activeSid)
    const selfRunning = isAcpRowBusyState(node.row.state) || node.row.badgeKind === 'running'

    return {
      anyMatch: node.matchesSelf || hasMatchingDescendant,
      anyActive: selfActive || hasActiveDescendant,
      anyRunning: selfRunning || hasRunningDescendant,
    }
  }

  for (const root of allRoots) {
    annotate(root, new Set())
  }

  const flattened: AcpConversationRow[] = []
  const visited = new Set<string>()
  const emitNode = (node: InternalTreeNode, depth: number) => {
    if (visited.has(node.row.key)) return
    if (norm && !node.matchesSelf && !node.hasMatchingDescendant) return
    visited.add(node.row.key)

    const visibleChildren = norm
      ? node.children.filter((child) => child.matchesSelf || child.hasMatchingDescendant || node.matchesSelf)
      : node.children
    const hasChildren = visibleChildren.length > 0

    let isExpanded = false
    if (hasChildren) {
      if (norm && node.hasMatchingDescendant) {
        isExpanded = true
      } else if (node.hasActiveDescendant) {
        isExpanded = true
      } else if (expandedParentKeys?.has(node.row.key)) {
        isExpanded = true
      } else if (collapsedParentKeys?.has(node.row.key)) {
        isExpanded = false
      } else if (node.hasRunningDescendant) {
        isExpanded = true
      }
    }

    flattened.push({
      ...node.row,
      depth,
      hasChildren,
      childCount: node.children.length,
      isExpanded,
    })

    if (hasChildren && isExpanded) {
      for (const child of visibleChildren) {
        emitNode(child, depth + 1)
      }
    }
  }

  for (const root of allRoots) {
    emitNode(root, 0)
  }

  return flattened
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

function groupAcpTreeRows(rows: readonly AcpConversationRow[]): AcpConversationRow[][] {
  const groups: AcpConversationRow[][] = []
  for (const row of rows) {
    if (row.depth === 0 || groups.length === 0) {
      groups.push([row])
    } else {
      groups[groups.length - 1]!.push(row)
    }
  }
  return groups
}

export function paginateAcpTreeRows(
  rows: readonly AcpConversationRow[],
  page: number,
  pageSize = ACP_PROJECT_SESSIONS_PAGE_SIZE,
): AcpPagedRows<AcpConversationRow> {
  const size = normalizePageSize(pageSize)
  const groups = groupAcpTreeRows(rows)
  const total = groups.length
  const pageCount = acpPageCount(total, size)
  const clampedPage = clampAcpPage(page, total, size)
  const start = clampedPage * size
  return {
    items: groups.slice(start, start + size).flat(),
    page: clampedPage,
    pageCount,
    total,
  }
}

export function findAcpTreeRowPage(
  rows: readonly AcpConversationRow[],
  matcher: (row: AcpConversationRow) => boolean,
  pageSize = ACP_PROJECT_SESSIONS_PAGE_SIZE,
): number | null {
  const groups = groupAcpTreeRows(rows)
  const groupIndex = groups.findIndex((group) => group.some(matcher))
  if (groupIndex < 0) return null
  return Math.floor(groupIndex / normalizePageSize(pageSize))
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
