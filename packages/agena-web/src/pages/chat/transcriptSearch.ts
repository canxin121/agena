import type { TextRange } from './transcriptTextCursor'

export type TranscriptSearchEntry = {
  key: string
  text: string
  start: number
  end: number
}

export type TranscriptSearchMatch = {
  key: string
  textStart: number
  textEnd: number
  globalStart: number
  globalEnd: number
}

function asciiCaseInsensitive(query: string): boolean {
  return /^[\x00-\x7F]*$/u.test(query)
}

function restoreSearchOffsets(text: string, ranges: TextRange[]): TextRange[] {
  const starts: number[] = []
  const ends: number[] = []
  let offset = 0
  for (const point of text) {
    const end = offset + point.length
    const lowerLength = point.toLowerCase().length
    for (let index = 0; index < lowerLength; index++) {
      starts.push(offset)
      ends.push(end)
    }
    offset = end
  }
  return ranges.map(({ start, end }) => ({ start: starts[start]!, end: ends[end - 1]! }))
}

export function transcriptSearchRanges(text: string, query: string): TextRange[] {
  const needle = query.trim()
  if (!needle) return []

  const insensitive = asciiCaseInsensitive(needle)
  const haystack = insensitive ? text.toLowerCase() : text
  const searched = insensitive ? needle.toLowerCase() : needle
  const ranges: TextRange[] = []
  let cursor = 0
  while (cursor < haystack.length) {
    const found = haystack.indexOf(searched, cursor)
    if (found < 0) break
    cursor = found + searched.length
    ranges.push({ start: found, end: cursor })
  }
  // Full lowercase can expand a single source code point (İ → i + combining dot).
  return ranges.length && haystack.length !== text.length ? restoreSearchOffsets(text, ranges) : ranges
}

export function collectTranscriptSearchMatches(
  entries: TranscriptSearchEntry[],
  query: string,
): TranscriptSearchMatch[] {
  const matches: TranscriptSearchMatch[] = []
  for (const entry of entries) {
    for (const range of transcriptSearchRanges(entry.text, query)) {
      matches.push({
        key: entry.key,
        textStart: range.start,
        textEnd: range.end,
        globalStart: entry.start + range.start,
        globalEnd: entry.start + range.end,
      })
    }
  }
  return matches.sort((left, right) => left.globalStart - right.globalStart || left.globalEnd - right.globalEnd)
}

export function nextTranscriptSearchMatchIndex(
  matches: TranscriptSearchMatch[],
  anchor: number,
  forward: boolean,
): number {
  if (!matches.length) return -1
  if (forward) {
    const next = matches.findIndex((match) => match.globalEnd > anchor)
    return next >= 0 ? next : 0
  }
  let previous = -1
  for (let index = 0; index < matches.length; index += 1) {
    if (matches[index].globalStart < anchor) previous = index
  }
  return previous >= 0 ? previous : matches.length - 1
}
