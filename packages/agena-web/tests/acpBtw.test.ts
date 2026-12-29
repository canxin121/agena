import { afterEach, describe, expect, test } from 'bun:test'
import { effectScope } from 'vue'
import { buildExternalAgentSessionCommands, matchSlashCommand, type LocalCommand } from '../src/pages/chat/useChatCommands'
import { askBtw, createBtwSession, disposeBtwSession } from '../src/pages/chat/btwRequest'
import { useBtw } from '../src/pages/chat/btwState'

const originalFetch = globalThis.fetch

afterEach(() => {
  globalThis.fetch = originalFetch
})

describe('Session-backed /btw support (native + ACP)', () => {
  test('keeps /btw available in external agent slash commands while filtering Agena-only actions', () => {
    const localCommands: LocalCommand[] = [
      {
        kind: 'builtin',
        action: 'btw',
        name: 'btw',
        description: 'Ask a temporary side question',
        scope: 'Built-in',
        aliases: [],
        arguments: '<question>',
        requiresArguments: true,
      },
      {
        kind: 'builtin',
        action: 'side',
        name: 'side',
        description: 'Open side thread',
        scope: 'Built-in',
        aliases: [],
        arguments: '',
        requiresArguments: false,
      },
      {
        kind: 'builtin',
        action: 'compact',
        name: 'compact',
        description: 'Compact conversation',
        scope: 'Built-in',
        aliases: [],
        arguments: '',
        requiresArguments: false,
      },
    ]

    const commands = buildExternalAgentSessionCommands(
      localCommands,
      {
        sessionId: '8918736555737089',
        label: 'Antigravity',
        commands: [
          { name: 'compact', description: 'Native compact' },
        ],
      },
      'Skills',
    )

    const btwMatch = matchSlashCommand(commands, '/btw what changed?')
    expect(btwMatch?.command.kind).toBe('builtin')
    expect(btwMatch?.command.name).toBe('btw')
    expect(btwMatch?.args).toBe('what changed?')
    expect(commands.some((cmd) => cmd.name === 'side')).toBe(true)
  })

  test('routes createBtwSession and disposeBtwSession to native vs ACP endpoints', async () => {
    const calls: Array<{ url: string; method: string }> = []
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      calls.push({ url: String(input), method: init?.method || 'GET' })
      if ((init?.method || 'GET') === 'DELETE') {
        return new Response(null, { status: 204 })
      }
      return new Response(
        JSON.stringify({ session_id: 9001, parent_session_id: 42, fork_head_part_id: 120 }),
        { status: 201, headers: { 'content-type': 'application/json' } },
      )
    }) as typeof fetch

    const nativeRes = await createBtwSession('42', 'Quick check')
    expect(nativeRes.session_id).toBe(9001)
    expect(nativeRes.fork_head_part_id).toBe(120)
    await disposeBtwSession('9001')

    await createBtwSession('8918736555737089', 'ACP check')
    await disposeBtwSession('8918736555737099')

    expect(calls).toEqual([
      { url: '/api/v1/sessions/42/btw/session', method: 'POST' },
      { url: '/api/v1/sessions/9001/btw/session', method: 'DELETE' },
      { url: '/api/v1/acp/sessions/8918736555737089/btw/session', method: 'POST' },
      { url: '/api/v1/acp/sessions/8918736555737099/btw/session', method: 'DELETE' },
    ])
  })

  test('useBtw forks once, supports multi-turn follow-ups, minimize, reset, and clear', async () => {
    let nextChildId = 500
    const created: string[] = []
    const retained: string[] = []
    const released: string[] = []
    const sent: Array<{ sid: string; text: string }> = []
    const aborted: string[] = []
    const disposed: string[] = []
    const clearedCache: string[] = []

    const scope = effectScope()
    const btw = scope.run(() =>
      useBtw({
        createSession: async (parentId) => {
          created.push(parentId)
          const id = nextChildId++
          return { session_id: id, parent_session_id: Number(parentId), fork_head_part_id: 88 }
        },
        disposeSession: async (childId) => {
          disposed.push(childId)
        },
        retainSession: (childId) => {
          retained.push(childId)
          return () => released.push(childId)
        },
        refreshMessages: async () => {},
        sendMessage: async (childId, text) => {
          sent.push({ sid: childId, text })
        },
        abortSession: async (childId) => {
          aborted.push(childId)
        },
        clearTranscriptCache: (childId) => {
          clearedCache.push(childId)
        },
      }),
    )!

    // Open with an initial question -> lazily forks child 500 and sends turn 1
    btw.open('42', 'First question')
    await new Promise((r) => setTimeout(r, 0))
    const state = btw.sessions.get('42')!
    expect(state.childSessionId).toBe('500')
    expect(state.forkHeadPartId).toBe('88')
    expect(state.expanded).toBe(true)
    expect(created).toEqual(['42'])
    expect(retained).toEqual(['500'])
    expect(sent).toEqual([{ sid: '500', text: 'First question' }])

    // Follow-up turn reuses the same forked child session 500
    state.draft = 'Follow-up question'
    await btw.submit('42')
    expect(created).toEqual(['42'])
    expect(sent).toEqual([
      { sid: '500', text: 'First question' },
      { sid: '500', text: 'Follow-up question' },
    ])

    // Minimize hides popup without disposing the session
    btw.minimize('42')
    expect(state.expanded).toBe(false)
    expect(disposed).toEqual([])

    // Stop forwards to abortSession on child 500
    btw.stop('42')
    expect(aborted).toEqual(['500'])

    // Reset disposes 500 and prepares a fresh fork on next message
    btw.reset('42')
    expect(released).toEqual(['500'])
    expect(disposed).toEqual(['500'])
    expect(clearedCache).toEqual(['500'])
    const resetState = btw.sessions.get('42')!
    expect(resetState.childSessionId).toBeNull()
    expect(resetState.expanded).toBe(true)

    resetState.draft = 'Fresh fork question'
    await btw.submit('42')
    expect(resetState.childSessionId).toBe('501')
    expect(sent.at(-1)).toEqual({ sid: '501', text: 'Fresh fork question' })

    // Clear disposes 501 and removes parent entry
    btw.clear('42')
    expect(btw.sessions.has('42')).toBe(false)
    expect(released).toEqual(['500', '501'])
    expect(disposed).toEqual(['500', '501'])

    scope.stop()
  })

  test('routes legacy askBtw to /api/v1/acp/sessions/<id>/btw for ACP sessions', async () => {
    const requestedUrls: string[] = []
    globalThis.fetch = (async (input: RequestInfo | URL) => {
      requestedUrls.push(String(input))
      const encoder = new TextEncoder()
      const body = new ReadableStream({
        start(controller) {
          controller.enqueue(
            encoder.encode('event: btw\ndata: {"question":"hi","text":"answer","done":true,"error":null}\n\n'),
          )
          controller.close()
        },
      })
      return new Response(body, {
        status: 200,
        headers: { 'content-type': 'text/event-stream' },
      })
    }) as typeof fetch

    const answers: Array<{ text: string; done: boolean }> = []
    await askBtw('8918736555737089', 'hi', new AbortController().signal, (answer) => {
      answers.push({ text: answer.text, done: answer.done })
    })

    expect(requestedUrls).toEqual(['/api/v1/acp/sessions/8918736555737089/btw'])
    expect(answers).toEqual([{ text: 'answer', done: true }])
  })
})

test('BtwSection renders inside tab portalTarget instead of global body overlay', () => {
  const { readFileSync } = require('node:fs')
  const btwSrc = readFileSync(new URL('../src/components/chat/BtwSection.vue', import.meta.url), 'utf8')
  const chatViewSrc = readFileSync(new URL('../src/pages/chat/ChatPageView.vue', import.meta.url), 'utf8')

  expect(btwSrc).not.toContain('<Teleport to="body">')
  expect(btwSrc).toContain('<Teleport v-if="portalTarget" :to="portalTarget">')
  expect(btwSrc).toContain('absolute inset-0 z-30')
  expect(btwSrc).not.toContain('fixed inset-0 z-50')
  expect(btwSrc).not.toContain('100vw')
  expect(btwSrc).toContain('!container.contains(target) && !container.contains(active)')
  expect(chatViewSrc).toContain(':portal-target="pageRef"')
})
