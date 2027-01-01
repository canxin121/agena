import { describe, expect, test } from 'bun:test'
import { hasToolAttachmentOutput, isDeferredAttachmentOutput, toolOutputAttachments } from '../src/lib/toolAttachments'
import { projectLocalPart } from '../src/pages/chat/transcriptProjection'
import {
  jsonRecord,
  operationAttachmentPresentation,
  operationBodyBlocks,
  operationPresentationBlocks,
} from '../src/pages/chat/transcriptPartPresentation'
import type { TranscriptDisplayPart } from '../src/components/chat/messageList.types'
import { attachmentPreviewUrl, attachmentDownloadUrl } from '../src/lib/attachmentLinks'
import {
  attachmentResourceKind,
  classifyAttachmentPreviewMedia,
  normalizeAttachmentMime,
} from '../src/lib/attachmentMedia'
import { resourceComposerNode } from '../src/lib/composerAttachments'

const attachment = {
  kind: 'image',
  mime: 'image/png',
  filename: 'generated.png',
  source: { source: 'local_path', path: '/state/generated_images/46/generated.png' },
}

function presentedBlocks(display: TranscriptDisplayPart, output = display.source.agenaContent?.output) {
  return operationBodyBlocks(
    operationPresentationBlocks(display.source.agenaPresentation),
    jsonRecord(output).attachments,
  )
}

describe('attachment output presentation', () => {
  test('deferred payload does not hide attachments or collapse their operation', () => {
    const output = { payload: null, attachments: [attachment], truncated: false }
    expect(toolOutputAttachments(output)).toEqual([attachment])
    expect(isDeferredAttachmentOutput(output)).toBe(true)
    expect(isDeferredAttachmentOutput({ ...output, payload: { text: 'complete' } })).toBe(false)
    expect(hasToolAttachmentOutput({ output }, {})).toBe(true)
    const display = projectLocalPart(
      { id: '1129', agenaKind: 'tool_call', agenaContent: { name: 'image.generate', output } },
      'assistant',
    )
    expect(display.defaultExpanded).toBe(true)
    const blocks = presentedBlocks(display)
    expect(blocks).toHaveLength(1)
    const media = blocks[0]!.attachment
    expect(media).toMatchObject({
      kind: 'image',
      mime: 'image/png',
      path: attachment.source.path,
      label: 'generated.png',
    })
  })

  test('media blocks and the same output attachment are not shown twice', () => {
    const display = projectLocalPart(
      {
        id: '1129',
        agenaKind: 'tool_call',
        agenaContent: { name: 'image.generate', output: { payload: null, attachments: [attachment] } },
        agenaPresentation: {
          blocks: [
            {
              type: 'media',
              artifact: { uri: `file://${attachment.source.path}`, mime: 'image/png', name: 'generated.png' },
            },
          ],
        },
      },
      'assistant',
    )
    expect(display.defaultExpanded).toBe(true)
    expect(presentedBlocks(display)).toHaveLength(1)
  })

  test('files with the same hash remain distinct when their artifact names differ', () => {
    const sha256 = 'same-hash'
    const uri = `file://${attachment.source.path}`
    const display = projectLocalPart(
      {
        id: '1130',
        agenaKind: 'tool_call',
        agenaContent: { output: { attachments: [{ ...attachment, sha256 }] } },
        agenaPresentation: {
          blocks: ['generated.png', 'another.png'].map((name) => ({
            type: 'media',
            artifact: { uri, mime: 'image/png', name, sha256 },
          })),
        },
      },
      'assistant',
    )
    const attachments = presentedBlocks(display).map(({ attachment }) => attachment!)
    expect(attachments.map(({ label }) => label)).toEqual(['generated.png', 'another.png'])
    expect(new Set(attachments.map(({ key }) => key)).size).toBe(2)
  })

  test('identical PDFs in different directories keep both cards when also presented as Media', () => {
    const paths = ['dir-a/report.pdf', 'dir-b/report.pdf']
    const filename = 'report.pdf'
    const mime = 'application/pdf'
    const sha256 = 'ab'.repeat(32)
    const attachments = paths.map((path) => ({
      kind: 'file',
      filename,
      mime,
      sha256,
      page_count: 2,
      source: { source: 'local_path', path },
    }))
    const media = { type: 'media', artifact: { uri: `file://${paths[1]}`, name: filename, mime, sha256 } }
    const inlineMedia = { ...media, artifact: { ...media.artifact, uri: `data:${mime};base64,AA==` } }
    const unlocatedMedia = { type: 'media', artifact: { name: filename, mime, sha256 } }

    for (const blocks of [[], [media], [inlineMedia, media], [unlocatedMedia, media]]) {
      const display = projectLocalPart(
        {
          id: '1131',
          agenaKind: 'tool_call',
          agenaContent: { output: { attachments } },
          agenaPresentation: { blocks },
        },
        'assistant',
      )
      const cards = presentedBlocks(display).map(({ attachment }) => attachment!)
      expect(cards.sort((a, b) => a.path.localeCompare(b.path))).toEqual(
        paths.map((path) => expect.objectContaining({ path, label: filename, pageCount: 2 })),
      )
      expect(new Set(cards.map(({ key }) => key)).size).toBe(2)
    }
  })

  test('fs.read_media tool calls stay collapsed by default even with media attachments', () => {
    for (const name of ['fs.read_media', 'agena.fs.read_media', 'read_media']) {
      const display = projectLocalPart(
        {
          id: `read-media-${name}`,
          agenaKind: 'tool_call',
          agenaContent: {
            name,
            output: { payload: null, attachments: [attachment] },
          },
          agenaPresentation: {
            blocks: [
              {
                type: 'media',
                artifact: { uri: `file://${attachment.source.path}`, mime: 'image/png', name: 'page.png' },
              },
            ],
          },
        },
        'assistant',
      )
      expect(display.defaultExpanded).toBe(false)
    }
  })

  test('uploaded resource parts open by default; ordinary tools retain their prior default', () => {
    expect(
      projectLocalPart({ id: '1', agenaKind: 'file_ref', agenaContent: { attachments: [attachment] } }, 'user')
        .defaultExpanded,
    ).toBe(true)
    expect(
      projectLocalPart({ id: '2', agenaKind: 'tool_call', agenaContent: { name: 'shell.exec' } }, 'assistant')
        .defaultExpanded,
    ).toBe(false)
  })

  test('Media uses ArtifactRef and retired media envelopes are not interpreted', () => {
    for (const mime of ['audio/wav', 'video/webm', 'application/pdf']) {
      expect(
        operationAttachmentPresentation({
          type: 'media',
          artifact: { uri: '/api/v1/sessions/46/media?path=x', mime, name: 'file' },
        }),
      ).toMatchObject({ mime, url: '/api/v1/sessions/46/media?path=x', label: 'file' })
    }
    for (const type of ['image', 'audio', 'video', 'file']) {
      const old = { type, uri: '/old', mime: 'image/png', filename: 'old.png' }
      expect(operationAttachmentPresentation(old)).toBeNull()
      expect(hasToolAttachmentOutput({}, { blocks: [old] })).toBe(false)
    }
    expect(
      operationAttachmentPresentation({ type: 'media', artifact: { url: '/old', mime_type: 'image/png' } }),
    ).toBeNull()
    expect(toolOutputAttachments({ raw_output: { attachments: [attachment] } })).toEqual([])
  })

  test('source discriminants preserve current inline, provider-owned and unavailable descriptors', () => {
    for (const source of [
      { source: 'url', url: '/image' },
      { source: 'data_url', url: 'data:image/png;base64,AA==' },
      { source: 'base64', data: 'AA==' },
      { source: 'provider_data', route: 'provider:model', data: 'AA==' },
    ]) {
      expect(
        operationAttachmentPresentation({ type: 'output_attachment', attachment: { ...attachment, source } })?.url,
      ).toBeTruthy()
    }
    expect(
      operationAttachmentPresentation({
        type: 'output_attachment',
        attachment: {
          ...attachment,
          source: { source: 'unavailable', reason: 'revoked', path: '/must-not-open', url: '/must-not-open' },
        },
      }),
    ).toMatchObject({ unavailable: true, unavailableReason: 'revoked', url: '', path: '' })
    expect(
      operationAttachmentPresentation({
        type: 'output_attachment',
        attachment: { ...attachment, source: { source: 'file_id', file_id: 'opaque' } },
      }),
    ).toMatchObject({ url: '', path: '' })
    expect(
      operationAttachmentPresentation({ type: 'output_attachment', attachment: { mime: 'image/png', url: '/old' } }),
    ).toBeNull()
  })

  test.each([
    ['image', 'image/png', 'landscape.png'],
    ['image', 'image/svg+xml', 'chart.svg'],
    ['audio', 'audio/wav', 'audio.wav'],
    ['video', 'video/webm', 'video.webm'],
    ['file', 'application/pdf', 'report.pdf'],
  ])('%s output keeps one session-authorized attachment across Output reads and folds', (kind, mime, filename) => {
    const path = `/home/canxin/agena/ai-art/${filename}`
    const item = {
      kind,
      mime,
      filename,
      sha256: '823d5df7772c6aed3f983a9667efafed2c32d29405144485cc560d463a33c26b',
      size_bytes: 2849031,
      source: { source: 'local_path', path },
    }
    const output = { payload: null, attachments: [item], truncated: false }
    const display = projectLocalPart(
      {
        id: '1146',
        agenaKind: 'tool_call',
        partState: 'completed',
        agenaContent: { name: 'chatgpt.image_generate', output },
        agenaPresentation: {
          blocks: [
            { type: 'markdown', id: 'provider-meta', text: 'The generated result.' },
            { type: 'media', id: 'media', artifact: { uri: `file://${path}`, mime, name: filename } },
          ],
        },
      },
      'assistant',
    )
    expect(display.defaultExpanded).toBe(true)
    const complete = { ...output, payload: { text: 'The generated result.' } }
    for (const candidateOutput of [output, complete, null]) {
      const blocks = presentedBlocks(display, candidateOutput)
      const attachments = blocks.flatMap(({ attachment }) => (attachment ? [attachment] : []))
      expect(attachments).toHaveLength(1)
      const media = attachments[0]!
      expect(media).toMatchObject({ path, mime, label: filename })
      const href = attachmentPreviewUrl({ ...media, sessionId: '48', workspaceRoot: '/workspace/repo' })
      const url = new URL(href, 'https://example.test')
      expect(url.pathname).toBe('/api/v1/sessions/48/media')
      expect(url.searchParams.get('path')).toBe(path)
      expect(url.searchParams.has('token')).toBe(false)
      expect(attachmentDownloadUrl({ ...media, sessionId: '48' })).toBe(`${href}&download=true`)
      expect(attachmentPreviewUrl({ ...media, sessionId: '49' })).not.toBe(href)
    }
    expect(display.source.agenaContent.output).toEqual(output)
  })

  test('TypeScript and other source files mislabeled as video/audio normalize to file parts', () => {
    for (const [filename, rawMime, expectedMime] of [
      ['src/app.ts', 'video/mp2t', 'text/typescript'],
      ['src/types.d.ts', 'video/mp2t', 'text/typescript'],
      ['src/entry.mts', 'video/mp2t', 'text/typescript'],
      ['src/cjs.cts', 'video/mp2t', 'text/typescript'],
      ['go.mod', 'audio/x-mod', 'text/plain'],
      ['arch/board.dts', 'audio/vnd.dts', 'text/plain'],
    ] as const) {
      expect(normalizeAttachmentMime(rawMime, filename)).toBe(expectedMime)
      expect(attachmentResourceKind(rawMime, filename)).toBe('file')
      expect(
        classifyAttachmentPreviewMedia({
          kind: 'video',
          mime: rawMime,
          label: filename.split('/').pop()!,
          path: filename,
        }),
      ).toBe('file')

      const composerNode = resourceComposerNode({
        path: filename,
        filename: filename.split('/').pop()!,
        mime: rawMime,
        size: 128,
      }) as { activity: { payload: { kind: string; media_type: string } } }
      expect(composerNode.activity.payload.kind).toBe('file')
      expect(composerNode.activity.payload.media_type).toBe(expectedMime)

      // Even legacy persisted transcript parts with `kind: 'video'` and `mime: 'video/mp2t'`
      // render as text/file parts instead of video players.
      const legacyBlock = operationAttachmentPresentation({
        type: 'output_attachment',
        attachment: {
          kind: 'video',
          mime: rawMime,
          filename: filename.split('/').pop()!,
          source: { source: 'local_path', path: `/workspace/${filename}` },
        },
      })
      expect(legacyBlock).toMatchObject({ kind: 'file', mime: expectedMime })
      expect(classifyAttachmentPreviewMedia(legacyBlock!)).toBe('file')
    }

    expect(classifyAttachmentPreviewMedia({ kind: 'video', mime: 'video/mp4', label: 'demo.mp4' })).toBe('video')
    expect(classifyAttachmentPreviewMedia({ kind: 'audio', mime: 'audio/wav', label: 'note.wav' })).toBe('audio')
    expect(classifyAttachmentPreviewMedia({ kind: 'image', mime: 'image/svg+xml', label: 'icon.svg' })).toBe('image')
    expect(attachmentResourceKind('video/mp4', 'demo.mp4')).toBe('video')
  })
})
