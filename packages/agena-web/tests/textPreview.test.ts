import { expect, test } from 'bun:test'
import {
  CODE_COLLAPSE_CHAR_LIMIT,
  CODE_COLLAPSE_LINE_LIMIT,
  CODE_PREVIEW_MAX_CHARS,
  CODE_PREVIEW_MAX_LINES,
  codeBlockPreview,
  codeLineCount,
  extractSingleLineExcerpt,
  normalizeNewlines,
  truncateGraphemes,
  truncateUtf8Bytes,
} from '../src/lib/textPreview'
import { renderMarkdown } from '../src/lib/markdown'

const clusters = ['𠮷', '🇺🇳', '👩🏽‍💻', 'e\u0301']
const unicode = clusters.join('')

test('grapheme budgets include the marker and stop lazily for head previews', () => {
  expect(truncateGraphemes(unicode, 4)).toEqual({ text: unicode, truncated: false, omittedCount: 0 })
  expect(truncateGraphemes(unicode, 3)).toEqual({ text: '𠮷🇺🇳…', truncated: true })
  expect(truncateGraphemes(unicode, 3, { strategy: 'middle' })).toEqual({
    text: '𠮷…e\u0301',
    truncated: true,
    omittedCount: 2,
  })
  expect(truncateGraphemes(unicode, 3, { strategy: 'tail' })).toEqual({
    text: '…👩🏽‍💻e\u0301',
    truncated: true,
    omittedCount: 2,
  })
  expect(truncateGraphemes(' abc\r\n \t de ', 4, { marker: '..', normalizeWhitespace: true })).toEqual({
    text: 'ab..',
    truncated: true,
    omittedCount: 4,
  })
  expect(truncateGraphemes(unicode, 0)).toEqual({ text: '', truncated: true })

  // A combining mark right after an ASCII prefix must not be split at the edge.
  expect(truncateGraphemes('abc\u0301def', 3)).toEqual({ text: 'ab…', truncated: true })
  expect(truncateGraphemes('abc\u0301', 3)).toEqual({ text: 'abc\u0301', truncated: false, omittedCount: 0 })

  // Large Unicode inputs stay lazy for head previews without full-string grapheme arrays.
  const large = '界'.repeat(200_000)
  expect(truncateGraphemes(large, 5)).toEqual({ text: '界界界界…', truncated: true })
})

test('the code-point fallback keeps surrogate pairs, flag pairs, joined emoji and marks together', () => {
  const descriptor = Object.getOwnPropertyDescriptor(Intl, 'Segmenter')!
  try {
    Object.defineProperty(Intl, 'Segmenter', { ...descriptor, value: undefined })
    for (let index = 1; index < clusters.length; index++) {
      expect(truncateGraphemes(unicode, index, { marker: '' })).toEqual({
        text: clusters.slice(0, index).join(''),
        truncated: true,
      })
    }
    expect(truncateGraphemes('🇺🇳🇨🇳🇮🇳', 2).text).toBe('🇺🇳…')
  } finally {
    Object.defineProperty(Intl, 'Segmenter', descriptor)
  }
})

test('UTF-8 previews leave complete code points within the byte budget', () => {
  expect(truncateUtf8Bytes('é𠮷tail', 8)).toEqual({ text: 'é…', truncated: true, omittedCount: 8 })
  expect(truncateUtf8Bytes('é𠮷tail', 6, { marker: '' })).toEqual({
    text: 'é𠮷',
    truncated: true,
    omittedCount: 4,
  })
  expect(truncateUtf8Bytes('é𠮷tail', 2)).toEqual({ text: 'é', truncated: true, omittedCount: 8 })
  expect(truncateUtf8Bytes(' \r\n é  ', 2, { normalizeWhitespace: true })).toEqual({
    text: 'é',
    truncated: false,
    omittedCount: 0,
  })
  expect(truncateUtf8Bytes('\ufeffabc', 4, { marker: '' }).text).toBe('\ufeffa')
})

test('single-line excerpts skip a leading heading, preserve its standalone form, and show continuation', () => {
  expect(extractSingleLineExcerpt(' # Title\r\n\r\n  A\t B\r\nDetail ', 12, { skipLeadingHeading: true })).toEqual({
    text: 'A B…',
    truncated: true,
  })
  expect(extractSingleLineExcerpt('# Title', 12, { skipLeadingHeading: true })).toEqual({
    text: '# Title',
    truncated: false,
    omittedCount: 0,
  })
  expect(extractSingleLineExcerpt(unicode, 2)).toEqual({ text: '𠮷🇺🇳…', truncated: true })
  expect(extractSingleLineExcerpt('Already ends…', 20, { hasMore: true })).toEqual({
    text: 'Already ends…',
    truncated: true,
  })
})

test('code previews count and limit the same CRLF and CR lines and preserve Unicode at the character edge', () => {
  const lines = Array.from({ length: 30 }, (_, index) => `line ${index + 1}`)
  const code = normalizeNewlines(lines.map((line, index) => (index % 2 === 0 ? line + '\r\n' : line + '\r')).join(''))
  expect(codeLineCount(code)).toBe(31)
  expect(codeBlockPreview(code, CODE_PREVIEW_MAX_LINES, CODE_PREVIEW_MAX_CHARS)).toBe(lines.slice(0, 24).join('\n'))

  const prefix = 'x'.repeat(CODE_PREVIEW_MAX_CHARS - 1)
  expect(codeBlockPreview(prefix + 'e\u0301', CODE_PREVIEW_MAX_LINES, CODE_PREVIEW_MAX_CHARS)).toBe(prefix)
})

test('Markdown collapses at the shared thresholds and keeps the full source available for expanding and copying', () => {
  const fence = (code: string) => ['```text', code, '```'].join('\n')
  expect(renderMarkdown(fence('line\n'.repeat(CODE_COLLAPSE_LINE_LIMIT - 2) + 'last'))).toContain('data-oc-large="0"')
  expect(renderMarkdown(fence('line\n'.repeat(CODE_COLLAPSE_LINE_LIMIT - 1) + 'last'))).toContain('data-oc-large="1"')
  expect(renderMarkdown(fence('x'.repeat(CODE_COLLAPSE_CHAR_LIMIT - 1)))).toContain('data-oc-large="0"')
  expect(renderMarkdown(fence('x'.repeat(CODE_COLLAPSE_CHAR_LIMIT)))).toContain('data-oc-large="1"')

  const html = renderMarkdown(fence('line\r'.repeat(CODE_PREVIEW_MAX_LINES) + '<last line>'))
  const visibleCode = /<pre[^>]*><code[^>]*>([\s\S]*?)<\/code><\/pre>/.exec(html)?.[1]
  expect(visibleCode).toBe(Array(CODE_PREVIEW_MAX_LINES).fill('line').join('\n'))
  expect(html).toContain(
    '<template data-oc-code-source>' + 'line\n'.repeat(CODE_PREVIEW_MAX_LINES) + '&lt;last line&gt;\n</template>',
  )
})
