import type { JsonObject } from '@/types/json'
import { attachmentResourceKind, normalizeAttachmentMime } from './attachmentMedia'

export function resourceComposerNode(input: {
  sha256?: string
  delivery?: 'reference' | 'model_input'
  path: string
  filename: string
  mime: string
  size?: number
}): JsonObject {
  const mediaType = normalizeAttachmentMime(String(input.mime || ''), input.filename || input.path)
  const inline = input.path.startsWith('data:application/octet-stream;base64,')
  return {
    type: 'activity',
    activity: {
      id: globalThis.crypto.randomUUID(),
      ...(input.sha256 ? { provenance: { content_hash: input.sha256 } } : {}),
      payload: {
        activity_type: 'resource',
        delivery: inline ? 'model_input' : input.delivery || 'reference',
        kind: attachmentResourceKind(mediaType, input.filename || input.path),
        reference: inline
          ? { reference_type: 'url', url: input.path }
          : { reference_type: 'workspace_path', path: input.path },
        name: input.filename,
        ...(mediaType ? { media_type: mediaType } : {}),
        ...(typeof input.size === 'number' ? { size_bytes: input.size } : {}),
      },
    },
  }
}
