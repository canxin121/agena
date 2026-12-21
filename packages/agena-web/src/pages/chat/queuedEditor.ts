import type { JsonValue } from '@/types/json'
import type { AttachedFile } from './useChatAttachments'
import type { ComposerSegment } from './composerInput'
import { restoredComposerFiles } from './queuedComposer'

export function queuedAttachmentIsResource(file: AttachedFile): boolean {
  const node = file.composerNode
  if (!node) return true
  if (typeof node !== 'object' || Array.isArray(node)) return false
  const activity = node.activity
  if (!activity || typeof activity !== 'object' || Array.isArray(activity)) return false
  const payload = activity.payload
  return Boolean(
    payload && typeof payload === 'object' && !Array.isArray(payload) && payload.activity_type === 'resource',
  )
}

export function syncResourceComposerNode(
  file: Pick<AttachedFile, 'filename' | 'delivery'>,
  node: JsonValue,
): JsonValue {
  if (node && typeof node === 'object' && !Array.isArray(node) && node.type === 'activity') {
    const activity = node.activity
    if (activity && typeof activity === 'object' && !Array.isArray(activity)) {
      const payload = activity.payload
      if (payload && typeof payload === 'object' && !Array.isArray(payload) && payload.activity_type === 'resource') {
        return {
          ...node,
          activity: {
            ...activity,
            payload: { ...payload, name: file.filename, delivery: file.delivery || 'reference' },
          },
        }
      }
    }
  }
  return node
}

export type ComposerDraftState = {
  text: string
  segments: ComposerSegment[]
  files: AttachedFile[]
}

function normalizeComposerSegments(segments: ComposerSegment[]): ComposerSegment[] {
  const normalized: ComposerSegment[] = []
  for (const part of segments) {
    if (part.type === 'text') {
      if (!part.text) continue
      const prev = normalized[normalized.length - 1]
      if (prev?.type === 'text') prev.text += part.text
      else normalized.push({ type: 'text', text: part.text })
    } else {
      normalized.push(part)
    }
  }
  return normalized
}

/** Merge a recalled queued message into the main composer without overwriting existing unsent content. */
export function mergeRecalledComposerState(
  current: ComposerDraftState,
  recalled: ComposerDraftState,
): ComposerDraftState {
  if (!current.text.trim() && current.files.length === 0) {
    return {
      files: recalled.files,
      segments: recalled.segments,
      text: recalled.text,
    }
  }

  const existingIds = new Set(current.files.map((file) => file.id))
  const remappedIds = new Map<string, string>()
  const recalledFiles = recalled.files.map((file) => {
    if (!existingIds.has(file.id)) {
      existingIds.add(file.id)
      return file
    }
    let suffix = 2
    let nextId = `${file.id}-${suffix}`
    while (existingIds.has(nextId)) {
      suffix += 1
      nextId = `${file.id}-${suffix}`
    }
    existingIds.add(nextId)
    remappedIds.set(file.id, nextId)
    return { ...file, id: nextId }
  })

  const recalledSegments: ComposerSegment[] = recalled.segments.map((part) =>
    part.type === 'attachment' && remappedIds.has(part.id)
      ? { type: 'attachment', id: remappedIds.get(part.id)! }
      : part,
  )

  const baseSegments: ComposerSegment[] =
    current.segments.length > 0
      ? current.segments
      : [
          ...(current.text ? [{ type: 'text' as const, text: current.text }] : []),
          ...current.files.map((file) => ({ type: 'attachment' as const, id: file.id })),
        ]

  const combinedSegments = normalizeComposerSegments([
    ...baseSegments,
    ...(baseSegments.length > 0 && recalledSegments.length > 0 ? [{ type: 'text' as const, text: '\n' }] : []),
    ...recalledSegments,
  ])

  return {
    files: [...current.files, ...recalledFiles],
    segments: combinedSegments,
    text: combinedSegments.flatMap((part) => (part.type === 'text' ? [part.text] : [])).join(''),
  }
}

/** Extract composer state (files, segments, text) from a queued composer document. */
export function queuedEditorState(document: JsonValue) {
  const files = restoredComposerFiles(document)
  let index = 0
  if (Array.isArray(document))
    for (const node of document)
      if (node && typeof node === 'object' && !Array.isArray(node) && node.type === 'activity') {
        const file = files[index++]!
        file.composerNode = node
        // Preview labels are shortened; editing must retain the full name.
        const activity = node.activity
        if (activity && typeof activity === 'object' && !Array.isArray(activity)) {
          const payload = activity.payload
          if (
            payload &&
            typeof payload === 'object' &&
            !Array.isArray(payload) &&
            payload.activity_type === 'resource' &&
            typeof payload.name === 'string'
          )
            file.filename = payload.name
        }
      }
  const segments: ComposerSegment[] = []
  index = 0
  if (Array.isArray(document))
    for (const node of document) {
      if (!node || typeof node !== 'object' || Array.isArray(node)) continue
      if (node.type === 'text' && typeof node.text === 'string') segments.push({ type: 'text', text: node.text })
      else if (node.type === 'activity') segments.push({ type: 'attachment', id: files[index++]!.id })
    }
  return { files, segments, text: segments.flatMap((part) => (part.type === 'text' ? [part.text] : [])).join('') }
}

export async function queuedEditorDocument(
  segments: ComposerSegment[],
  files: AttachedFile[],
  prepare: (file: AttachedFile) => Promise<JsonValue>,
): Promise<JsonValue[]> {
  const nodes = new Map<string, JsonValue>()
  for (const file of files) {
    const node = syncResourceComposerNode(file, file.composerNode ?? (await prepare(file)))
    nodes.set(file.id, node)
  }
  const document: JsonValue[] = []
  const used = new Set<string>()
  for (const part of segments) {
    if (part.type === 'text') {
      if (part.text) document.push({ type: 'text', text: part.text })
    } else if (nodes.has(part.id) && !used.has(part.id)) {
      document.push(nodes.get(part.id)!)
      used.add(part.id)
    }
  }
  for (const [id, node] of nodes) if (!used.has(id)) document.push(node)
  return document
}
