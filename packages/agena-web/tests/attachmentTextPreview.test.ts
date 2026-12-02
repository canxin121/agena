import { expect, test } from 'bun:test'
import { effectScope, ref } from 'vue'
import { attachmentPlaceholder } from '../src/pages/chat/attachmentPlaceholder'
import { useChatAttachments } from '../src/pages/chat/useChatAttachments'

test('pasted attachment previews normalize text past the former UTF-16 cutoff', async () => {
  const scope = effectScope()
  try {
    const text = ' '.repeat(2047) + '𠮷  and more'
    const attachments = scope.run(() =>
      useChatAttachments({
        composerRef: ref(null),
        toasts: {
          push: (_kind, message) => {
            throw new Error(message)
          },
        },
      }),
    )!
    await attachments.handlePaste({
      preventDefault() {},
      clipboardData: { getData: () => text },
    } as unknown as ClipboardEvent)
    const [attached] = attachments.attachedFiles.value
    expect(attached?.pastePreview).toBe('𠮷 and more')
    expect(await attached?.blob?.text()).toBe(text)
  } finally {
    scope.stop()
  }
})

test('attachment placeholders retain the ordinal and whole graphemes', () => {
  expect(attachmentPlaceholder('🇺🇳'.repeat(25), { ordinal: 2 })).toBe(`[#2 ${'🇺🇳'.repeat(23)}…]`)
})
