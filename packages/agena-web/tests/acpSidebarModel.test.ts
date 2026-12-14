import { describe, expect, it } from 'bun:test'

import {
  ACP_PROJECT_SESSIONS_PAGE_SIZE,
  acpChildStatusBadge,
  acpDirectoryActivityState,
  acpPageCount,
  acpSessionStatusDot,
  clampAcpPage,
  collectAcpSubtreeSessionIds,
  deriveAcpChildBadgeKind,
  deriveLocalAcpSessionState,
  filterAcpDirectories,
  findAcpRowPage,
  findAcpTreeRowPage,
  isAcpRowBusyState,
  mergeProjectConversations,
  paginateAcpRows,
  paginateAcpTreeRows,
  resolveAcpRowState,
  shouldShowAcpLoadMore,
  syncLiveAcpSubagentsToChildSessions,
  type AcpChildSessionInput,
  type AcpDraftSession,
} from '../src/layout/acpSidebar/acpSidebarModel'
import type { NativeIndexedSession } from '../src/features/sessions/api/nativeAgentSessions'
import type { DirectoryEntry } from '../src/features/sessions/model/types'

describe('acpSidebarModel', () => {
  const nativeSessions: NativeIndexedSession[] = [
    {
      native_id: 'nat-1',
      cwd: '/repo/a',
      title: 'Fix login throttling',
      updated_at: '2026-11-28T10:00:00Z',
      archived: false,
      model: 'claude-sonnet',
      state: 'running',
      last_prompt_at: null,
    },
    {
      native_id: 'nat-2',
      cwd: '/repo/a',
      title: 'Audit MCP transport',
      updated_at: '2026-11-28T09:00:00Z',
      archived: false,
      model: null,
      state: 'idle',
      last_prompt_at: null,
    },
  ]

  it('merges unsent drafts and deduplicates linked native sessions', () => {
    const drafts: AcpDraftSession[] = [
      {
        sessionId: '4503599627370497',
        workspaceId: 1,
        agent: 'antigravity',
        title: 'Antigravity',
        updatedAtMs: Date.parse('2026-11-28T11:00:00Z'),
      },
      {
        sessionId: '4503599627370498',
        workspaceId: 1,
        agent: 'antigravity',
        title: 'Linked draft that should deduplicate',
        updatedAtMs: Date.parse('2026-11-28T10:30:00Z'),
      },
      {
        sessionId: '4503599627370499',
        workspaceId: 2,
        agent: 'antigravity',
        title: 'Other workspace draft',
        updatedAtMs: Date.parse('2026-11-28T11:30:00Z'),
      },
    ]

    const rows = mergeProjectConversations({
      workspaceId: 1,
      agent: 'antigravity',
      nativeSessions,
      capabilities: { index: true, archive: true, batch_get: false, watch: true },
      drafts,
      sessionIdByNativeId: new Map([['nat-1', '4503599627370498']]),
      nativeIdBySessionId: new Map([['4503599627370498', 'nat-1']]),
    })

    expect(rows.map((r) => r.key)).toEqual(['draft:4503599627370497', 'native:nat-1', 'native:nat-2'])
    expect(rows[1]?.sessionId).toBe('4503599627370498')
    expect(rows[2]?.sessionId).toBeNull()
  })

  it('filters rows and directories by query across directory labels and session titles', () => {
    const rows = mergeProjectConversations({
      workspaceId: 1,
      agent: 'antigravity',
      nativeSessions,
      capabilities: null,
      drafts: [],
      sessionIdByNativeId: new Map(),
      nativeIdBySessionId: new Map(),
      query: 'mcp',
    })
    expect(rows.map((r) => r.nativeId)).toEqual(['nat-2'])

    const dirs: DirectoryEntry[] = [
      { id: '1', path: '/repo/alpha', label: 'alpha' },
      { id: '2', path: '/repo/beta', label: 'beta' },
    ]
    const matched = filterAcpDirectories(dirs, 'mcp', (id) => id === '1')
    expect(matched.map((d) => d.id)).toEqual(['1'])
  })

  it('computes session dots and directory activity states', () => {
    expect(acpSessionStatusDot('running').dotClass).toContain('animate-pulse')
    expect(acpSessionStatusDot('requires_action').dotClass).toContain('bg-amber-500')
    expect(acpSessionStatusDot('idle').dotClass).toBe('')

    const runningOnly = mergeProjectConversations({
      workspaceId: 1,
      agent: 'antigravity',
      nativeSessions,
      capabilities: null,
      drafts: [],
      sessionIdByNativeId: new Map(),
      nativeIdBySessionId: new Map(),
    })
    expect(acpDirectoryActivityState(runningOnly)).toBe('running')

    const mixed = [...runningOnly, { ...runningOnly[0]!, key: 'native:nat-3', state: 'requires_action' }]
    expect(acpDirectoryActivityState(mixed)).toBe('mixed')
  })

  it('paginates unpaginated agent session lists with clamping, active-row reveal, and load-more gating', () => {
    const manyNative: NativeIndexedSession[] = Array.from({ length: 24 }, (_, idx) => ({
      native_id: `nat-${idx + 1}`,
      cwd: '/repo/a',
      title: `Session ${idx + 1}`,
      updated_at: `2026-11-28T${String(23 - (idx % 24)).padStart(2, '0')}:00:00Z`,
      archived: null,
      model: null,
      state: null,
      last_prompt_at: null,
    }))

    const rows = mergeProjectConversations({
      workspaceId: 1,
      agent: 'antigravity',
      nativeSessions: manyNative,
      capabilities: { index: false, archive: false, batch_get: false, watch: false },
      drafts: [],
      sessionIdByNativeId: new Map([['nat-22', '4503599627370522']]),
      nativeIdBySessionId: new Map([['4503599627370522', 'nat-22']]),
    })

    expect(ACP_PROJECT_SESSIONS_PAGE_SIZE).toBe(10)
    expect(acpPageCount(rows.length)).toBe(3)
    expect(acpPageCount(0)).toBe(1)
    expect(clampAcpPage(-2, rows.length)).toBe(0)
    expect(clampAcpPage(99, rows.length)).toBe(2)

    const first = paginateAcpRows(rows, 0)
    expect(first.page).toBe(0)
    expect(first.pageCount).toBe(3)
    expect(first.total).toBe(24)
    expect(first.items.map((row) => row.nativeId)).toEqual([
      'nat-1',
      'nat-2',
      'nat-3',
      'nat-4',
      'nat-5',
      'nat-6',
      'nat-7',
      'nat-8',
      'nat-9',
      'nat-10',
    ])

    const last = paginateAcpRows(rows, 99)
    expect(last.page).toBe(2)
    expect(last.items.map((row) => row.nativeId)).toEqual(['nat-21', 'nat-22', 'nat-23', 'nat-24'])

    expect(findAcpRowPage(rows, (row) => row.sessionId === '4503599627370522')).toBe(2)
    expect(findAcpRowPage(rows, (row) => row.nativeId === 'missing')).toBeNull()

    expect(shouldShowAcpLoadMore({ cursor: null, page: 2, pageCount: 3 })).toBe(false)
    expect(shouldShowAcpLoadMore({ cursor: 'next-1', page: 0, pageCount: 3 })).toBe(false)
    expect(shouldShowAcpLoadMore({ cursor: 'next-1', page: 2, pageCount: 3 })).toBe(true)
    expect(shouldShowAcpLoadMore({ cursor: 'next-1', page: 0, pageCount: 3, query: 'session' })).toBe(true)
  })

  it('prioritizes ACP state, falls back to SQLite snapshot and live local state, and renders failed/waiting dots', () => {
    expect(acpSessionStatusDot('failed')).toEqual({
      dotClass: 'bg-destructive',
      labelKey: 'chat.externalAgentDetails.states.failed',
    })
    expect(acpSessionStatusDot('needs_permission').dotClass).toContain('bg-amber-500')
    expect(acpSessionStatusDot('needs_reply').dotClass).toContain('bg-sky-500')
    expect(isAcpRowBusyState('running')).toBe(true)
    expect(isAcpRowBusyState('needs_permission')).toBe(true)
    expect(isAcpRowBusyState('needs_reply')).toBe(true)
    expect(isAcpRowBusyState('failed')).toBe(false)

    // 1. Remote ACP active state beats local state.
    expect(
      resolveAcpRowState({
        remoteState: 'running',
        stateSource: 'acp',
        local: { known: true, state: 'failed' },
      }),
    ).toBe('running')

    // 1b. Remote ACP generic requires_action is refined by local permission/reply detail.
    expect(
      resolveAcpRowState({
        remoteState: 'requires_action',
        stateSource: 'acp',
        local: { known: true, state: 'needs_permission' },
      }),
    ).toBe('needs_permission')

    // 2. Live local in-memory state supersedes older local SQLite snapshot (including clearing to idle).
    expect(
      resolveAcpRowState({
        remoteState: 'running',
        stateSource: 'local',
        local: { known: true, state: null },
      }),
    ).toBeNull()
    expect(
      resolveAcpRowState({
        remoteState: 'running',
        stateSource: 'local',
        local: { known: true, state: 'failed' },
      }),
    ).toBe('failed')

    // 3. Stored local SQLite snapshot applies immediately when local store hasn't loaded the session yet.
    expect(
      resolveAcpRowState({
        remoteState: 'failed',
        stateSource: 'local',
        local: { known: false, state: null },
      }),
    ).toBe('failed')

    // Local derivation maps SessionState / executionStatus / attention accurately.
    expect(
      deriveLocalAcpSessionState({
        sessionState: { kind: 'awaiting_interaction', data: { requests: [{ kind: 'permission' }] } },
      }),
    ).toEqual({ known: true, state: 'needs_permission' })
    expect(
      deriveLocalAcpSessionState({
        sessionState: { kind: 'awaiting_interaction', data: { requests: [{ kind: 'question' }] } },
      }),
    ).toEqual({ known: true, state: 'needs_reply' })
    expect(deriveLocalAcpSessionState({ sessionState: { kind: 'failed', data: {} } })).toEqual({
      known: true,
      state: 'failed',
    })
    expect(deriveLocalAcpSessionState({})).toEqual({ known: false, state: null })

    // mergeProjectConversations hydrates backend session_id and combines local state for both native and draft rows.
    const rows = mergeProjectConversations({
      workspaceId: 1,
      agent: 'antigravity',
      nativeSessions: [
        {
          native_id: 'nat-stored-failed',
          session_id: 4503599627370601,
          cwd: '/repo/a',
          title: 'Failed after reload',
          updated_at: '2026-11-29T10:00:00Z',
          archived: null,
          model: null,
          state: 'failed',
          state_source: 'local',
          last_prompt_at: null,
        },
        {
          native_id: 'nat-live-running',
          session_id: 4503599627370602,
          cwd: '/repo/a',
          title: 'Running in tab',
          updated_at: '2026-11-29T09:00:00Z',
          archived: null,
          model: null,
          state: null,
          state_source: null,
          last_prompt_at: null,
        },
      ],
      capabilities: null,
      drafts: [
        {
          sessionId: '4503599627370603',
          workspaceId: 1,
          agent: 'antigravity',
          title: 'Draft running',
          updatedAtMs: Date.parse('2026-11-29T11:00:00Z'),
        },
      ],
      sessionIdByNativeId: new Map(),
      nativeIdBySessionId: new Map(),
      resolveLocalState: (sid) => {
        if (sid === '4503599627370602') return { known: true, state: 'running' }
        if (sid === '4503599627370603') return { known: true, state: 'running' }
        return { known: false, state: null }
      },
    })

    expect(rows.map((r) => [r.key, r.sessionId, r.state])).toEqual([
      ['draft:4503599627370603', '4503599627370603', 'running'],
      ['native:nat-stored-failed', '4503599627370601', 'failed'],
      ['native:nat-live-running', '4503599627370602', 'running'],
    ])
    expect(acpDirectoryActivityState(rows)).toBe('mixed')
    expect(acpDirectoryActivityState([rows[1]!])).toBe('attention')
  })

  it('nests child sessions under parent rows with auto-expand, multi-level support, and orphan fallback', () => {
    const childSessions: AcpChildSessionInput[] = [
      {
        id: '4503599627370701',
        parentId: '4503599627370501',
        workspaceId: 1,
        agent: 'claude-code',
        title: 'Inspect API routes',
        updatedAtMs: Date.parse('2026-11-28T10:05:00Z'),
        executionStatus: 'completed',
        isSubagent: true,
      },
      {
        id: '4503599627370702',
        parentId: '4503599627370701',
        workspaceId: 1,
        agent: 'claude-code',
        title: 'Nested grandchild check',
        updatedAtMs: Date.parse('2026-11-28T10:06:00Z'),
        executionStatus: 'completed',
        isSubagent: true,
      },
      {
        id: '4503599627370799',
        parentId: '999999999',
        workspaceId: 1,
        agent: 'claude-code',
        title: 'Orphan child fallback',
        updatedAtMs: Date.parse('2026-11-28T11:00:00Z'),
        executionStatus: 'failed',
        isSubagent: true,
      },
    ]

    const sessionIdByNativeId = new Map([['nat-1', '4503599627370501']])
    const nativeIdBySessionId = new Map([['4503599627370501', 'nat-1']])

    // Default collapsed when idle and no descendant is active; orphan still renders at depth 0.
    const collapsed = mergeProjectConversations({
      workspaceId: 1,
      agent: 'claude-code',
      nativeSessions,
      capabilities: null,
      drafts: [],
      childSessions,
      sessionIdByNativeId,
      nativeIdBySessionId,
    })
    expect(collapsed.map((r) => [r.key, r.depth, r.hasChildren, r.childCount, r.isExpanded])).toEqual([
      ['native:nat-1', 0, true, 1, false],
      ['native:nat-2', 0, false, 0, false],
      ['child:4503599627370799', 0, false, 0, false],
    ])

    // Selecting the grandchild auto-expands both parent and intermediate child.
    const autoExpanded = mergeProjectConversations({
      workspaceId: 1,
      agent: 'claude-code',
      nativeSessions,
      capabilities: null,
      drafts: [],
      childSessions,
      sessionIdByNativeId,
      nativeIdBySessionId,
      activeSessionId: '4503599627370702',
    })
    expect(autoExpanded.map((r) => [r.key, r.depth, r.parentId, r.isExpanded, r.badgeKind])).toEqual([
      ['native:nat-1', 0, null, true, null],
      ['child:4503599627370701', 1, '4503599627370501', true, 'completed'],
      ['child:4503599627370702', 2, '4503599627370701', false, 'completed'],
      ['native:nat-2', 0, null, false, null],
      ['child:4503599627370799', 0, '999999999', false, 'failed'],
    ])

    // Manual collapse overrides running auto-expand when child is not active.
    const manualCollapsed = mergeProjectConversations({
      workspaceId: 1,
      agent: 'claude-code',
      nativeSessions,
      capabilities: null,
      drafts: [],
      childSessions: [
        {
          ...childSessions[0]!,
          state: 'running',
          executionStatus: 'running',
        },
        childSessions[2]!,
      ],
      sessionIdByNativeId,
      nativeIdBySessionId,
      collapsedParentKeys: new Set(['native:nat-1']),
    })
    expect(manualCollapsed.map((r) => r.key)).toEqual([
      'native:nat-1',
      'native:nat-2',
      'child:4503599627370799',
    ])

    // Running child auto-expands parent even when not selected.
    const runningExpanded = mergeProjectConversations({
      workspaceId: 1,
      agent: 'claude-code',
      nativeSessions,
      capabilities: null,
      drafts: [],
      childSessions: [
        {
          ...childSessions[0]!,
          state: 'running',
          executionStatus: 'running',
        },
      ],
      sessionIdByNativeId,
      nativeIdBySessionId,
    })
    expect(runningExpanded.map((r) => [r.key, r.depth, r.badgeKind])).toEqual([
      ['native:nat-1', 0, null],
      ['child:4503599627370701', 1, 'running'],
      ['native:nat-2', 0, null],
    ])

    // Search query matching a nested child keeps parent and child visible.
    const searched = mergeProjectConversations({
      workspaceId: 1,
      agent: 'claude-code',
      nativeSessions,
      capabilities: null,
      drafts: [],
      childSessions,
      sessionIdByNativeId,
      nativeIdBySessionId,
      query: 'grandchild',
    })
    expect(searched.map((r) => [r.key, r.depth])).toEqual([
      ['native:nat-1', 0],
      ['child:4503599627370701', 1],
      ['child:4503599627370702', 2],
    ])
  })

  it('derives child status badges and paginates tree rows without splitting parent groups', () => {
    expect(deriveAcpChildBadgeKind({ state: 'running', executionStatus: 'running' })).toBe('running')
    expect(deriveAcpChildBadgeKind({ state: 'requires_action', executionStatus: 'idle' })).toBe('attention')
    expect(deriveAcpChildBadgeKind({ state: 'failed', executionStatus: 'failed' })).toBe('failed')
    expect(deriveAcpChildBadgeKind({ state: 'idle', executionStatus: 'cancelled' })).toBe('cancelled')
    expect(deriveAcpChildBadgeKind({ state: 'idle', executionStatus: 'completed' })).toBe('completed')
    expect(acpChildStatusBadge('running').labelKey).toBe('chat.externalAgentDetails.states.running')
    expect(acpChildStatusBadge('completed').labelKey).toBe('chat.nativeAgent.childStatus.completed')
    expect(acpChildStatusBadge('failed').labelKey).toBe('chat.externalAgentDetails.states.failed')
    expect(acpChildStatusBadge('cancelled').labelKey).toBe('chat.nativeAgent.childStatus.cancelled')

    const manyNative: NativeIndexedSession[] = Array.from({ length: 12 }, (_, idx) => ({
      native_id: `nat-${idx + 1}`,
      cwd: '/repo/a',
      title: `Parent ${idx + 1}`,
      updated_at: `2026-11-28T${String(23 - idx).padStart(2, '0')}:00:00Z`,
      archived: false,
      model: 'claude-sonnet',
      message_count: 2,
      agent: 'claude-code',
    }))
    const rows = mergeProjectConversations({
      workspaceId: 1,
      agent: 'claude-code',
      nativeSessions: manyNative,
      capabilities: null,
      drafts: [],
      childSessions: [
        {
          id: '7001',
          parentId: '5010',
          workspaceId: 1,
          agent: 'claude-code',
          title: 'Child of Parent 10',
          updatedAtMs: Date.parse('2026-11-28T14:30:00Z'),
          state: 'running',
          executionStatus: 'running',
          isSubagent: true,
        },
        {
          id: '7002',
          parentId: '5011',
          workspaceId: 1,
          agent: 'claude-code',
          title: 'Child of Parent 11',
          updatedAtMs: Date.parse('2026-11-28T13:30:00Z'),
          state: 'running',
          executionStatus: 'running',
          isSubagent: true,
        },
      ],
      sessionIdByNativeId: new Map([
        ['nat-10', '5010'],
        ['nat-11', '5011'],
      ]),
      nativeIdBySessionId: new Map([
        ['5010', 'nat-10'],
        ['5011', 'nat-11'],
      ]),
    })

    const page1 = paginateAcpTreeRows(rows, 0, 10)
    expect(page1.page).toBe(0)
    expect(page1.pageCount).toBe(2)
    expect(page1.total).toBe(12)
    expect(page1.items.some((r) => r.key === 'native:nat-10')).toBe(true)
    expect(page1.items.some((r) => r.key === 'child:7001')).toBe(true)
    expect(page1.items.some((r) => r.key === 'native:nat-11')).toBe(false)

    expect(findAcpTreeRowPage(rows, (r) => r.sessionId === '7001', 10)).toBe(0)
    expect(findAcpTreeRowPage(rows, (r) => r.sessionId === '7002', 10)).toBe(1)
  })

  it('prioritizes agent_status cancelled/failed/running over idle/completed session states', () => {
    // Cancelled subagent with idle/completed SQLite state must render cancelled badge, not green completed.
    expect(
      deriveAcpChildBadgeKind({
        state: 'idle',
        executionStatus: 'completed',
        agentStatus: 'cancelled',
      }),
    ).toBe('cancelled')
    expect(
      deriveAcpChildBadgeKind({
        state: 'open',
        executionStatus: null,
        agentStatus: 'canceled',
        local: { known: true, state: null },
      }),
    ).toBe('cancelled')
    expect(
      deriveAcpChildBadgeKind({
        state: 'idle',
        executionStatus: 'completed',
        agentStatus: 'failed',
      }),
    ).toBe('failed')
    expect(
      deriveAcpChildBadgeKind({
        state: 'idle',
        executionStatus: null,
        agentStatus: 'running',
      }),
    ).toBe('running')
    // Running subagent awaiting permission still surfaces attention badge.
    expect(
      deriveAcpChildBadgeKind({
        state: 'idle',
        agentStatus: 'running',
        local: { known: true, state: 'needs_permission' },
      }),
    ).toBe('attention')

    const rows = mergeProjectConversations({
      workspaceId: 1,
      agent: 'claude-code',
      nativeSessions,
      capabilities: null,
      drafts: [],
      childSessions: [
        {
          id: '4503599627370801',
          parentId: '4503599627370501',
          workspaceId: 1,
          agent: 'claude-code',
          title: 'Cancelled task',
          updatedAtMs: Date.parse('2026-11-28T10:15:00Z'),
          state: 'idle',
          executionStatus: 'completed',
          agentStatus: 'cancelled',
          isSubagent: true,
        },
      ],
      sessionIdByNativeId: new Map([['nat-1', '4503599627370501']]),
      nativeIdBySessionId: new Map([['4503599627370501', 'nat-1']]),
      expandedParentKeys: new Set(['native:nat-1']),
    })
    const cancelledChild = rows.find((row) => row.sessionId === '4503599627370801')
    expect(cancelledChild?.badgeKind).toBe('cancelled')
  })

  it('suppresses orphan drift while pagination hasMore is true and falls back once loaded', () => {
    const childSessions: AcpChildSessionInput[] = [
      {
        id: '4503599627370901',
        parentId: '4503599627370501',
        workspaceId: 1,
        agent: 'claude-code',
        title: 'Attached child',
        updatedAtMs: Date.parse('2026-11-28T10:10:00Z'),
        state: 'running',
        agentStatus: 'running',
        isSubagent: true,
      },
      {
        id: '4503599627370902',
        parentId: '4503599627370999',
        workspaceId: 1,
        agent: 'claude-code',
        title: 'Child of unloaded page-2 parent',
        updatedAtMs: Date.parse('2026-11-28T08:00:00Z'),
        state: 'idle',
        agentStatus: 'completed',
        isSubagent: true,
      },
      {
        id: '4503599627370903',
        parentId: '4503599627370902',
        workspaceId: 1,
        agent: 'claude-code',
        title: 'Grandchild of unloaded page-2 parent',
        updatedAtMs: Date.parse('2026-11-28T08:05:00Z'),
        state: 'idle',
        agentStatus: 'completed',
        isSubagent: true,
      },
      {
        id: '4503599627370904',
        parentId: '',
        workspaceId: 1,
        agent: 'claude-code',
        title: 'Truly parentless child',
        updatedAtMs: Date.parse('2026-11-28T07:00:00Z'),
        state: 'idle',
        agentStatus: 'completed',
        isSubagent: true,
      },
    ]

    // While hasMore is true, children whose parent is not yet loaded do not drift to top-level.
    const partialPage = mergeProjectConversations({
      workspaceId: 1,
      agent: 'claude-code',
      nativeSessions,
      capabilities: null,
      drafts: [],
      childSessions,
      sessionIdByNativeId: new Map([['nat-1', '4503599627370501']]),
      nativeIdBySessionId: new Map([['4503599627370501', 'nat-1']]),
      hasMore: true,
    })
    expect(partialPage.map((row) => [row.key, row.depth])).toEqual([
      ['native:nat-1', 0],
      ['child:4503599627370901', 1],
      ['native:nat-2', 0],
      ['child:4503599627370904', 0],
    ])

    // Once all pages are loaded (hasMore: false), missing-parent subtrees fall back as orphans.
    const fullPage = mergeProjectConversations({
      workspaceId: 1,
      agent: 'claude-code',
      nativeSessions,
      capabilities: null,
      drafts: [],
      childSessions,
      sessionIdByNativeId: new Map([['nat-1', '4503599627370501']]),
      nativeIdBySessionId: new Map([['4503599627370501', 'nat-1']]),
      hasMore: false,
    })
    expect(fullPage.map((row) => [row.key, row.depth])).toEqual([
      ['native:nat-1', 0],
      ['child:4503599627370901', 1],
      ['native:nat-2', 0],
      ['child:4503599627370902', 0],
      ['child:4503599627370904', 0],
    ])
  })

  it('merges live execution subagents into childSessions and tracks status transitions and nesting', () => {
    const first = syncLiveAcpSubagentsToChildSessions({
      existing: [],
      parentSessionId: '4503599627370501',
      workspaceId: 1,
      agent: 'claude-code',
      nowIso: '2026-11-28T10:15:00Z',
      subagents: {
        'ext-sub-1': {
          parent_id: 'nat-1',
          agena_session_id: 4503599627370811,
          title: 'Inspect tests',
          state: 'running',
        },
        'ext-sub-2': {
          parent_id: 'ext-sub-1',
          agena_session_id: 4503599627370812,
          title: 'Nested subagent',
          state: 'running',
        },
        'ext-unmirrored': {
          parent_id: 'nat-1',
          title: 'No agena id yet',
          state: 'running',
        },
      },
    })
    expect(first.changed).toBe(true)
    expect(first.addedIds).toEqual(['4503599627370811', '4503599627370812'])
    expect(first.childSessions.map((s) => [s.id, s.parent_id, s.agent_status, s.state?.kind])).toEqual([
      ['4503599627370811', 4503599627370501, 'running', 'running'],
      ['4503599627370812', 4503599627370811, 'running', 'running'],
    ])

    // Transition first subagent to cancelled and second to failed without re-adding.
    const second = syncLiveAcpSubagentsToChildSessions({
      existing: first.childSessions,
      parentSessionId: '4503599627370501',
      workspaceId: 1,
      agent: 'claude-code',
      nowIso: '2026-11-28T10:16:00Z',
      subagents: {
        'ext-sub-1': {
          parent_id: 'nat-1',
          agena_session_id: 4503599627370811,
          title: 'Inspect tests',
          state: 'cancelled',
        },
        'ext-sub-2': {
          parent_id: 'ext-sub-1',
          agena_session_id: 4503599627370812,
          title: 'Nested subagent',
          error: 'tool crashed',
        },
      },
    })
    expect(second.changed).toBe(true)
    expect(second.addedIds).toEqual([])
    expect(second.childSessions.map((s) => [s.id, s.agent_status, s.state?.kind])).toEqual([
      ['4503599627370811', 'cancelled', 'ready'],
      ['4503599627370812', 'failed', 'failed'],
    ])

    // Identical update is a no-op.
    const third = syncLiveAcpSubagentsToChildSessions({
      existing: second.childSessions,
      parentSessionId: '4503599627370501',
      workspaceId: 1,
      agent: 'claude-code',
      nowIso: '2026-11-28T10:17:00Z',
      subagents: {
        'ext-sub-1': {
          parent_id: 'nat-1',
          agena_session_id: 4503599627370811,
          title: 'Inspect tests',
          state: 'cancelled',
        },
        'ext-sub-2': {
          parent_id: 'ext-sub-1',
          agena_session_id: 4503599627370812,
          title: 'Nested subagent',
          error: 'tool crashed',
        },
      },
    })
    expect(third.changed).toBe(false)
    expect(third.addedIds).toEqual([])
  })

  it('recursively collects parent and nested descendant session IDs for deletion cleanup', () => {
    const ids = collectAcpSubtreeSessionIds('100', [
      { id: '101', parent_id: 100 },
      { id: '102', parent_id: 100 },
      { id: '201', parent_id: 101 },
      { id: '301', parent_id: 201 },
      { id: '999', parent_id: 888 },
    ])
    expect(ids).toEqual(['100', '101', '102', '201', '301'])
    expect(collectAcpSubtreeSessionIds('', [{ id: '101', parent_id: 100 }])).toEqual([])
  })
})
