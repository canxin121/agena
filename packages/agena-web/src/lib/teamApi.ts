import { apiJson } from './api'

export type AgentTeamTaskStatus = 'pending' | 'in_progress' | 'completed' | 'blocked' | 'cancelled'

export type AgentTeamTaskView = {
  id: string
  title: string
  description?: string
  status: AgentTeamTaskStatus
  owner?: string | null
  blocked_by: string[]
  result_summary?: string | null
  created_by: string
  created_at_ms: number
  updated_at_ms: number
  is_ready: boolean
  open_blockers: string[]
}

export type AgentTeamMemberSnapshot = {
  name: string
  agent_id: number
  is_lead: boolean
  profile?: string | null
  specialty?: string | null
  worktree_path?: string | null
  status: string
  active_tasks: number
  completed_tasks: number
  joined_at_ms: number
}

export type AgentTeamBudgetSnapshot = {
  active_subagents: number
  max_active_subagents?: number | null
  used_tokens: number
  max_tree_tokens?: number | null
  used_cost_microusd: number
  max_tree_cost_microusd?: number | null
  used_rollout_units: number
  max_rollout_units?: number | null
  exceeded: boolean
}

export type AgentTeamTaskCounts = {
  total: number
  pending: number
  ready: number
  in_progress: number
  completed: number
  blocked: number
  cancelled: number
}

export type AgentTeamSnapshot = {
  name: string
  goal?: string | null
  lead_session_id: number
  active: boolean
  revision: number
  created_at_ms: number
  updated_at_ms: number
  members: AgentTeamMemberSnapshot[]
  task_counts: AgentTeamTaskCounts
  tasks: AgentTeamTaskView[]
  budget?: AgentTeamBudgetSnapshot | null
}

export type AgentTeamSessionResponse = {
  team?: AgentTeamSnapshot | null
}

export type AgentTeamShutdownRequest = {
  target?: string
  disband?: boolean
  summary?: string
}

export type AgentTeamWorktreeStatusEntry = {
  path: string
  status: string
}

export type AgentTeamWorktreeDiff = {
  member_name: string
  agent_id: number
  worktree_path: string
  base_commit?: string | null
  files_changed: number
  insertions: number
  deletions: number
  entries: AgentTeamWorktreeStatusEntry[]
  diff: string
  truncated: boolean
}

export type AgentTeamWorktreeIntegrateRequest = {
  check_only?: boolean
  cleanup_after?: boolean
}

export type AgentTeamWorktreeIntegrateResult = {
  member_name: string
  agent_id: number
  applied: boolean
  check_only: boolean
  cleaned_up: boolean
  tracked_files: number
  untracked_files: number
  message: string
}

export type AgentTeamWorktreeDiscardRequest = {
  force?: boolean
}

export type AgentTeamWorktreeDiscardResult = {
  member_name: string
  agent_id: number
  removed: boolean
  worktree_path?: string | null
}

const VALID_TASK_STATUSES = new Set<AgentTeamTaskStatus>([
  'pending',
  'in_progress',
  'completed',
  'blocked',
  'cancelled',
])

function asStringList(raw: unknown): string[] {
  if (!Array.isArray(raw)) return []
  return raw.filter((item): item is string => typeof item === 'string' && item.trim().length > 0)
}

function asNonNegativeInt(raw: unknown): number {
  const num = typeof raw === 'number' ? raw : Number(raw)
  return Number.isFinite(num) && num >= 0 ? Math.floor(num) : 0
}

function normalizeTaskView(raw: unknown): AgentTeamTaskView | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null
  const record = raw as Record<string, unknown>
  const id = typeof record.id === 'string' ? record.id.trim() : ''
  const title = typeof record.title === 'string' ? record.title.trim() : ''
  if (!id || !title) return null
  const rawStatus = typeof record.status === 'string' ? (record.status as AgentTeamTaskStatus) : 'pending'
  const status: AgentTeamTaskStatus = VALID_TASK_STATUSES.has(rawStatus) ? rawStatus : 'pending'
  return {
    id,
    title,
    description: typeof record.description === 'string' ? record.description : undefined,
    status,
    owner: typeof record.owner === 'string' && record.owner.trim() ? record.owner.trim() : null,
    blocked_by: asStringList(record.blocked_by),
    result_summary:
      typeof record.result_summary === 'string' && record.result_summary.trim() ? record.result_summary.trim() : null,
    created_by: typeof record.created_by === 'string' ? record.created_by : 'lead',
    created_at_ms: asNonNegativeInt(record.created_at_ms),
    updated_at_ms: asNonNegativeInt(record.updated_at_ms),
    is_ready: Boolean(record.is_ready),
    open_blockers: asStringList(record.open_blockers),
  }
}

function asOptionalPositiveInt(raw: unknown): number | null {
  if (raw === null || raw === undefined) return null
  const num = typeof raw === 'number' ? raw : Number(raw)
  return Number.isFinite(num) && num > 0 ? Math.floor(num) : null
}

function asNonNegativeFloat(raw: unknown): number {
  const num = typeof raw === 'number' ? raw : Number(raw)
  return Number.isFinite(num) && num >= 0 ? num : 0
}

function asOptionalPositiveFloat(raw: unknown): number | null {
  if (raw === null || raw === undefined) return null
  const num = typeof raw === 'number' ? raw : Number(raw)
  return Number.isFinite(num) && num > 0 ? num : null
}

function normalizeBudget(raw: unknown): AgentTeamBudgetSnapshot | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null
  const record = raw as Record<string, unknown>
  return {
    active_subagents: asNonNegativeInt(record.active_subagents),
    max_active_subagents: asOptionalPositiveInt(record.max_active_subagents),
    used_tokens: asNonNegativeInt(record.used_tokens),
    max_tree_tokens: asOptionalPositiveInt(record.max_tree_tokens),
    used_cost_microusd: asNonNegativeInt(record.used_cost_microusd),
    max_tree_cost_microusd: asOptionalPositiveInt(record.max_tree_cost_microusd),
    used_rollout_units: asNonNegativeFloat(record.used_rollout_units),
    max_rollout_units: asOptionalPositiveFloat(record.max_rollout_units),
    exceeded: Boolean(record.exceeded),
  }
}

function normalizeMember(raw: unknown): AgentTeamMemberSnapshot | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null
  const record = raw as Record<string, unknown>
  const name = typeof record.name === 'string' ? record.name.trim() : ''
  const agentId = typeof record.agent_id === 'number' ? record.agent_id : Number(record.agent_id)
  if (!name || !Number.isFinite(agentId)) return null
  return {
    name,
    agent_id: Math.trunc(agentId),
    is_lead: Boolean(record.is_lead),
    profile: typeof record.profile === 'string' && record.profile.trim() ? record.profile.trim() : null,
    specialty: typeof record.specialty === 'string' && record.specialty.trim() ? record.specialty.trim() : null,
    worktree_path:
      typeof record.worktree_path === 'string' && record.worktree_path.trim() ? record.worktree_path.trim() : null,
    status: typeof record.status === 'string' && record.status.trim() ? record.status.trim() : 'idle',
    active_tasks: asNonNegativeInt(record.active_tasks),
    completed_tasks: asNonNegativeInt(record.completed_tasks),
    joined_at_ms: asNonNegativeInt(record.joined_at_ms),
  }
}

export function normalizeAgentTeamResponse(raw: unknown): AgentTeamSnapshot | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null
  const envelope = raw as Record<string, unknown>
  const source = 'team' in envelope ? envelope.team : envelope
  if (!source || typeof source !== 'object' || Array.isArray(source)) return null
  const record = source as Record<string, unknown>
  const name = typeof record.name === 'string' ? record.name.trim() : ''
  const leadSessionId =
    typeof record.lead_session_id === 'number' ? record.lead_session_id : Number(record.lead_session_id)
  if (!name || !Number.isFinite(leadSessionId)) return null

  const members = Array.isArray(record.members)
    ? record.members.map(normalizeMember).filter((entry): entry is AgentTeamMemberSnapshot => entry !== null)
    : []
  const tasks = Array.isArray(record.tasks)
    ? record.tasks.map(normalizeTaskView).filter((entry): entry is AgentTeamTaskView => entry !== null)
    : []
  const rawCounts =
    record.task_counts && typeof record.task_counts === 'object' && !Array.isArray(record.task_counts)
      ? (record.task_counts as Record<string, unknown>)
      : {}

  return {
    name,
    goal: typeof record.goal === 'string' && record.goal.trim() ? record.goal.trim() : null,
    lead_session_id: Math.trunc(leadSessionId),
    active: Boolean(record.active),
    revision: asNonNegativeInt(record.revision),
    created_at_ms: asNonNegativeInt(record.created_at_ms),
    updated_at_ms: asNonNegativeInt(record.updated_at_ms),
    members,
    task_counts: {
      total: asNonNegativeInt(rawCounts.total ?? tasks.length),
      pending: asNonNegativeInt(rawCounts.pending),
      ready: asNonNegativeInt(rawCounts.ready),
      in_progress: asNonNegativeInt(rawCounts.in_progress),
      completed: asNonNegativeInt(rawCounts.completed),
      blocked: asNonNegativeInt(rawCounts.blocked),
      cancelled: asNonNegativeInt(rawCounts.cancelled),
    },
    tasks,
    budget: normalizeBudget(record.budget),
  }
}

export async function fetchSessionTeam(sessionId: string, signal?: AbortSignal): Promise<AgentTeamSnapshot | null> {
  const response = await apiJson<AgentTeamSessionResponse>(`/api/v1/sessions/${encodeURIComponent(sessionId)}/team`, {
    signal,
  })
  return normalizeAgentTeamResponse(response)
}

export async function shutdownSessionTeam(
  sessionId: string,
  request: AgentTeamShutdownRequest = {},
): Promise<AgentTeamSnapshot | null> {
  const response = await apiJson<AgentTeamSessionResponse>(
    `/api/v1/sessions/${encodeURIComponent(sessionId)}/team/shutdown`,
    {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(request),
    },
  )
  return normalizeAgentTeamResponse(response)
}

function normalizeWorktreeStatusEntry(raw: unknown): AgentTeamWorktreeStatusEntry | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null
  const record = raw as Record<string, unknown>
  const path = typeof record.path === 'string' ? record.path.trim() : ''
  if (!path) return null
  const status = typeof record.status === 'string' && record.status.trim() ? record.status.trim() : 'modified'
  return { path, status }
}

export function normalizeAgentTeamWorktreeDiff(raw: unknown): AgentTeamWorktreeDiff | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null
  const record = raw as Record<string, unknown>
  const memberName = typeof record.member_name === 'string' ? record.member_name.trim() : ''
  const agentId = typeof record.agent_id === 'number' ? record.agent_id : Number(record.agent_id)
  if (!memberName || !Number.isFinite(agentId)) return null
  const entries = Array.isArray(record.entries)
    ? record.entries
        .map(normalizeWorktreeStatusEntry)
        .filter((entry): entry is AgentTeamWorktreeStatusEntry => entry !== null)
    : []
  return {
    member_name: memberName,
    agent_id: Math.trunc(agentId),
    worktree_path: typeof record.worktree_path === 'string' ? record.worktree_path : '',
    base_commit: typeof record.base_commit === 'string' && record.base_commit.trim() ? record.base_commit.trim() : null,
    files_changed: asNonNegativeInt(record.files_changed),
    insertions: asNonNegativeInt(record.insertions),
    deletions: asNonNegativeInt(record.deletions),
    entries,
    diff: typeof record.diff === 'string' ? record.diff : '',
    truncated: Boolean(record.truncated),
  }
}

export function normalizeAgentTeamWorktreeIntegrateResult(raw: unknown): AgentTeamWorktreeIntegrateResult | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null
  const record = raw as Record<string, unknown>
  const memberName = typeof record.member_name === 'string' ? record.member_name.trim() : ''
  const agentId = typeof record.agent_id === 'number' ? record.agent_id : Number(record.agent_id)
  if (!memberName || !Number.isFinite(agentId)) return null
  return {
    member_name: memberName,
    agent_id: Math.trunc(agentId),
    applied: Boolean(record.applied),
    check_only: Boolean(record.check_only),
    cleaned_up: Boolean(record.cleaned_up),
    tracked_files: asNonNegativeInt(record.tracked_files),
    untracked_files: asNonNegativeInt(record.untracked_files),
    message: typeof record.message === 'string' ? record.message : '',
  }
}

export function normalizeAgentTeamWorktreeDiscardResult(raw: unknown): AgentTeamWorktreeDiscardResult | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null
  const record = raw as Record<string, unknown>
  const memberName = typeof record.member_name === 'string' ? record.member_name.trim() : ''
  const agentId = typeof record.agent_id === 'number' ? record.agent_id : Number(record.agent_id)
  if (!memberName || !Number.isFinite(agentId)) return null
  return {
    member_name: memberName,
    agent_id: Math.trunc(agentId),
    removed: Boolean(record.removed),
    worktree_path:
      typeof record.worktree_path === 'string' && record.worktree_path.trim() ? record.worktree_path.trim() : null,
  }
}

export async function fetchTeamMemberWorktreeDiff(
  sessionId: string,
  target: string,
  signal?: AbortSignal,
): Promise<AgentTeamWorktreeDiff | null> {
  const response = await apiJson<AgentTeamWorktreeDiff>(
    `/api/v1/sessions/${encodeURIComponent(sessionId)}/team/members/${encodeURIComponent(target)}/worktree/diff`,
    { signal },
  )
  return normalizeAgentTeamWorktreeDiff(response)
}

export async function integrateTeamMemberWorktree(
  sessionId: string,
  target: string,
  request: AgentTeamWorktreeIntegrateRequest = {},
): Promise<AgentTeamWorktreeIntegrateResult | null> {
  const response = await apiJson<AgentTeamWorktreeIntegrateResult>(
    `/api/v1/sessions/${encodeURIComponent(sessionId)}/team/members/${encodeURIComponent(target)}/worktree/integrate`,
    {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(request),
    },
  )
  return normalizeAgentTeamWorktreeIntegrateResult(response)
}

export async function discardTeamMemberWorktree(
  sessionId: string,
  target: string,
  request: AgentTeamWorktreeDiscardRequest = {},
): Promise<AgentTeamWorktreeDiscardResult | null> {
  const response = await apiJson<AgentTeamWorktreeDiscardResult>(
    `/api/v1/sessions/${encodeURIComponent(sessionId)}/team/members/${encodeURIComponent(target)}/worktree/discard`,
    {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(request),
    },
  )
  return normalizeAgentTeamWorktreeDiscardResult(response)
}
