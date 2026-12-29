import { isAcpSessionId, sessionApiPath } from '@/lib/acpSession'
import { i18n } from '@/i18n'
import { withInterfaceLocale } from '@/i18n/interfaceLocale'
import type { RequestPerformance } from '@/types/usage'
// Agena REST API client for the chat subsystem.
//
// All endpoints live under /api/v1. Ids are numeric; timestamps are RFC3339
// UTC. Error responses are {problem:{id, code, category, ...}} envelopes;
// apiJson throws ApiError with .status / .code on non-2xx.
//
// RunOptions are flattened into message/continue/compact request bodies. The
// server rejects unknown fields, including the old Agent/profile selection.

import { apiJson } from '../../lib/api'
import { normalizeAttachmentMime } from '../../lib/attachmentMedia'
import { conditionalJsonObserved } from '../../lib/conditionalJson'
import { invalidateResourcePrefix, invalidateResources } from '../../lib/resourceSync'
import {
  reconcileSessionMutation,
  rememberSessionRoute,
  sessionRoutingScope,
  sessionWasDeleted,
} from './sessionMutationSync'
import { isRunInFlight, isRunTerminal } from '../../lib/chatRunState'
import { decodeStructuredObject, toolInputRecord } from '../../lib/toolInput'
import { normalizeMessageIdentity } from '@/lib/messageIdentity'
import { toolFailurePresentation } from '../../lib/toolFailures'
import { normalizeSessionState } from '../../types/chat'
import type { JsonObject, JsonValue } from '@/types/json'
import type { PromptLayer, PromptResolution } from '@/lib/promptLayers'
import type { PermissionConfig } from '@/lib/permissionConfig'
import type {
  ExternalAgentOptions,
  ExternalAgentCommand,
  ExternalAgentDetails,
  MessageAuthor,
  MessageOrigin,
  MessageEntry,
  MessageFold,
  MessageInfo,
  MessagePart,
  Session,
  SessionOwnerSurface,
  SessionState,
} from '../../types/chat'
import { compareChatIds } from './messageIndex'
import { DEFAULT_TRANSCRIPT_PART_PAGE_SIZE } from '@/pages/chat/transcriptPartPaging'
import { buildRunRequestBody, type RunOptionsPayload } from './runOptions'

export { buildRunRequestBody, type AgenaModelRef, type RunOptionsPayload } from './runOptions'

// --- agena wire projections ------------------------------------------------

/** SessionResource — GET /api/v1/sessions, overview items, etc. */
export type AgenaSession = {
  id: number
  parent_id?: number | null
  depth?: number
  root_id?: number
  workspace_id?: number
  title?: string
  favorite?: boolean
  pinned?: boolean
  version?: number
  relation_kind?: string
  lifecycle_state?: string
  state?: SessionState
  is_subagent?: boolean
  message_count?: number
  child_session_count?: number
  last_message_at?: string | null
  created_at?: string
  updated_at?: string
  /** Bot that owns this conversation, when any. */
  owner_bot_id?: string | null
  /** Entrance shape of a Bot conversation. */
  owner_surface?: string | null
  [k: string]: JsonValue
}

/** One public Part envelope for windows, details and live changes. */
export type AgenaPart = {
  part_id: number
  message_boundary?: boolean
  kind: string
  role: string
  author?: MessageAuthor
  origin?: MessageOrigin
  state: string
  content: JsonValue
  sections: Array<{ section: ToolDetailSection; revision: number }>
  presentation?: JsonValue | null
  summary?: string | null
  created_at_ms?: number
  started_at_ms?: number
  finished_at_ms?: number | null
  run_id?: number | null
  message_id?: number | null
  user_message_ordinal?: number
  [k: string]: JsonValue
}

export type ToolDetailSection = 'metadata' | 'input' | 'output' | 'presentation'

export type ToolDetailResource = {
  part_id: number
  revision: number
  updated_at_ms: number
  part_state?: string
  section: ToolDetailSection
  value: JsonValue
  observation?: ReturnType<typeof import('../../lib/resourceSync').captureResourceObservation>
}

/** SessionPartsResource — GET /api/v1/sessions/{id}/parts. */
export type AgenaSessionParts = {
  session_id: number
  version: number
  parts: AgenaPart[]
  user_message_count?: number | null
  runs: Array<{
    run_id: number
    part_count: number
    page: { returned: number; has_more: boolean; next_cursor?: string | null }
  }>
  page?: {
    returned?: number
    has_more?: boolean
    next_cursor?: string | null
  }
}

export type AgenaMessageIndexEntry = {
  ordinal?: number | null
  message_id: number
  anchor_part_id: number
  run_id: number
  role: string
}

/** SessionMessageIndexResource — GET /api/v1/sessions/{id}/message-index. */
export type AgenaSessionMessageIndex = {
  session_id: number
  version: number
  user_message_count: number
  entries: AgenaMessageIndexEntry[]
}

/** SessionExecutionResource — GET /api/v1/sessions/{id}/state. */
export type QueuedMessage = { execution_id: string; message_id: number }

export type AgenaExecutionState = {
  queued_messages?: QueuedMessage[]
  queue_paused?: boolean
  session: AgenaSession
  parts: AgenaPart[]
  part_page: { returned: number; has_more: boolean; next_cursor?: string | null } | null
  latest_event_seq?: number | null
  execution?: {
    queued_messages?: QueuedMessage[]
    queue_paused?: boolean
    provider_retry?: { attempt: number; max_retries: number; next_at_ms: number; message: string }
    agent_id?: string
    external_agent_options?: ExternalAgentOptions
    external_agent_commands?: ExternalAgentCommand[]
    external_agent_command_preview?: boolean
    external_agent_native_takeover_pending?: boolean
    external_agent_details?: ExternalAgentDetails
    model_provider_id?: string | null
    model_adapter_id?: string | null
    model_id?: string | null
    model_thinking_mode?: string | null
    model_speed_mode?: string | null
    model_verbosity?: string | null
    model_parallel_tool_calls?: boolean | null
    /** Raw saved choices and the profile/runtime baseline, independent of effective model_* values. */
    selected_selection?: JsonValue
    inherited_selection?: JsonValue
    profile?: string | null
    profile_is_default?: boolean
    permission_ceiling?: PermissionConfig
    permission_ceiling_layers?: PermissionConfig[]
    prompts?: PromptLayer
    effective_workspace_root?: string | null
    [k: string]: JsonValue
  }
  usage?: {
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
    [k: string]: JsonValue
  }
  [k: string]: JsonValue
}

export type SessionListResponse = {
  sessions: Session[]
  total?: number
  hasMore?: boolean
  nextCursor?: string | null
  observation?: Awaited<ReturnType<typeof conditionalJsonObserved>>['observation']
}

export type MessageListResponse = {
  version?: number
  entries: MessageEntry[]
  hasMore?: boolean
  nextCursor?: string | null
}

export type TranscriptMessageListResponse = MessageListResponse & {
  userMessageCount: number
  observation?: Awaited<ReturnType<typeof conditionalJsonObserved>>['observation']
}

function messageFoldsFromWindow(page: AgenaSessionParts): MessageFold[] {
  return page.runs.flatMap((run) => {
    const hiddenCount = Math.max(0, run.part_count - run.page.returned)
    const anchor =
      page.parts.find((part) => part.run_id === run.run_id && part.part_id !== run.run_id) ||
      page.parts.find((part) => part.run_id === run.run_id)
    if (!hiddenCount || !anchor) return []
    return [
      {
        runId: run.run_id,
        runIds: [run.run_id],
        anchorPartId: String(anchor.part_id),
        hiddenCount,
        nextCursor: run.page.next_cursor ?? null,
      },
    ]
  })
}

export type SessionExecutionStatus = {
  /** Durable session control version; independent of session metadata and SSE cursors. */
  controlVersion?: number
  queuedMessages?: QueuedMessage[]
  queuePaused?: boolean
  observation?: Awaited<ReturnType<typeof conditionalJsonObserved>>['observation']
  session: Session
  state: SessionState
  execution?: AgenaExecutionState['execution']
  usage?: AgenaExecutionState['usage']
  parts: AgenaPart[]
}

export type CancellationResult = 'cancellation_requested' | 'already_terminal' | 'not_found' | 'execution_mismatch'

export type CancellationOutcome = {
  result: CancellationResult
  restored_user_message?: JsonValue | null
  restored_user_run_id?: number | null
}

// --- helpers ---------------------------------------------------------------

function isRecord(value: JsonValue): value is JsonObject {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function asRecord(value: JsonValue): JsonObject {
  return isRecord(value) ? value : {}
}

function str(v: unknown): string {
  return typeof v === 'string' ? v.trim() : ''
}

export function toSession(s: unknown, scope = sessionRoutingScope()): Session | null {
  const rec = asRecord(s as JsonValue)
  if (!rec || typeof rec.id !== 'number') return null
  const id = String(rec.id)
  if (scope === sessionRoutingScope() && sessionWasDeleted(id)) return null
  const title = str(rec.title)
  const lastAt = typeof rec.last_message_at === 'string' ? (rec.last_message_at as string) : null
  const created = str(rec.created_at)
  const updated = str(rec.updated_at)
  const session: Session = {
    ...(rec as unknown as Session),
    id,
    state: normalizeSessionState(rec.state),
    ...(title ? { title } : {}),
    ...(lastAt ? { last_message_at: lastAt } : {}),
    ...(created ? { created_at: created } : {}),
    ...(updated ? { updated_at: updated } : {}),
  }
  rememberSessionRoute(session, scope)
  return session
}

function entriesFromParts(
  sessionId: string,
  parts: JsonValue[],
  folds: MessageFold[] = [],
  contextRunIds: readonly number[] = [],
): MessageEntry[] {
  const list: MessageEntry[] = []
  const map = new Map<string, MessageEntry>()
  const order: string[] = []
  const now = Date.now()

  const runMarkers = new Set<string>()
  for (const raw of parts) {
    const part = asRecord(raw)
    if (part.message_boundary !== true || typeof part.part_id !== 'number') continue
    runMarkers.add(String(part.part_id))
  }
  const contextualRuns = new Set(contextRunIds.filter((runId) => Number.isFinite(runId)).map(String))

  const ensure = (key: string, info: MessageInfo): MessageEntry => {
    let entry = map.get(key)
    if (!entry) {
      entry = { info, parts: [] }
      map.set(key, entry)
      order.push(key)
    }
    return entry
  }

  for (const raw of parts) {
    const part = asRecord(raw)
    const partId = typeof part.part_id === 'number' ? part.part_id : undefined
    if (typeof partId !== 'number') continue
    const partIdStr = String(partId)
    const role = str(part.role) || 'assistant'
    const content = isRecord(part.content) ? part.content : {}
    const createdMs = typeof part.created_at_ms === 'number' ? part.created_at_ms : now
    const runIdRaw = typeof part.run_id === 'number' ? part.run_id : undefined

    if (part.message_boundary === true) {
      const created = typeof part.created_at_ms === 'number' ? part.created_at_ms : now
      const finished = typeof part.finished_at_ms === 'number' ? part.finished_at_ms : undefined
      const runState = str(part.run_state) || str(part.state)
      const info: MessageInfo = {
        id: partIdStr,
        sessionID: sessionId,
        role,
        ...normalizeMessageIdentity(part),
        runId: partId,
        ...(typeof part.message_id === 'number' ? { messageId: part.message_id } : {}),
        revision: typeof part.revision === 'number' ? part.revision : 0,
        updatedAt: typeof part.updated_at_ms === 'number' ? part.updated_at_ms : 0,
        ...(runState ? { runState } : {}),
        runContent: content,
        ...(isRunTerminal(runState) ? { finish: runState } : {}),
        time: { created, ...(typeof finished === 'number' ? { completed: finished } : {}) },
      }
      // Run marker metadata can carry provider/model identity.
      const providerID = str(content.provider_id)
      const adapterID = str(content.adapter_id)
      const modelID = str(content.model_id)
      const turnId = str(content.turn_id)
      const replyId = str(content.reply_id)
      if (providerID) info.providerID = providerID
      if (adapterID) info.adapterID = adapterID
      if (modelID) info.modelID = modelID
      if (turnId) info.turnId = turnId
      if (replyId) info.replyId = replyId
      const ordinalRaw = part.user_message_ordinal
      if (typeof ordinalRaw === 'number' && Number.isFinite(ordinalRaw) && ordinalRaw > 0) {
        info.userMessageOrdinal = Math.floor(ordinalRaw)
      }
      ensure(partIdStr, info)
    }

    // Every content part must point at a materialized message boundary. A missing
    // or unknown owner is malformed current data, not a message that can be
    // reconstructed by the client.
    if (runIdRaw == null) continue
    const key = String(runIdRaw)
    if (!runMarkers.has(key) && !contextualRuns.has(key)) continue
    let entry = map.get(key)
    if (!entry) {
      entry = ensure(key, {
        id: key,
        sessionID: sessionId,
        role,
        runId: runIdRaw,
        time: { created: createdMs },
      })
    }
    if (!entry.parts) entry.parts = []
    const normalized = normalizeAgenaPart(partIdStr, sessionId, key, raw as JsonValue)
    if (normalized) entry.parts.push(normalized)
  }

  for (const key of order) {
    const entry = map.get(key)
    if (entry && entry.parts) {
      entry.parts.sort((a, b) => compareChatIds(a.id, b.id))
    }
    if (entry) {
      const messageFolds = folds.filter((fold) => String(entry?.info.runId || entry?.info.id) === String(fold.runId))
      if (messageFolds.length) entry.folds = messageFolds
      list.push(entry)
    }
  }
  return list
}

// --- part normalization ----------------------------------------------------

function asObject(value: JsonValue): JsonObject {
  return isRecord(value) ? value : {}
}

function stringField(value: JsonValue, keys: string[]): string {
  const rec = asObject(value)
  for (const key of keys) {
    const v = rec[key]
    if (typeof v === 'string' && v.trim()) return v.trim()
  }
  return ''
}

function arrayStringField(value: JsonValue, key: string): string {
  const rec = asObject(value)
  const raw = rec[key]
  if (Array.isArray(raw)) {
    return raw
      .filter((v): v is string => typeof v === 'string')
      .join('')
      .trim()
  }
  return ''
}

function problemMessage(value: JsonValue): string {
  const problem = asObject(value)
  const user = asObject(problem.user)
  return stringField(user, ['fallback'])
}

function normalizeToolContent(content: JsonValue): JsonValue {
  const tool = asObject(content)
  // The invocation variant declares StructuredObject. Current transcript
  // snapshots and lazy Input sections already carry ordinary JSON.
  const invocation = asObject(tool.invocation)
  if (!Object.hasOwn(tool, 'input') && typeof invocation.name === 'string') {
    const input = decodeStructuredObject(invocation.input)
    if (input !== undefined) return { ...tool, name: tool.name ?? invocation.name, input }
  }
  return content
}

/**
 * Map an agena part (PartResource / SessionTranscriptPart) into the frontend
 * MessagePart shape projected by pages/chat/transcriptProjection.ts and
 * rendered by components/chat/AgenaOperationPart.vue. Content is parsed defensively per part kind:
 *
 *   run           → message marker (handled by entriesFromParts)
 *   text          → type 'text', text = content.text
 *   think         → type 'reasoning', text = summary[] + raw[]
 *   tool_call     → type 'tool', tool = content.name, state {status, input, output, error, metadata}
 *   file_ref      → type 'file', url/filename/mime from content
 *   paste_ref     → type 'text', text
 *   skill_ref     → type 'tool' (tool='command')
 *   notice/hook   → type 'tool' (tool=hook/kind, output=summary)
 *   compaction    → type 'compaction', text = summary
 *   system_notification → type 'tool' (tool=operation_kind, output=summary)
 *   unknown       → type 'text' with JSON fallback
 */
export function normalizeAgenaPart(
  partIdStr: string,
  sessionId: string,
  messageId: string,
  raw: JsonValue,
): MessagePart | null {
  const part = asRecord(raw)
  const kind = str(part.kind)
  const state = str(part.state)
  const content = kind === 'tool_call' ? normalizeToolContent(part.content) : part.content
  const createdMs = typeof part.created_at_ms === 'number' ? part.created_at_ms : Date.now()
  const startedMs = typeof part.started_at_ms === 'number' ? part.started_at_ms : createdMs
  const finishedMs = typeof part.finished_at_ms === 'number' ? part.finished_at_ms : undefined
  const runId = typeof part.run_id === 'number' ? part.run_id : null
  const agenaSummary = typeof part.summary === 'string' ? part.summary : null
  const agenaPresentation = part.presentation ?? null

  const base: MessagePart = {
    id: partIdStr,
    sessionID: sessionId,
    messageID: messageId,
    createdAt: createdMs,
    ...(typeof part.origin_session_id === 'number' ? { originSessionId: part.origin_session_id } : {}),
    type: 'text',
    revision: typeof part.revision === 'number' ? part.revision : 0,
    updatedAt: typeof part.updated_at_ms === 'number' ? part.updated_at_ms : 0,
    ...(state ? { partState: state } : {}),
    agenaKind: kind,
    agenaRole: str(part.role) || 'assistant',
    agenaSummary,
    agenaContent: content,
    agenaSections: Array.isArray(part.sections) ? part.sections : [],
    agenaPresentation,
    agenaInlineUi: part.inline_ui ?? null,
    runId,
    time: {
      start: startedMs,
      ...(typeof finishedMs === 'number' ? { end: finishedMs } : {}),
    },
  }

  const toStatus = (s: string): 'pending' | 'running' | 'completed' | 'error' | '' => {
    if (s === 'pending') return 'pending'
    if (isRunInFlight(s)) return 'running'
    if (s === 'completed') return 'completed'
    if (isRunTerminal(s)) return 'error'
    return ''
  }

  switch (kind) {
    case 'text': {
      const text = typeof asObject(content).text === 'string' ? (asObject(content).text as string) : ''
      return { ...base, type: 'text', text }
    }
    case 'think': {
      const summary = arrayStringField(content, 'summary')
      const rawContent = arrayStringField(content, 'raw')
      const text = summary || rawContent
      return { ...base, type: 'reasoning', text }
    }
    case 'tool_call': {
      const contentRecord = asObject(content)
      const toolName = stringField(contentRecord, ['name']) || 'unknown'
      const input = toolInputRecord(contentRecord.input)
      const outputRecord = asObject(contentRecord.output)
      const payloadRecord = asObject(outputRecord.payload)
      const output =
        stringField(agenaPresentation, ['summary']) ||
        stringField(outputRecord, ['text']) ||
        stringField(payloadRecord, ['text'])
      const error = toolFailurePresentation(contentRecord.error).message
      const metaCandidate = {
        ...asObject(outputRecord.metadata),
        ...asObject(contentRecord.metadata),
      }
      const title = stringField(agenaPresentation, ['title'])
      const status = toStatus(stringField(content, ['state']) || state)
      const toolState: JsonObject = {
        ...(status ? { status } : {}),
        input,
        ...(output ? { output } : {}),
        ...(error ? { error } : {}),
        ...(title ? { title } : {}),
        ...(Object.keys(metaCandidate).length ? { metadata: metaCandidate } : {}),
      }
      return {
        ...base,
        type: 'tool',
        tool: toolName,
        state: toolState,
        ...(Object.keys(metaCandidate).length ? { metadata: metaCandidate } : {}),
      }
    }
    case 'file_ref': {
      const contentRecord = asObject(content)
      const attachments = Array.isArray(contentRecord.attachments) ? contentRecord.attachments : []
      const firstAttachment = attachments.length > 0 ? asObject(attachments[0]) : {}
      const source = asObject(firstAttachment.source)
      const sourceKind = stringField(source, ['source'])
      const name = stringField(firstAttachment, ['filename', 'title'])
      const path = sourceKind === 'local_path' ? stringField(source, ['path']) : ''
      const directUrl = sourceKind === 'url' || sourceKind === 'data_url' ? stringField(source, ['url']) : ''
      const mime = normalizeAttachmentMime(stringField(firstAttachment, ['mime']), path || name || directUrl)
      const base64 = sourceKind === 'base64' || sourceKind === 'provider_data' ? stringField(source, ['data']) : ''
      const url = directUrl || (base64 && mime ? `data:${mime};base64,${base64}` : '') || path
      return {
        ...base,
        type: 'file',
        ...(name ? { filename: name } : {}),
        ...(url ? { url } : {}),
        ...(path ? { serverPath: path } : {}),
        ...(mime ? { mime } : {}),
      }
    }
    case 'paste_ref': {
      const text = stringField(content, ['text'])
      if (!text) return null
      return { ...base, type: 'text', text, synthetic: true }
    }
    case 'skill_ref': {
      const contentRecord = asObject(content)
      const references = Array.isArray(contentRecord.commands) ? contentRecord.commands : []
      const firstReference = references.length > 0 ? asObject(references[0]) : {}
      const name = stringField(firstReference, ['name']) || 'command'
      const description = stringField(firstReference, ['description'])
      return {
        ...base,
        type: 'tool',
        tool: 'command',
        state: {
          ...(toStatus(state) ? { status: toStatus(state) } : {}),
          input: { name },
          ...(description ? { output: description } : {}),
        },
      }
    }
    case 'notice':
    case 'hook': {
      const hook = stringField(content, ['hook', 'kind']) || kind
      const title = stringField(content, ['summary', 'title'])
      const output = stringField(content, ['detail', 'message', 'summary'])
      return {
        ...base,
        type: 'tool',
        tool: hook,
        state: {
          ...(toStatus(state) ? { status: toStatus(state) } : {}),
          input: {},
          ...(title ? { title } : {}),
          ...(output ? { output } : {}),
        },
      }
    }
    case 'compaction': {
      const checkpoint = asObject(content.checkpoint)
      const summary =
        stringField(asObject(checkpoint.content), ['summary']) ||
        stringField(content, ['summary', 'detail']) ||
        str(part.summary)
      return { ...base, type: 'compaction', ...(summary ? { text: summary } : {}) }
    }
    // A cleared context keeps its own identity: it carries no summary text, so
    // folding it into `compaction` would render one as the other.
    case 'context_cleared':
      return { ...base, type: 'context_cleared' }
    case 'error': {
      const message = problemMessage(asObject(content).problem)
      return { ...base, type: 'text', text: message }
    }
    case 'system_notification': {
      const opKind = stringField(content, ['operation_kind']) || 'background'
      const title = stringField(content, ['summary'])
      const output = stringField(content, ['body', 'detail', 'summary'])
      return {
        ...base,
        type: 'tool',
        tool: opKind,
        state: {
          ...(toStatus(state) ? { status: toStatus(state) } : {}),
          input: {},
          ...(title ? { title } : {}),
          ...(output ? { output } : {}),
        },
      }
    }
    default: {
      // Unknown kinds: keep as text so nothing disappears from the transcript.
      try {
        const text = JSON.stringify(content)
        if (!text || text === '{}') return null
        return { ...base, type: 'text', text, synthetic: true }
      } catch {
        return null
      }
    }
  }
}

// --- sessions --------------------------------------------------------------

export function sessionListResourceKey(opts?: {
  workspaceId?: number | string
  ownerBotId?: string
  ownerSurface?: string
  parentId?: number | string
  roots?: boolean
  bucket?: string
  countOnly?: boolean
}): string {
  const workspace = Number(opts?.workspaceId)
  if (Number.isSafeInteger(workspace) && workspace > 0) {
    const base = `workspace:${workspace}:sessions`
    if (opts?.bucket) return `${base}:bucket:${opts.bucket}`
    const parent = Number(opts?.parentId)
    if (Number.isSafeInteger(parent) && parent > 0) return `${base}:parent:${parent}`
    return opts?.roots ? `${base}:roots` : base
  }
  // A Bot's conversations are one resource: its list must not share a cache
  // entry with the project-wide list or with another Bot's.
  const bot = typeof opts?.ownerBotId === 'string' ? opts.ownerBotId.trim() : ''
  if (bot) {
    const base = `bot:${bot}:sessions`
    return opts?.ownerSurface ? `${base}:surface:${opts.ownerSurface}` : base
  }
  const parent = Number(opts?.parentId)
  if (Number.isSafeInteger(parent) && parent > 0) return `session:${parent}:children`
  return opts?.bucket ? `sessions:bucket:${opts.bucket}${opts.countOnly ? ':count' : ''}` : 'sessions'
}

/** GET /api/v1/sessions — flat recent list. */
export async function listSessions(opts?: {
  limit?: number
  cursor?: string
  search?: string
  workspaceId?: number | string
  ownerBotId?: string
  ownerSurface?: SessionOwnerSurface
  parentId?: number | string
  roots?: boolean
  excludeSubagents?: boolean
  offset?: number
  bucket?: 'pinned' | 'favorite' | 'running' | 'attention' | 'recent'
  includeTotal?: boolean
  countOnly?: boolean
  /** Skip the retained body and request a fresh representation. */
  force?: boolean
  /** Also ignore the retained ETag if the body itself is known to be stale. */
  forceFresh?: boolean
  signal?: AbortSignal
}): Promise<SessionListResponse> {
  const params: string[] = []
  const limit = typeof opts?.limit === 'number' && Number.isFinite(opts.limit) ? Math.floor(opts.limit) : 30
  params.push(`limit=${encodeURIComponent(String(Math.max(1, Math.min(1000, limit))))}`)
  const cursor = typeof opts?.cursor === 'string' ? opts.cursor.trim() : ''
  if (cursor) params.push(`cursor=${encodeURIComponent(cursor)}`)
  const search = typeof opts?.search === 'string' ? opts.search.trim() : ''
  if (search) params.push(`search=${encodeURIComponent(search)}`)
  const workspaceId = Number(opts?.workspaceId)
  if (Number.isSafeInteger(workspaceId) && workspaceId > 0) {
    params.push(`workspace_id=${encodeURIComponent(String(workspaceId))}`)
  }
  const ownerBotId = typeof opts?.ownerBotId === 'string' ? opts.ownerBotId.trim() : ''
  if (ownerBotId) params.push(`owner_bot_id=${encodeURIComponent(ownerBotId)}`)
  if (opts?.ownerSurface) params.push(`owner_surface=${encodeURIComponent(opts.ownerSurface)}`)
  const parentId = Number(opts?.parentId)
  if (Number.isSafeInteger(parentId) && parentId > 0) {
    params.push(`parent_id=${encodeURIComponent(String(parentId))}`)
  }
  if (typeof opts?.roots === 'boolean') params.push(`roots=${opts.roots ? 'true' : 'false'}`)
  if (typeof opts?.excludeSubagents === 'boolean') {
    params.push(`exclude_subagents=${opts.excludeSubagents ? 'true' : 'false'}`)
  }
  if (opts?.offset) params.push(`offset=${Math.max(0, Math.floor(opts.offset))}`)
  if (opts?.bucket) params.push(`bucket=${encodeURIComponent(opts.bucket)}`)
  if (opts?.includeTotal) params.push('include_total=true')
  if (opts?.countOnly) params.push('count_only=true')
  const suffix = params.length ? `?${params.join('&')}` : ''
  const basePath = isAcpSessionId(opts?.parentId) ? '/api/v1/acp/sessions' : '/api/v1/sessions'

  const { value: payload, observation } = await conditionalJsonObserved<JsonValue>(
    sessionListResourceKey(opts),
    `${basePath}${suffix}`,
    opts?.signal ? { signal: opts.signal } : undefined,
    opts?.force === true,
    undefined,
    opts?.forceFresh === true,
  )
  const body = asRecord(payload)
  const rawItems = body.items
  const items = Array.isArray(rawItems) ? rawItems : []
  const sessions = items.map((s) => toSession(s, observation.scope)).filter((s): s is Session => Boolean(s))
  const page = asRecord(body.page)
  const nextCursor = typeof page.next_cursor === 'string' ? (page.next_cursor as string) : null
  return {
    sessions,
    total: typeof body.total === 'number' ? Number(body.total) : undefined,
    hasMore: page.has_more === true,
    nextCursor,
    observation,
  }
}

/** GET /api/v1/acp/sessions — live ACP session views. */
export async function listAcpSessions(opts?: {
  limit?: number
  search?: string
  workspaceId?: number | string
  excludeSubagents?: boolean
  signal?: AbortSignal
}): Promise<Session[]> {
  const params: string[] = []
  const limit = typeof opts?.limit === 'number' && Number.isFinite(opts.limit) ? Math.floor(opts.limit) : 50
  params.push(`limit=${encodeURIComponent(String(Math.max(1, Math.min(200, limit))))}`)
  params.push(`exclude_subagents=${opts?.excludeSubagents === false ? 'false' : 'true'}`)
  const search = typeof opts?.search === 'string' ? opts.search.trim() : ''
  if (search) params.push(`search=${encodeURIComponent(search)}`)
  const workspaceId = Number(opts?.workspaceId)
  if (Number.isSafeInteger(workspaceId) && workspaceId > 0) {
    params.push(`workspace_id=${encodeURIComponent(String(workspaceId))}`)
  }
  const suffix = params.length ? `?${params.join('&')}` : ''
  const scope = sessionRoutingScope()
  const payload = await apiJson<JsonValue>(`/api/v1/acp/sessions${suffix}`, opts?.signal ? { signal: opts.signal } : undefined)
  const body = asRecord(payload)
  const items = Array.isArray(body.items) ? body.items : []
  return items.map((s) => toSession(s, scope)).filter((s): s is Session => Boolean(s))
}

export type CreateSessionInput = {
  externalAgent?: Session['external_agent']
  workspaceId: number
  title: string
  autoTitle?: boolean
  parentId?: number
  /** Omit for the configured default; an empty string explicitly selects no profile. */
  profile?: string
}

export function buildCreateSessionRequest(input: CreateSessionInput): JsonObject {
  const workspaceId = Number(input.workspaceId)
  const title = String(input.title || '').trim()
  if (!Number.isSafeInteger(workspaceId) || workspaceId <= 0)
    throw new Error(i18n.global.t('chat.errors.workspaceIdRequired'))
  if (!title) throw new Error(i18n.global.t('chat.errors.sessionTitleRequired'))

  const payload: JsonObject = { workspace_id: workspaceId, title, auto_title: input.autoTitle === true }
  if (input.profile !== undefined) payload.profile = input.profile
  if (input.externalAgent) payload.external_agent = input.externalAgent
  if (typeof input.parentId === 'number' && Number.isSafeInteger(input.parentId) && input.parentId > 0) {
    payload.parent_id = input.parentId
  }
  return payload
}

/** POST /api/v1/sessions — create a session in a concrete server workspace. */
export async function createSession(input: CreateSessionInput): Promise<Session> {
  const payload = buildCreateSessionRequest(input)
  const scope = sessionRoutingScope()
  const created = await apiJson<JsonValue>(input.externalAgent ? '/api/v1/acp/sessions' : '/api/v1/sessions', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(payload),
  })
  const session = toSession(created, scope)
  if (!session) throw new Error(i18n.global.t('chat.errors.sessionMissing'))
  // A successful local write must reconcile its lists even if the stream is
  // disconnected. Probe only this workspace and affected bucket versions;
  // unchanged queries continue to reuse their displayed bodies.
  reconcileSessionMutation(session.id, 'created', scope)
  return session
}

/** POST /api/v1/workspaces/resolve — resolve a path and create its workspace when needed. */
export async function resolveWorkspace(path: string): Promise<{ id: number; path: string }> {
  const workspacePath = String(path || '').trim()
  if (!workspacePath) throw new Error(i18n.global.t('chat.errors.workspacePathRequired'))
  const scope = sessionRoutingScope()
  const payload = await apiJson<JsonValue>('/api/v1/workspaces/resolve', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ path: workspacePath, create_if_missing: true }),
  })
  const record = asRecord(payload)
  const id = record.id
  const resolvedPath = str(record.path)
  if (typeof id !== 'number' || !Number.isSafeInteger(id) || id <= 0 || !resolvedPath) {
    throw new Error(i18n.global.t('chat.errors.workspaceMissing'))
  }
  if (scope === sessionRoutingScope()) invalidateResources(['workspaces:catalog'])
  return { id, path: resolvedPath }
}

/** GET /api/v1/workspaces/{id} — read the authoritative workspace path. */
export async function getWorkspace(workspaceId: number): Promise<{ id: number; path: string }> {
  if (!Number.isSafeInteger(workspaceId) || workspaceId <= 0)
    throw new Error(i18n.global.t('chat.errors.workspaceIdRequired'))
  const payload = await apiJson<JsonValue>(`/api/v1/workspaces/${encodeURIComponent(String(workspaceId))}`)
  const record = asRecord(payload)
  const id = record.id
  const path = str(record.path)
  if (typeof id !== 'number' || !Number.isSafeInteger(id) || id <= 0 || !path) {
    throw new Error(i18n.global.t('chat.errors.workspaceMissing'))
  }
  return { id, path }
}

/** GET /api/v1/runtime — resolve the server's active workspace for first-run clients. */
export async function getRuntimeWorkspaceRoot(): Promise<string> {
  const payload = await apiJson<JsonValue>('/api/v1/runtime')
  const root = str(asRecord(payload).workspace_root)
  if (!root) throw new Error(i18n.global.t('chat.errors.workspaceRootMissing'))
  return root
}

export type WorkspaceFileUpload = {
  sha256?: string
  workspace_id: number | null
  session_id?: number
  path: string
  name: string
  mime?: string | null
  size_bytes: number
}

/** POST /api/v1/workspaces/{id}/files — upload a composer attachment. */
export async function uploadWorkspaceFile(
  workspaceId: number,
  input: { filename: string; dataBase64?: string; blob?: Blob; mime?: string },
): Promise<WorkspaceFileUpload> {
  if (!Number.isSafeInteger(workspaceId) || workspaceId <= 0)
    throw new Error(i18n.global.t('chat.errors.workspaceIdRequired'))
  const filename = String(input.filename || '').trim()
  if (input.blob) {
    if (!filename || !input.blob.size) throw new Error(i18n.global.t('chat.errors.attachmentNameAndDataRequired'))
    const query = new URLSearchParams({ filename, ...(input.mime ? { mime: input.mime } : {}) })
    return await apiJson<WorkspaceFileUpload>(`/api/v1/workspaces/${workspaceId}/files?${query}`, {
      method: 'POST',
      headers: { 'content-type': 'application/octet-stream' },
      body: input.blob,
    })
  }
  const dataBase64 = String(input.dataBase64 || '').trim()
  if (!filename || !dataBase64) throw new Error(i18n.global.t('chat.errors.attachmentNameAndDataRequired'))
  return await apiJson<WorkspaceFileUpload>(`/api/v1/workspaces/${encodeURIComponent(String(workspaceId))}/files`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({
      filename,
      data_base64: dataBase64,
      ...(String(input.mime || '').trim() ? { mime: String(input.mime).trim() } : {}),
    }),
  })
}

/** POST /api/v1/workspaces — create a workspace (project) by path. Returns the new workspace id. */
export async function uploadSessionFile(
  sessionId: number,
  input: { filename: string; dataBase64?: string; blob?: Blob; mime?: string },
  signal?: AbortSignal,
): Promise<WorkspaceFileUpload> {
  if (!Number.isSafeInteger(sessionId) || sessionId <= 0)
    throw new Error(i18n.global.t('chat.errors.sessionIdRequired'))
  const filename = String(input.filename || '').trim()
  if (input.blob) {
    if (!filename || !input.blob.size) throw new Error(i18n.global.t('chat.errors.attachmentNameAndDataRequired'))
    const query = new URLSearchParams({ filename, ...(input.mime ? { mime: input.mime } : {}) })
    return await apiJson<WorkspaceFileUpload>(`${sessionApiPath(sessionId)}/attachments?${query}`, {
      method: 'POST',
      headers: { 'content-type': 'application/octet-stream' },
      body: input.blob,
      signal,
    })
  }
  const dataBase64 = String(input.dataBase64 || '').trim()
  if (!filename || !dataBase64) throw new Error(i18n.global.t('chat.errors.attachmentNameAndDataRequired'))
  return await apiJson<WorkspaceFileUpload>(`${sessionApiPath(sessionId)}/attachments`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    signal,
    body: JSON.stringify({
      filename,
      data_base64: dataBase64,
      ...(String(input.mime || '').trim() ? { mime: String(input.mime).trim() } : {}),
    }),
  })
}

/** POST /api/v1/workspaces — create a workspace (project) by path. Returns the new workspace id. */
export async function createWorkspace(path: string): Promise<number> {
  const scope = sessionRoutingScope()
  const created = await apiJson<JsonValue>('/api/v1/workspaces', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ path }),
  })
  const record = asRecord(created)
  const id = record?.id
  if (typeof id !== 'number' || !Number.isFinite(id)) {
    throw new Error(i18n.global.t('chat.errors.workspaceIdMissing'))
  }
  if (scope === sessionRoutingScope()) invalidateResources(['workspaces:catalog'])
  return id
}

/** DELETE /api/v1/workspaces/{id} — remove a workspace (project). */
export async function deleteWorkspace(workspaceId: string): Promise<void> {
  const wid = String(workspaceId || '').trim()
  if (!wid) throw new Error(i18n.global.t('chat.errors.workspaceIdNotProvided'))
  const scope = sessionRoutingScope()
  await apiJson(`/api/v1/workspaces/${encodeURIComponent(wid)}`, { method: 'DELETE' })
  if (scope !== sessionRoutingScope()) return
  invalidateResources(['workspaces:catalog'])
  invalidateResourcePrefix(`workspace:${wid}:`)
  invalidateResourcePrefix('sessions:bucket:')
}

/** DELETE /api/v1/sessions/{id} */
export async function deleteSession(sessionId: string): Promise<void> {
  const scope = sessionRoutingScope()
  await apiJson(`${sessionApiPath(sessionId)}`, { method: 'DELETE' })
  reconcileSessionMutation(sessionId, 'deleted', scope)
}

/**
 * POST /api/v1/sessions/{id}/clear — start a conversation over without
 * deleting its stored history. `history` also clears the transcript the client
 * shows; `context_only` keeps it readable and restarts only the prompt.
 */
export async function clearSession(sessionId: string, mode: SessionClearMode = 'history'): Promise<void> {
  const scope = sessionRoutingScope()
  await apiJson(`${sessionApiPath(sessionId)}/clear`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ mode }),
  })
  // Clearing changes membership (and, in history mode, the transcript the
  // client holds), so every cached view of this session must be re-read.
  reconcileSessionMutation(sessionId, 'execution', scope)
}

export type SessionClearMode = 'history' | 'context_only'

export type SessionUpdatePayload = {
  title?: string
  favorite?: boolean
  pinned?: boolean
  /** Omit to preserve; an empty string removes the selected agent profile. */
  profile?: string
  /** Omitted leaves the session layer unchanged; an object replaces it. */
  prompts?: PromptLayer
}

/** PUT /api/v1/sessions/{id} — atomically update user-editable settings. */
export async function patchSessionMetadata(sessionId: string, patch: SessionUpdatePayload): Promise<Session> {
  const scope = sessionRoutingScope()
  const updated = await apiJson<JsonValue>(`${sessionApiPath(sessionId)}`, {
    method: 'PUT',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(patch),
  })
  const session = toSession(updated, scope)
  if (!session) throw new Error(i18n.global.t('chat.errors.sessionMissing'))
  const change =
    Object.prototype.hasOwnProperty.call(patch, 'prompts') || Object.prototype.hasOwnProperty.call(patch, 'profile')
      ? 'execution'
      : 'metadata'
  reconcileSessionMutation(session.id, change, scope, patch)
  return session
}

export async function setSessionPrompts(sessionId: string, prompts: PromptLayer): Promise<Session> {
  return patchSessionMetadata(sessionId, { prompts })
}

/** GET /api/v1/sessions/{id}/prompts/preview — resolved fragments and warnings. */
export async function getSessionPromptPreview(sessionId: string, signal?: AbortSignal): Promise<PromptResolution> {
  return await apiJson<PromptResolution>(
    `${sessionApiPath(sessionId)}/prompts/preview`,
    signal ? { signal } : undefined,
  )
}

export async function patchSessionTitle(sessionId: string, title: string): Promise<Session> {
  return patchSessionMetadata(sessionId, { title })
}

/** GET /api/v1/sessions/{id} — single session read-back. */
export async function getSession(sessionId: string, signal?: AbortSignal): Promise<Session> {
  const scope = sessionRoutingScope()
  const session = toSession(
    await apiJson<JsonValue>(`${sessionApiPath(sessionId)}`, { signal }),
    scope,
  )
  if (!session) throw new Error(i18n.global.t('chat.errors.sessionMissing'))
  return session
}

/** GET /api/v1/sessions/{id}/state — execution + parts + tagged session state. */
export async function getSessionExecution(sessionId: string): Promise<AgenaExecutionState> {
  const scope = sessionRoutingScope()
  const raw = await apiJson<AgenaExecutionState>(`${sessionApiPath(sessionId)}/state`)
  toSession(raw.session, scope)
  return {
    ...raw,
    session: {
      ...raw.session,
      state: normalizeSessionState(raw.session?.state),
    },
  }
}

/** GET /api/v1/sessions/{id}/parts — ordered part snapshot (reconnect catch-up). */
export async function getSessionParts(
  sessionId: string,
  limit?: number,
  cursor?: string | null,
): Promise<AgenaSessionParts> {
  const params = new URLSearchParams()
  if (typeof limit === 'number' && Number.isFinite(limit)) params.set('limit', String(Math.floor(limit)))
  if (typeof cursor === 'string' && cursor.trim()) params.set('cursor', cursor.trim())
  const suffix = params.toString() ? `?${params.toString()}` : ''
  return await apiJson<AgenaSessionParts>(
    withInterfaceLocale(`${sessionApiPath(sessionId)}/parts${suffix}`),
  )
}

/** GET one lazy tool-call detail section. */
export async function getToolPartDetail(
  sessionId: string,
  partId: string,
  section: ToolDetailSection,
  signal?: AbortSignal,
  force = false,
): Promise<ToolDetailResource> {
  const sid = String(sessionId || '').trim()
  const pid = String(partId || '').trim()
  if (!sid || !pid) throw new Error(i18n.global.t('chat.errors.sessionAndPartIdRequired'))
  const { value, observation } = await conditionalJsonObserved<ToolDetailResource>(
    section === 'presentation' ? `part:${pid}` : `part:${pid}:${section}`,
    withInterfaceLocale(
      `${sessionApiPath(sid)}/parts/${encodeURIComponent(pid)}/tool-sections/${section}`,
    ),
    signal ? { signal } : undefined,
    force,
  )
  return { ...value, observation }
}

/** GET /api/v1/sessions/{id}/message-index — lightweight message anchor index. */
export async function getSessionMessageIndex(
  sessionId: string,
  signal?: AbortSignal,
): Promise<AgenaSessionMessageIndex> {
  const sid = String(sessionId || '').trim()
  if (!sid) throw new Error(i18n.global.t('chat.errors.sessionIdRequired'))
  return await apiJson<AgenaSessionMessageIndex>(
    `${sessionApiPath(sid)}/message-index`,
    signal ? { signal } : { signal: AbortSignal.timeout(30_000) },
  )
}

export type ListMessagesOptions = {
  untilPartId?: number | null
  untilUserMessageOrdinal?: number | null
}

/**
 * Load a session's collapsed transcript as MessageEntry[].
 * The server returns bounded factual run windows. Grouping and disclosure
 * state are derived locally from membership counts and cursors.
 */
export async function listMessages(
  sessionId: string,
  limit: number,
  cursor?: string | null,
  activityLimit?: number,
  force = false,
  options?: ListMessagesOptions,
): Promise<TranscriptMessageListResponse> {
  const sid = String(sessionId || '').trim()
  if (!sid) return { entries: [], hasMore: false, nextCursor: null, userMessageCount: 0 }
  const params = new URLSearchParams()
  params.set('limit', String(Math.max(1, Math.min(12, Math.floor(limit || 8)))))
  // `part_limit` is the per-message tail: a message loads its newest parts and
  // leaves the rest to its explicit "load n"/"load all" control. Never inflate
  // it past the requested page size, or entry downloads parts it hides.
  const partLimit =
    typeof activityLimit === 'number' && Number.isFinite(activityLimit)
      ? Math.floor(activityLimit)
      : DEFAULT_TRANSCRIPT_PART_PAGE_SIZE
  params.set('part_limit', String(Math.max(1, Math.min(128, partLimit))))
  if (typeof cursor === 'string' && cursor.trim()) params.set('cursor', cursor.trim())
  if (typeof options?.untilPartId === 'number' && Number.isFinite(options.untilPartId)) {
    params.set('until_part_id', String(Math.floor(options.untilPartId)))
  }
  if (
    typeof options?.untilUserMessageOrdinal === 'number' &&
    Number.isFinite(options.untilUserMessageOrdinal)
  ) {
    params.set('until_user_message_ordinal', String(Math.max(0, Math.floor(options.untilUserMessageOrdinal))))
  }
  const { value: parts, observation } = await conditionalJsonObserved<AgenaSessionParts>(
    `session:${sid}:parts`,
    withInterfaceLocale(`${sessionApiPath(sid)}/runs?${params.toString()}`),
    { signal: AbortSignal.timeout(30_000) },
    force,
  )
  const folds = messageFoldsFromWindow(parts)
  if (typeof parts.user_message_count !== 'number' || !Number.isFinite(parts.user_message_count)) {
    throw new Error(i18n.global.t('chat.errors.transcriptCountMissing'))
  }
  return {
    entries: entriesFromParts(sid, parts.parts as unknown as JsonValue[], folds),
    observation,
    version: parts.version,
    hasMore: Boolean(parts.page?.has_more),
    nextCursor: parts.page?.next_cursor ?? null,
    userMessageCount: Math.max(0, Math.floor(parts.user_message_count)),
  }
}

/** Reconcile only the parts already loaded by this client. Missing ids are
 * removed memberships, not a reason to enumerate the complete transcript. */
export async function getLoadedParts(sessionId: string, ids: string[]): Promise<AgenaPart[]> {
  const parts: AgenaPart[] = []
  for (let start = 0; start < ids.length; start += 256) {
    const query = new URLSearchParams({ ids: ids.slice(start, start + 256).join(',') })
    const page = await apiJson<AgenaSessionParts>(
      withInterfaceLocale(`${sessionApiPath(sessionId)}/parts?${query}`),
      {
        signal: AbortSignal.timeout(30_000),
      },
    )
    parts.push(...page.parts)
  }
  return parts
}

/** Read the complete visible history for explicit copy/export and message lookup. */
export async function listSessionMessages(sessionId: string): Promise<MessageEntry[]> {
  const sid = String(sessionId || '').trim()
  if (!sid) throw new Error(i18n.global.t('chat.errors.sessionIdRequired'))
  const parts = new Map<number, AgenaPart>()
  const cursors = new Set<string>()
  let cursor = ''
  for (;;) {
    const params = new URLSearchParams({ limit: '500' })
    if (cursor) params.set('cursor', cursor)
    const page = await apiJson<AgenaSessionParts>(
      withInterfaceLocale(`${sessionApiPath(sid)}/parts?${params.toString()}`),
      { signal: AbortSignal.timeout(30_000) },
    )
    for (const part of page.parts) parts.set(part.part_id, part)
    if (!page.page?.has_more) break
    const next = typeof page.page.next_cursor === 'string' ? page.page.next_cursor.trim() : ''
    if (!next || cursors.has(next)) throw new Error(i18n.global.t('chat.errors.historyPaginationStalled'))
    cursors.add(next)
    cursor = next
  }
  const ordered = [...parts.values()].sort(
    (a, b) => (a.created_at_ms ?? 0) - (b.created_at_ms ?? 0) || a.part_id - b.part_id,
  )
  return entriesFromParts(sid, ordered)
}

/** GET /api/v1/sessions/{id}/transcript/runs/{run_id} — one expansion chunk. */
export async function listTranscriptRunParts(
  sessionId: string,
  runId: number,
  limit: number,
  cursor?: string | null,
): Promise<MessageListResponse> {
  const sid = String(sessionId || '').trim()
  if (!sid || !Number.isFinite(runId)) return { entries: [], hasMore: false, nextCursor: null }
  const params = new URLSearchParams()
  params.set('limit', String(Math.max(1, Math.min(1024, Math.floor(limit || 5)))))
  if (typeof cursor === 'string' && cursor.trim()) params.set('cursor', cursor.trim())
  const parts = await apiJson<AgenaSessionParts>(
    withInterfaceLocale(
      `${sessionApiPath(sid)}/parts?run_ids=${encodeURIComponent(String(runId))}&${params.toString()}`,
    ),
    { signal: AbortSignal.timeout(30_000) },
  )
  return {
    entries: entriesFromParts(sid, parts.parts as unknown as JsonValue[], [], [runId]),
    hasMore: Boolean(parts.page?.has_more),
    nextCursor: parts.page?.next_cursor ?? null,
  }
}

/** GET /api/v1/sessions/{id}/transcript/folds — one expansion chunk. */
export async function listTranscriptFoldParts(
  sessionId: string,
  runIds: number[],
  limit: number,
  cursor?: string | null,
): Promise<MessageListResponse> {
  const sid = String(sessionId || '').trim()
  const ids = runIds.filter((runId) => Number.isFinite(runId))
  if (!sid || !ids.length) return { entries: [], hasMore: false, nextCursor: null }
  const params = new URLSearchParams()
  params.set('limit', String(Math.max(1, Math.min(1024, Math.floor(limit || 5)))))
  if (typeof cursor === 'string' && cursor.trim()) params.set('cursor', cursor.trim())
  const parts = await apiJson<AgenaSessionParts>(
    withInterfaceLocale(
      `${sessionApiPath(sid)}/parts?run_ids=${encodeURIComponent(ids.join(','))}&${params.toString()}`,
    ),
    { signal: AbortSignal.timeout(30_000) },
  )
  return {
    entries: entriesFromParts(sid, parts.parts as unknown as JsonValue[], [], ids),
    hasMore: Boolean(parts.page?.has_more),
    nextCursor: parts.page?.next_cursor ?? null,
  }
}

export type SendMessagePayload = RunOptionsPayload & {
  document: JsonValue[]
}

export function buildMessageRequestBody(payload: SendMessagePayload): JsonObject {
  return {
    ...buildRunRequestBody(payload),
    document: Array.isArray(payload.document) ? payload.document : [],
  }
}

/** POST /api/v1/sessions/{id}/messages — submit a composer document + run options. */
export async function sendMessage(sessionId: string, payload: SendMessagePayload): Promise<AgenaExecutionState | null> {
  const scope = sessionRoutingScope()
  const state = await apiJson<AgenaExecutionState>(`${sessionApiPath(sessionId)}/messages`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(buildMessageRequestBody(payload)),
  })
  toSession(state?.session, scope)
  reconcileSessionMutation(sessionId, 'execution', scope)
  return state
}

/** POST /api/v1/sessions/{id}/steer — inject mid-run steering input into a native session. */
export async function steerSession(sessionId: string, document: JsonValue[]): Promise<AgenaExecutionState> {
  const scope = sessionRoutingScope()
  const state = await apiJson<AgenaExecutionState>(`${sessionApiPath(sessionId)}/steer`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ document: Array.isArray(document) ? document : [] }),
  })
  reconcileSessionMutation(sessionId, 'execution', scope)
  return state
}

/** PUT /selection: empty objects restore inheritance; empty modes clear one override. */
export function buildSessionSelectionRequest(options: RunOptionsPayload): JsonObject {
  const body = buildRunRequestBody(options)
  // Empty modes deliberately clear one saved override while keeping the other
  // fields. Message requests continue to omit empty display values.
  for (const key of ['thinking_mode', 'speed_mode', 'verbosity'] as const) {
    if (typeof options[key] === 'string' && !options[key]!.trim()) body[key] = ''
  }
  return body
}

export async function setSessionSelection(sessionId: string, options: RunOptionsPayload): Promise<AgenaExecutionState> {
  const scope = sessionRoutingScope()
  const state = await apiJson<AgenaExecutionState>(`${sessionApiPath(sessionId)}/selection`, {
    method: 'PUT',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(buildSessionSelectionRequest(options)),
  })
  toSession(state.session, scope)
  reconcileSessionMutation(sessionId, 'execution', scope)
  return state
}

/** PUT /api/v1/sessions/{id}/permission — update the session policy. */
export async function setSessionPermission(sessionId: string, permission: JsonValue): Promise<AgenaExecutionState> {
  return updateSessionPermission(sessionId, { permission })
}

export async function setSessionPermissionProfile(
  sessionId: string,
  profile: string | null,
): Promise<AgenaExecutionState> {
  return updateSessionPermission(sessionId, { permission_profile: profile })
}

async function updateSessionPermission(sessionId: string, update: JsonObject): Promise<AgenaExecutionState> {
  const scope = sessionRoutingScope()
  const state = await apiJson<AgenaExecutionState>(`${sessionApiPath(sessionId)}/permission`, {
    method: 'PUT',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(update),
  })
  toSession(state.session, scope)
  reconcileSessionMutation(sessionId, 'execution', scope)
  return state
}

/** POST /api/v1/sessions/{id}/continue — resume a paused/interrupted run. */
export async function continueSession(sessionId: string, options?: RunOptionsPayload): Promise<AgenaExecutionState> {
  const scope = sessionRoutingScope()
  const body = buildRunRequestBody(options)
  const state = await apiJson<AgenaExecutionState>(`${sessionApiPath(sessionId)}/continue`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(body),
  })
  toSession(state.session, scope)
  reconcileSessionMutation(sessionId, 'execution', scope)
  return state
}

/** POST /api/v1/sessions/{id}/compact — context compaction. */
export async function compactSession(sessionId: string, options?: RunOptionsPayload): Promise<AgenaExecutionState> {
  const scope = sessionRoutingScope()
  const body = buildRunRequestBody(options)
  const state = await apiJson<AgenaExecutionState>(`${sessionApiPath(sessionId)}/compact`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(body),
  })
  toSession(state.session, scope)
  reconcileSessionMutation(sessionId, 'execution', scope)
  return state
}

export type QueuedMessageEdit = {
  execution_id: string
  message_id: number
  revision: number
  document: JsonValue
}

export function getQueuedMessageForEdit(sessionId: string, executionId: string): Promise<QueuedMessageEdit> {
  return apiJson(`${sessionApiPath(sessionId)}/queue/${encodeURIComponent(executionId)}`)
}

export async function editQueuedMessage(
  sessionId: string,
  executionId: string,
  revision: number,
  document: JsonValue,
): Promise<AgenaExecutionState> {
  const scope = sessionRoutingScope()
  const state = await apiJson<AgenaExecutionState>(
    `${sessionApiPath(sessionId)}/queue/${encodeURIComponent(executionId)}`,
    {
      method: 'PUT',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ request_id: crypto.randomUUID(), expected_revision: revision, document }),
    },
  )
  reconcileSessionMutation(sessionId, 'execution', scope)
  return state
}

export async function deleteQueuedMessage(sessionId: string, executionId: string): Promise<AgenaExecutionState> {
  const scope = sessionRoutingScope()
  const state = await apiJson<AgenaExecutionState>(
    `${sessionApiPath(sessionId)}/queue/${encodeURIComponent(executionId)}`,
    {
      method: 'DELETE',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ request_id: crypto.randomUUID() }),
    },
  )
  reconcileSessionMutation(sessionId, 'execution', scope)
  return state
}

/** POST /api/v1/{acp/}sessions/{id}/queue/{execution_id}/steer — steer active run immediately with a queued message. */
export async function steerQueuedMessage(sessionId: string, executionId: string): Promise<AgenaExecutionState> {
  const scope = sessionRoutingScope()
  const state = await apiJson<AgenaExecutionState>(
    `${sessionApiPath(sessionId)}/queue/${encodeURIComponent(executionId)}/steer`,
    {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ request_id: crypto.randomUUID() }),
    },
  )
  reconcileSessionMutation(sessionId, 'execution', scope)
  return state
}

/** Conditional backend queue mutations; clients never dispatch pending items. */

export async function updateMessageQueue(
  sessionId: string,
  action: 'pause' | 'resume' | 'clear',
): Promise<AgenaExecutionState> {
  const scope = sessionRoutingScope()
  const state = await apiJson<AgenaExecutionState>(
    `${sessionApiPath(sessionId)}/queue/${action === 'clear' ? 'clear' : 'pause'}`,
    {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(action === 'clear' ? { request_id: crypto.randomUUID() } : { paused: action === 'pause' }),
    },
  )
  reconcileSessionMutation(sessionId, 'execution', scope)
  return state
}

/** POST /api/v1/sessions/{id}/cancel — abort an active execution. */
export async function cancelSession(sessionId: string, executionId?: string | null): Promise<CancellationOutcome> {
  const scope = sessionRoutingScope()
  const response = await apiJson<JsonValue>(`${sessionApiPath(sessionId)}/cancel`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ execution_id: executionId || null }),
  })
  const body = asRecord(response)
  reconcileSessionMutation(sessionId, 'execution', scope)
  const rawResult = str(body.result)
  const result: CancellationResult =
    rawResult === 'already_terminal' ||
    rawResult === 'not_found' ||
    rawResult === 'execution_mismatch' ||
    rawResult === 'cancellation_requested'
      ? rawResult
      : 'not_found'
  return {
    result,
    ...(Object.prototype.hasOwnProperty.call(body, 'restored_user_message')
      ? { restored_user_message: body.restored_user_message }
      : {}),
    ...(Object.prototype.hasOwnProperty.call(body, 'restored_user_run_id')
      ? {
          restored_user_run_id:
            typeof body.restored_user_run_id === 'number' && Number.isFinite(body.restored_user_run_id)
              ? body.restored_user_run_id
              : null,
        }
      : {}),
  }
}

/** `fork` keeps the source session and creates a branch; `in_place` truncates it. */
export type RewindMode = 'fork' | 'in_place'

export type SessionCheckpointSummary = {
  entry_id: number
  tree_oid: string
  created_at_ms: number
  workspace_root: string
}

export type SessionCheckpointListResponse = {
  checkpoints: SessionCheckpointSummary[]
}

export type SessionCheckpointDiffResponse = {
  entry_id: number
  tree_oid: string
  files_changed: number
  insertions: number
  deletions: number
  diff: string
  truncated: boolean
}

/** GET /api/v1/sessions/{id}/checkpoints — list captured workspace file checkpoints. */
export async function fetchSessionCheckpoints(
  sessionId: string,
  signal?: AbortSignal,
): Promise<SessionCheckpointSummary[]> {
  const response = await apiJson<SessionCheckpointListResponse>(`${sessionApiPath(sessionId)}/checkpoints`, {
    signal,
  })
  return Array.isArray(response?.checkpoints) ? response.checkpoints : []
}

/** GET /api/v1/sessions/{id}/checkpoints/{entry_id}/diff — preview file changes since a checkpoint. */
export async function fetchSessionCheckpointDiff(
  sessionId: string,
  entryId: number,
  signal?: AbortSignal,
): Promise<SessionCheckpointDiffResponse> {
  return apiJson<SessionCheckpointDiffResponse>(
    `${sessionApiPath(sessionId)}/checkpoints/${encodeURIComponent(String(entryId))}/diff`,
    { signal },
  )
}

/** POST /api/v1/sessions/{id}/rewind — retract a user message and its successors. */
export async function rewindSession(
  sessionId: string,
  atMessageId: number,
  mode: RewindMode = 'fork',
  restoreFiles = false,
): Promise<AgenaExecutionState> {
  if (!Number.isSafeInteger(atMessageId) || atMessageId <= 0)
    throw new Error(i18n.global.t('chat.errors.userMessageIdRequired'))
  const scope = sessionRoutingScope()
  const created = await apiJson<AgenaExecutionState>(`${sessionApiPath(sessionId)}/rewind`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({
      at_message_id: atMessageId,
      mode,
      ...(restoreFiles ? { restore_files: true } : {}),
    }),
  })
  const session = toSession(created.session, scope)
  if (!session) throw new Error(i18n.global.t('chat.errors.rewoundSessionMissing'))
  reconcileSessionMutation(session.id, mode === 'in_place' ? 'execution' : 'created', scope)
  return created
}

/** POST /api/v1/sessions/{id}/fork — clone history into a child session. */
export async function forkSession(
  sessionId: string,
  opts?: { at_message_id?: number; title?: string; conversation_mode?: 'side' },
): Promise<AgenaExecutionState> {
  const scope = sessionRoutingScope()
  const body: JsonValue = {}
  if (opts?.at_message_id !== undefined) {
    if (!Number.isSafeInteger(opts.at_message_id) || opts.at_message_id <= 0) {
      throw new Error(i18n.global.t('chat.errors.messageIdRequired'))
    }
    ;(body as JsonObject).at_message_id = opts.at_message_id
  }
  if (opts?.conversation_mode) (body as JsonObject).conversation_mode = opts.conversation_mode
  const title = typeof opts?.title === 'string' ? opts.title.trim() : ''
  if (title) (body as JsonObject).title = title
  const created = await apiJson<AgenaExecutionState>(`${sessionApiPath(sessionId)}/fork`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(body),
  })
  const session = toSession(created.session, scope)
  if (!session) throw new Error(i18n.global.t('chat.errors.forkedSessionMissing'))
  reconcileSessionMutation(session.id, 'created', scope)
  return created
}

// --- interactive replies ---------------------------------------------------

/** POST /api/v1/sessions/{id}/permission-replies */
export async function replyPermission(
  sessionId: string,
  requestId: string,
  reply: 'once' | 'always' | 'reject' | 'reject_always',
  message?: string,
): Promise<AgenaExecutionState> {
  const scope = sessionRoutingScope()
  const kind =
    reply === 'once'
      ? 'allow_once'
      : reply === 'always'
        ? 'allow_always'
        : reply === 'reject_always'
          ? 'deny_always'
          : 'deny_once'
  const replyBody: JsonValue = { request_id: requestId, kind }
  if (typeof message === 'string' && message.trim()) {
    ;(replyBody as JsonObject).reason = message.trim()
  }
  const state = await apiJson<AgenaExecutionState>(
    `${sessionApiPath(sessionId)}/permission-replies`,
    {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ reply: replyBody }),
    },
  )
  toSession(state.session, scope)
  reconcileSessionMutation(sessionId, 'execution', scope)
  return state
}

/** POST /api/v1/sessions/{id}/user-input-replies */
export async function replyQuestion(
  sessionId: string,
  requestId: string,
  answers: Record<string, string[]>,
): Promise<AgenaExecutionState> {
  const scope = sessionRoutingScope()
  const replyBody: JsonValue = { request_id: requestId, kind: 'submit', answers }
  const state = await apiJson<AgenaExecutionState>(
    `${sessionApiPath(sessionId)}/user-input-replies`,
    {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ reply: replyBody }),
    },
  )
  toSession(state.session, scope)
  reconcileSessionMutation(sessionId, 'execution', scope)
  return state
}

/** POST /api/v1/sessions/{id}/user-input-replies — cancel a question. */
export async function rejectQuestion(sessionId: string, requestId: string): Promise<AgenaExecutionState> {
  const scope = sessionRoutingScope()
  const replyBody: JsonValue = { request_id: requestId, kind: 'cancel' }
  const state = await apiJson<AgenaExecutionState>(
    `${sessionApiPath(sessionId)}/user-input-replies`,
    {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ reply: replyBody }),
    },
  )
  toSession(state.session, scope)
  reconcileSessionMutation(sessionId, 'execution', scope)
  return state
}

/** POST /api/v1/sessions/{id}/interactive/{request_id}/present — presentation ack. */
export function interactivePresentationPath(sessionId: string, requestId: string): string {
  return `${sessionApiPath(sessionId)}/interactive/${encodeURIComponent(requestId)}/present`
}

export async function presentInteractiveRequest(
  sessionId: string,
  requestId: string,
): Promise<AgenaExecutionState | null> {
  const scope = sessionRoutingScope()
  try {
    const state = await apiJson<AgenaExecutionState>(interactivePresentationPath(sessionId, requestId), {
      method: 'POST',
    })
    toSession(state.session, scope)
    reconcileSessionMutation(sessionId, 'execution', scope)
    return state
  } catch {
    // Best-effort; presentation ack is advisory.
    return null
  }
}

// --- session execution status ----------------------------------------------

/** Execution status derived from GET /state. */
export async function getSessionExecutionStatus(
  sessionId: string,
  force = false,
  forceFresh = false,
): Promise<SessionExecutionStatus | null> {
  const sid = String(sessionId || '').trim()
  if (!sid) return null
  const { value: raw, observation } = await conditionalJsonObserved<AgenaExecutionState>(
    `session:${sid}:state`,
    `${sessionApiPath(sid)}/state?include_parts=false`,
    { signal: AbortSignal.timeout(30_000) },
    force,
    undefined,
    forceFresh,
  )
  const state = {
    ...raw,
    session: {
      ...raw.session,
      state: normalizeSessionState(raw.session?.state),
    },
  }
  const s = normalizeSessionState(state.session?.state)
  return {
    controlVersion: state.latest_event_seq ?? undefined,
    session: toSession(state.session, observation.scope)!,
    state: s,
    execution: state.execution,
    usage: state.usage,
    parts: state.parts || [],
    queuedMessages: raw.queued_messages || [],
    queuePaused: Boolean(raw.queue_paused),
    observation,
  }
}

// Re-export normalization helpers for other modules.
export { entriesFromParts }

// Shared normalizeSessionDiffPayload / SessionFileDiff types were removed:
// agena has no per-session diff endpoint. (See MISSING endpoints in report.)
