import type { SseEvent } from '../lib/sse'
import type { JsonValue as JsonLike } from './json'
import type { RequestPerformance } from './usage'
import {
  EXECUTION_PHASES,
  SESSION_STATE_ATTENTION_KINDS,
  SESSION_STATE_BUSY_KINDS,
  SESSION_STATE_KINDS,
  WORKFLOW_STATES,
} from '../generated/agenaState'
import type {
  ActiveExecutionResource,
  ExecutionPhase,
  ExecutionStatus,
  SessionLifecycleState,
  SessionRelationKind,
  SessionState,
  SessionStateKind,
  AgentStatus,
  MessageAuthor,
  MessageOrigin,
  WorkflowState,
} from '../generated/agenaState'

// State types are generated from the backend definitions; the web client never
// keeps a hand-written copy of a state union. Regenerate the mirror with
// `cargo run -p agena-web-types > packages/agena-web/src/generated/agenaState.ts`.
// The mirror is imported relatively so the shipped parser stays loadable by the
// `node:test` contract suite without a bundler alias.
export type {
  ActiveExecutionResource,
  ExecutionPhase,
  ExecutionStatus,
  SessionLifecycleState,
  SessionRelationKind,
  SessionState,
  SessionStateKind,
  AgentStatus,
  MessageAuthor,
  MessageOrigin,
  WorkflowState,
}

// ---------------------------------------------------------------------------
// Agena wire types (mirror crates/agena-api/src/resource.rs + live.rs).
//
// The server talks /api/v1 with numeric session/part ids and RFC3339 UTC
// timestamps. Sessions are flat (no frontend directory concept): the server
// owns the workspace. `Session` keeps an open index signature so every field
// survives round-trips.
// ---------------------------------------------------------------------------

/** Live execution snapshot attached to a session state (generated type). */
export type SessionExecutionSnapshot = ActiveExecutionResource

export type SessionPendingInteraction = JsonLike

const SESSION_STATE_KIND_SET: readonly string[] = SESSION_STATE_KINDS
const SESSION_STATE_BUSY_SET: readonly string[] = SESSION_STATE_BUSY_KINDS
const SESSION_STATE_ATTENTION_SET: readonly string[] = SESSION_STATE_ATTENTION_KINDS
const EXECUTION_PHASE_SET: readonly string[] = EXECUTION_PHASES
const WORKFLOW_STATE_SET: readonly string[] = WORKFLOW_STATES

function hasOwn(record: Record<string, unknown>, key: string): boolean {
  return Object.prototype.hasOwnProperty.call(record, key)
}

function isSessionStateKind(value: unknown): value is SessionStateKind {
  return typeof value === 'string' && SESSION_STATE_KIND_SET.includes(value)
}

function isExecutionPhase(value: unknown): value is ExecutionPhase {
  return typeof value === 'string' && EXECUTION_PHASE_SET.includes(value)
}

function isWorkflowState(value: unknown): value is WorkflowState {
  return typeof value === 'string' && WORKFLOW_STATE_SET.includes(value)
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function jsonObject(value: unknown): Record<string, JsonLike> {
  return isRecord(value) ? (value as Record<string, JsonLike>) : {}
}

function executionSnapshot(value: unknown): SessionExecutionSnapshot | undefined {
  if (!isRecord(value)) return undefined
  const executionId = typeof value.execution_id === 'string' ? value.execution_id.trim() : ''
  const phase = value.phase
  if (!executionId || !isExecutionPhase(phase)) return undefined
  return { execution_id: executionId, phase }
}

/** Normalize the tagged wire value once at the API boundary. */
export function normalizeSessionState(value: unknown): SessionState {
  if (!isRecord(value) || !isSessionStateKind(value.kind)) {
    // Unknown kinds fall back to `ready`: the single documented fallback for a
    // payload this client version does not know yet.
    return { kind: 'ready', data: {} }
  }

  const data = jsonObject(value.data)
  const kind = value.kind
  switch (kind) {
    case 'creating':
      return { kind: 'creating' }
    case 'ready':
      return {
        kind: 'ready',
        data: hasOwn(data, 'last_failure') ? { last_failure: data.last_failure } : {},
      }
    case 'running': {
      const requests = Array.isArray(data.requests) ? (data.requests as JsonLike[]) : undefined
      const execution = executionSnapshot(data.execution)
      return {
        kind: 'running',
        data: {
          workflow: isWorkflowState(data.workflow) ? data.workflow : 'quiescent',
          ...(execution ? { execution } : {}),
          ...(requests ? { requests } : {}),
        },
      }
    }
    case 'awaiting_interaction': {
      const requests = Array.isArray(data.requests) ? (data.requests as JsonLike[]) : undefined
      const execution = executionSnapshot(data.execution)
      return {
        kind: 'awaiting_interaction',
        data: {
          ...(typeof data.run_id === 'number' ? { run_id: data.run_id } : {}),
          ...(execution ? { execution } : {}),
          ...(requests ? { requests } : {}),
        },
      }
    }
    case 'failed':
      return {
        kind: 'failed',
        data: hasOwn(data, 'failure') ? { failure: data.failure } : {},
      }
    default: {
      // Exhaustiveness guard: every generated kind is handled above, so a new
      // backend state kind fails to compile here instead of degrading silently.
      const unhandled: never = kind
      return unhandled
    }
  }
}

export function sessionStateKind(state: SessionState | null | undefined): SessionStateKind {
  return state?.kind || 'ready'
}

export function sessionStateData(state: SessionState | null | undefined): Record<string, JsonLike> {
  if (!state || state.kind === 'creating') return {}
  return state.data as Record<string, JsonLike>
}

export function sessionStateExecution(state: SessionState | null | undefined): SessionExecutionSnapshot | undefined {
  return executionSnapshot(sessionStateData(state).execution)
}

export function sessionStateRequests(state: SessionState | null | undefined): SessionPendingInteraction[] {
  const requests = sessionStateData(state).requests
  return Array.isArray(requests) ? (requests as SessionPendingInteraction[]) : []
}

export function sessionStateIsBusy(state: SessionState | null | undefined): boolean {
  return SESSION_STATE_BUSY_SET.includes(sessionStateKind(state))
}

export function sessionStateNeedsAttention(state: SessionState | null | undefined): boolean {
  const kind = sessionStateKind(state)
  return (
    SESSION_STATE_ATTENTION_SET.includes(kind) ||
    (SESSION_STATE_BUSY_SET.includes(kind) && sessionStateRequests(state).length > 0)
  )
}

export type ExternalAgent = string

export type ExternalAgentCatalogEntry = {
  id: ExternalAgent
  name: string
  builtin: boolean
  command: string
  args?: string[]
  available?: boolean
}

export const externalAgentLabels: Record<string, string> = {
  antigravity: 'Antigravity',
  'claude-code': 'Claude Code',
}

export function formatExternalAgentLabel(agent: ExternalAgent, catalog?: readonly ExternalAgentCatalogEntry[]): string {
  return catalog?.find((entry) => entry.id === agent)?.name || externalAgentLabels[agent] || agent
}

export type ExternalAgentOptions = {
  selection: Record<string, string | undefined>
  preview_commands?: ExternalAgentCommand[]
  options: {
    id: string
    kind: string
    name: string
    description?: string
    category?: string
    type?: 'select' | 'boolean'
    current_value: string
    choices: { value: string; name: string; description?: string; group?: string }[]
  }[]
}

export type ExternalAgentCommand = {
  name: string
  description: string
  argument_hint?: string | null
  skill?: boolean
  skill_inline?: boolean
  skill_path?: string | null
}

export type ExternalAgentMessage = {
  id: string
  role: string
  text: string
  sender_id?: string
  recipient_id?: string
}

export type ExternalAgentSuggestion = {
  prompt: (
    | { type: 'text'; text: string }
    | { type: 'resource_link'; uri: string; name: string; mimeType?: string; size?: number }
  )[]
}

export type ExternalAgentWorkItem = {
  cancel_id: string
  kind: 'tool_call' | 'terminal' | 'subagent' | 'async_task'
  session_id: string
  target_id: string
  title?: string
}

export type ExternalAgentAuthStatus = {
  state: 'authenticated' | 'unauthenticated' | 'not_required' | 'unknown'
  accounts?: {
    label: string
    active: boolean
    description?: string
    name?: string
    email?: string
    organization?: string
  }[]
}

export type ExternalAgentDetails = {
  cost?: { amount: number; currency: string }
  notices?: { severity: string; title: string; description?: string; session_id?: string }[]
  compactions?: { id: string; status: string; summary?: string; error?: string }[]
  subagents?: Record<
    string,
    {
      parent_id: string
      agena_session_id?: number
      title?: string
      description?: string
      state?: string
      stop_reason?: string
      error?: string
      cwd?: string
      additional_directories?: string[]
      messages?: ExternalAgentMessage[]
    }
  >
  messages?: ExternalAgentMessage[]
  suggestions?: ExternalAgentSuggestion[]
  terminals?: {
    id: string
    session_id: string
    command?: string
    cwd?: string
    output?: string
    exited: boolean
    exit_code?: number
    signal?: string
  }[]
}

export type Session = {
  id: string
  title?: string
  // Agena fields (kept on the open signature as well; listed for docs).
  state?: SessionState
  relation_kind?: SessionRelationKind
  external_agent?: ExternalAgent
  parent_id?: number | null
  is_subagent?: boolean
  agent_name?: string | null
  agent_status?: string | null
  favorite?: boolean
  pinned?: boolean
  version?: number
  message_count?: number
  child_session_count?: number
  created_at?: string
  updated_at?: string
  last_message_at?: string | null
  workspace_id?: number
  /** Bot that owns this conversation, when any. */
  owner_bot_id?: string
  /** Entrance shape of a Bot conversation: local | direct | group | broadcast. */
  owner_surface?: SessionOwnerSurface
  [k: string]: JsonLike
}

/** Where a Bot conversation was entered from. */
export type SessionOwnerSurface = 'local' | 'direct' | 'group' | 'broadcast'

/** Agena part execution states → tool status mapping in reducers.ts. */
export type PartState = ExecutionStatus

export type MessageInfo = {
  revision?: number
  updatedAt?: number
  id: string
  sessionID: string
  role: 'user' | 'assistant' | 'system' | 'tool' | 'runtime' | string
  author?: MessageAuthor
  origin?: MessageOrigin
  time?: { created?: number; completed?: number }
  finish?: string
  modelID?: string
  providerID?: string
  adapterID?: string
  // Conversation identities carried by the run marker content. The reply id
  // is the presentation identity of the reply lifecycle row, so a reply keeps
  // one id while it runs, fails, or is continued.
  turnId?: string
  replyId?: string
  // Durable numeric ids that back this message (agena run marker).
  runId?: number
  messageId?: number
  // 1-based ordinal of this message among the session's user-send messages,
  // ordered by the server's durable `(created_at_ms, part_id)` order. Present
  // only on user messages. Server-derived, so it is the message's true
  // absolute position in the conversation and never shifts with paging.
  userMessageOrdinal?: number
  // Preserve the run marker's durable state/content. Transcript projection
  // uses these fields for TUI-parity lifecycle chrome and assistant-run
  // folding instead of inferring state from the presence of text.
  runState?: string
  runContent?: JsonLike
  [k: string]: JsonLike
}

export type MessagePart = {
  revision?: number
  updatedAt?: number
  createdAt?: number
  id: string
  sessionID: string
  messageID: string
  originSessionId?: number
  type: string
  text?: string
  // Agena part state (string wire value, e.g. "completed").
  partState?: string
  // Lossless Agena transcript identity. The frontend presentation layer must
  // be able to project the same open-set part kinds as the TUI; flattening a
  // tool call down to {tool,input,output} discards operation sections,
  // interaction records, attachments, lifecycle, and future part kinds.
  agenaKind?: string
  agenaRole?: string
  agenaSummary?: string | null
  agenaContent?: JsonLike
  agenaSections?: Array<{ section: 'metadata' | 'input' | 'output' | 'presentation'; revision: number }>
  agenaPresentation?: JsonLike
  runId?: number | null
  // Tool state consumed by transcriptProjection and the AgenaOperationPart presentation.
  tool?: string
  state?: JsonLike
  metadata?: JsonLike
  time?: { start?: number; end?: number }
  // For file/attachment parts.
  url?: string
  filename?: string
  mime?: string
  [k: string]: JsonLike
}

export type MessageFold = {
  runId: number
  runIds: number[]
  anchorPartId: string
  hiddenCount: number
  nextCursor: string | null
}

export type MessageEntry = {
  info: MessageInfo
  parts: MessagePart[]
  folds?: MessageFold[]
}

export type AttentionEvent = {
  kind: 'permission' | 'question'
  at: number
  payload: SseEvent
}

export type SessionRunConfig = {
  providerID?: string
  adapterID?: string
  modelID?: string
  thinkingMode?: string
  speedMode?: string
  verbosity?: string
  at: number
}

export type SessionUsage = {
  last_performance?: RequestPerformance | null
  measured_prompt_tokens?: number | null
  current_tokens?: number
  projected_tokens?: number | null
  input_limit_tokens?: number | null
  limit_tokens?: number | null
  limit_basis?: string | null
  reserved_tokens?: number | null
  model_context_window_tokens?: number | null
  model_max_input_tokens?: number | null
  model_max_output_tokens?: number | null
  /** Prompt tokens the last request read from the provider cache. */
  last_cache_read_tokens?: number | null
  /** Prompt tokens the last request could have cached. */
  last_cache_input_tokens?: number | null
  /** last_cache_read_tokens / last_cache_input_tokens (0.0–1.0). */
  last_cache_hit_rate?: number | null
  /** Prompt tokens read from cache by the preceding completed request. */
  previous_cache_read_tokens?: number | null
  /** Significant drop in cached prompt tokens between consecutive requests. */
  cache_reuse_drop_tokens?: number | null
  /** Whether automatic context compaction is currently enabled for this session. */
  auto_compaction_enabled?: boolean | null
  /** Effective token threshold at which automatic compaction triggers. */
  auto_compaction_threshold_tokens?: number | null
  /** Effective auto-compaction trigger percentage (1–100) relative to the usable context limit. */
  auto_compaction_threshold_percent?: number | null
  /** Number of completed context compactions observed in this session. */
  compaction_count?: number | null
}

// ---------------------------------------------------------------------------
// Pending-interactive requests (permission / user input) are carried by
// `session.state.data.requests` inside SessionExecutionResource. A
// `runtime_signal` only tells the client to refresh that canonical state.
// ---------------------------------------------------------------------------

export type AgenaPermissionRequest = {
  request_id: string
  session_id?: number
  action?: { kind?: string; tool_name?: string; target_path?: string; target?: string; [k: string]: JsonLike }
  reason?: string
  explanation?: string
  scope?: string
  [k: string]: JsonLike
}

export type AgenaUserInputRequest = {
  request_id: string
  session_id?: number
  title?: string
  body_markdown?: string
  input_kind?: string
  questions?: Array<{ question_id?: string; title?: string; options?: JsonLike; [k: string]: JsonLike }>
  [k: string]: JsonLike
}

export type AgenaPendingInteractiveRequest = {
  session_id?: number
  kind?: 'permission' | 'user_input'
  request_id?: string
  // flatten: permission fields
  action?: AgenaPermissionRequest['action']
  reason?: string
  explanation?: string
  scope?: string
  // flatten: user-input fields
  title?: string
  body_markdown?: string
  input_kind?: string
  questions?: AgenaUserInputRequest['questions']
  [k: string]: JsonLike
}
