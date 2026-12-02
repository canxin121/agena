import { expect, test } from 'bun:test'
import { computed } from 'vue'
import {
  createTerminalOutputBuffers,
  TERMINAL_OUTPUT_MAX_BYTES,
  TerminalOutputBuffer,
} from '../src/features/terminal/lib/terminalOutputBuffer'
import {
  createUniqueTerminalSessionName,
  normalizeTerminalSessionName,
} from '../src/features/terminal/lib/sessionNameKey'
import { getTerminalUiState } from '../src/features/terminal/api/terminalApi'

test('terminal replay measures UTF-8 and keeps an oversized newest chunk intact', () => {
  const buffer = new TerminalOutputBuffer(7)
  buffer.append('中')
  buffer.append('😀')
  expect(buffer.text()).toBe('中😀')
  expect(buffer.byteLength).toBe(7)
  expect(buffer.evicted).toBe(false)

  buffer.append('!')
  expect(buffer.text()).toBe('😀!')
  expect(buffer.byteLength).toBe(5)
  expect(buffer.evicted).toBe(true)

  const oversized = '\x1b[31m😀😀'
  buffer.append(oversized)
  expect(buffer.text()).toBe(oversized)
  expect(buffer.byteLength).toBe(13)
  buffer.append('')
  expect(buffer.text()).toBe(oversized)
  buffer.append('next')
  expect(buffer.text()).toBe('next')
  expect(buffer.byteLength).toBe(4)
  expect(buffer.evicted).toBe(true)
})

test('the eviction notice is reactive, session-local and reset with the buffer', () => {
  const buffers = createTerminalOutputBuffers()
  const firstEvicted = computed(() => buffers.get('first')?.evicted ?? false)
  const secondEvicted = computed(() => buffers.get('second')?.evicted ?? false)
  const oversized = 'é'.repeat(TERMINAL_OUTPUT_MAX_BYTES / 2 + 1)
  expect(firstEvicted.value).toBe(false)
  buffers.append('first', oversized)
  expect(buffers.get('first')?.text()).toBe(oversized)
  expect(firstEvicted.value).toBe(false)
  buffers.append('first', 'new')
  expect(firstEvicted.value).toBe(true)
  expect(secondEvicted.value).toBe(false)
  buffers.delete('first')
  expect(firstEvicted.value).toBe(false)
})

test('terminal names fit the wire limit without cutting clusters or suffixes', () => {
  expect(normalizeTerminalSessionName('😀'.repeat(85))).toBe('😀'.repeat(80))
  expect(normalizeTerminalSessionName('x'.repeat(79) + '🇺🇳')).toBe('x'.repeat(79))
  expect(normalizeTerminalSessionName('x'.repeat(79) + 'e\u0301')).toBe('x'.repeat(79))
  expect(normalizeTerminalSessionName('name\ud83d')).toBe('name�')

  const name = 'x'.repeat(75) + '👩‍💻'
  const used = new Set([name])
  expect(createUniqueTerminalSessionName(name, used)).toBe('x'.repeat(75) + ' (2)')
  expect(createUniqueTerminalSessionName(name, used)).toBe('x'.repeat(75) + ' (3)')
})

test('terminal API names match the same normalization used at creation and display', async () => {
  const originalFetch = globalThis.fetch
  const name = '  ' + '😀'.repeat(78) + '\t 🇺🇳 tail'
  try {
    globalThis.fetch = (async (url) => {
      expect(String(url)).toEndWith('/api/v1/workbench/terminal/state')
      return Response.json({ sessionIds: ['test'], sessionMetaById: { test: { name } } })
    }) as typeof fetch
    const state = await getTerminalUiState()
    expect(state.sessionMetaById.test?.name).toBe('😀'.repeat(78))
    expect(state.sessionMetaById.test?.name).toBe(normalizeTerminalSessionName(name))
  } finally {
    globalThis.fetch = originalFetch
  }
})
