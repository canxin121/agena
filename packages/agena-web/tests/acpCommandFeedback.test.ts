import { describe, expect, test } from 'bun:test'
import { createPinia, disposePinia, setActivePinia } from 'pinia'

import { waitForSessionCompaction } from '../src/lib/cacheBustGuard'
import { projectLocalPart } from '../src/pages/chat/transcriptProjection'
import {
  isExternalAgentCompactCommand,
  noticeStatusOverride,
  parseExternalAgentCommandDisplay,
} from '../src/pages/chat/transcriptPartPresentation'
import { buildExternalAgentSessionCommands, matchSlashCommand } from '../src/pages/chat/useChatCommands'
import { useChatStore } from '../src/stores/chat'
import type { AgenaExecutionState } from '../src/stores/chat/api'
import type { ExternalAgentCommand } from '../src/types/chat'

describe('ACP command display and notice presentation', () => {
  test('parseExternalAgentCommandDisplay extracts native command token and arguments', () => {
    expect(parseExternalAgentCommandDisplay('/agent:compact')).toEqual({
      name: 'compact',
      command: '/compact',
      args: '',
      raw: '/agent:compact',
    })
    expect(parseExternalAgentCommandDisplay('  /AGENT:compact keep architectural decisions  ')).toEqual({
      name: 'compact',
      command: '/compact',
      args: 'keep architectural decisions',
      raw: '/AGENT:compact keep architectural decisions',
    })
    expect(parseExternalAgentCommandDisplay('/compact')).toBeNull()
    expect(parseExternalAgentCommandDisplay('//agent:compact')).toBeNull()
    expect(parseExternalAgentCommandDisplay('/agent:/nested')).toBeNull()
    expect(parseExternalAgentCommandDisplay('hello world')).toBeNull()

    // In external agent sessions, bare known commands (including replayed
    // Antigravity history such as `/compact` or `/plan ...`) also render as
    // structured command chips while rejecting file paths and unknown words.
    expect(parseExternalAgentCommandDisplay('/compact', { isExternalAgent: true })).toEqual({
      name: 'compact',
      command: '/compact',
      args: '',
      raw: '/compact',
    })
    expect(
      parseExternalAgentCommandDisplay('/plan design auth layer', { isExternalAgent: true }),
    ).toEqual({
      name: 'plan',
      command: '/plan',
      args: 'design auth layer',
      raw: '/plan design auth layer',
    })
    expect(
      parseExternalAgentCommandDisplay('/custom-cmd --fast', {
        isExternalAgent: true,
        knownCommands: ['custom-cmd'],
      }),
    ).toEqual({
      name: 'custom-cmd',
      command: '/custom-cmd',
      args: '--fast',
      raw: '/custom-cmd --fast',
    })
    expect(parseExternalAgentCommandDisplay('/home/canxin/file.ts', { isExternalAgent: true })).toBeNull()
    expect(parseExternalAgentCommandDisplay('//compact', { isExternalAgent: true })).toBeNull()
    expect(parseExternalAgentCommandDisplay('/unknown', { isExternalAgent: true })).toBeNull()

    expect(isExternalAgentCompactCommand('/agent:compact')).toBe(true)
    expect(isExternalAgentCompactCommand('/compact', true)).toBe(true)
    expect(isExternalAgentCompactCommand('/compact keep edits', true)).toBe(true)
    expect(isExternalAgentCompactCommand('/compact', false)).toBe(false)
    expect(isExternalAgentCompactCommand('/agent:goal build it', true)).toBe(false)
  })

  test('noticeStatusOverride styles external agent warnings distinctly', () => {
    const warning = projectLocalPart(
      {
        id: '10',
        type: 'tool',
        agenaKind: 'notice',
        partState: 'completed',
        agenaContent: {
          kind: 'external_agent_warning',
          title: 'Antigravity',
          summary: 'Nothing to compact yet.',
        },
      },
      'assistant',
    )
    expect(noticeStatusOverride(warning)?.tone).toBe('warning')

    const info = projectLocalPart(
      {
        id: '11',
        type: 'tool',
        agenaKind: 'notice',
        partState: 'completed',
        agenaContent: {
          kind: 'external_agent_command',
          title: 'Antigravity · /clear',
          summary: 'Antigravity completed /clear.',
        },
      },
      'assistant',
    )
    expect(noticeStatusOverride(info)).toBeNull()
  })

  test('ACP compaction and command notice parts project cleanly like native Agena parts', () => {
    const labels = {
      compaction: 'Compaction',
      compactionUnchanged: 'Context is already compact; the existing history was kept.',
      compactionTokens: (before: number, after: number) => `${before} → ${after} tokens`,
    }

    const tokenCompaction = projectLocalPart(
      {
        id: '21',
        type: 'compaction',
        agenaKind: 'compaction',
        partState: 'completed',
        agenaContent: {
          outcome: 'compacted',
          run_kind: 'compaction',
          checkpoint: { before_tokens: 18500, after_tokens: 4200 },
        },
      },
      'assistant',
      labels,
    )
    expect(tokenCompaction.kind).toBe('compaction')
    expect(tokenCompaction.title).toBe('Compaction')
    expect(tokenCompaction.summary).toBe('18500 → 4200 tokens')

    const summaryCompaction = projectLocalPart(
      {
        id: '22',
        type: 'compaction',
        agenaKind: 'compaction',
        partState: 'completed',
        agenaContent: {
          outcome: 'compacted',
          run_kind: 'compaction',
          summary: '## Summary\nKept key edits.',
        },
      },
      'assistant',
      labels,
    )
    expect(summaryCompaction.kind).toBe('compaction')
    expect(summaryCompaction.summary).toBe('## Summary\nKept key edits.')

    const errorNotice = projectLocalPart(
      {
        id: '23',
        type: 'tool',
        agenaKind: 'notice',
        partState: 'failed',
        agenaContent: {
          kind: 'external_agent_error',
          title: 'Antigravity',
          summary: 'Compaction failed.',
          detail: 'Rate limit exceeded.',
        },
      },
      'assistant',
      labels,
    )
    expect(errorNotice.kind).toBe('notice')
    expect(errorNotice.defaultExpanded).toBe(true)

    const messageNotice = projectLocalPart(
      {
        id: '24',
        type: 'tool',
        agenaKind: 'notice',
        partState: 'completed',
        agenaContent: {
          kind: 'external_agent_message',
          title: 'Antigravity · /usage',
          summary: 'Usage summary',
          detail: 'Line 1\nLine 2',
        },
      },
      'assistant',
      labels,
    )
    expect(messageNotice.kind).toBe('notice')
    expect(messageNotice.defaultExpanded).toBe(true)
  })
})

describe('ACP slash command catalog aliases and optional arguments', () => {
  test('maps non-conflicting bare commands like /compact to /agent:compact and treats [hint] as optional', () => {
    const acpCommands: ExternalAgentCommand[] = [
      {
        name: 'compact',
        description: 'Compact the native Antigravity conversation',
        argument_hint: '[message]',
        skill: false,
      },
      {
        name: 'goal',
        description: 'Run autonomous goal',
        argument_hint: '<objective>',
        skill: false,
      },
    ]

    const commands = buildExternalAgentSessionCommands(
      [],
      {
        sessionId: String(2 ** 52 + 1),
        label: 'Antigravity',
        commands: acpCommands,
      },
      'Skills',
    )

    const matchedCompact = matchSlashCommand(commands, '/compact keep API details')
    expect(matchedCompact?.command.kind).toBe('external')
    expect(matchedCompact?.command.name).toBe('agent:compact')
    expect(matchedCompact?.command.requiresArguments).toBe(false)
    expect(matchedCompact?.args).toBe('keep API details')

    const matchedGoal = matchSlashCommand(commands, '/goal ship feature')
    expect(matchedGoal?.command.kind).toBe('external')
    expect(matchedGoal?.command.name).toBe('agent:goal')
    expect(matchedGoal?.command.requiresArguments).toBe(true)
    expect(matchedGoal?.args).toBe('ship feature')

    // Local Agena /usage must not shadow Antigravity's native /usage command in ACP sessions.
    const withLocalUsage = buildExternalAgentSessionCommands(
      [
        {
          kind: 'builtin',
          id: 'agena.commands.usage',
          name: 'usage',
          action: 'usage',
          aliases: [],
          usage: '',
          requiresArguments: false,
          acceptsEmptyInput: true,
          docs: {},
          command: {} as never,
          description: 'Local usage',
          arguments: '',
        },
      ],
      {
        sessionId: String(2 ** 52 + 1),
        label: 'Antigravity',
        commands: [
          {
            name: 'usage',
            description: 'Show session token usage and account quota',
            skill: false,
          },
          {
            name: 'run-workflow',
            description: 'Run a dynamic workflow',
            argument_hint: '<task>',
            skill: false,
          },
        ],
      },
      'Skills',
    )
    const matchedUsage = matchSlashCommand(withLocalUsage, '/usage')
    expect(matchedUsage?.command.kind).toBe('external')
    expect(matchedUsage?.command.name).toBe('agent:usage')
    expect(matchedUsage?.command.requiresArguments).toBe(false)
    expect(parseExternalAgentCommandDisplay('/usage', { isExternalAgent: true })?.name).toBe('usage')
    expect(parseExternalAgentCommandDisplay('/run-workflow audit', { isExternalAgent: true })?.name).toBe(
      'run-workflow',
    )
  })
})

describe('ACP compaction settlement and live SSE deduplication', () => {
  test('waitForSessionCompaction tracks external_agent_details.compactions until terminal state', async () => {
    const snapshots = [
      {
        session: { state: { kind: 'ready' } },
        parts: [],
        execution: {
          external_agent_details: {
            compactions: [{ id: 'c1', status: 'in_progress', summary: '' }],
          },
        },
      },
      {
        session: { state: { kind: 'ready' } },
        parts: [],
        execution: {
          external_agent_details: {
            compactions: [{ id: 'c1', status: 'completed', summary: 'Done.' }],
          },
        },
      },
    ] as unknown as AgenaExecutionState[]

    let idx = 0
    const okResult = await waitForSessionCompaction('4503599627370497', {
      pollIntervalMs: 5,
      timeoutMs: 2_000,
      fetchState: async () => snapshots[Math.min(idx++, snapshots.length - 1)],
    })
    expect(okResult.ok).toBe(true)

    const failedResult = await waitForSessionCompaction('4503599627370497', {
      pollIntervalMs: 5,
      timeoutMs: 2_000,
      fetchState: async () =>
        ({
          session: { state: { kind: 'ready' } },
          parts: [],
          execution: {
            external_agent_details: {
              compactions: [{ id: 'c2', status: 'failed', summary: '', error: 'boom' }],
            },
          },
        }) as unknown as AgenaExecutionState,
    })
    expect(failedResult.ok).toBe(false)
    expect(failedResult.reason).toBe('failed')
  })

  test('live SSE renders standalone compaction immediately and deduplicates if later re-anchored', () => {
    const pinia = createPinia()
    setActivePinia(pinia)
    try {
      const chat = useChatStore(pinia)
      const sid = String(2 ** 52 + 88)
      chat.selectedSessionId = sid

      // User submits /agent:compact
      chat.applyEvent({
        type: 'session_changed',
        properties: {
          kind: 'part_updated',
          session_id: Number(sid),
          part: {
            part_id: 100,
            kind: 'text',
            role: 'user',
            state: 'completed',
            run_state: 'completed',
            message_boundary: true,
            run_id: 100,
            message_id: 100,
            revision: 1,
            created_at_ms: 1000,
            updated_at_ms: 1000,
            content: { text: '/agent:compact', run_kind: 'user_send' },
          },
        },
      })

      // Live standalone compaction part arrives immediately over SSE
      chat.applyEvent({
        type: 'session_changed',
        properties: {
          kind: 'part_updated',
          session_id: Number(sid),
          part: {
            part_id: 101,
            kind: 'compaction',
            role: 'assistant',
            state: 'completed',
            run_state: 'completed',
            message_boundary: true,
            run_id: 101,
            message_id: 100,
            revision: 1,
            created_at_ms: 1005,
            updated_at_ms: 1005,
            summary: 'Antigravity compacted the conversation context.',
            content: { outcome: 'compacted', run_kind: 'compaction' },
          },
        },
      })

      let loaded = chat.getMessagesForSession(sid)
      expect(loaded).toHaveLength(2)
      expect(loaded[1].info.id).toBe('101')
      expect(loaded[1].parts[0].agenaKind).toBe('compaction')

      // If a text reply later anchors the attempt to run 102 and re-projects part 101 under run 102,
      // part 101 is cleanly moved without leaving a duplicate standalone wrapper.
      chat.applyEvent({
        type: 'session_changed',
        properties: {
          kind: 'part_updated',
          session_id: Number(sid),
          part: {
            part_id: 102,
            kind: 'text',
            role: 'assistant',
            state: 'completed',
            run_state: 'completed',
            message_boundary: true,
            run_id: 102,
            message_id: 100,
            revision: 1,
            created_at_ms: 1010,
            updated_at_ms: 1010,
            content: { text: 'Done.' },
          },
        },
      })
      chat.applyEvent({
        type: 'session_changed',
        properties: {
          kind: 'part_updated',
          session_id: Number(sid),
          part: {
            part_id: 101,
            kind: 'compaction',
            role: 'assistant',
            state: 'completed',
            message_boundary: false,
            run_id: 102,
            message_id: 100,
            revision: 2,
            created_at_ms: 1005,
            updated_at_ms: 1007,
            summary: 'Antigravity compacted the conversation context.',
            content: { outcome: 'compacted', run_kind: 'compaction' },
          },
        },
      })

      loaded = chat.getMessagesForSession(sid)
      expect(loaded).toHaveLength(2)
      expect(loaded[1].info.id).toBe('102')
      expect(loaded[1].parts.map((part) => part.id)).toEqual(['101', '102'])
    } finally {
      disposePinia(pinia)
      setActivePinia(undefined)
    }
  })
})
