import { describe, expect, it } from 'bun:test'

import {
  ACP_PROJECT_SESSIONS_PAGE_SIZE,
  acpDirectoryActivityState,
  acpPageCount,
  acpSessionStatusDot,
  clampAcpPage,
  deriveLocalAcpSessionState,
  filterAcpDirectories,
  findAcpRowPage,
  isAcpRowBusyState,
  mergeProjectConversations,
  paginateAcpRows,
  resolveAcpRowState,
  shouldShowAcpLoadMore,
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
})
