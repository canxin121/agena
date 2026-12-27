import { i18n } from '@/i18n'
import { transcriptDiffFiles, type DiffFile } from './transcriptDiff'
import type { TranscriptDisplayPart } from '@/components/chat/messageList.types'
import type { JsonValue } from '@/types/json'
import { attachmentLabel } from '../../lib/attachmentLabels'
import { isNonMediaCodeOrTextFilename, normalizeAttachmentMime } from '../../lib/attachmentMedia'
import { isRunFailureState, isRunInFlight, isRunTerminal, normalizeRunState } from '../../lib/chatRunState'
import { toolInputRecord } from '../../lib/toolInput'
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
  outcome: PermissionOutcome
  action: string
  reason: string
  explanation: string
  replyReason: string
  provenance: string
}

const permissionReplyLabels = {
  allow_once: 'allowedOnce',
  allow_always: 'allowedPersistently',
  auto_approve: 'approvedAutomatically',
  deny_once: 'deniedOnce',
  deny_always: 'deniedPersistently',
} as const

type PermissionOutcome =
  | { kind: keyof typeof permissionReplyLabels | 'awaiting_approval' }
  | { kind: 'other_reply'; replyKind: string }
  | { kind: 'part_status'; status: string }

export type OperationPresentation = {
  title: string
  summary: string
  toolName: string
  outcome: { reason: string; details: JsonRecord | null } | null
  durationMs: number | null
  userInputs: InteractionPresentation[]
  permissions: OperationPermissionPresentation[]
}

export type OperationViewBlock = {
  block: JsonRecord
  diffFiles?: DiffFile[]
  attachment?: AttachmentPresentation
}

export type AgentSessionBlockPresentation = {
  navigableSessionId: string
  fallbackSessionId: string
  label: string
}

function parsePositiveSessionId(value: unknown): string {
  if (typeof value === 'number') {
    return Number.isSafeInteger(value) && value > 0 ? String(value) : ''
  }
  if (typeof value === 'string') {
    const trimmed = value.trim()
    if (!/^\d+$/.test(trimmed)) return ''
    const parsed = Number(trimmed)
    return Number.isSafeInteger(parsed) && parsed > 0 ? String(parsed) : ''
  }
  return ''
}

export function resolveAgentSessionBlock(block: JsonRecord): AgentSessionBlockPresentation {
  const agenaId = parsePositiveSessionId(block.agena_session_id)
  const numericSessionId = parsePositiveSessionId(block.session_id)
  const navigableSessionId = agenaId || numericSessionId
  const rawSessionId = typeof block.session_id === 'string' ? block.session_id.trim() : ''
  const fallbackSessionId = navigableSessionId ? '' : rawSessionId
  const title = typeof block.title === 'string' ? block.title.trim() : ''
  const blockLabel = typeof block.label === 'string' ? block.label.trim() : ''
  const name = typeof block.name === 'string' ? block.name.trim() : ''
  return {
    navigableSessionId,
    fallbackSessionId,
    label: title || blockLabel || name,
  }
}

export type AttachmentPresentation = {
  key: string
  reference: string
  fingerprint: string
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
  const status = normalizeRunState(statusInput)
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

function backtickFence(text: string, minimum: number): string {
  let length = minimum
  for (const match of text.matchAll(/`+/g)) length = Math.max(length, match[0].length + 1)
  return '`'.repeat(length)
}

function inlineLiteral(value: string): string {
  const text = /[\r\n]/.test(value) || !value.trim() ? JSON.stringify(value) : value
  const fence = backtickFence(text, 1)
  return `${fence} ${text} ${fence}`
}

function inlineLiteralValue(value: JsonValue): string {
  if (Array.isArray(value)) return value.length ? '' : '`[]`'
  if (isJsonRecord(value)) return Object.keys(value).length ? '' : '`{}`'
  if (typeof value === 'string' && /[\r\n]/.test(value)) return ''
  return inlineLiteral(String(value))
}

function markdownLines(value: JsonValue, depth: number): string[] {
  const indent = '  '.repeat(depth)
  const inline = inlineLiteralValue(value)
  if (inline) return [`${indent}${inline}`]
  // Multiline arguments are literal data. Fencing keeps Markdown typography
  // and syntax from changing commands, quotes, backslashes, or code fences.
  if (typeof value === 'string' && /[\r\n]/.test(value)) {
    return fencedCodeBlock(value, 'text')
      .trimEnd()
      .split('\n')
      .map((line) => `${indent}${line}`)
  }
  const entry = (prefix: string, nested: JsonValue) => {
    const inline = inlineLiteralValue(nested)
    return inline ? [`${prefix} ${inline}`] : [prefix, ...markdownLines(nested, depth + 1)]
  }
  if (Array.isArray(value)) return value.flatMap((item) => entry(`${indent}-`, item))
  return Object.entries(jsonRecord(value)).flatMap(([key, nested]) =>
    entry(`${indent}- ${inlineLiteral(key)}:`, nested),
  )
}

/** Format literal tool arguments. Wire decoding belongs to the API client. */
export function structuredValueMarkdown(value: JsonValue): string {
  return markdownLines(value, 0).join('\n')
}

function isInlineAttachmentReference(reference: string): boolean {
  return /^data:/i.test(reference)
}

function attachmentFromRecord(value: JsonValue, index: number, operationIndex?: number): AttachmentPresentation | null {
  const item = jsonRecord(value)
  const source = jsonRecord(item.source)
  const sourceKind = stringValue(source.source)
  if (!['url', 'data_url', 'base64', 'provider_data', 'file_id', 'local_path', 'unavailable'].includes(sourceKind)) {
    return null
  }
  const rawMime = stringValue(item.mime)
  const unavailable = sourceKind === 'unavailable'
  const unavailableReason = unavailable ? stringValue(source.reason) : ''
  const path = sourceKind === 'local_path' ? stringValue(source.path) : ''
  const directUrl = sourceKind === 'url' || sourceKind === 'data_url' ? stringValue(source.url) : ''
  const base64 = sourceKind === 'base64' || sourceKind === 'provider_data' ? stringValue(source.data) : ''
  const fileId = sourceKind === 'file_id' ? stringValue(source.file_id) : ''
  const name = firstString(item, ['filename', 'title'])
  const hint = path || name || directUrl
  const mime = normalizeAttachmentMime(rawMime, hint)
  const rawKind = stringValue(item.kind)
  const kind = isNonMediaCodeOrTextFilename(hint) && ['video', 'audio', 'image'].includes(rawKind.toLowerCase()) ? 'file' : rawKind
  const url = directUrl || (base64 && mime ? `data:${mime};base64,${base64}` : '') || path
  const label =
    attachmentLabel({ title: item.title, filename: item.filename, path, fileId, mime }) || `attachment-${index + 1}`
  const hash = stringValue(item.sha256)
  const checksum = hash.toLowerCase()
  const fingerprint = checksum && name ? JSON.stringify([checksum, name]) : ''
  const reference = path ? `file://${path}` : fileId ? `file-id:${fileId}` : url.startsWith('unavailable:') ? '' : url
  let key = hash || url || `${label}:${index}`
  if (operationIndex !== undefined) {
    key =
      reference && !isInlineAttachmentReference(reference)
        ? JSON.stringify([reference, checksum, name])
        : JSON.stringify([checksum, name || label, operationIndex])
  }
  return {
    key,
    reference,
    fingerprint,
    label,
    kind,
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

/** Public media blocks carry ArtifactRef. */
export function operationAttachmentPresentation(block: JsonRecord, index = 0): AttachmentPresentation | null {
  if (block.type === 'output_attachment') return attachmentFromRecord(block.attachment, index, index)
  if (block.type !== 'media') return null
  const artifact = jsonRecord(block.artifact)
  const uri = stringValue(artifact.uri)
  const name = stringValue(artifact.name)
  const hash = stringValue(artifact.sha256)
  if (!uri && (!name || !hash || typeof artifact.mime !== 'string')) return null
  const path = uri.startsWith('file://') ? uri.slice('file://'.length) : ''
  return attachmentFromRecord(
    {
      mime: artifact.mime ?? '',
      filename: name,
      size_bytes: artifact.size_bytes ?? null,
      sha256: hash,
      source: path ? { source: 'local_path', path } : { source: 'url', url: uri },
    },
    index,
    index,
  )
}

const COMMAND_INPUT_KEYS = ['command', 'CommandLine', 'cmd', 'script'] as const

function commandMarkdownFromInput(input: JsonValue | null): string {
  if (!input || typeof input !== 'object' || Array.isArray(input)) return ''
  const record = input as Record<string, JsonValue>
  for (const key of COMMAND_INPUT_KEYS) {
    const command = record[key]
    if (typeof command === 'string' && command.trim()) return fencedCodeBlock(command, 'sh')
  }
  const rawInput = record.raw_input
  if (rawInput && typeof rawInput === 'object' && !Array.isArray(rawInput)) {
    return commandMarkdownFromInput(rawInput)
  }
  return ''
}

export function fencedCodeBlock(text: string, language: string): string {
  const fence = backtickFence(text, 3)
  const body = text.endsWith('\n') ? text.slice(0, -1) : text
  return `${fence}${language}\n${body}\n${fence}\n`
}

export function operationInput(value: JsonValue | undefined): JsonRecord | null {
  const input = toolInputRecord(value)
  return Object.keys(input).length ? input : null
}

/** Keep the full command readable when the operation has no Command block yet. */
export function operationCommandMarkdown(input: JsonRecord | null, blocks: readonly OperationViewBlock[]): string {
  return blocks.some(({ block }) => block.type === 'command') ? '' : commandMarkdownFromInput(input)
}

function permissionOutcome(replyKind: string, status: string): PermissionOutcome {
  if (Object.hasOwn(permissionReplyLabels, replyKind)) return { kind: replyKind as keyof typeof permissionReplyLabels }
  if (replyKind) return { kind: 'other_reply', replyKind }
  return isRunTerminal(status) ? { kind: 'part_status', status } : { kind: 'awaiting_approval' }
}

export function permissionOutcomeLabel(outcome: PermissionOutcome): string {
  const t = i18n.global.t
  if (outcome.kind === 'part_status') return partStatusPresentation(outcome.status).label
  if (outcome.kind === 'other_reply')
    return t('chat.attention.ui.permissionStatus.replied', { kind: outcome.replyKind })
  if (outcome.kind === 'awaiting_approval') return t('chat.attention.ui.permissionStatus.awaitingApproval')
  return t(`chat.attention.ui.permissionStatus.${permissionReplyLabels[outcome.kind]}`)
}

function operationInteractions(part: TranscriptDisplayPart) {
  const content = jsonRecord(part.source.agenaContent)
  const canReply = isRunInFlight(part.status) && partOwnsInteractions(part.source)
  const userInputs = jsonArray(jsonRecord(content.user_input).requests).flatMap((raw) => {
    const record = jsonRecord(raw)
    const request = jsonRecord(record.request)
    if (!Object.keys(request).length) return []
    const presentation = userInputPresentationFromRequest(request, record.reply ?? null, part.title)
    return [{ ...presentation, pending: canReply && presentation.pending }]
  })
  const permissions = jsonArray(jsonRecord(content.authorization).permissions).map(
    (raw): OperationPermissionPresentation => {
      const permission = jsonRecord(raw)
      const request = jsonRecord(permission.request)
      const reply = jsonRecord(permission.reply)
      return {
        requestId: firstString(request, ['request_id']),
        pending: canReply && permission.reply == null,
        outcome: permissionOutcome(firstString(reply, ['kind']), part.status),
        action: permissionActionLabel(jsonRecord(request.action)),
        reason: firstString(request, ['reason']),
        explanation: firstString(request, ['explanation']),
        replyReason: firstString(reply, ['reason']),
        provenance: [firstString(request, ['source']), firstString(request, ['scope'])].filter(Boolean).join(' · '),
      }
    },
  )
  return { userInputs, permissions }
}

function comparableText(value: string): string {
  return value.replace(/\s+/g, ' ').trim()
}

function operationOutcome(
  part: TranscriptDisplayPart,
  error: JsonValue,
  permissions: readonly OperationPermissionPresentation[],
): OperationPresentation['outcome'] {
  const failure = toolFailurePresentation(error)
  const status = normalizeRunState(part.status)
  if (!failure.message && !isRunFailureState(status)) return null
  const declineReason =
    status === 'user_declined'
      ? permissions.find(
          ({ outcome, replyReason }) => (outcome.kind === 'deny_once' || outcome.kind === 'deny_always') && replyReason,
        )?.replyReason
      : ''
  const reason =
    failure.message ||
    declineReason ||
    i18n.global.t(
      status === 'failed' || status === 'error'
        ? 'chat.toolDetails.errorUnavailable'
        : 'chat.toolDetails.outcomeUnavailable',
    )
  const { user, ...details } = failure.details ?? {}
  const { fallback: _fallback, ...userDetails } = jsonRecord(user)
  if (Object.keys(userDetails).length) details.user = userDetails
  return { reason, details: Object.keys(details).length ? details : null }
}

export function operationPresentation(
  part: TranscriptDisplayPart,
  presentationValue = part.source.agenaPresentation,
): OperationPresentation {
  const content = jsonRecord(part.source.agenaContent)
  const presentation = jsonRecord(presentationValue)
  const { userInputs, permissions } = operationInteractions(part)
  const outcome = operationOutcome(part, content.error, permissions)
  const lifecycle = jsonRecord(content.lifecycle)
  const startMs = numericValue(lifecycle.start_ms) ?? part.source.time?.start ?? null
  const endMs = numericValue(lifecycle.end_ms) ?? part.source.time?.end ?? null
  const duplicateReason = comparableText(outcome?.reason ?? '')
  return {
    title: firstString(presentation, ['title']) || part.title,
    // An empty projected summary can supersede an older stored summary.
    summary: typeof presentation.summary === 'string' ? presentation.summary.trim() : part.summary,
    toolName: firstString(content, ['name']) || part.source.tool || '',
    outcome,
    durationMs: startMs !== null && endMs !== null && endMs >= startMs ? endMs - startMs : null,
    userInputs,
    permissions: duplicateReason
      ? permissions.map((permission) => ({
          ...permission,
          reason: comparableText(permission.reason) === duplicateReason ? '' : permission.reason,
          explanation: comparableText(permission.explanation) === duplicateReason ? '' : permission.explanation,
          replyReason: comparableText(permission.replyReason) === duplicateReason ? '' : permission.replyReason,
        }))
      : permissions,
  }
}

/** Prepare only the projected document, independently of lazy detail sections. */
export function operationPresentationBlocks(presentation: JsonValue | undefined): OperationViewBlock[] {
  const blocks = jsonArray(jsonRecord(presentation).blocks).filter(
    (block): block is JsonRecord => isJsonRecord(block) && Object.keys(block).length > 0,
  )
  const diffPaths = new Set<string>()
  const prepared = blocks.map((block): OperationViewBlock => {
    if (block.type !== 'diff') return { block }
    const diffFiles = transcriptDiffFiles(typeof block.diff === 'string' ? block.diff : '')
    for (const { path, oldPath } of diffFiles) {
      if (path) diffPaths.add(path)
      if (oldPath) diffPaths.add(oldPath)
    }
    return { block, diffFiles }
  })
  return prepared.flatMap((view) => {
    if (view.block.type === 'monitor_subscription') return []
    if (view.block.type !== 'file_changes') return [view]
    const changes = jsonArray(view.block.changes)
    if (!changes.length) return []
    if (!diffPaths.size) return [view]
    const distinct = changes.filter((change) => !diffPaths.has(stringValue(jsonRecord(change).path)))
    return distinct.length ? [{ block: { ...view.block, changes: distinct } }] : []
  })
}

function mergeAttachments(first: AttachmentPresentation, descriptor: AttachmentPresentation): AttachmentPresentation {
  if (descriptor.unavailable) return descriptor
  if (first.unavailable) return first
  const locatedDescriptor = descriptor.reference && !isInlineAttachmentReference(descriptor.reference)
  return {
    ...descriptor,
    key: locatedDescriptor ? descriptor.key : first.key,
    reference: locatedDescriptor ? descriptor.reference : first.reference || descriptor.reference,
    fingerprint: descriptor.fingerprint || first.fingerprint,
    kind: descriptor.kind || first.kind,
    mime: descriptor.mime || first.mime,
    url: first.url || descriptor.url,
    path: first.path || descriptor.path,
    sizeBytes: descriptor.sizeBytes ?? first.sizeBytes,
    width: descriptor.width ?? first.width,
    height: descriptor.height ?? first.height,
    durationMs: descriptor.durationMs ?? first.durationMs,
    pageCount: descriptor.pageCount ?? first.pageCount,
  }
}

type IndexedAttachment = { index: number; attachment: AttachmentPresentation }

function uniqueAttachmentFingerprints(attachments: ReadonlyMap<string, IndexedAttachment>) {
  const keys = new Map<string, string | null>()
  for (const [key, { attachment: { fingerprint } }] of attachments) {
    if (fingerprint) keys.set(fingerprint, keys.has(fingerprint) ? null : key)
  }
  return keys
}

export function operationBodyBlocks(
  prepared: readonly OperationViewBlock[],
  attachments: JsonValue | undefined,
  outcomeReason = '',
  hasUserInputs = false,
): OperationViewBlock[] {
  const result: OperationViewBlock[] = []
  const media = new Map<string, IndexedAttachment>()
  const descriptors = new Map<string, IndexedAttachment>()

  const reason = comparableText(outcomeReason)
  for (const [index, view] of prepared.entries()) {
    const { block } = view
    if (hasUserInputs && ['answers', 'interaction-answers', 'interaction-meta'].includes(stringValue(block.id)))
      continue
    if (reason && typeof block.text === 'string' && comparableText(block.text) === reason) continue
    const attachment = operationAttachmentPresentation(block, index)
    if (attachment && block.type === 'media') {
      const existing = media.get(attachment.key)
      if (existing) {
        existing.attachment = mergeAttachments(existing.attachment, attachment)
        result[existing.index] = { ...result[existing.index]!, attachment: existing.attachment }
        continue
      }
      media.set(attachment.key, { index: result.length, attachment })
    }
    result.push(attachment ? { ...view, attachment } : view)
  }
  for (const [index, descriptor] of jsonArray(attachments).entries()) {
    const attachment = attachmentFromRecord(descriptor, index, prepared.length + index)
    if (!attachment) continue
    const existing = descriptors.get(attachment.key)
    if (existing) existing.attachment = mergeAttachments(existing.attachment, attachment)
    else descriptors.set(attachment.key, { index, attachment })
  }

  function mergePair(mediaKey: string, descriptorKey: string) {
    const { index, attachment: preview } = media.get(mediaKey)!
    const attachment = mergeAttachments(preview, descriptors.get(descriptorKey)!.attachment)
    result[index] = { ...result[index]!, attachment }
    media.delete(mediaKey)
    descriptors.delete(descriptorKey)
  }

  function matchReferences(requireFingerprint: boolean) {
    for (const [descriptorKey, { attachment: descriptor }] of descriptors) {
      if (!descriptor.reference) continue
      for (const [mediaKey, { attachment }] of media) {
        if (attachment.reference !== descriptor.reference) continue
        if (requireFingerprint && attachment.fingerprint !== descriptor.fingerprint) continue
        mergePair(mediaKey, descriptorKey)
        break
      }
    }
  }

  // When a reference is shared, pair matching names and hashes first.
  matchReferences(true)
  matchReferences(false)

  // Once references are matched, content can pair a single remaining preview
  // and descriptor when one side has only inline bytes or lacks a reference.
  const mediaByFingerprint = uniqueAttachmentFingerprints(media)
  for (const [fingerprint, descriptorKey] of uniqueAttachmentFingerprints(descriptors)) {
    const mediaKey = mediaByFingerprint.get(fingerprint)
    if (mediaKey == null || descriptorKey == null) continue
    const mediaReference = media.get(mediaKey)!.attachment.reference
    const descriptorReference = descriptors.get(descriptorKey)!.attachment.reference
    if (
      mediaReference &&
      descriptorReference &&
      isInlineAttachmentReference(mediaReference) === isInlineAttachmentReference(descriptorReference)
    )
      continue
    mergePair(mediaKey, descriptorKey)
  }

  for (const { index, attachment } of descriptors.values()) {
    result.push({ block: { type: 'output_attachment', id: `output-attachment-${index}` }, attachment })
  }
  return result
}

export function partInteractionRequestIds(part: TranscriptDisplayPart): string[] {
  if (part.kind !== 'operation') return []
  const { userInputs, permissions } = operationInteractions(part)
  return [...new Set([...userInputs, ...permissions].map((item) => item.requestId).filter(Boolean))]
}

export function attachmentPresentations(part: TranscriptDisplayPart): AttachmentPresentation[] {
  return jsonArray(jsonRecord(part.source.agenaContent).attachments)
    .map((item, index) => attachmentFromRecord(item, index))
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
  'run-workflow',
  'usage',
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
  if (kind === 'external_agent_steer') {
    return {
      icon: '↳',
      label: i18n.global.t('chat.partTitles.notice'),
      tone: 'pending',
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
    outcome: { kind: 'awaiting_approval' },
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
  return {
    message: firstString(user, ['fallback']) || String(i18n.global.t('chat.partStatus.failed')),
    code: firstString(problem, ['code']),
    category: firstString(problem, ['category']),
    responsibility: firstString(problem, ['responsibility']),
    impact: firstString(problem, ['impact']),
    recovery: firstString(problem, ['recovery']),
    retry: firstString(problem, ['retry']),
    correlationId: firstString(problem, ['id']),
    details: problem,
  }
}
