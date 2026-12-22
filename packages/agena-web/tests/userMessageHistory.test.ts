import { describe, expect, test } from 'bun:test'

import {
  buildUserMessageHistoryItems,
  extractUserMessageText,
  extractUserPartText,
  filterUserMessageHistoryItems,
} from '../src/pages/chat/userMessageHistory'
import type { AgenaMessageIndexEntry, AgenaPart } from '../src/stores/chat/api'

describe('userMessageHistory', () => {
  test('extractUserMessageText skips synthetic/ignored parts and falls back to runContent', () => {
    expect(
      extractUserMessageText({
        info: { id: '1', role: 'user' },
        parts: [
          { type: 'text', text: 'hidden', synthetic: true },
          { type: 'text', text: 'ignored', ignored: true },
          { type: 'text', text: 'First line' },
          { type: 'text', text: 'Second line' },
        ],
      }),
    ).toBe('First line\nSecond line')

    expect(
      extractUserMessageText({
        info: {
          id: '2',
          role: 'user',
          runContent: {
            document: [{ activity: { payload: { name: 'report.pdf' } } }],
          },
        },
        parts: [],
      }),
    ).toBe('report.pdf')
  })

  test('extractUserPartText extracts text, document fallback, or summary', () => {
    const textPart = {
      part_id: 10,
      kind: 'text',
      role: 'user',
      state: 'completed',
      content: { text: 'Hello from older history' },
      sections: [],
    } as AgenaPart
    expect(extractUserPartText(textPart)).toBe('Hello from older history')

    const summaryPart = {
      part_id: 11,
      kind: 'text',
      role: 'user',
      state: 'completed',
      content: {},
      summary: 'Summary fallback',
      sections: [],
    } as AgenaPart
    expect(extractUserPartText(summaryPart)).toBe('Summary fallback')
  })

  test('buildUserMessageHistoryItems merges loaded messages with full session index and remote parts in ordinal order', () => {
    const loadedMessages = [
      {
        info: { id: '30', role: 'user', userMessageOrdinal: 3, time: { created: 3000 } },
        parts: [{ type: 'text', text: 'Third message' }],
      },
      {
        info: { id: '31', role: 'assistant', time: { created: 3100 } },
        parts: [{ type: 'text', text: 'Assistant reply' }],
      },
      {
        info: { id: '40', role: 'user', userMessageOrdinal: 4, time: { created: 4000 } },
        parts: [{ type: 'text', text: 'Fourth message' }],
      },
    ]

    const indexEntries: AgenaMessageIndexEntry[] = [
      { ordinal: 1, message_id: 10, anchor_part_id: 10, run_id: 10, role: 'user' },
      { ordinal: null, message_id: 11, anchor_part_id: 11, run_id: 11, role: 'assistant' },
      { ordinal: 2, message_id: 20, anchor_part_id: 20, run_id: 20, role: 'user' },
      { ordinal: 3, message_id: 30, anchor_part_id: 30, run_id: 30, role: 'user' },
    ]

    const remoteParts = new Map<string, AgenaPart>([
      [
        '10',
        {
          part_id: 10,
          kind: 'text',
          role: 'user',
          state: 'completed',
          content: { text: 'First historical message' },
          created_at_ms: 1000,
          sections: [],
        } as AgenaPart,
      ],
      [
        '20',
        {
          part_id: 20,
          kind: 'text',
          role: 'user',
          state: 'completed',
          content: { text: 'Second historical message' },
          created_at_ms: 2000,
          sections: [],
        } as AgenaPart,
      ],
    ])

    const items = buildUserMessageHistoryItems({
      messages: loadedMessages,
      serverUserMessageCount: 4,
      indexEntries,
      remotePartsById: remoteParts,
    })

    expect(items).toEqual([
      {
        id: '10',
        ordinal: 1,
        fullText: 'First historical message',
        preview: 'First historical message',
        createdAt: 1000,
        loaded: false,
      },
      {
        id: '20',
        ordinal: 2,
        fullText: 'Second historical message',
        preview: 'Second historical message',
        createdAt: 2000,
        loaded: false,
      },
      {
        id: '30',
        ordinal: 3,
        fullText: 'Third message',
        preview: 'Third message',
        createdAt: 3000,
        loaded: true,
      },
      {
        id: '40',
        ordinal: 4,
        fullText: 'Fourth message',
        preview: 'Fourth message',
        createdAt: 4000,
        loaded: true,
      },
    ])
  })

  test('filterUserMessageHistoryItems matches by text and by ordinal number', () => {
    const items = [
      { id: '1', ordinal: 1, fullText: 'Fix login redirect', preview: 'Fix login redirect', loaded: true },
      { id: '2', ordinal: 2, fullText: 'Add dark mode toggle', preview: 'Add dark mode toggle', loaded: true },
      { id: '3', ordinal: 12, fullText: 'Update deployment script', preview: 'Update deployment script', loaded: true },
    ]

    expect(filterUserMessageHistoryItems(items, '').length).toBe(3)
    expect(filterUserMessageHistoryItems(items, 'DARK').map((item) => item.id)).toEqual(['2'])
    expect(filterUserMessageHistoryItems(items, '#12').map((item) => item.id)).toEqual(['3'])
    expect(filterUserMessageHistoryItems(items, '2').map((item) => item.id)).toEqual(['2'])
    expect(filterUserMessageHistoryItems(items, 'nonexistent')).toEqual([])
  })
})
