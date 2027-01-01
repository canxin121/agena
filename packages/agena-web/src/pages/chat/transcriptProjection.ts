import { expandInlineReferences, mergeInlineReferences } from '@/features/inlineUi/references'
import { computed, shallowRef, type ComputedRef, type ShallowRef } from 'vue'
import type {
  MessageLike,
  MessagePartLike,
  MessageRenderBlock,
  RenderBlock,
  TranscriptDisplayPart,
  TranscriptPartKind,
} from '@/components/chat/messageList.types'
import {
  isKnownRunState,
  isRunCancelled,
  isRunFailureState,
  isRunInFlight,
  normalizeRunState,
} from '../../lib/chatRunState'
import { attachmentLabelFromRecord } from '../../lib/attachmentLabels'
import { toolInputRecord } from '../../lib/toolInput'
import { publicUserProblem } from '../../lib/toolFailures'
import { hasToolAttachmentOutput } from '../../lib/toolAttachments'
import type { JsonValue } from '@/types/json'
import { pendingPartInteractions } from '../../lib/interactiveRequests'
import { conversationMessages, sameAssistantReply } from './conversationMessages'
import { isSkillReferenceType } from './skillReferences'

type JsonRecord = Record<string, JsonValue>

export type TranscriptProjectionLabels = {
  /**
   * Title for an attachment row whose part carries no runtime presentation
   * title. The TUI localizes the same row from its own catalogue
   * (`message-input-activity-attachment`), so the transcript must never keep
   * a hardcoded English label for something the user just attached.
   */
  attachment?: string
  /** Fallback titles for rows whose part carries no runtime presentation. */
  operation?: string
  skill?: string
  error?: string
  notice?: string
  agentMessage?: string
  compaction?: string
  compactionUnchanged?: string
  compactionTokens?: (before: number, after: number) => string
  contextCleared?: string
  contextClearedSummary?: string
  answer?: string
  reasoning?: string
  textSegment?: string
  responseRunning?: string
  responseCompleted?: string
  responseCancelled?: string
  responseFailed?: string
  runFailed?: string
}

export function transcriptProjectionLabels(
  t: (key: string, values?: Record<string, number>) => string,
): TranscriptProjectionLabels {
  return {
    attachment: String(t('chat.attachments.rowTitle')),
    operation: String(t('chat.partTitles.operation')),
    skill: String(t('chat.skills.title')),
    error: String(t('chat.partTitles.error')),
    notice: String(t('chat.partTitles.notice')),
    agentMessage: String(t('chat.partTitles.agentMessage')),
    compaction: String(t('chat.partTitles.compaction')),
    compactionUnchanged: String(t('chat.partTitles.compactionUnchanged')),
    compactionTokens: (before: number, after: number) =>
      String(t('chat.partTitles.compactionTokens', { before, after })),
    contextCleared: String(t('chat.partTitles.contextCleared')),
    contextClearedSummary: String(t('chat.partTitles.contextClearedSummary')),
    answer: String(t('chat.partTitles.answer')),
    reasoning: String(t('chat.partTitles.reasoning')),
    textSegment: String(t('chat.partTitles.textSegment')),
    responseRunning: String(t('chat.partTitles.responseRunning')),
    responseCompleted: String(t('chat.partTitles.responseCompleted')),
    responseCancelled: String(t('chat.partTitles.responseCancelled')),
    responseFailed: String(t('chat.partTitles.responseFailed')),
    runFailed: String(t('chat.partTitles.runFailed')),
  }
}

export type TranscriptProjectionOptions = {
  showReasoning: boolean
  labels?: TranscriptProjectionLabels
}

function isRecord(value: unknown): value is JsonRecord {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function record(value: unknown): JsonRecord {
  return isRecord(value) ? value : {}
}

function text(value: unknown): string {
  return typeof value === 'string' ? value.trim() : ''
}

function rawText(value: unknown): string {
  return typeof value === 'string' ? value : ''
}

function firstText(source: JsonRecord, keys: readonly string[]): string {
  for (const key of keys) {
    const candidate = text(source[key])
    if (candidate) return candidate
  }
  return ''
}

function fragmentText(source: JsonRecord, key: string): string {
  const value = source[key]
  if (!Array.isArray(value)) return ''
  return value.filter((item): item is string => typeof item === 'string').join('')
}

function compactJson(value: unknown): string {
  try {
    return JSON.stringify(value)
  } catch {
    return String(value ?? '')
  }
}

function prettyJson(value: unknown): string {
  try {
    return JSON.stringify(value, null, 2)
  } catch {
    return String(value ?? '')
  }
}

export function compareTranscriptIds(left: string, right: string): number {
  if (/^\d+$/.test(left) && /^\d+$/.test(right)) {
    const a = BigInt(left)
    const b = BigInt(right)
    return a < b ? -1 : a > b ? 1 : 0
  }
  return left.localeCompare(right)
}

function compareTranscriptParts(left: MessagePartLike, right: MessagePartLike): number {
  const leftCreated = left.createdAt ?? left.time?.start
  const rightCreated = right.createdAt ?? right.time?.start
  if (typeof leftCreated === 'number' && typeof rightCreated === 'number' && leftCreated !== rightCreated) {
    return leftCreated - rightCreated
  }
  // A projected failure has a synthetic id outside the entry-id sequence.
  // At a timestamp tie, keep the earlier attempt's error before its successor.
  if (typeof left.runId === 'number' && typeof right.runId === 'number' && left.runId !== right.runId) {
    return left.runId - right.runId
  }
  return compareTranscriptIds(String(left.id || ''), String(right.id || ''))
}

export function durablePartKind(part: MessagePartLike): string {
  return text(part.agenaKind).toLowerCase() || 'unknown'
}

export function durablePartContent(part: MessagePartLike): JsonRecord {
  return record(part.agenaContent)
}

export function transcriptPartText(part: MessagePartLike): string {
  const kind = durablePartKind(part)
  const content = durablePartContent(part)
  if (kind === 'text' || kind === 'paste_ref') {
    return rawText(part.text) || rawText(content.text)
  }
  if (kind === 'think') {
    return rawText(part.text) || fragmentText(content, 'summary') || fragmentText(content, 'raw')
  }
  if (kind === 'compaction') {
    return (
      firstText(record(record(content.checkpoint).content), ['summary']) ||
      firstText(content, ['summary', 'detail']) ||
      text(part.agenaSummary) ||
      rawText(part.text)
    )
  }
  if (kind === 'error') {
    const problem = record(content.problem)
    const user = record(problem.user)
    return firstText(user, ['fallback'])
  }
  return rawText(part.text)
}

function operationTitle(part: MessagePartLike, labels?: TranscriptProjectionLabels): string {
  const content = durablePartContent(part)
  return (
    firstText(record(part.agenaPresentation), ['title']) ||
    firstText(content, ['name']) ||
    text(part.tool) ||
    text(labels?.operation) ||
    'Operation'
  )
}

function operationSummary(part: MessagePartLike): string {
  const presentation = record(part.agenaPresentation)
  // A projected empty summary is intentional when the title/body already
  // contains that text. Do not revive the older stored summary in its place.
  if (typeof presentation.summary === 'string') return text(presentation.summary)
  return text(part.agenaSummary) || firstText(record(part.state), ['title'])
}

function operationCopyText(part: MessagePartLike): string {
  const content = durablePartContent(part)
  const presentation = record(part.agenaPresentation)
  const input = toolInputRecord(content.input)
  const blocks = Array.isArray(presentation.blocks) ? presentation.blocks : []
  const output = firstText(presentation, ['summary']) || (blocks.length ? prettyJson(blocks) : '')
  const sections = [operationTitle(part)]
  if (Object.keys(input).length) sections.push(`Input\n${prettyJson(input)}`)
  if (output) sections.push(`Output\n${output}`)
  return sections.join('\n\n')
}

function attachmentLabels(part: MessagePartLike): string[] {
  const attachments = durablePartContent(part).attachments
  return Array.isArray(attachments) ? attachments.map(attachmentLabelFromRecord).filter(Boolean) : []
}

/**
 * A user message keeps its submitted text intact.
 *
 * Inline attachments are submitted as their own parts and the text already
 * carries one placeholder per attachment, so the transcript shows those parts
 * together above that text (the placement the TUI gives input activities)
 * instead of splitting the text again. Attachments keep their submitted order,
 * and a message without attachments is returned unchanged.
 */
export function userInputOrder(parts: TranscriptDisplayPart[]): TranscriptDisplayPart[] {
  const attachments = parts.filter((part) => part.kind === 'resource')
  if (attachments.length === 0) return parts
  return [...attachments, ...parts.filter((part) => part.kind !== 'resource')]
}

function skillLabels(part: MessagePartLike): string[] {
  const content = durablePartContent(part)
  const skills = content.skills ?? content.commands
  return Array.isArray(skills) ? skills.map((value) => text(record(value).name)).filter(Boolean) : []
}

function noticeTitle(part: MessagePartLike, labels?: TranscriptProjectionLabels): string {
  const kind = durablePartKind(part)
  const content = durablePartContent(part)
  if (kind === 'system_notification') {
    const operationKind = firstText(content, ['operation_kind']) || 'background'
    const operationId = firstText(content, ['operation_id'])
    if (operationKind === 'agent_message') {
      const title = text(labels?.agentMessage) || 'Agent message'
      const sender = firstText(content, ['sender_name']) || (operationId ? `#${operationId}` : '')
      return sender ? `${title} · ${sender}` : title
    }
    return operationId ? `${operationKind}:${operationId}` : operationKind
  }
  if (kind === 'context_cleared') {
    return text(labels?.contextCleared) || 'Context cleared'
  }
  return (
    firstText(content, ['title', 'hook', 'kind']) ||
    (kind === 'compaction' ? text(labels?.compaction) || 'Compaction' : text(labels?.notice) || 'Notice')
  )
}

function noticeSummary(part: MessagePartLike, labels?: TranscriptProjectionLabels): string {
  const content = durablePartContent(part)
  if (durablePartKind(part) === 'compaction') return transcriptPartText(part)
  if (durablePartKind(part) === 'context_cleared') {
    return text(labels?.contextClearedSummary) || 'Earlier turns stay readable but are no longer sent to the model.'
  }
  return firstText(content, ['summary', 'body', 'message', 'detail']) || text(part.agenaSummary)
}

export function partHasPendingInteraction(part: MessagePartLike): boolean {
  return pendingPartInteractions(part).length > 0
}

export function partPendingInteractionRequestIds(part: MessagePartLike): string[] {
  return pendingPartInteractions(part).map((request) => request.requestId)
}

export function partHasInteraction(part: MessagePartLike): boolean {
  if (durablePartKind(part) !== 'tool_call') return false
  const content = durablePartContent(part)
  const requests = record(content.user_input).requests
  const permissions = record(content.authorization).permissions
  if (Array.isArray(requests) && requests.length) return true
  if (Array.isArray(permissions) && permissions.length) return true
  const resources = Array.isArray(content.resources) ? content.resources : []
  if (resources.some((resource) => record(resource).kind === 'terminal')) return true
  const blocks = record(part.agenaPresentation).blocks
  return Array.isArray(blocks) && blocks.some((block) => record(record(block).resource).kind === 'terminal')
}

function classifyPart(part: MessagePartLike, answerPartId: string | null, assistant: boolean): TranscriptPartKind {
  const kind = durablePartKind(part)
  if (kind === 'text') {
    if (!assistant) return 'text'
    return String(part.id || '') === answerPartId ? 'answer' : 'text_segment'
  }
  if (kind === 'paste_ref') return 'text'
  if (kind === 'think') return 'reasoning'
  if (kind === 'tool_call') return 'operation'
  if (kind === 'file_ref') return 'resource'
  if (kind === 'skill_ref') return 'skill'
  if (kind === 'notice' || kind === 'hook' || kind === 'system_notification') return 'notice'
  if (kind === 'compaction') return 'compaction'
  // A cleared context is its own row: it is not a summary and must not be
  // presented as one.
  if (kind === 'context_cleared') return 'context_cleared'
  if (kind === 'assistant_reply_lifecycle') return 'lifecycle'
  if (kind === 'error') return 'error'
  return 'unknown'
}

/// The label a row shows is the one its part carries; the derived label is
/// only the fallback. Copy/jump text must use the same value or it would
/// disagree with the visible transcript.
function shownTitle(_part: MessagePartLike, presented: string, derived: string): string {
  return presented || derived
}

function shownSummary(_part: MessagePartLike, presented: string, derived: string): string {
  return presented || derived
}

function displayFields(
  part: MessagePartLike,
  kind: TranscriptPartKind,
  presentationLabels?: TranscriptProjectionLabels,
): Pick<TranscriptDisplayPart, 'title' | 'summary' | 'copyText'> {
  // Presentation is part metadata: when the runtime already projects a
  // human title/summary for this part, that wins over the client default.
  const presented = record(part.agenaPresentation)
  const presentedTitle = firstText(presented, ['title'])
  const presentedSummary = firstText(presented, ['summary'])
  if (kind === 'text' || kind === 'answer' || kind === 'text_segment' || kind === 'reasoning') {
    const body = transcriptPartText(part)
    // Start at the first non-whitespace character. A leading greedy line
    // matcher backtracks quadratically for a long whitespace-only response.
    const firstLine = body.match(/\S[^\r\n]*/)?.[0].trim()
    return {
      title:
        presentedTitle ||
        (kind === 'answer'
          ? text(presentationLabels?.answer) || 'Answer'
          : kind === 'reasoning'
            ? text(presentationLabels?.reasoning) || 'thinking'
            : kind === 'text_segment'
              ? text(presentationLabels?.textSegment) || 'Text'
              : ''),
      summary: presentedSummary || firstLine || '',
      copyText:
        kind !== 'reasoning' && (text(part.agenaRole) || 'assistant') === 'assistant'
          ? expandInlineReferences(body, mergeInlineReferences(null, part.agenaInlineUi) || {})
          : body,
    }
  }
  if (kind === 'operation') {
    return { title: operationTitle(part, presentationLabels), summary: operationSummary(part), copyText: '' }
  }
  if (kind === 'resource') {
    const labels = attachmentLabels(part)
    return {
      title: presentedTitle || text(presentationLabels?.attachment) || 'Attachment',
      summary: presentedSummary || labels.join(', '),
      copyText: labels.join('\n'),
    }
  }
  if (kind === 'skill') {
    const labels = skillLabels(part)
    return {
      title: presentedTitle || text(presentationLabels?.skill) || 'Skill',
      summary: presentedSummary || labels.join(', '),
      copyText: labels.join('\n'),
    }
  }
  if (kind === 'lifecycle') {
    const state = normalizeRunState(text(part.partState) || firstText(durablePartContent(part), ['state']))
    const title = isRunInFlight(state)
      ? text(presentationLabels?.responseRunning) || 'Response running'
      : state === 'completed'
        ? text(presentationLabels?.responseCompleted) || 'Response completed'
        : isRunCancelled(state)
          ? text(presentationLabels?.responseCancelled) || 'Response cancelled'
          : isRunFailureState(state)
            ? text(presentationLabels?.responseFailed) || 'Response failed'
            : state
    return { title: presentedTitle || title, summary: presentedSummary || '', copyText: title }
  }
  if (kind === 'error') {
    const body = transcriptPartText(part) || text(presentationLabels?.runFailed) || 'The run failed.'
    const problem = publicUserProblem(durablePartContent(part).problem)
    return {
      title: presentedTitle || text(presentationLabels?.error) || 'Error',
      summary: presentedSummary || body,
      copyText: Object.keys(problem).length ? `${body}\n${prettyJson(problem)}` : body,
    }
  }
  if (kind === 'notice' || kind === 'compaction' || kind === 'context_cleared') {
    const title = shownTitle(part, presentedTitle, noticeTitle(part, presentationLabels))
    const content = durablePartContent(part)
    let summary =
      kind === 'compaction' && content.outcome === 'unchanged'
        ? text(presentationLabels?.compactionUnchanged) || 'Context is already compact; the existing history was kept.'
        : shownSummary(part, presentedSummary, noticeSummary(part, presentationLabels))
    const checkpoint = record(content.checkpoint)
    if (
      kind === 'compaction' &&
      !summary &&
      typeof checkpoint.before_tokens === 'number' &&
      typeof checkpoint.after_tokens === 'number'
    ) {
      summary =
        presentationLabels?.compactionTokens?.(checkpoint.before_tokens, checkpoint.after_tokens) ||
        `${checkpoint.before_tokens} → ${checkpoint.after_tokens} tokens`
    }
    const body = content.operation_kind === 'agent_message' ? rawText(content.detail) || rawText(content.body) : summary
    return { title, summary, copyText: [title, body || summary].filter(Boolean).join('\n') }
  }
  const content = durablePartContent(part)
  const body = transcriptPartText(part) || compactJson(content)
  return { title: durablePartKind(part), summary: body, copyText: body }
}

/** Project a standalone part through the shared transcript projection. */
export function projectLocalPart(
  source: MessagePartLike,
  role: string,
  labels?: TranscriptProjectionLabels,
): TranscriptDisplayPart {
  return projectPart(source, role, null, labels)
}

function projectPart(
  part: MessagePartLike,
  role: string,
  answerPartId: string | null,
  labels?: TranscriptProjectionLabels,
): TranscriptDisplayPart {
  const id = String(part.id || '')
  const kind = classifyPart(part, answerPartId, role === 'assistant')
  const fields = displayFields(part, kind, labels)
  const toggleable = !['text', 'lifecycle'].includes(kind)
  const result: TranscriptDisplayPart = {
    key: `part:${id || compactJson(part).slice(0, 48)}`,
    id,
    kind,
    status: text(part.partState),
    role: text(part.agenaRole) || role,
    source: part,
    ...fields,
    toggleable,
    defaultExpanded:
      kind === 'answer' ||
      kind === 'text' ||
      kind === 'resource' ||
      partHasInteraction(part) ||
      (kind === 'notice' &&
        ['external_agent_error', 'external_agent_message', 'external_agent_steer'].includes(
          text(durablePartContent(part).kind),
        )) ||
      (kind === 'operation' &&
        !isReadMediaOperation(part) &&
        hasToolAttachmentOutput(part.agenaContent, part.agenaPresentation)),
  }
  if (kind === 'operation') {
    const copy = computed(() => operationCopyText(part))
    Object.defineProperty(result, 'copyText', { enumerable: true, get: () => copy.value })
  }
  return result
}

function lifecyclePart(message: MessageLike, runIds: string[]): TranscriptDisplayPart | null {
  if (text(message.info.role) !== 'assistant') return null
  const state = text(message.info.runState) || text(message.info.finish)
  if (!state) return null

  // The reply id is the durable identity of this lifecycle row; run ids only
  // remain as a fallback for markers written before it was published.
  const id = text(message.info.replyId) || runIds.at(-1) || String(message.info.id || '')
  const source: MessagePartLike = {
    id: `lifecycle:${id}`,
    type: 'tool',
    partState: state,
    agenaKind: 'assistant_reply_lifecycle',
    agenaRole: 'assistant',
    agenaContent: {
      state,
      run_ids: runIds,
      run_content: message.info.runContent ?? null,
    },
  }
  return projectPart(source, 'assistant', null)
}

function runNeedsLifecycle(stateInput: string, displayParts: TranscriptDisplayPart[]): boolean {
  const state = normalizeRunState(stateInput)
  if (!isKnownRunState(state)) return false
  // A failed execution normally carries a synthesized durable error part.
  // Manager-level failures may have no round to project, so keep the generic
  // lifecycle line as the final fallback.
  if (isRunFailureState(state)) {
    return !displayParts.some((part) => part.kind === 'error')
  }
  return displayParts.length === 0 || (isRunCancelled(state) && !displayParts.some((part) => part.kind === 'error'))
}

function cloneMessage(message: MessageLike): MessageLike {
  return {
    info: { ...message.info },
    parts: [...(message.parts || [])],
    ...(message.folds ? { folds: [...message.folds] } : {}),
  }
}

export function foldAssistantMessages(messages: MessageLike[]): Array<{ message: MessageLike; runIds: string[] }> {
  const folded: Array<{ message: MessageLike; runIds: string[] }> = []
  for (const source of conversationMessages(messages)) {
    const message = cloneMessage(source)
    const id = String(message.info.id || '')
    const role = text(message.info.role)
    const previous = folded.at(-1)
    if (role === 'assistant' && previous && sameAssistantReply(previous.message, message)) {
      previous.message.parts.push(...message.parts)
      if (message.folds?.length) {
        previous.message.folds = [...(previous.message.folds || []), ...message.folds]
      }
      previous.runIds.push(id)

      // Compaction owns its status on its own part. Maintenance of the prompt
      // must never relabel the preceding answer as failed/running/cancelled.
      if (
        record(message.info.runContent).run_kind === 'compaction' &&
        record(previous.message.info.runContent).run_kind !== 'compaction'
      )
        continue

      // Adjacent assistant runs form one visual reply, but their lifecycle is
      // not cumulative. Keep the latest run marker's server-owned metadata
      // instead of promoting an older failure over a newer running/completed
      // run. The first id/created time remain the stable visual block anchor.
      const firstId = previous.message.info.id
      const firstCreated = previous.message.info.time?.created
      previous.message.info = {
        ...message.info,
        id: firstId || message.info.id,
        ...(message.info.time || firstCreated !== undefined
          ? {
              time: {
                ...message.info.time,
                ...(firstCreated !== undefined ? { created: firstCreated } : {}),
              },
            }
          : {}),
      }
      continue
    }
    folded.push({ message, runIds: id ? [id] : [] })
  }
  for (const entry of folded) {
    // Storage indexes use ids for lookup; visual order follows committed time.
    // Otherwise a historical synthetic error sorts after every retry's content.
    entry.message.parts.sort(compareTranscriptParts)
  }
  return folded
}

function finalAnswerPartId(role: string, parts: MessagePartLike[]): string | null {
  if (role !== 'assistant') return null
  for (let index = parts.length - 1; index >= 0; index -= 1) {
    const candidate = parts[index]
    // Once an operation is encountered, no preceding text can be the answer.
    if (candidate && durablePartKind(candidate) === 'tool_call') return null
    if (!candidate || durablePartKind(candidate) !== 'text') continue
    const resources = durablePartContent(candidate).resources
    if (!transcriptPartText(candidate).trim() && !(Array.isArray(resources) && resources.length)) continue
    return String(candidate.id || '') || null
  }
  return null
}

function expandComposerActivities(part: MessagePartLike): MessagePartLike[] {
  const document = durablePartContent(part).document
  if (!Array.isArray(document)) return expandTaskNotificationUserPart(part)
  const activities: MessagePartLike[] = []
  for (const node of document) {
    const activity = record(record(node).activity)
    const payload = record(activity.payload)
    const id = text(activity.id)
    if (!id) continue
    const base = { ...part, id, agenaRole: 'user' }
    if (payload.activity_type === 'resource') {
      const reference = record(payload.reference)
      const path = firstText(reference, ['path'])
      const url = firstText(reference, ['url', 'uri'])
      const source: JsonRecord = path
        ? { source: 'local_path', path }
        : url
          ? { source: 'url', url }
          : { source: 'file_id', file_id: reference.file_id ?? '' }
      const attachment: JsonRecord = {
        ...payload,
        mime: payload.media_type ?? '',
        filename: payload.name ?? '',
        source,
        sha256: reference.sha256 ?? null,
      }
      activities.push({
        ...base,
        type: 'file',
        agenaKind: 'file_ref',
        filename: text(payload.name),
        mime: text(payload.media_type),
        serverPath: path,
        url: url || path,
        agenaContent: { attachments: [attachment] },
      })
    } else if (isSkillReferenceType(payload.activity_type)) {
      activities.push({
        ...base,
        type: 'tool',
        agenaKind: 'skill_ref',
        agenaContent: { skills: [payload] },
      })
    } else if (payload.activity_type === 'text_artifact') {
      activities.push({
        ...base,
        type: 'text',
        agenaKind: 'paste_ref',
        text: rawText(payload.text),
        agenaContent: payload,
      })
    }
  }
  return [...activities, ...expandTaskNotificationUserPart(part)]
}

function isReadMediaOperation(part: MessagePartLike): boolean {
  const content = durablePartContent(part)
  const rawName = (
    firstText(content, ['name', 'tool', 'tool_name']) ||
    text(part.tool)
  ).toLowerCase()
  return (
    rawName === 'read_media' ||
    rawName === 'fs.read_media' ||
    rawName === 'agena.fs.read_media' ||
    rawName.endsWith('.read_media')
  )
}

const TASK_NOTIFICATION_WAKEUP_TRAILER =
  'Continue the task if follow-up action is needed based on this background event'

function parseTaskNotificationHeader(
  line: string,
): { operation_kind: string; operation_id: string; status: string; detail?: string } | null {
  const trimmed = line.trim()
  if (!trimmed.startsWith('[')) return null
  const closeBracket = trimmed.indexOf(']')
  if (closeBracket <= 1) return null
  const bracketInner = trimmed.slice(1, closeBracket)
  const afterBracket = trimmed.slice(closeBracket + 1).trim()
  let detail: string | undefined
  if (afterBracket) {
    if (!afterBracket.startsWith('(') || !afterBracket.endsWith(')')) return null
    const inner = afterBracket.slice(1, -1).trim()
    if (inner) detail = inner
  }
  const sep = bracketInner.indexOf('| status:')
  if (sep < 0) return null
  const leftParts = bracketInner.slice(0, sep).trim().split(/\s+/).filter(Boolean)
  const status = bracketInner.slice(sep + '| status:'.length).trim()
  if (leftParts.length !== 2 || !status) return null
  return {
    operation_kind: leftParts[0]!,
    operation_id: leftParts[1]!,
    status,
    ...(detail ? { detail } : {}),
  }
}

function parseTaskNotificationWakeup(raw: string): JsonRecord[] | null {
  const trimmed = raw.trim()
  if (!trimmed.startsWith('<task_notification>')) return null
  const closeIdx = trimmed.indexOf('</task_notification>')
  if (closeIdx < 0) return null
  const inner = trimmed.slice('<task_notification>'.length, closeIdx)
  const after = trimmed.slice(closeIdx + '</task_notification>'.length).trim()
  if (after && !after.startsWith(TASK_NOTIFICATION_WAKEUP_TRAILER)) return null

  const items: JsonRecord[] = []
  let current: {
    header: { operation_kind: string; operation_id: string; status: string; detail?: string }
    lines: string[]
  } | null = null
  const flush = () => {
    if (!current) return
    const body = current.lines.join('\n').trim()
    const firstLine =
      body
        .split('\n')
        .map((line) => line.trim())
        .find(Boolean) || ''
    const summary =
      firstLine || `${current.header.operation_kind}:${current.header.operation_id} (${current.header.status})`
    items.push({
      ...current.header,
      summary,
      body,
    })
    current = null
  }
  for (const line of inner.split('\n')) {
    const header = parseTaskNotificationHeader(line)
    if (header) {
      flush()
      current = { header, lines: [] }
    } else if (current) {
      current.lines.push(line)
    } else if (line.trim()) {
      return null
    }
  }
  flush()
  return items.length > 0 ? items : null
}

function expandTaskNotificationUserPart(part: MessagePartLike): MessagePartLike[] {
  if (durablePartKind(part) !== 'text') return [part]
  const raw = transcriptPartText(part)
  const notifications = parseTaskNotificationWakeup(raw)
  if (!notifications) return [part]
  return notifications.map((content, idx) => ({
    ...part,
    id: notifications.length > 1 ? `${String(part.id || 'task-notif')}:${idx}` : part.id,
    type: 'tool',
    agenaKind: 'system_notification',
    agenaRole: 'assistant',
    agenaSummary: text(content.summary),
    agenaContent: content,
  }))
}

// Earlier versions persisted routine hook observations as transcript parts.
// Keep them in history, but do not render empty successful dispatch notices.
// Explicit decisions, continuations, and failures still appear.
function isRoutineHookPart(part: MessagePartLike): boolean {
  if (durablePartKind(part) !== 'hook') return false
  const content = durablePartContent(part)
  if (firstText(content, ['detail', 'message'])) return false

  const status = text(content.status).toLowerCase()
  if (status === 'failed' || status === 'timed_out') return false
  if (status === 'applied' || status === 'skipped') return true

  // Older hook part resources did not expose the status field.
  const hook = text(content.hook)
  const summary = firstText(content, ['summary']) || text(part.agenaSummary)
  return summary === `${hook} hook ran` || summary === `${hook} hook notified`
}

export function projectTranscriptBlocks(
  messages: MessageLike[],
  options: TranscriptProjectionOptions = { showReasoning: true },
  project: typeof projectPart = projectPart,
): RenderBlock[] {
  return foldAssistantMessages(messages || []).map(({ message, runIds }, messageIndex): MessageRenderBlock => {
    const role = text(message.info.role) || 'assistant'
    const ordered = role === 'user' ? message.parts.flatMap(expandComposerActivities) : message.parts
    const answerId = finalAnswerPartId(role, ordered)
    const displayParts = ordered
      .filter((part) => !isRoutineHookPart(part))
      .map((part) => project(part, role, answerId, options.labels))
      .filter((part) => {
        if (part.kind === 'reasoning') return options.showReasoning
        return true
      })
    const runState = text(message.info.runState) || text(message.info.finish)
    if (record(message.info.runContent).run_kind !== 'compaction' && runNeedsLifecycle(runState, displayParts)) {
      const lifecycle = lifecyclePart(message, runIds)
      if (lifecycle) displayParts.push(lifecycle)
    }
    return {
      kind: 'message',
      key: `msg:${String(message.info.id || messageIndex)}`,
      message,
      displayParts,
      runIds,
      hasActivity: displayParts.some((part) => part.kind !== 'text'),
    }
  })
}

/** Own reactive work per reply and part so a stream leaves older identities
 * stable. Weak part keys and pruning reply keys bound the cache to this view.
 * Nested computeds observe in-place edits as well as replaced parts.
 */
export function createTranscriptProjector(options: () => TranscriptProjectionOptions) {
  const parts = new WeakMap<MessagePartLike, Map<string, ComputedRef<TranscriptDisplayPart>>>()
  const replies = new Map<
    MessageLike,
    {
      sources: ShallowRef<MessageLike[]>
      block: ComputedRef<RenderBlock>
    }
  >()
  const project: typeof projectPart = (part, role, answerId) => {
    const kind = classifyPart(part, answerId, role === 'assistant')
    const key = `${role}:${kind}`
    let variants = parts.get(part)
    if (!variants) parts.set(part, (variants = new Map()))
    let result = variants.get(key)
    if (!result) {
      result = computed(() =>
        projectPart(part, role, kind === 'answer' ? String(part.id || '') : null, options().labels),
      )
      variants.set(key, result)
    }
    return result.value
  }
  return (messages: MessageLike[]): RenderBlock[] => {
    const groups: MessageLike[][] = []
    for (const message of conversationMessages(messages)) {
      const previous = groups.at(-1)
      if (previous?.[0] && sameAssistantReply(previous[0], message)) previous.push(message)
      else groups.push([message])
    }
    const retained = new Set<MessageLike>()
    const blocks = groups.map((group) => {
      const first = group[0]!
      retained.add(first)
      let reply = replies.get(first)
      if (!reply) {
        const sources = shallowRef(group)
        reply = { sources, block: computed(() => projectTranscriptBlocks(sources.value, options(), project)[0]!) }
        replies.set(first, reply)
      } else if (
        reply.sources.value.length !== group.length ||
        group.some((source, i) => source !== reply!.sources.value[i])
      ) {
        reply.sources.value = group
      }
      return reply.block.value
    })
    for (const first of replies.keys()) if (!retained.has(first)) replies.delete(first)
    return blocks
  }
}
