import { beforeEach, describe, expect, test } from 'bun:test'
import {
  acpSupportsNativeCompaction,
  DEFAULT_CACHE_BUST_THRESHOLD_TOKENS,
  estimateTranscriptTokens,
  evaluateCacheBustRisk,
  evaluateComposerCompactionChip,
  getCacheBustGuardPrefs,
  guardActiveSessionForSharedConfigChange,
  guardContextMutation,
  guardInPlaceRewind,
  guardSessionMutationFromSettings,
  hasCompletedAssistantTurn,
  resetCacheBustGuardPrefsForTest,
  setCacheBustGuardPrefs,
  STALE_CACHE_IDLE_MS,
  waitForSessionCompaction,
} from '../src/lib/cacheBustGuard'
import { chooseAction, clearAppChoiceQueue } from '../src/lib/appChoice'
import { appDialogRequest, finishAppDialog } from '../src/lib/appDialogQueue'

beforeEach(() => {
  resetCacheBustGuardPrefsForTest()
  clearAppChoiceQueue()
})

describe('evaluateCacheBustRisk', () => {
  test('never triggers on empty sessions without a completed turn', () => {
    const res = evaluateCacheBustRisk({
      isExternalAgent: false,
      hasCompletedTurn: false,
      contextTokens: 120_000,
      lastCacheReadTokens: 100_000,
      lastCacheHitRate: 0.9,
      mutationKind: 'model',
      supportsCompaction: true,
      thresholdTokens: DEFAULT_CACHE_BUST_THRESHOLD_TOKENS,
    })
    expect(res.atRisk).toBe(false)
  })

  test('respects threshold and triggers on exact context or warm cache read', () => {
    const below = evaluateCacheBustRisk({
      isExternalAgent: false,
      hasCompletedTurn: true,
      contextTokens: 49_999,
      lastCacheReadTokens: 40_000,
      mutationKind: 'model',
      supportsCompaction: true,
      thresholdTokens: 50_000,
    })
    expect(below.atRisk).toBe(false)

    const aboveByContext = evaluateCacheBustRisk({
      isExternalAgent: false,
      hasCompletedTurn: true,
      contextTokens: 50_000,
      mutationKind: 'profile',
      supportsCompaction: true,
      thresholdTokens: 50_000,
    })
    expect(aboveByContext.atRisk).toBe(true)
    expect(aboveByContext.isEstimated).toBe(false)

    const aboveByCache = evaluateCacheBustRisk({
      isExternalAgent: false,
      hasCompletedTurn: true,
      contextTokens: 10_000,
      lastCacheReadTokens: 65_000,
      lastCacheHitRate: 0.92,
      mutationKind: 'prompts',
      supportsCompaction: true,
      thresholdTokens: 50_000,
    })
    expect(aboveByCache.atRisk).toBe(true)
    expect(aboveByCache.effectiveTokens).toBe(65_000)
  })

  test('falls back to estimated tokens for imported native ACP sessions without usage_update yet', () => {
    const res = evaluateCacheBustRisk({
      isExternalAgent: true,
      hasCompletedTurn: true,
      contextTokens: null,
      estimatedContextTokens: 82_000,
      mutationKind: 'acp_option',
      supportsCompaction: true,
      thresholdTokens: 50_000,
    })
    expect(res.atRisk).toBe(true)
    expect(res.isEstimated).toBe(true)
    expect(res.effectiveTokens).toBe(82_000)
  })
})

describe('ACP compaction capability and transcript helpers', () => {
  test('acpSupportsNativeCompaction detects advertised compact command and builtin native agents', () => {
    expect(
      acpSupportsNativeCompaction(
        'custom' as never,
        [{ name: 'compact', description: 'Compact' }],
        false,
      ),
    ).toBe(true)
    expect(acpSupportsNativeCompaction('antigravity', [], true)).toBe(true)
    expect(acpSupportsNativeCompaction('claude-code', [], true)).toBe(true)
    expect(acpSupportsNativeCompaction('antigravity', [], false)).toBe(false)
    expect(acpSupportsNativeCompaction('custom' as never, [], true)).toBe(false)
  })

  test('hasCompletedAssistantTurn and estimateTranscriptTokens inspect loaded messages safely', () => {
    expect(hasCompletedAssistantTurn([])).toBe(false)
    expect(hasCompletedAssistantTurn([{ info: { role: 'user' }, parts: [{ text: 'hi' }] } as never])).toBe(false)
    const msgs = [
      { info: { role: 'user' }, parts: [{ text: 'a'.repeat(350) }] },
      { info: { role: 'assistant' }, parts: [{ text: 'b'.repeat(700), reasoning: 'c'.repeat(350) }] },
    ] as never
    expect(hasCompletedAssistantTurn(msgs)).toBe(true)
    expect(estimateTranscriptTokens(msgs)).toBe(400)
  })
})

describe('evaluateComposerCompactionChip', () => {
  test('offers ACP native takeover compaction chip only while takeover is pending and large', () => {
    const shown = evaluateComposerCompactionChip({
      isExternalAgent: true,
      nativeTakeoverPending: true,
      hasCompletedTurn: true,
      supportsCompaction: true,
      isReadOnly: false,
      contextTokens: 145_000,
      thresholdTokens: 50_000,
    })
    expect(shown.visible).toBe(true)
    expect(shown.reason).toBe('acp_native_takeover')
    expect(shown.effectiveTokens).toBe(145_000)

    const afterTakeover = evaluateComposerCompactionChip({
      isExternalAgent: true,
      nativeTakeoverPending: false,
      hasCompletedTurn: true,
      supportsCompaction: true,
      isReadOnly: false,
      contextTokens: 145_000,
      thresholdTokens: 50_000,
    })
    expect(afterTakeover.visible).toBe(false)

    const readOnly = evaluateComposerCompactionChip({
      isExternalAgent: true,
      nativeTakeoverPending: true,
      hasCompletedTurn: true,
      supportsCompaction: true,
      isReadOnly: true,
      contextTokens: 145_000,
      thresholdTokens: 50_000,
    })
    expect(readOnly.visible).toBe(false)
  })

  test('offers stale-cache compaction chip on large regular sessions idle past TTL', () => {
    const now = 1_700_000_000_000
    const fresh = evaluateComposerCompactionChip({
      isExternalAgent: false,
      nativeTakeoverPending: false,
      hasCompletedTurn: true,
      supportsCompaction: true,
      isReadOnly: false,
      contextTokens: 120_000,
      lastActivityAtMs: now - (STALE_CACHE_IDLE_MS - 10_000),
      nowMs: now,
      thresholdTokens: 50_000,
    })
    expect(fresh.visible).toBe(false)

    const stale = evaluateComposerCompactionChip({
      isExternalAgent: false,
      nativeTakeoverPending: false,
      hasCompletedTurn: true,
      supportsCompaction: true,
      isReadOnly: false,
      contextTokens: 120_000,
      lastActivityAtMs: now - (STALE_CACHE_IDLE_MS + 1_000),
      nowMs: now,
      thresholdTokens: 50_000,
    })
    expect(stale.visible).toBe(true)
    expect(stale.reason).toBe('stale_cache')
  })
})

describe('guardContextMutation orchestration', () => {
  test('runs compaction strictly before applying mutation and persists remembered choice', async () => {
    const events: string[] = []
    const outcome = await guardContextMutation({
      sessionId: '10',
      mutationKind: 'model',
      changeSummary: 'Model: A -> B',
      isExternalAgent: false,
      hasCompletedTurn: true,
      contextTokens: 150_000,
      lastCacheReadTokens: 140_000,
      lastCacheHitRate: 0.93,
      supportsCompaction: true,
      promptDecision: async () => ({ choice: 'compact_first', remember: true }),
      runCompactAndWait: async () => {
        events.push('compact')
        return true
      },
      applyMutation: async () => {
        events.push('apply')
      },
    })
    expect(outcome).toBe('compacted_and_applied')
    expect(events).toEqual(['compact', 'apply'])
    expect(getCacheBustGuardPrefs().policy).toBe('compact_first')
  })

  test('never applies mutation when compaction fails or user cancels', async () => {
    let applied = false
    const aborted = await guardContextMutation({
      sessionId: '10',
      mutationKind: 'profile',
      changeSummary: 'Profile: main -> review',
      isExternalAgent: false,
      hasCompletedTurn: true,
      contextTokens: 100_000,
      supportsCompaction: true,
      promptDecision: async () => ({ choice: 'compact_first', remember: false }),
      runCompactAndWait: async () => false,
      applyMutation: () => {
        applied = true
      },
    })
    expect(aborted).toBe('aborted')
    expect(applied).toBe(false)

    const cancelled = await guardContextMutation({
      sessionId: '10',
      mutationKind: 'prompts',
      changeSummary: 'Session prompt',
      isExternalAgent: false,
      hasCompletedTurn: true,
      contextTokens: 100_000,
      supportsCompaction: true,
      promptDecision: async () => null,
      runCompactAndWait: async () => true,
      applyMutation: () => {
        applied = true
      },
    })
    expect(cancelled).toBe('cancelled')
    expect(applied).toBe(false)
  })

  test('honors apply_directly and compact_first policies without prompting', async () => {
    setCacheBustGuardPrefs({ policy: 'apply_directly' })
    let prompted = false
    let compacted = false
    let applied = false
    const direct = await guardContextMutation({
      sessionId: '11',
      mutationKind: 'model',
      changeSummary: 'Model switch',
      isExternalAgent: false,
      hasCompletedTurn: true,
      contextTokens: 200_000,
      supportsCompaction: true,
      promptDecision: async () => {
        prompted = true
        return null
      },
      runCompactAndWait: async () => {
        compacted = true
        return true
      },
      applyMutation: () => {
        applied = true
      },
    })
    expect(direct).toBe('applied')
    expect(prompted).toBe(false)
    expect(compacted).toBe(false)
    expect(applied).toBe(true)

    setCacheBustGuardPrefs({ policy: 'compact_first' })
    const order: string[] = []
    const auto = await guardContextMutation({
      sessionId: '11',
      mutationKind: 'acp_option',
      changeSummary: 'ACP model switch',
      isExternalAgent: true,
      hasCompletedTurn: true,
      contextTokens: 200_000,
      supportsCompaction: true,
      promptDecision: async () => {
        prompted = true
        return null
      },
      runCompactAndWait: async () => {
        order.push('compact')
        return true
      },
      applyMutation: () => {
        order.push('apply')
      },
    })
    expect(auto).toBe('compacted_and_applied')
    expect(prompted).toBe(false)
    expect(order).toEqual(['compact', 'apply'])
  })
})

describe('waitForSessionCompaction and appChoice queue', () => {
  test('polls until session and compaction parts settle to ready', async () => {
    const states = [
      { session: { state: { kind: 'running' } }, parts: [{ kind: 'compaction', state: 'running' }] },
      { session: { state: { kind: 'ready' } }, parts: [{ kind: 'compaction', state: 'running' }] },
      { session: { state: { kind: 'ready' } }, parts: [{ kind: 'compaction', state: 'completed' }] },
    ]
    let idx = 0
    const res = await waitForSessionCompaction('42', {
      pollIntervalMs: 5,
      timeoutMs: 2_000,
      fetchState: async () => states[Math.min(idx++, states.length - 1)] as never,
    })
    expect(res.ok).toBe(true)
    expect(idx).toBe(3)

    const failed = await waitForSessionCompaction('42', {
      pollIntervalMs: 5,
      timeoutMs: 2_000,
      fetchState: async () => ({ session: { state: { kind: 'failed', data: {} } }, parts: [] }) as never,
    })
    expect(failed.ok).toBe(false)
    expect(failed.reason).toBe('failed')
  })

  test('appChoice resolves choice and remember flag cleanly', async () => {
    const promise = chooseAction({
      title: 'Cache guard',
      options: [{ id: 'compact_first', label: 'Compact first' }],
    })
    expect(appDialogRequest.value?.kind).toBe('choice')
    finishAppDialog(appDialogRequest.value!.id, { choice: 'compact_first', remember: true })
    expect(await promise).toEqual({ choice: 'compact_first', remember: true })
  })
})

describe('guardActiveSessionForSharedConfigChange and guardInPlaceRewind', () => {
  test('skips shared-config prompt when workspace edit does not affect global session or predicate returns false', async () => {
    let prompted = false
    let applied = 0
    const globalRes = await guardActiveSessionForSharedConfigChange({
      scope: 'workspace',
      mutationKind: 'prompts',
      changeSummary: 'System prompt',
      activeSessionId: '99',
      fetchState: async () =>
        ({
          session: { id: '99', title: 'Global chat', workspace_id: null, state: { kind: 'ready', data: {} } },
          usage: { current_tokens: 180_000, last_cache_read_tokens: 160_000 },
          execution: {},
        }) as never,
      promptDecision: async () => {
        prompted = true
        return null
      },
      applyMutation: () => {
        applied += 1
      },
    })
    expect(globalRes).toBe('applied')
    expect(prompted).toBe(false)
    expect(applied).toBe(1)

    const unaffected = await guardActiveSessionForSharedConfigChange({
      scope: 'workspace',
      workspaceId: 1,
      mutationKind: 'profile',
      changeSummary: 'Agent profiles: reviewer',
      activeSessionId: '100',
      affectsSession: (state) => state.execution?.profile === 'reviewer',
      fetchState: async () =>
        ({
          session: { id: '100', title: 'Coding session', workspace_id: 1, state: { kind: 'ready', data: {} } },
          usage: { current_tokens: 180_000, last_cache_read_tokens: 160_000 },
          execution: { profile: 'main' },
        }) as never,
      promptDecision: async () => {
        prompted = true
        return null
      },
      applyMutation: () => {
        applied += 1
      },
    })
    expect(unaffected).toBe('applied')
    expect(prompted).toBe(false)
    expect(applied).toBe(2)

    const otherWorkspace = await guardActiveSessionForSharedConfigChange({
      scope: 'workspace',
      workspaceId: 2,
      mutationKind: 'prompts',
      changeSummary: 'System prompt',
      activeSessionId: '100',
      fetchState: async () =>
        ({
          session: { id: '100', title: 'Coding session', workspace_id: 1, state: { kind: 'ready', data: {} } },
          usage: { current_tokens: 180_000, last_cache_read_tokens: 160_000 },
          execution: { profile: 'main' },
        }) as never,
      promptDecision: async () => {
        prompted = true
        return null
      },
      applyMutation: () => {
        applied += 1
      },
    })
    expect(otherWorkspace).toBe('applied')
    expect(prompted).toBe(false)
    expect(applied).toBe(3)

    const externalAcp = await guardActiveSessionForSharedConfigChange({
      scope: 'global',
      mutationKind: 'model',
      changeSummary: 'Default model: gpt-5',
      activeSessionId: '102',
      fetchState: async () =>
        ({
          session: {
            id: '102',
            title: 'Claude Code session',
            workspace_id: 1,
            external_agent: 'claude-code',
            state: { kind: 'ready', data: {} },
          },
          usage: { current_tokens: 180_000, last_cache_read_tokens: 160_000 },
          execution: {},
        }) as never,
      promptDecision: async () => {
        prompted = true
        return null
      },
      applyMutation: () => {
        applied += 1
      },
    })
    expect(externalAcp).toBe('applied')
    expect(prompted).toBe(false)
    expect(applied).toBe(4)

    const externalSessionSetting = await guardSessionMutationFromSettings({
      sessionId: '102',
      mutationKind: 'model',
      changeSummary: 'Default model: gpt-5',
      fetchState: async () =>
        ({
          session: {
            id: '102',
            title: 'Claude Code session',
            workspace_id: 1,
            external_agent: 'claude-code',
            state: { kind: 'ready', data: {} },
          },
          usage: { current_tokens: 180_000, last_cache_read_tokens: 160_000 },
          execution: {},
        }) as never,
      promptDecision: async () => {
        prompted = true
        return null
      },
      applyMutation: () => {
        applied += 1
      },
    })
    expect(externalSessionSetting).toBe('applied')
    expect(prompted).toBe(false)
    expect(applied).toBe(5)
  })

  test('guards affected large active session on shared workspace config change and compacts before applying', async () => {
    const order: string[] = []
    let capturedSummary = ''
    const outcome = await guardActiveSessionForSharedConfigChange({
      scope: 'workspace',
      workspaceId: 1,
      mutationKind: 'prompts',
      changeSummary: 'System prompt',
      activeSessionId: '101',
      fetchState: async () =>
        ({
          session: { id: '101', title: 'Refactor ACP', workspace_id: 1, state: { kind: 'ready', data: {} } },
          usage: { current_tokens: 160_000, last_cache_read_tokens: 150_000, last_cache_hit_rate: 0.94 },
          execution: { profile: 'main' },
        }) as never,
      promptDecision: async (_assessment, summary) => {
        capturedSummary = summary
        return { choice: 'compact_first', remember: false }
      },
      runCompactAndWait: async () => {
        order.push('compact')
        return true
      },
      applyMutation: () => {
        order.push('save')
      },
    })
    expect(outcome).toBe('compacted_and_applied')
    expect(order).toEqual(['compact', 'save'])
    expect(capturedSummary).toContain('Refactor ACP')
    expect(capturedSummary).toContain('System prompt')
  })

  test('guardInPlaceRewind offers fork_instead for multi-turn early rewind on large session and skips single-turn rewind', async () => {
    // Rewinding only the latest turn (discardedTurns < 2): never prompts
    expect(
      await guardInPlaceRewind({
        isExternalAgent: false,
        contextTokens: 180_000,
        lastCacheReadTokens: 160_000,
        discardedTurns: 1,
        canFork: true,
        promptDecision: async () => {
          throw new Error('should not prompt')
        },
      }),
    ).toBe('rewind_in_place')

    // Multi-turn early rewind on large session: prompts and respects fork_instead
    let sawSummary = ''
    expect(
      await guardInPlaceRewind({
        isExternalAgent: false,
        contextTokens: 180_000,
        lastCacheReadTokens: 160_000,
        lastCacheHitRate: 0.9,
        discardedTurns: 6,
        canFork: true,
        promptDecision: async (summary) => {
          sawSummary = summary
          return 'fork_instead'
        },
      }),
    ).toBe('fork_instead')
    expect(sawSummary).toContain('6')

    // Respects apply_directly preference
    setCacheBustGuardPrefs({ policy: 'apply_directly' })
    expect(
      await guardInPlaceRewind({
        isExternalAgent: false,
        contextTokens: 180_000,
        discardedTurns: 6,
        canFork: true,
        promptDecision: async () => {
          throw new Error('should not prompt')
        },
      }),
    ).toBe('rewind_in_place')
  })
})
