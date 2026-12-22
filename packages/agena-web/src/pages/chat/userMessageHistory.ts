import type { MessageLike } from '@/components/chat/messageList.types'
import { truncateGraphemes } from '@/lib/textPreview'
import type { AgenaMessageIndexEntry, AgenaPart } from '@/stores/chat/api'

import { isQueueOnlyMessage } from './conversationMessages'
import { timelineCurrentOrdinal, timelineTotal, type NavigableMessage } from './timelineOrdinal'

export type UserMessageHistoryItem = {
  id: string
  ordinal: number
  preview: string
  fullText: string
  createdAt?: number
  loaded: boolean
}

export type UserMessageHistoryTarget = {
  id: string
  ordinal: number
}

type ChatPartValue = unknown

type ChatMessageLike = {
  info?: {
    role?: string
    id?: string
    messageId?: number
    userMessageOrdinal?: number
    time?: { created?: number }
    runContent?: unknown
  }
  parts?: ChatPartValue[]
}

const PREVIEW_MAX_GRAPHEMES = 240

function asRecord(value: unknown): Record<string, unknown> {
  return value && typeof value === 'object' && !Array.isArray(value) ? (value as Record<string, unknown>) : {}
}

function finiteOrdinal(value: unknown): number | null {
  if (typeof value !== 'number' || !Number.isFinite(value) || value <= 0) return null
  return Math.floor(value)
}

function isVisibleUserTextPart(part: ChatPartValue): part is { text: string } {
  if (!part || typeof part !== 'object') return false
  const maybe = part as {
    type?: unknown
    synthetic?: unknown
    ignored?: unknown
    text?: unknown
  }
  return (
    maybe.type === 'text' &&
    maybe.synthetic !== true &&
    maybe.ignored !== true &&
    typeof maybe.text === 'string' &&
    maybe.text.trim().length > 0
  )
}

function extractDocumentFallbackText(documentValue: unknown): string {
  if (!Array.isArray(documentValue)) return ''
  const labels: string[] = []
  for (const node of documentValue) {
    const rec = asRecord(node)
    if (typeof rec.text === 'string' && rec.text.trim()) {
      labels.push(rec.text.trim())
      continue
    }
    const payload = asRecord(asRecord(rec.activity).payload)
    const label = payload.text || payload.name || payload.label || rec.filename || rec.name || rec.title
    if (typeof label === 'string' && label.trim()) {
      labels.push(label.trim())
    }
  }
  return labels.join(' · ')
}

export function extractUserMessageText(message: ChatMessageLike | undefined): string {
  if (!message) return ''
  const partTexts = Array.isArray(message.parts)
    ? message.parts.filter(isVisibleUserTextPart).map((part) => part.text.trim())
    : []
  if (partTexts.length > 0) return partTexts.join('\n')

  const runContent = asRecord(message.info?.runContent)
  if (typeof runContent.text === 'string' && runContent.text.trim()) {
    return runContent.text.trim()
  }
  return extractDocumentFallbackText(runContent.document)
}

export function extractUserPartText(part: AgenaPart | undefined): string {
  if (!part) return ''
  const content = asRecord(part.content)
  if (typeof content.text === 'string' && content.text.trim()) {
    return content.text.trim()
  }
  const docText = extractDocumentFallbackText(content.document)
  if (docText) return docText
  if (typeof part.summary === 'string' && part.summary.trim()) {
    return part.summary.trim()
  }
  return ''
}

export function formatUserMessagePreview(text: string): string {
  const trimmed = text.trim()
  if (!trimmed) return ''
  return truncateGraphemes(trimmed, PREVIEW_MAX_GRAPHEMES, { normalizeWhitespace: true }).text
}

export function buildUserMessageHistoryItems(opts: {
  messages: readonly ChatMessageLike[]
  serverUserMessageCount?: number | null
  indexEntries?: readonly AgenaMessageIndexEntry[] | null
  remotePartsById?: ReadonlyMap<string, AgenaPart> | null
}): UserMessageHistoryItem[] {
  const loadedMessages: Array<{
    id: string
    messageId: string | null
    ordinal: number | null
    fullText: string
    createdAt?: number
  }> = []

  for (const message of opts.messages) {
    const role = String(message?.info?.role || '')
    if (role !== 'user' || isQueueOnlyMessage(message as MessageLike)) continue
    const id = typeof message?.info?.id === 'string' ? message.info.id.trim() : ''
    if (!id) continue
    const fullText = extractUserMessageText(message)
    const hasVisibleText = Array.isArray(message?.parts) ? message.parts.some(isVisibleUserTextPart) : false
    if (!hasVisibleText && !fullText) continue
    const createdRaw = message?.info?.time?.created
    loadedMessages.push({
      id,
      messageId:
        typeof message?.info?.messageId === 'number' && Number.isFinite(message.info.messageId)
          ? String(Math.floor(message.info.messageId))
          : null,
      ordinal: finiteOrdinal(message?.info?.userMessageOrdinal),
      fullText,
      ...(typeof createdRaw === 'number' && Number.isFinite(createdRaw) ? { createdAt: createdRaw } : {}),
    })
  }

  const navigable: NavigableMessage[] = loadedMessages.map((entry) => ({
    id: entry.id,
    ordinal: entry.ordinal,
  }))
  const total = timelineTotal(navigable, opts.serverUserMessageCount)

  const loadedItems: UserMessageHistoryItem[] = loadedMessages.map((entry, idx) => ({
    id: entry.id,
    ordinal: timelineCurrentOrdinal(navigable, idx, total),
    fullText: entry.fullText,
    preview: formatUserMessagePreview(entry.fullText),
    ...(typeof entry.createdAt === 'number' ? { createdAt: entry.createdAt } : {}),
    loaded: true,
  }))

  const indexUsers = (opts.indexEntries || []).filter((entry) => entry.role === 'user')
  if (!indexUsers.length) {
    return loadedItems.sort((a, b) => a.ordinal - b.ordinal)
  }

  const loadedById = new Map<string, UserMessageHistoryItem>()
  const loadedByOrdinal = new Map<number, UserMessageHistoryItem>()
  const loadedByMessageId = new Map<string, UserMessageHistoryItem>()
  loadedItems.forEach((item, idx) => {
    loadedById.set(item.id, item)
    loadedByOrdinal.set(item.ordinal, item)
    const msgId = loadedMessages[idx]?.messageId
    if (msgId) loadedByMessageId.set(msgId, item)
  })

  const merged: UserMessageHistoryItem[] = []
  const seenIds = new Set<string>()
  const seenOrdinals = new Set<number>()

  indexUsers.forEach((entry, idx) => {
    const anchorId = String(entry.anchor_part_id)
    const messageId = String(entry.message_id)
    const ordinal = finiteOrdinal(entry.ordinal) ?? idx + 1
    const loaded = loadedById.get(anchorId) || loadedByMessageId.get(messageId) || loadedByOrdinal.get(ordinal)
    if (loaded) {
      if (seenIds.has(loaded.id) || seenOrdinals.has(ordinal)) return
      seenIds.add(loaded.id)
      seenOrdinals.add(ordinal)
      merged.push({
        ...loaded,
        ordinal,
      })
      return
    }

    if (seenIds.has(anchorId) || seenOrdinals.has(ordinal)) return
    seenIds.add(anchorId)
    seenOrdinals.add(ordinal)
    const remotePart = opts.remotePartsById?.get(anchorId)
    const fullText = extractUserPartText(remotePart)
    const createdAt =
      typeof remotePart?.created_at_ms === 'number' && Number.isFinite(remotePart.created_at_ms)
        ? remotePart.created_at_ms
        : undefined
    merged.push({
      id: anchorId,
      ordinal,
      fullText,
      preview: formatUserMessagePreview(fullText),
      ...(typeof createdAt === 'number' ? { createdAt } : {}),
      loaded: false,
    })
  })

  // Append any newly sent/live loaded user messages that arrived after the last index fetch.
  for (const item of loadedItems) {
    if (seenIds.has(item.id) || seenOrdinals.has(item.ordinal)) continue
    seenIds.add(item.id)
    seenOrdinals.add(item.ordinal)
    merged.push(item)
  }

  return merged.sort((a, b) => a.ordinal - b.ordinal)
}

export function filterUserMessageHistoryItems(
  items: readonly UserMessageHistoryItem[],
  query: string,
): UserMessageHistoryItem[] {
  const normalized = query.trim().toLowerCase()
  if (!normalized) return [...items]
  const ordinalQuery = normalized.startsWith('#') ? normalized.slice(1).trim() : normalized
  const isNumericQuery = /^\d+$/.test(ordinalQuery)
  return items.filter((item) => {
    if (item.fullText.toLowerCase().includes(normalized)) return true
    if (item.preview.toLowerCase().includes(normalized)) return true
    if (isNumericQuery && String(item.ordinal) === ordinalQuery) return true
    if (normalized.startsWith('#') && `#${item.ordinal}`.includes(normalized)) return true
    return false
  })
}
