import { describe, expect, test } from 'bun:test'

import {
  WORKSPACE_WINDOW_TEMPLATE_DRAG_MIME,
  hasWorkspaceWindowDragDataTransfer,
  readWorkspaceWindowTemplateFromDataTransfer,
  resolveWorkspaceWindowTemplateDragData,
  writeWorkspaceWindowTemplateToDataTransfer,
} from '../src/layout/workspaceWindowDrag'

function createMockDataTransfer(opts?: { blockCustomMime?: boolean }): DataTransfer {
  const store = new Map<string, string>()
  return {
    get types() {
      return Array.from(store.keys())
    },
    setData(format: string, value: string) {
      if (opts?.blockCustomMime && format === WORKSPACE_WINDOW_TEMPLATE_DRAG_MIME) {
        throw new Error('custom mime blocked')
      }
      store.set(format, value)
    },
    getData(format: string) {
      return store.get(format) || ''
    },
  } as unknown as DataTransfer
}

describe('workspaceWindowDrag ACP template support', () => {
  test('round-trips acp session template via custom MIME and text/plain fallback', () => {
    const dt = createMockDataTransfer()
    const ok = writeWorkspaceWindowTemplateToDataTransfer(dt, {
      tab: 'acp',
      query: { sessionId: '42' },
      title: 'AGY Session',
      matchKeys: ['sessionId'],
    })

    expect(ok).toBe(true)
    expect(hasWorkspaceWindowDragDataTransfer(dt)).toBe(true)
    expect(readWorkspaceWindowTemplateFromDataTransfer(dt)).toEqual({
      tab: 'acp',
      query: { sessionId: '42' },
      title: 'AGY Session',
      matchKeys: ['sessionId'],
    })

    const plainOnlyDt = createMockDataTransfer({ blockCustomMime: true })
    expect(
      writeWorkspaceWindowTemplateToDataTransfer(plainOnlyDt, {
        tab: 'acp',
        query: { sessionId: '99' },
        title: 'Fallback AGY',
        matchKeys: ['sessionId'],
      }),
    ).toBe(true)
    expect(hasWorkspaceWindowDragDataTransfer(plainOnlyDt)).toBe(true)
    expect(readWorkspaceWindowTemplateFromDataTransfer(plainOnlyDt)).toEqual({
      tab: 'acp',
      query: { sessionId: '99' },
      title: 'Fallback AGY',
      matchKeys: ['sessionId'],
    })
  })

  test('round-trips unopened native acpOpen payload and ignores acpOpen on non-acp tabs', () => {
    const dt = createMockDataTransfer()
    const ok = writeWorkspaceWindowTemplateToDataTransfer(dt, {
      tab: 'acp',
      title: 'Native AGY Thread',
      matchKeys: ['sessionId'],
      acpOpen: {
        workspaceId: 7,
        agent: 'antigravity',
        nativeId: 'cascade-abc',
      },
    })

    expect(ok).toBe(true)
    expect(readWorkspaceWindowTemplateFromDataTransfer(dt)).toEqual({
      tab: 'acp',
      title: 'Native AGY Thread',
      matchKeys: ['sessionId'],
      acpOpen: {
        workspaceId: 7,
        agent: 'antigravity',
        nativeId: 'cascade-abc',
      },
    })

    const chatDt = createMockDataTransfer()
    writeWorkspaceWindowTemplateToDataTransfer(chatDt, {
      tab: 'chat',
      query: { sessionId: '1' },
      acpOpen: {
        workspaceId: 7,
        agent: 'antigravity',
        nativeId: 'cascade-abc',
      },
    })
    expect(readWorkspaceWindowTemplateFromDataTransfer(chatDt)).toEqual({
      tab: 'chat',
      query: { sessionId: '1' },
    })
  })

  test('resolveWorkspaceWindowTemplateDragData opens unopened native ACP session and records binding', async () => {
    const opened: Array<{ workspace: number; agent: string; nativeId: string }> = []
    const remembered: Array<{
      sessionId: string
      workspaceId: number
      agent: string
      nativeId: string
      title?: string
    }> = []

    const resolved = await resolveWorkspaceWindowTemplateDragData(
      {
        tab: 'acp',
        title: 'AGY Task',
        matchKeys: ['sessionId'],
        acpOpen: {
          workspaceId: 12,
          agent: 'antigravity',
          nativeId: 'native-123',
        },
      },
      {
        openNativeSession: async (workspace, agent, nativeId) => {
          opened.push({ workspace, agent, nativeId })
          return 777
        },
        rememberBinding: (binding) => {
          remembered.push(binding)
        },
      },
    )

    expect(opened).toEqual([{ workspace: 12, agent: 'antigravity', nativeId: 'native-123' }])
    expect(remembered).toEqual([
      {
        sessionId: '777',
        workspaceId: 12,
        agent: 'antigravity',
        nativeId: 'native-123',
        title: 'AGY Task',
      },
    ])
    expect(resolved).toEqual({
      tab: 'acp',
      query: { sessionId: '777' },
      title: 'AGY Task',
      matchKeys: ['sessionId'],
    })
  })

  test('resolveWorkspaceWindowTemplateDragData skips openNativeSession when sessionId is already present', async () => {
    let called = false
    const resolved = await resolveWorkspaceWindowTemplateDragData(
      {
        tab: 'acp',
        query: { sessionId: '55' },
        title: 'Already Open',
        matchKeys: ['sessionId'],
        acpOpen: {
          workspaceId: 12,
          agent: 'antigravity',
          nativeId: 'native-123',
        },
      },
      {
        openNativeSession: async () => {
          called = true
          return 999
        },
      },
    )

    expect(called).toBe(false)
    expect(resolved?.query?.sessionId).toBe('55')
  })
})
