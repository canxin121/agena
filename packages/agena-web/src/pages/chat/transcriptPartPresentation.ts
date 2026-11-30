import { i18n } from '@/i18n'
import { transcriptDiffFiles } from './transcriptDiff'
import type { TranscriptDisplayPart } from '@/components/chat/messageList.types'
import type { ToolDetailSection } from '@/stores/chat/api'
import type { JsonValue } from '@/types/json'
import { attachmentLabel } from '../../lib/attachmentLabels'
import { isRunInFlight } from '../../lib/chatRunState'
import { toolInputRecord } from '../../lib/toolInput'
import { toolOutputAttachments } from '../../lib/toolAttachments'
import { publicUserProblem, toolFailurePresentation } from '../../lib/toolFailures'
import { partOwnsInteractions } from '../../lib/interactiveRequests'

export type JsonRecord = Record<string, JsonValue>

export type PartStatusPresentation = {
  icon: string
  label: string
  tone: 'pending' | 'success' | 'warning' | 'danger' | 'muted'
  spinning: boolean
  terminal: boolean
}

export type OperationPermissionPresentation = {
  requestId: string
  pending: boolean
  status: string
  action: string
  reason: string
  explanation: string
  replyReason: string
  provenance: string
}

export type OperationPresentation = {
  title: string
  summary: string
  toolName: string
  input: JsonValue | null
  inputMarkdown: string
  commandMarkdown: string
  error: string
  errorDetails: JsonRecord | null
  rawOutput: JsonValue | null
  blocks: JsonRecord[]
  presentationBlocks: JsonRecord[]
  metadata: JsonRecord
  durationMs: number | null
  userInputs: InteractionPresentation[]
  permissions: OperationPermissionPresentation[]
}

export type OperationSectionValues = Partial<Record<ToolDetailSection, JsonValue>>

export type AttachmentPresentation = {
  key: string
  label: string
  kind: string
  mime: string
  url: string
  path: string
  sizeBytes: number | null
  width: number | null
  height: number | null
  durationMs: number | null
  pageCount: number | null
  /**
   * Set when the attachment's bytes can no longer be delivered here: an upload
   * bound to a route that is no longer selected, an expired provider file id,
   * or a blob that left the conversation. The row still renders, without media.
   */
  unavailable: boolean
  /** Why the bytes are gone, when the runtime recorded a reason. */
  unavailableReason: string
}

export type SkillPresentation = {
  name: string
  description: string
  source: string
  contentHash: string
}

export type InteractionOptionPresentation = { label: string; description: string; custom?: boolean }
export type InteractionQuestionPresentation = {
  questionId: string
  header: string
  question: string
  multiple: boolean
  allowCustom: boolean
  optional: boolean
  options: InteractionOptionPresentation[]
}

export type InteractionPresentation = {
  requestId: string
  title: string
  bodyMarkdown: string
  kind: string
  pending: boolean
  reply: JsonValue | null
  questions: InteractionQuestionPresentation[]
}

export type ErrorPresentation = {
  message: string
  code: string
  category: string
  responsibility: string
  impact: string
  recovery: string
  retry: string
  correlationId: string
  details: JsonRecord
}

export function isJsonRecord(value: unknown): value is JsonRecord {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

export function jsonRecord(value: unknown): JsonRecord {
  return isJsonRecord(value) ? value : {}
}

export function jsonArray(value: unknown): JsonValue[] {
  return Array.isArray(value) ? value : []
}

export function stringValue(value: unknown): string {
  return typeof value === 'string' ? value.trim() : ''
}

export function firstString(source: JsonRecord, keys: readonly string[]): string {
  for (const key of keys) {
    const candidate = stringValue(source[key])
    if (candidate) return candidate
  }
  return ''
}

function booleanValue(source: JsonRecord, keys: readonly string[]): boolean {
  return keys.some((key) => source[key] === true)
}

export function attentionRequestId(payload: JsonValue | null | undefined): string {
  return stringValue(jsonRecord(jsonRecord(jsonRecord(payload).properties).request).request_id)
}

export type AttentionPresentationSource = {
  kind: 'permission' | 'question'
  payload: JsonValue
}

function numericValue(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) ? value : null
}

export function prettyJson(value: unknown): string {
  try {
    return JSON.stringify(value, null, 2)
  } catch {
    return String(value ?? '')
  }
}

export function partStatusPresentation(statusInput: string): PartStatusPresentation {
  const status = String(statusInput || '')
    .trim()
    .toLowerCase()
  if (status === 'in_progress' || status === 'running') {
    return {
      icon: '⠋',
      label: i18n.global.t('chat.partStatus.running'),
      tone: 'pending',
      spinning: true,
      terminal: false,
    }
  }
  if (status === 'completed') {
    return {
      icon: '●',
      label: i18n.global.t('chat.partStatus.completed'),
      tone: 'success',
      spinning: false,
      terminal: true,
    }
  }
  if (status === 'policy_denied') {
    return {
      icon: '⊘',
      label: i18n.global.t('chat.partStatus.policyDenied'),
      tone: 'warning',
      spinning: false,
      terminal: true,
    }
  }
  if (status === 'user_declined') {
    return {
      icon: '–',
      label: i18n.global.t('chat.partStatus.declined'),
      tone: 'muted',
      spinning: false,
      terminal: true,
    }
  }
  if (status === 'capability_unavailable' || status === 'tool_unavailable') {
    return {
      icon: '◇',
      label: i18n.global.t('chat.partStatus.unavailable'),
      tone: 'warning',
      spinning: false,
      terminal: true,
    }
  }
  if (status === 'failed' || status === 'error') {
    return {
      icon: '×',
      label: i18n.global.t('chat.partStatus.failed'),
      tone: 'danger',
      spinning: false,
      terminal: true,
    }
  }
  if (status === 'cancelled' || status === 'canceled') {
    return {
      icon: '–',
      label: i18n.global.t('chat.partStatus.cancelled'),
      tone: 'muted',
      spinning: false,
      terminal: true,
    }
  }
  if (status === 'pending') {
    return {
      icon: '○',
      label: i18n.global.t('chat.partStatus.pending'),
      tone: 'pending',
      spinning: false,
      terminal: false,
    }
  }
  return { icon: '', label: '', tone: 'muted', spinning: false, terminal: false }
}

/** Decode the API StructuredValue/StructuredObject envelope into ordinary JSON. */
export function decodeStructuredValue(value: JsonValue): JsonValue {
  if (Array.isArray(value)) return value.map((item) => decodeStructuredValue(item))
  if (!isJsonRecord(value)) return value

  const kind = stringValue(value.kind)
  if (kind === 'null') return null
  if (kind === 'text' || kind === 'number') return value.value ?? ''
  if (kind === 'integer' || kind === 'boolean') return value.value ?? null
  if (kind === 'array') return jsonArray(value.items).map((item) => decodeStructuredValue(item))
  if (kind === 'object' || Array.isArray(value.fields)) {
    const output: JsonRecord = {}
    for (const rawField of jsonArray(value.fields)) {
      const field = jsonRecord(rawField)
      const name = stringValue(field.name)
      if (!name) continue
      output[name] = decodeStructuredValue(field.value ?? null)
    }
    if (Object.keys(output).length || kind === 'object' || Array.isArray(value.fields)) return output
  }

  const output: JsonRecord = {}
  for (const [key, nested] of Object.entries(value)) output[key] = decodeStructuredValue(nested)
  return output
}

function inlineValue(value: JsonValue): string {
  if (value === null) return '`null`'
  if (typeof value === 'string') return value.includes('\n') ? '' : `\`${value}\``
  if (typeof value === 'number' || typeof value === 'boolean') return `\`${String(value)}\``
  return ''
}

function markdownLines(value: JsonValue, depth: number): string[] {
  const indent = '  '.repeat(depth)
  // Multiline arguments are literal data. Fencing keeps Markdown typography
  // and syntax from changing commands, quotes, backslashes, or code fences.
  if (typeof value === 'string' && value.includes('\n')) {
    return fencedCodeBlock(value, 'text')
      .trimEnd()
      .split('\n')
      .map((line) => `${indent}${line}`)
  }
  if (Array.isArray(value)) {
    return value.flatMap((item) => {
      const inline = inlineValue(item)
      if (inline) return [`${indent}- ${inline}`]
      return [`${indent}-`, ...markdownLines(item, depth + 1)]
    })
  }
  if (isJsonRecord(value)) {
    return Object.entries(value).flatMap(([key, nested]) => {
      const inline = inlineValue(nested)
      if (inline) return [`${indent}- **${key}**: ${inline}`]
      return [`${indent}- **${key}**`, ...markdownLines(nested, depth + 1)]
    })
  }
  const inline = inlineValue(value)
  return inline ? [`${indent}- ${inline}`] : []
}

export function structuredValueMarkdown(value: JsonValue): string {
  return markdownLines(decodeStructuredValue(value), 0).join('\n')
}

function attachmentFromRecord(value: JsonValue, index: number): AttachmentPresentation | null {
  const item = jsonRecord(value)
  const source = jsonRecord(item.source)
  const sourceKind = stringValue(source.source)
  if (!['url', 'data_url', 'base64', 'provider_data', 'file_id', 'local_path', 'unavailable'].includes(sourceKind)) {
    return null
  }
  const mime = stringValue(item.mime)
  const unavailable = sourceKind === 'unavailable'
  const unavailableReason = unavailable ? stringValue(source.reason) : ''
  const path = sourceKind === 'local_path' ? stringValue(source.path) : ''
  const directUrl = sourceKind === 'url' || sourceKind === 'data_url' ? stringValue(source.url) : ''
  const base64 = sourceKind === 'base64' || sourceKind === 'provider_data' ? stringValue(source.data) : ''
  const fileId = sourceKind === 'file_id' ? stringValue(source.file_id) : ''
  const url = directUrl || (base64 && mime ? `data:${mime};base64,${base64}` : '') || path
  const label =
    attachmentLabel({ title: item.title, filename: item.filename, path, fileId, mime }) || `attachment-${index + 1}`
  return {
    key: stringValue(item.sha256) || url || `${label}:${index}`,
    label,
    kind: stringValue(item.kind),
    mime,
    url,
    path,
    sizeBytes: numericValue(item.size_bytes),
    width: numericValue(item.width),
    height: numericValue(item.height),
    durationMs: numericValue(item.duration_ms),
    pageCount: numericValue(item.page_count),
    unavailable,
    unavailableReason,
  }
}

/** Public media blocks carry ArtifactRef. Output descriptors use a separate,
 * local block so unavailable or provider-owned attachments keep their source. */
export function operationAttachmentPresentation(block: JsonRecord): AttachmentPresentation | null {
  if (block.type === 'output_attachment') return attachmentFromRecord(block.attachment ?? null, 0)
  if (block.type !== 'media') return null
  const artifact = jsonRecord(block.artifact)
  const uri = stringValue(artifact.uri)
  if (!uri) return null
  const path = uri.startsWith('file://') ? uri.slice('file://'.length) : ''
  return attachmentFromRecord(
    {
      mime: artifact.mime ?? '',
      filename: artifact.name ?? null,
      size_bytes: artifact.size_bytes ?? null,
      sha256: artifact.sha256 ?? null,
      source: path ? { source: 'local_path', path } : { source: 'url', url: uri },
    },
    0,
  )
}

const COMMAND_INPUT_KEYS = ['command', 'CommandLine', 'cmd', 'script'] as const

/**
 * The durable invocation already carries the command, but the collapsed
 * headline clips it. Project the full command as a fenced Markdown block so a
 * tool that is still running can be read instead of guessed from a truncated
 * line.
 */
function hasCommandBlock(blocks: readonly JsonRecord[]): boolean {
  return blocks.some((block) => block.type === 'command')
}

function commandMarkdownFromInput(input: JsonValue | null): string {
  if (!input || typeof input !== 'object' || Array.isArray(input)) return ''
  const record = input as Record<string, JsonValue>
  for (const key of COMMAND_INPUT_KEYS) {
    const command = stringValue(record[key])
    if (command.trim()) return fencedCodeBlock(command, 'sh')
  }
  const rawInput = record.raw_input
  if (rawInput && typeof rawInput === 'object' && !Array.isArray(rawInput)) {
    return commandMarkdownFromInput(rawInput)
  }
  return ''
}

export function fencedCodeBlock(text: string, language: string): string {
  let longestFence = 0
  for (const match of text.matchAll(/`+/g)) longestFence = Math.max(longestFence, match[0].length)
  const fence = '`'.repeat(Math.max(3, longestFence + 1))
  const body = text.endsWith('\n') ? text.slice(0, -1) : text
  return `${fence}${language}\n${body}\n${fence}\n`
}

export function operationPresentation(
  part: TranscriptDisplayPart,
  sectionValues: OperationSectionValues = {},
  details = true,
): OperationPresentation {
  const sourceContent = jsonRecord(part.source.agenaContent)
  const content: JsonRecord = { ...sourceContent }
  const hasSection = (section: ToolDetailSection): boolean =>
    Object.prototype.hasOwnProperty.call(sectionValues, section) && sectionValues[section] !== undefined
  if (hasSection('metadata')) content.metadata = sectionValues.metadata as JsonValue
  if (hasSection('input')) content.input = sectionValues.input as JsonValue
  if (hasSection('output')) content.output = sectionValues.output as JsonValue
  const presentationValue = hasSection('presentation')
    ? (sectionValues.presentation as JsonValue)
    : (part.source.agenaPresentation ?? null)
  const presentation = jsonRecord(presentationValue)
  const presentationSummary = presentation.summary
  const encodedInput = toolInputRecord(content.input)
  const input = Object.keys(encodedInput).length ? decodeStructuredValue(encodedInput) : null
  const toolName = firstString(content, ['name']) || 'unknown'
  const rawOutput = content.output ?? null
  const failure = toolFailurePresentation(content.error ?? null)
  const error =
    failure.message ||
    (['failed', 'error'].includes(part.status.trim().toLowerCase())
      ? i18n.global.t('chat.toolDetails.errorUnavailable')
      : '')
  const blocks = jsonArray(presentation.blocks)
    .map(jsonRecord)
    .filter((item) => Object.keys(item).length > 0)

  // A deferred Output still includes current attachment descriptors. Render
  // descriptors without a Media block, preserving their source and availability.
  const presentedAttachments = new Set(
    blocks.flatMap((block) => {
      const attachment = operationAttachmentPresentation(block)
      return attachment ? [attachment.path || attachment.url] : []
    }),
  )
  for (const [index, item] of toolOutputAttachments(rawOutput).entries()) {
    const block = { type: 'output_attachment', id: `output-attachment-${index}`, attachment: item } as JsonRecord
    const attachment = operationAttachmentPresentation(block)
    const reference = attachment?.path || attachment?.url || ''
    if (!attachment || (reference && presentedAttachments.has(reference))) continue
    if (reference) presentedAttachments.add(reference)
    blocks.push(block)
  }

  const startMs = numericValue(jsonRecord(content.lifecycle).start_ms) ?? part.source.time?.start ?? null
  const endMs = numericValue(jsonRecord(content.lifecycle).end_ms) ?? part.source.time?.end ?? null
  const terminal = partStatusPresentation(part.status).terminal
  const canReply = isRunInFlight(part.status) && partOwnsInteractions(part.source)
  const userInput = jsonRecord(content.user_input)
  const userInputs = jsonArray(userInput.requests)
    .map((raw) => {
      const record = jsonRecord(raw)
      const request = jsonRecord(record.request)
      if (!Object.keys(request).length) return null
      const presentation = userInputPresentationFromRequest(request, record.reply ?? null, part.title)
      return { ...presentation, pending: canReply && presentation.pending }
    })
    .filter((item): item is InteractionPresentation => Boolean(item))
  const authorization = jsonRecord(content.authorization)
  const permissions = jsonArray(authorization.permissions).map((raw) => {
    const permission = jsonRecord(raw)
    const request = jsonRecord(permission.request)
    const hasReply = permission.reply !== null && permission.reply !== undefined
    const reply = jsonRecord(permission.reply)
    const action = jsonRecord(request.action)
    const replyKind = firstString(reply, ['kind'])
    const status =
      replyKind === 'allow_once'
        ? 'Allowed once'
        : replyKind === 'allow_always'
          ? 'Allowed persistently'
          : replyKind === 'auto_approve'
            ? 'Approved automatically'
            : replyKind === 'deny_once'
              ? 'Denied once'
              : replyKind === 'deny_always'
                ? 'Denied persistently'
                : replyKind
                  ? `Replied (${replyKind})`
                  : terminal
                    ? partStatusPresentation(part.status).label
                    : 'Awaiting user approval'
    return {
      requestId: firstString(request, ['request_id']),
      pending: canReply && !hasReply,
      status,
      action: permissionActionLabel(action),
      reason: firstString(request, ['reason']),
      explanation: firstString(request, ['explanation']),
      replyReason: firstString(reply, ['reason']),
      provenance: [firstString(request, ['source']), firstString(request, ['scope'])].filter(Boolean).join(' · '),
    }
  })

  const diffPaths = new Set(
    (details ? blocks : [])
      .filter((block) => block.type === 'diff')
      .flatMap((block) => transcriptDiffFiles(stringValue(block.diff)).flatMap((file) => [file.path, file.oldPath]))
      .filter(Boolean),
  )
  const presentationBlocks = (details ? blocks : []).flatMap((block) => {
    if (block.type === 'monitor_subscription') return []
    if (block.type === 'file_changes') {
      const changes = jsonArray(block.changes).filter((change) => !diffPaths.has(stringValue(jsonRecord(change).path)))
      return changes.length ? [{ ...block, changes }] : []
    }
    // The interaction card already presents questions and the user's answers.
    if (userInputs.length && ['answers', 'interaction-answers', 'interaction-meta'].includes(stringValue(block.id)))
      return []
    const text = stringValue(block.text)
    if (text && text.trim() === error.trim()) return []
    return [block]
  })

  return {
    title: firstString(presentation, ['title']) || part.title,
    // Empty is a loaded presentation value, not a reason to restore the
    // snapshot's older summary after a lazy detail read.
    summary: typeof presentationSummary === 'string' ? presentationSummary.trim() : part.summary,
    toolName,
    input,
    inputMarkdown: !details || input === null ? '' : structuredValueMarkdown(input),
    commandMarkdown: !details || hasCommandBlock(presentationBlocks) ? '' : commandMarkdownFromInput(input),
    error,
    errorDetails: failure.details || (error ? { message: error } : null),
    rawOutput,
    blocks,
    presentationBlocks,
    metadata: jsonRecord(content.metadata),
    durationMs: startMs !== null && endMs !== null && endMs >= startMs ? endMs - startMs : null,
    userInputs,
    permissions,
  }
}

export function partInteractionRequestIds(part: TranscriptDisplayPart): string[] {
  if (part.kind !== 'operation') return []
  const operation = operationPresentation(part)
  return [...operation.userInputs.map((item) => item.requestId), ...operation.permissions.map((item) => item.requestId)]
    .filter(Boolean)
    .filter((id, index, values) => values.indexOf(id) === index)
}

export function attachmentPresentations(part: TranscriptDisplayPart): AttachmentPresentation[] {
  return jsonArray(jsonRecord(part.source.agenaContent).attachments)
    .map(attachmentFromRecord)
    .filter((item): item is AttachmentPresentation => Boolean(item))
}

export function skillPresentations(part: TranscriptDisplayPart): SkillPresentation[] {
  const content = jsonRecord(part.source.agenaContent)
  return jsonArray(content.skills ?? content.commands)
    .map((value) => {
      const skill = jsonRecord(value)
      const name = stringValue(skill.name)
      if (!name) return null
      return {
        name,
        description: firstString(skill, ['description']),
        source: firstString(skill, ['source']),
        contentHash: firstString(skill, ['content_hash']),
      }
    })
    .filter((item): item is SkillPresentation => Boolean(item))
}

function interactionQuestion(value: JsonValue, index: number): InteractionQuestionPresentation | null {
  const question = jsonRecord(value)
  const label = firstString(question, ['question'])
  if (!label) return null
  return {
    questionId: String(index),
    header: firstString(question, ['header']),
    question: label,
    multiple: booleanValue(question, ['multiple']),
    allowCustom: booleanValue(question, ['allow_custom']),
    optional: booleanValue(question, ['optional']),
    options: jsonArray(question.options)
      .map((raw): InteractionOptionPresentation | null => {
        const option = jsonRecord(raw)
        const label = firstString(option, ['label'])
        return label
          ? { label, description: firstString(option, ['description']), custom: option.custom === true }
          : null
      })
      .filter((item): item is InteractionOptionPresentation => Boolean(item)),
  }
}

/** Choice labels are user content. Only the explicit custom flag selects the
 * custom editor; allowCustom adds an independent local affordance if needed. */
export function interactionQuestionOptions(question: InteractionQuestionPresentation) {
  const options = question.options.map((option) => ({ ...option, custom: option.custom === true, synthetic: false }))
  if (question.allowCustom && !options.some((option) => option.custom)) {
    let label = 'Custom'
    while (options.some((option) => option.label === label)) label += '_'
    options.push({ label, description: '', custom: true, synthetic: true })
  }
  return options
}

function userInputPresentationFromRequest(
  request: JsonRecord,
  reply: JsonValue | null,
  fallbackTitle: string,
): InteractionPresentation {
  return {
    requestId: firstString(request, ['request_id']),
    title: firstString(request, ['title']) || fallbackTitle,
    bodyMarkdown: firstString(request, ['body_markdown']),
    kind: stringValue(request.kind),
    pending: reply === null || reply === undefined,
    reply,
    questions: jsonArray(request.questions)
      .map((value, index) => interactionQuestion(value, index))
      .filter((item): item is InteractionQuestionPresentation => Boolean(item)),
  }
}

function permissionActionLabel(action: JsonRecord): string {
  const actionKind = firstString(action, ['kind'])
  if (actionKind === 'path_access') {
    return [firstString(action, ['access_kind']), firstString(action, ['target_path'])].filter(Boolean).join(' ')
  }
  if (actionKind === 'network_access') {
    return `network ${stringValue(action.target)}`.trim()
  }
  return (
    [stringValue(action.tool_name), firstString(action, ['qualifier'])].filter(Boolean).join(' · ') ||
    actionKind ||
    'permission'
  )
}

function attentionRequest(attention: AttentionPresentationSource): JsonRecord {
  return jsonRecord(jsonRecord(jsonRecord(attention.payload).properties).request)
}

export type ExternalAgentCommandDisplay = {
  /** Native command name without leading `/` or `agent:` prefix (e.g. `compact`). */
  name: string
  /** Display token shown in the command chip (e.g. `/compact`). */
  command: string
  /** Optional arguments following the command name. */
  args: string
  /** Original submitted text preserved for copy/search. */
  raw: string
}

const FALLBACK_EXTERNAL_AGENT_COMMANDS = new Set([
  'compact',
  'goal',
  'schedule',
  'browser',
  'plan',
  'grill-me',
  'teamwork',
  'learn',
  'boost',
  'swarm',
  'clear',
  'status',
])

export type ParseExternalAgentCommandOptions = {
  /** True when the rendered message belongs to an external ACP agent session. */
  isExternalAgent?: boolean
  /** Command names currently advertised by the active ACP session. */
  knownCommands?: readonly string[]
}

/**
 * Parse a user-submitted ACP slash command (`/agent:<name> [args]`, or bare
 * `/<name> [args]` for known commands in an external agent session such as
 * replayed Antigravity history) so the transcript renders a structured command
 * chip instead of raw plain text.
 */
export function parseExternalAgentCommandDisplay(
  raw: string,
  options?: ParseExternalAgentCommandOptions,
): ExternalAgentCommandDisplay | null {
  const trimmed = String(raw || '').trim()
  if (!trimmed.startsWith('/') || trimmed.startsWith('//')) return null
  const body = trimmed.slice(1).trimStart()
  if (!body) return null
  if (body.toLowerCase().startsWith('agent:')) {
    const rest = body.slice('agent:'.length)
    const sep = rest.search(/\s/)
    const name = (sep < 0 ? rest : rest.slice(0, sep)).trim()
    if (!name || name.startsWith('/') || name.includes('/') || /[\u0000-\u001f\u007f]/.test(name)) return null
    const args = sep < 0 ? '' : rest.slice(sep + 1).trim()
    return {
      name,
      command: `/${name}`,
      args,
      raw: trimmed,
    }
  }
  if (!options?.isExternalAgent) return null
  // Bare `/<name>` commands must sit directly after `/` (no whitespace before the token)
  // and cannot contain `/` (avoiding file paths like `/home/user/file`).
  const rest = trimmed.slice(1)
  if (!rest || /^\s/.test(rest)) return null
  const sep = rest.search(/\s/)
  const name = (sep < 0 ? rest : rest.slice(0, sep)).trim()
  if (!name || name.includes('/') || /[\u0000-\u001f\u007f]/.test(name)) return null
  const lower = name.toLowerCase()
  const known =
    FALLBACK_EXTERNAL_AGENT_COMMANDS.has(lower) ||
    (options.knownCommands ?? []).some((candidate) => candidate.replace(/^\/+/, '').trim().toLowerCase() === lower)
  if (!known) return null
  const args = sep < 0 ? '' : rest.slice(sep + 1).trim()
  return {
    name,
    command: `/${name}`,
    args,
    raw: trimmed,
  }
}

export function isExternalAgentCompactCommand(raw: string, isExternalAgent = true): boolean {
  const parsed = parseExternalAgentCommandDisplay(raw, { isExternalAgent })
  return parsed?.name.toLowerCase() === 'compact'
}

export function noticeStatusOverride(part: TranscriptDisplayPart): PartStatusPresentation | null {
  if (part.kind !== 'notice') return null
  const content = jsonRecord(part.source.agenaContent)
  const kind = stringValue(content.kind).toLowerCase()
  if (kind === 'external_agent_warning') {
    return {
      icon: '!',
      label: i18n.global.t('chat.partTitles.notice'),
      tone: 'warning',
      spinning: false,
      terminal: true,
    }
  }
  return null
}

/** Convert the state-driven question attention into the same presentation used by durable parts. */
export function interactionPresentationFromAttention(
  attention: AttentionPresentationSource | null | undefined,
): InteractionPresentation | null {
  if (!attention || attention.kind !== 'question') return null
  const request = attentionRequest(attention)
  const requestId = stringValue(request.request_id)
  if (!requestId) return null
  const presentation = userInputPresentationFromRequest(
    { ...request, kind: request.input_kind ?? null },
    null,
    firstString(request, ['title']) || String(i18n.global.t('chat.attention.title.question')),
  )
  return presentation.questions.length ? presentation : null
}

/** Convert the state-driven permission attention into the durable permission presentation. */
export function permissionPresentationFromAttention(
  attention: AttentionPresentationSource | null | undefined,
): OperationPermissionPresentation | null {
  if (!attention || attention.kind !== 'permission') return null
  const request = attentionRequest(attention)
  const requestId = stringValue(request.request_id)
  if (!requestId) return null
  const action = jsonRecord(request.action)
  return {
    requestId,
    pending: true,
    status: 'Awaiting user approval',
    action: permissionActionLabel(action),
    reason: firstString(request, ['reason']),
    explanation: firstString(request, ['explanation']),
    replyReason: '',
    provenance: [firstString(request, ['source']), firstString(request, ['scope'])].filter(Boolean).join(' · '),
  }
}

/**
 * Present a pending request from authoritative attention data when its owner
 * is outside the loaded transcript. A loaded owner suppresses this panel.
 */
export function pendingInteractionPresentationFromAttention(
  attention: AttentionPresentationSource | null | undefined,
  durableRequestIds: ReadonlySet<string>,
): {
  requestId: string
  interaction: InteractionPresentation | null
  permission: OperationPermissionPresentation | null
} | null {
  if (!attention) return null
  const requestId = attentionRequestId(attention.payload)
  if (!requestId || durableRequestIds.has(requestId)) return null
  const interaction = interactionPresentationFromAttention(attention)
  const permission = permissionPresentationFromAttention(attention)
  return interaction || permission ? { requestId, interaction, permission } : null
}

export function errorPresentation(part: TranscriptDisplayPart): ErrorPresentation {
  const content = jsonRecord(part.source.agenaContent)
  const problem = publicUserProblem(content.problem)
  const user = jsonRecord(problem.user)
  const progress = jsonRecord(content.retry)
  const outcome = firstString(progress, ['outcome'])
  const outcomeState = { retrying: 'in_progress', recovered: 'completed', failed: 'failed', cancelled: 'cancelled' }[
    outcome
  ]
  const retry = [
    firstString(problem, ['retry']),
    ...(outcomeState
      ? [`${progress.attempt ?? 0}/${progress.max_retries ?? 0}`, partStatusPresentation(outcomeState).label]
      : []),
  ]
    .filter(Boolean)
    .join(' · ')
  return {
    message: firstString(user, ['fallback']) || String(i18n.global.t('chat.partStatus.failed')),
    code: firstString(problem, ['code']),
    category: firstString(problem, ['category']),
    responsibility: firstString(problem, ['responsibility']),
    impact: firstString(problem, ['impact']),
    recovery: firstString(problem, ['recovery']),
    retry,
    correlationId: firstString(problem, ['id']),
    details: problem,
  }
}
