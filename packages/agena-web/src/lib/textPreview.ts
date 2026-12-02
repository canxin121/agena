export type TextPreviewResult = {
  text: string
  truncated: boolean
  /** Exact source units omitted from the preview when known without scanning an unbounded tail. */
  omittedCount?: number
}

type TextPreviewOptions = {
  marker?: string
  normalizeWhitespace?: boolean
}

const ELLIPSIS = '…'
const utf8Encoder = new TextEncoder()
const utf8Decoder = new TextDecoder('utf-8', { ignoreBOM: true })
let graphemeSegmenter: Intl.Segmenter | undefined

function simpleAscii(text: string): boolean {
  return !/[^\x00-\x7f]|\r\n/.test(text)
}

function* graphemes(text: string): Iterable<string> {
  if (typeof Intl !== 'undefined' && typeof Intl.Segmenter === 'function') {
    graphemeSegmenter ??= new Intl.Segmenter(undefined, { granularity: 'grapheme' })
    for (const { segment } of graphemeSegmenter.segment(text)) yield segment
    return
  }

  // Cover combining marks, flag pairs and joined emoji in the code-point fallback.
  let cluster = ''
  let previous = ''
  let regionalIndicators = 0
  for (const point of text) {
    const regional = /\p{Regional_Indicator}/u.test(point)
    const extendsCluster =
      /[\p{Mark}\p{Emoji_Modifier}\u200c\u200d\u{e0020}-\u{e007f}]/u.test(point) ||
      previous === '\u200d' ||
      (previous === '\r' && point === '\n') ||
      (regional && regionalIndicators % 2 === 1)
    if (cluster && !extendsCluster) {
      yield cluster
      cluster = ''
    }
    cluster += point
    regionalIndicators = regional ? regionalIndicators + 1 : 0
    previous = point
  }
  if (cluster) yield cluster
}

function graphemeCount(text: string): number {
  if (simpleAscii(text)) return text.length
  let count = 0
  for (const _ of graphemes(text)) count++
  return count
}

function normalizedText(text: string, options?: TextPreviewOptions): string {
  return options?.normalizeWhitespace ? text.replace(/\s+/g, ' ').trim() : text
}

function nonnegativeLimit(limit: number): number {
  return Math.max(0, Math.floor(limit) || 0)
}

/** The marker shares the grapheme budget and is skipped when it cannot fit. */
export function truncateGraphemes(
  text: string,
  maxGraphemes: number,
  options?: TextPreviewOptions & { strategy?: 'head' | 'middle' | 'tail' },
): TextPreviewResult {
  const value = normalizedText(text, options)
  const limit = nonnegativeLimit(maxGraphemes)
  if (value.length <= limit) return { text: value, truncated: false, omittedCount: 0 }

  const marker = options?.marker ?? ELLIPSIS
  const markerLength = graphemeCount(marker)
  const fits = markerLength <= limit
  const retained = limit - (fits ? markerLength : 0)
  const strategy = options?.strategy ?? 'head'

  if (strategy === 'head') {
    if (simpleAscii(value.slice(0, limit + 2))) {
      return {
        text: value.slice(0, retained) + (fits ? marker : ''),
        truncated: true,
        ...(simpleAscii(value) ? { omittedCount: value.length - retained } : {}),
      }
    }
    let seen = 0
    let prefixEnd = 0
    for (const segment of graphemes(value)) {
      if (seen < retained) prefixEnd += segment.length
      seen++
      if (seen > limit) {
        return { text: value.slice(0, prefixEnd) + (fits ? marker : ''), truncated: true }
      }
    }
    return { text: value, truncated: false, omittedCount: 0 }
  }

  const startLength = strategy === 'tail' ? 0 : Math.ceil(retained / 2)
  const endLength = retained - startLength
  if (simpleAscii(value)) {
    const start = value.slice(0, startLength)
    const end = endLength > 0 ? value.slice(value.length - endLength) : ''
    return { text: start + (fits ? marker : '') + end, truncated: true, omittedCount: value.length - retained }
  }

  let length = 0
  let startEnd = 0
  const tailRing: string[] = endLength > 0 ? new Array(endLength) : []
  for (const segment of graphemes(value)) {
    if (length < startLength) startEnd += segment.length
    if (endLength > 0) tailRing[length % endLength] = segment
    length++
  }
  if (length <= limit) return { text: value, truncated: false, omittedCount: 0 }

  let end = ''
  if (endLength > 0) {
    const oldest = length % endLength
    for (let i = 0; i < endLength; i++) end += tailRing[(oldest + i) % endLength]!
  }
  return {
    text: value.slice(0, startEnd) + (fits ? marker : '') + end,
    truncated: true,
    omittedCount: length - retained,
  }
}

/** The marker shares the UTF-8 byte budget and is skipped when it cannot fit. */
export function truncateUtf8Bytes(text: string, maxBytes: number, options?: TextPreviewOptions): TextPreviewResult {
  const value = normalizedText(text, options)
  const bytes = utf8Encoder.encode(value)
  const limit = nonnegativeLimit(maxBytes)
  if (bytes.length <= limit) return { text: value, truncated: false, omittedCount: 0 }

  const marker = options?.marker ?? ELLIPSIS
  const markerBytes = utf8Encoder.encode(marker).length
  const fits = markerBytes <= limit
  let end = limit - (fits ? markerBytes : 0)
  while (end > 0 && (bytes[end]! & 0xc0) === 0x80) end--
  return {
    text: utf8Decoder.decode(bytes.subarray(0, end)) + (fits ? marker : ''),
    truncated: true,
    omittedCount: bytes.length - end,
  }
}

/** Select the first body line, keeping up to the given number of source graphemes plus an ellipsis. */
export function extractSingleLineExcerpt(
  text: string,
  maxGraphemes: number,
  options?: { skipLeadingHeading?: boolean; hasMore?: boolean },
): TextPreviewResult {
  let start = 0
  while (start < text.length && /\s/.test(text[start]!)) start++
  const newlineMatch = /[\r\n\u2028\u2029]/.exec(text.slice(start))
  let lineStart = start
  let lineEnd = newlineMatch ? start + newlineMatch.index : text.length
  let hasTrailingLines = newlineMatch !== null

  if (options?.skipLeadingHeading && hasTrailingLines) {
    const firstRawLine = text.slice(lineStart, lineEnd)
    if (/^#{1,6}[ \t]+\S/.test(firstRawLine)) {
      let nextStart = lineEnd + 1
      while (nextStart < text.length && /\s/.test(text[nextStart]!)) nextStart++
      if (nextStart < text.length) {
        lineStart = nextStart
        const nextNewline = /[\r\n\u2028\u2029]/.exec(text.slice(lineStart))
        lineEnd = nextNewline ? lineStart + nextNewline.index : text.length
        hasTrailingLines = nextNewline !== null
      }
    }
  }

  const hasNonWhitespaceTail = hasTrailingLines && /\S/.test(text.slice(lineEnd))
  const firstLine = text.slice(lineStart, lineEnd)
  const excerpt = truncateGraphemes(firstLine, maxGraphemes, { marker: '', normalizeWhitespace: true })
  const truncated = excerpt.truncated || hasNonWhitespaceTail || options?.hasMore === true
  const prefix = excerpt.text.trimEnd()
  return {
    text: truncated && prefix && !prefix.endsWith(ELLIPSIS) ? prefix + ELLIPSIS : prefix,
    truncated,
    ...(truncated ? {} : { omittedCount: 0 }),
  }
}

function takeGraphemePrefix(text: string, limit: number, measure: (segment: string) => number): string {
  if (text.length <= limit) return text
  if (simpleAscii(text)) return text.slice(0, limit)
  let remaining = limit
  let end = 0
  for (const segment of graphemes(text)) {
    remaining -= measure(segment)
    if (remaining < 0) break
    end += segment.length
  }
  return text.slice(0, end)
}

/** Fit a code-point limit used by a transport or storage contract, keeping grapheme boundaries. */
export function truncateAtCodePointLimit(text: string, maxCodePoints: number): string {
  return takeGraphemePrefix(text, nonnegativeLimit(maxCodePoints), (segment) => Array.from(segment).length)
}

export const CODE_COLLAPSE_LINE_LIMIT = 18
export const CODE_COLLAPSE_CHAR_LIMIT = 1400
export const CODE_PREVIEW_MAX_LINES = 24
export const CODE_PREVIEW_MAX_CHARS = 4096

export function normalizeNewlines(text: string): string {
  return text.replace(/\r\n?/g, '\n')
}

export function codeLineCount(code: string): number {
  return code ? code.split('\n').length : 0
}

/** Limit a block whose newlines have already been normalized. */
export function codeBlockPreview(code: string, maxLines: number, maxChars: number): string {
  return takeGraphemePrefix(code.split('\n', maxLines).join('\n'), maxChars, (segment) => segment.length)
}
