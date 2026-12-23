import { describe, expect, it } from 'bun:test'

import type { NativeSessionStatus } from '@/features/sessions/api/nativeAgentSessions'
import {
  acpCanForkMessage,
  acpCanForkSession,
  acpCanRewindMessage,
  acpForkPointIds,
  acpIsMirroredSubagentSession,
  acpIsReadOnlyHistory,
  acpReadOnlyReason,
  acpRewindPointIds,
  acpSessionParentId,
  acpSupportsAdditionalDirectories,
  acpSupportsSystemPrompt,
  canPerformAcpComposerAction,
  externalAgentSuggestionLabel,
  groupAcpOptionChoices,
  MAX_ACP_ADDITIONAL_DIRECTORIES,
  mergeLiveAcpOptions,
  normalizeAdditionalDirectories,
  orderExtraAcpOptions,
  shouldAutoFetchAcpOptions,
  shouldAutoRefreshMissingModel,
  shouldHideAcpComposerOption,
  shouldRefreshAcpOptionsForMenu,
} from '@/pages/chat/acpSessionControls'
import {
  noticeStatusOverride,
  resolveAgentSessionBlock,
} from '@/pages/chat/transcriptPartPresentation'
import { projectLocalPart } from '@/pages/chat/transcriptProjection'
import type { ExternalAgentOptions } from '@/types/chat'

function makeStatus(overrides: Partial<NativeSessionStatus> = {}): NativeSessionStatus {
  return {
    kind: 'status',
    session: {
      native_id: 'native-1',
      cwd: '/repo',
      title: 'Session',
      updated_at: '2026-11-28T00:00:00Z',
    },
    native_status: 'open',
    additional_directories: ['/extra'],
    fork_points: [
      { message_id: 101, label: 'First prompt' },
      { message_id: 205, label: 'Second prompt' },
    ],
    rewind_points: [{ message_id: 205, label: 'Second prompt' }],
    capabilities: {
      status: true,
      title: true,
      close: true,
      delete: true,
      fork: true,
      fork_before_message: true,
      rewind_before_message: true,
      continue_conversation: true,
      additional_directories: true,
      system_prompt: true,
    },
    ...overrides,
  }
}

describe('acpSessionControls', () => {
  it('filters fork and rewind points strictly by advertised ACP capabilities', () => {
    const enabled = makeStatus()
    expect([...acpForkPointIds(enabled)]).toEqual(['101', '205'])
    expect([...acpRewindPointIds(enabled)]).toEqual(['205'])
    expect(acpCanForkMessage(enabled, '101')).toBe(true)
    expect(acpCanForkMessage(enabled, '999')).toBe(false)
    expect(acpCanRewindMessage(enabled, '205')).toBe(true)
    expect(acpCanRewindMessage(enabled, '101')).toBe(false)

    const disabled = makeStatus({
      capabilities: {
        ...makeStatus().capabilities,
        fork_before_message: false,
        rewind_before_message: false,
      },
    })
    expect(acpForkPointIds(disabled).size).toBe(0)
    expect(acpRewindPointIds(disabled).size).toBe(0)
    expect(acpCanForkMessage(disabled, '101')).toBe(false)
    expect(acpCanRewindMessage(disabled, '205')).toBe(false)
    expect(acpForkPointIds(null).size).toBe(0)
  })

  it('detects read-only history only when continue_conversation is explicitly false', () => {
    expect(acpIsReadOnlyHistory(null)).toBe(false)
    expect(acpIsReadOnlyHistory(makeStatus())).toBe(false)
    expect(
      acpIsReadOnlyHistory(
        makeStatus({
          capabilities: {
            ...makeStatus().capabilities,
            continue_conversation: undefined,
          },
        }),
      ),
    ).toBe(false)
    expect(
      acpIsReadOnlyHistory(
        makeStatus({
          capabilities: {
            ...makeStatus().capabilities,
            continue_conversation: false,
          },
        }),
      ),
    ).toBe(true)
  })

  it('checks session-level fork, directories, and system prompt capabilities', () => {
    const full = makeStatus()
    expect(acpCanForkSession(full)).toBe(true)
    expect(acpSupportsAdditionalDirectories(full)).toBe(true)
    expect(acpSupportsSystemPrompt(full)).toBe(true)

    const unstarted = makeStatus({ session: null })
    expect(acpCanForkSession(unstarted)).toBe(false)

    const limited = makeStatus({
      capabilities: {
        ...full.capabilities,
        fork: false,
        additional_directories: false,
        system_prompt: false,
      },
    })
    expect(acpCanForkSession(limited)).toBe(false)
    expect(acpSupportsAdditionalDirectories(limited)).toBe(false)
    expect(acpSupportsSystemPrompt(limited)).toBe(false)
  })

  it('normalizes, deduplicates, and caps additional workspace directories', () => {
    expect(normalizeAdditionalDirectories(['  /a  ', '', '  ', '/b', '/a', '/c '])).toEqual(['/a', '/b', '/c'])

    const oversized = Array.from({ length: 24 }, (_, idx) => `/dir-${idx}`)
    const capped = normalizeAdditionalDirectories(oversized)
    expect(capped.length).toBe(MAX_ACP_ADDITIONAL_DIRECTORIES)
    expect(capped[0]).toBe('/dir-0')
    expect(capped.at(-1)).toBe('/dir-15')
  })

  it('formats compact single-line labels from ACP prompt suggestions', () => {
    expect(
      externalAgentSuggestionLabel({
        prompt: [
          { type: 'text', text: 'Run\n  unit   tests  ' },
          { type: 'resource_link', uri: 'file:///repo/tests', name: 'tests/' },
        ],
      }),
    ).toBe('Run unit tests tests/')

    expect(
      externalAgentSuggestionLabel({
        prompt: [{ type: 'resource_link', uri: 'file:///repo/README.md', name: '' }],
      }),
    ).toBe('file:///repo/README.md')
  })

  it('orders ACP model_config and speed options ahead of generic config options', () => {
    const ordered = orderExtraAcpOptions([
      { id: 'custom_a', category: undefined },
      { id: 'fast_mode', category: 'speed' },
      { id: 'context_size', category: 'model_config' },
      { id: 'custom_b', category: 'other' },
      { id: 'temperature', category: 'model_config' },
    ])
    expect(ordered.map((item) => item.id)).toEqual(['context_size', 'temperature', 'fast_mode', 'custom_a', 'custom_b'])
  })

  it('groups ACP select choices by SessionConfigSelectGroup while keeping flat lists ungrouped', () => {
    expect(
      groupAcpOptionChoices([
        { value: 'a', name: 'A' },
        { value: 'b', name: 'B' },
      ]),
    ).toEqual([
      {
        group: null,
        choices: [
          { value: 'a', name: 'A' },
          { value: 'b', name: 'B' },
        ],
      },
    ])

    expect(
      groupAcpOptionChoices([
        { value: 'g1', name: 'Gemini', group: 'Google' },
        { value: 'c1', name: 'Claude', group: 'Anthropic' },
        { value: 'g2', name: 'Gemini Flash', group: 'Google' },
      ]),
    ).toEqual([
      {
        group: 'Google',
        choices: [
          { value: 'g1', name: 'Gemini', group: 'Google' },
          { value: 'g2', name: 'Gemini Flash', group: 'Google' },
        ],
      },
      {
        group: 'Anthropic',
        choices: [{ value: 'c1', name: 'Claude', group: 'Anthropic' }],
      },
    ])
  })

  it('preserves model and thought_level when incoming ACP options drop the model catalog', () => {
    const full: ExternalAgentOptions = {
      selection: {},
      options: [
        {
          id: 'model',
          kind: 'model',
          name: 'Model',
          type: 'select',
          current_value: 'gemini-4-neon',
          choices: [
            { value: 'gemini-4-neon', name: 'Gemini 4 Neon' },
            { value: 'orchestrator', name: 'Orchestrator' },
          ],
        },
        {
          id: 'thought_level',
          kind: 'thought_level',
          name: 'Thinking Level',
          type: 'select',
          current_value: 'xhigh',
          choices: [
            { value: 'high', name: 'High' },
            { value: 'xhigh', name: 'Extra' },
          ],
        },
        {
          id: 'mode',
          kind: 'mode',
          name: 'Mode',
          type: 'select',
          current_value: 'default',
          choices: [
            { value: 'default', name: 'Default' },
            { value: 'plan', name: 'Plan' },
          ],
        },
      ],
    }
    const degradedModeOnly: ExternalAgentOptions = {
      selection: {},
      options: [
        {
          id: 'mode',
          kind: 'mode',
          name: 'Mode',
          type: 'select',
          current_value: 'plan',
          choices: [
            { value: 'default', name: 'Default' },
            { value: 'plan', name: 'Plan' },
          ],
        },
      ],
    }

    const merged = mergeLiveAcpOptions(full, degradedModeOnly)
    expect(merged?.options.map((o) => [o.kind, o.current_value])).toEqual([
      ['model', 'gemini-4-neon'],
      ['thought_level', 'xhigh'],
      ['mode', 'plan'],
    ])

    expect(mergeLiveAcpOptions(full, { selection: {}, options: [] })?.options).toEqual(full.options)
    expect(mergeLiveAcpOptions(full, undefined)).toEqual(full)

    const switchedNoThinking: ExternalAgentOptions = {
      selection: { model: 'orchestrator' },
      options: [
        {
          id: 'model',
          kind: 'model',
          name: 'Model',
          type: 'select',
          current_value: 'orchestrator',
          choices: [{ value: 'orchestrator', name: 'Orchestrator' }],
        },
      ],
    }
    expect(mergeLiveAcpOptions(full, switchedNoThinking)).toEqual(switchedNoThinking)

    expect(shouldRefreshAcpOptionsForMenu(undefined, 'model')).toEqual({ load: true, refresh: false })
    expect(shouldRefreshAcpOptionsForMenu(degradedModeOnly, 'model')).toEqual({ load: true, refresh: true })
    expect(shouldRefreshAcpOptionsForMenu(degradedModeOnly, 'mode')).toEqual({ load: false, refresh: false })
    expect(shouldRefreshAcpOptionsForMenu(full, 'model')).toEqual({ load: false, refresh: false })

    expect(shouldAutoRefreshMissingModel('antigravity', degradedModeOnly)).toBe(true)
    expect(shouldAutoRefreshMissingModel('antigravity', full)).toBe(false)
    expect(shouldAutoRefreshMissingModel('claude-code', degradedModeOnly)).toBe(false)
  })

  it('detects read-only mirrored ACP child sessions and explicit read-only flags', () => {
    const openStatus = makeStatus()

    const mirroredSubagent = {
      parent_id: 42,
      external_agent: 'claude-code',
      relation_kind: 'subagent',
    }
    expect(acpSessionParentId(mirroredSubagent)).toBe('42')
    expect(acpIsMirroredSubagentSession(mirroredSubagent)).toBe(true)
    expect(acpReadOnlyReason(openStatus, mirroredSubagent)).toBe('mirrored_subagent')
    expect(acpIsReadOnlyHistory(openStatus, mirroredSubagent)).toBe(true)
    expect(acpCanForkSession(openStatus, mirroredSubagent)).toBe(false)

    const mirroredViaBoolAndAcpId = {
      id: '4503599627370602',
      parent_id: '4503599627370601',
      is_subagent: true,
    }
    expect(acpSessionParentId(mirroredViaBoolAndAcpId)).toBe('4503599627370601')
    expect(acpIsMirroredSubagentSession(mirroredViaBoolAndAcpId)).toBe(true)
    expect(acpReadOnlyReason(null, mirroredViaBoolAndAcpId)).toBe('mirrored_subagent')
    expect(acpIsReadOnlyHistory(null, mirroredViaBoolAndAcpId)).toBe(true)

    const forkedChild = {
      parent_id: 42,
      external_agent: 'claude-code',
      relation_kind: 'fork',
    }
    expect(acpIsMirroredSubagentSession(forkedChild)).toBe(false)
    expect(acpReadOnlyReason(openStatus, forkedChild)).toBeNull()
    expect(acpIsReadOnlyHistory(openStatus, forkedChild)).toBe(false)
    expect(acpCanForkSession(openStatus, forkedChild)).toBe(true)

    const managedAcpSubagent = {
      id: 109,
      parent_id: 42,
      external_agent: 'antigravity',
      external_agent_mirrored: false,
      relation_kind: 'subagent',
    }
    expect(acpIsMirroredSubagentSession(managedAcpSubagent)).toBe(false)
    expect(acpReadOnlyReason(openStatus, managedAcpSubagent)).toBeNull()

    const explicitReadOnly = {
      parent_id: 42,
      external_agent: 'claude-code',
      read_only: true,
    }
    expect(acpReadOnlyReason(openStatus, explicitReadOnly)).toBe('explicit')
    expect(acpIsReadOnlyHistory(openStatus, explicitReadOnly)).toBe(true)

    const explicitReadOnlyAlt = {
      readonly: true,
    }
    expect(acpReadOnlyReason(openStatus, explicitReadOnlyAlt)).toBe('explicit')
    expect(acpIsReadOnlyHistory(openStatus, explicitReadOnlyAlt)).toBe(true)

    const historyStatus = makeStatus({
      capabilities: {
        ...makeStatus().capabilities,
        continue_conversation: false,
      },
    })
    expect(acpReadOnlyReason(historyStatus, forkedChild)).toBe('history')
    expect(acpIsReadOnlyHistory(historyStatus, forkedChild)).toBe(true)
    expect(acpIsReadOnlyHistory(historyStatus)).toBe(true)
  })

  it('resolves clickable and degraded agent_session transcript blocks', () => {
    expect(
      resolveAgentSessionBlock({
        type: 'agent_session',
        agena_session_id: 108,
        title: 'Explore codebase',
      }),
    ).toEqual({
      navigableSessionId: '108',
      fallbackSessionId: '',
      label: 'Explore codebase',
    })

    expect(
      resolveAgentSessionBlock({
        type: 'agent_session',
        agena_session_id: '4503599627370609',
        session_id: 'ext-sub-9',
        label: 'Run verification',
      }),
    ).toEqual({
      navigableSessionId: '4503599627370609',
      fallbackSessionId: '',
      label: 'Run verification',
    })

    expect(
      resolveAgentSessionBlock({
        type: 'agent_session',
        session_id: 204,
        name: 'Numeric fallback',
      }),
    ).toEqual({
      navigableSessionId: '204',
      fallbackSessionId: '',
      label: 'Numeric fallback',
    })

    expect(
      resolveAgentSessionBlock({
        type: 'agent_session',
        session_id: 'claude-subagent-uuid-1234',
        title: 'External mirrored task',
      }),
    ).toEqual({
      navigableSessionId: '',
      fallbackSessionId: 'claude-subagent-uuid-1234',
      label: 'External mirrored task',
    })

    expect(
      resolveAgentSessionBlock({
        type: 'agent_session',
        session_id: '  ',
      }),
    ).toEqual({
      navigableSessionId: '',
      fallbackSessionId: '',
      label: '',
    })
  })

  it('blocks composer actions and automatic option fetches on read-only ACP sessions', () => {
    const actions = [
      'option_change',
      'command_palette',
      'attachments',
      'footer_picker',
      'steer',
      'working_directories',
    ] as const
    for (const action of actions) {
      expect(canPerformAcpComposerAction(true, action)).toBe(false)
      expect(canPerformAcpComposerAction(false, action)).toBe(true)
      expect(canPerformAcpComposerAction(null, action)).toBe(true)
    }

    const modeOnlyOptions: ExternalAgentOptions = {
      selection: {},
      options: [
        {
          id: 'mode',
          kind: 'mode',
          name: 'Mode',
          type: 'select',
          current_value: 'default',
          choices: [{ value: 'default', name: 'Default' }],
        },
      ],
    }

    // Disabled (read-only) chips never auto-fetch POST /agent-options.
    expect(
      shouldAutoFetchAcpOptions({
        sessionId: '4503599627370602',
        executionReady: true,
        disabled: true,
        options: undefined,
        liveOptions: undefined,
        agent: 'claude-code',
      }),
    ).toEqual({ load: false, refresh: false })

    expect(
      shouldAutoFetchAcpOptions({
        sessionId: '4503599627370602',
        executionReady: true,
        disabled: true,
        options: modeOnlyOptions,
        liveOptions: modeOnlyOptions,
        agent: 'antigravity',
      }),
    ).toEqual({ load: false, refresh: false })

    // Writable sessions still auto-fetch initial options and refresh missing Antigravity models.
    expect(
      shouldAutoFetchAcpOptions({
        sessionId: '4503599627370601',
        executionReady: true,
        disabled: false,
        options: undefined,
        liveOptions: undefined,
        agent: 'claude-code',
      }),
    ).toEqual({ load: true, refresh: false })

    expect(
      shouldAutoFetchAcpOptions({
        sessionId: '4503599627370601',
        executionReady: true,
        disabled: false,
        options: modeOnlyOptions,
        liveOptions: modeOnlyOptions,
        agent: 'antigravity',
        autoRefreshedSession: '',
      }),
    ).toEqual({ load: true, refresh: true })
  })

  it('hides Antigravity mode composer option while preserving other options and agents', () => {
    expect(shouldHideAcpComposerOption('antigravity', 'mode')).toBe(true)
    expect(shouldHideAcpComposerOption('antigravity', 'model')).toBe(false)
    expect(shouldHideAcpComposerOption('antigravity', 'thought_level')).toBe(false)
    expect(shouldHideAcpComposerOption('antigravity', 'boolean')).toBe(false)

    expect(shouldHideAcpComposerOption('claude-code', 'mode')).toBe(false)
    expect(shouldHideAcpComposerOption('codex', 'mode')).toBe(false)
    expect(shouldHideAcpComposerOption('gemini-cli', 'mode')).toBe(false)
    expect(shouldHideAcpComposerOption(undefined, 'mode')).toBe(false)
  })

  it('expands external_agent_steer notices by default with a dedicated status indicator', () => {
    const projected = projectLocalPart(
      {
        id: 'part-steer-1',
        type: 'tool',
        agenaKind: 'notice',
        agenaRole: 'assistant',
        agenaContent: {
          kind: 'external_agent_steer',
          title: 'Additional instruction',
          detail: 'Switch to bun test instead',
        },
      },
      'assistant',
    )

    expect(projected.kind).toBe('notice')
    expect(projected.defaultExpanded).toBe(true)
    expect(projected.title).toBe('Additional instruction')
    expect(projected.summary).toBe('Switch to bun test instead')
    expect(noticeStatusOverride(projected)).toMatchObject({
      icon: '↳',
      tone: 'pending',
      spinning: false,
      terminal: true,
    })
  })
})
