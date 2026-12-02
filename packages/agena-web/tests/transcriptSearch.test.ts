import { expect, test } from 'bun:test'
import { collectTranscriptSearchMatches, transcriptSearchRanges } from '../src/pages/chat/transcriptSearch'

test('expanded lowercase characters map matches to original UTF-16 highlight and jump offsets', () => {
  const text = '𠮷İ I İ NExT'
  const ranges = transcriptSearchRanges(text, 'i')
  expect(ranges).toEqual([
    { start: 2, end: 3 },
    { start: 4, end: 5 },
    { start: 6, end: 7 },
  ])
  expect(ranges.map(({ start, end }) => text.slice(start, end))).toEqual(['İ', 'I', 'İ'])
  expect(collectTranscriptSearchMatches([{ key: 'part', text, start: 100, end: 100 + text.length }], 'next')).toEqual([
    { key: 'part', textStart: 8, textEnd: 12, globalStart: 108, globalEnd: 112 },
  ])
})

test('ASCII search stays case-insensitive and non-ASCII queries match literally', () => {
  expect(transcriptSearchRanges('a Aa A', ' aa ')).toEqual([{ start: 2, end: 4 }])
  expect(transcriptSearchRanges('É é', 'é')).toEqual([{ start: 2, end: 3 }])
})
