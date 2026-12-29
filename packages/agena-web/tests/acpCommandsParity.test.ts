import { describe, expect, test } from 'bun:test'
import {
  buildExternalAgentSessionCommands,
  matchSlashCommand,
  type BuiltInCommand,
} from '../src/pages/chat/useChatCommands'
import type { ClientCommandAction } from '../src/pages/chat/chatCommandsCatalog'

function builtin(action: ClientCommandAction, overrides: Partial<BuiltInCommand> = {}): BuiltInCommand {
  return {
    kind: 'builtin',
    id: `builtin.${action}`,
    action,
    name: action,
    description: `${action} command`,
    scope: 'Built-in',
    aliases: [],
    usage: '',
    arguments: '',
    requiresArguments: false,
    ...overrides,
  }
}

const UNLOCKED_ACTIONS: ClientCommandAction[] = [
  'side',
  'fork',
  'rewind',
  'rename',
  'favorite',
  'clear',
  'usage',
  'schedules',
  'children',
  'parent',
  'lineage',
  'btw',
]

const FILTERED_ACTIONS: ClientCommandAction[] = [
  'integrations',
  'assistant',
  'model',
  'compact',
  'hub',
]

describe('ACP external agent command parity', () => {
  test('keeps unlocked session commands available and filters Agena-only actions', () => {
    const localCommands = [
      ...UNLOCKED_ACTIONS.map((action) => builtin(action)),
      ...FILTERED_ACTIONS.map((action) => builtin(action)),
    ]

    const commands = buildExternalAgentSessionCommands(
      localCommands,
      {
        sessionId: '8918736555737089',
        label: 'Antigravity',
        commands: [],
      },
      'Skills',
    )

    for (const action of UNLOCKED_ACTIONS) {
      const match = matchSlashCommand(commands, `/${action}`)
      expect(match?.command.kind).toBe('builtin')
      expect(match?.command.name).toBe(action)
    }

    for (const action of FILTERED_ACTIONS) {
      expect(matchSlashCommand(commands, `/${action}`)).toBeNull()
      expect(commands.some((cmd) => cmd.name === action)).toBe(false)
    }
  })

  test('exposes bare alias for filtered external agent commands like compact', () => {
    const localCommands = [
      builtin('compact'),
      builtin('model'),
    ]

    const commands = buildExternalAgentSessionCommands(
      localCommands,
      {
        sessionId: '8918736555737089',
        label: 'Antigravity',
        commands: [
          { name: 'compact', description: 'Native compact' },
          { name: 'model', description: 'Native model', argument_hint: '[name]' },
        ],
      },
      'Skills',
    )

    const compactBare = matchSlashCommand(commands, '/compact')
    expect(compactBare?.command.kind).toBe('external')
    expect(compactBare?.command.name).toBe('agent:compact')
    expect(compactBare?.command.aliases).toEqual(['compact'])

    const compactQualified = matchSlashCommand(commands, '/agent:compact')
    expect(compactQualified?.command.kind).toBe('external')
    expect(compactQualified?.command.name).toBe('agent:compact')

    const modelBare = matchSlashCommand(commands, '/model fast')
    expect(modelBare?.command.kind).toBe('external')
    expect(modelBare?.command.name).toBe('agent:model')
    expect(modelBare?.args).toBe('fast')
    expect(modelBare?.command.requiresArguments).toBe(false)
  })

  test('gives unlocked builtin commands bare-name priority while keeping /agent:<name> accessible', () => {
    const localCommands = [
      builtin('fork'),
      builtin('rename', { usage: '<title>', arguments: '<title>', requiresArguments: true }),
      builtin('side', { aliases: ['agent:side'] }),
    ]

    const commands = buildExternalAgentSessionCommands(
      localCommands,
      {
        sessionId: '8918736555737089',
        label: 'Antigravity',
        commands: [
          { name: 'fork', description: 'Agent fork' },
          { name: 'rename', description: 'Agent rename' },
          { name: 'side', description: 'Agent side' },
        ],
      },
      'Skills',
    )

    for (const action of ['fork', 'rename', 'side'] as const) {
      const bareMatch = matchSlashCommand(commands, `/${action}`)
      expect(bareMatch?.command.kind).toBe('builtin')
      expect(bareMatch?.command.name).toBe(action)

      const qualifiedMatch = matchSlashCommand(commands, `/agent:${action}`)
      expect(qualifiedMatch?.command.kind).toBe('external')
      expect(qualifiedMatch?.command.name).toBe(`agent:${action}`)
      expect(qualifiedMatch?.command.aliases).toEqual([])
    }
  })
})
