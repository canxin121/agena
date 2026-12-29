import { afterEach, expect, test } from 'bun:test'
import { readFileSync } from 'node:fs'
import { createPinia, disposePinia, setActivePinia } from 'pinia'
import { useUiStore } from '../src/stores/ui'

const cleanups: Array<() => void> = []

afterEach(() => {
  for (const cleanup of cleanups.splice(0).reverse()) cleanup()
  setActivePinia(undefined)
})

function setupSplitUi() {
  const storage = Object.getOwnPropertyDescriptor(globalThis, 'localStorage')
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: undefined })
  cleanups.push(() => {
    if (storage) Object.defineProperty(globalThis, 'localStorage', storage)
    else Reflect.deleteProperty(globalThis, 'localStorage')
  })

  const pinia = createPinia()
  setActivePinia(pinia)
  cleanups.push(() => disposePinia(pinia))

  const ui = useUiStore(pinia)
  const groupOf = (windowId: string) => ui.workspaceGroups.find((group) => group.tabIds.includes(windowId))?.id || ''
  const groupTabs = (groupId: string) => [...(ui.workspaceGroups.find((group) => group.id === groupId)?.tabIds || [])]

  const pane1Chat = ui.openWorkspaceWindow('chat', { path: '/chat', query: { sessionId: '10' } })
  const pane1GroupId = groupOf(pane1Chat)
  expect(pane1GroupId).toBeTruthy()

  // Split into a second workspace group (pane 2) on the right
  expect(ui.splitWorkspaceWindowToRight(pane1Chat)).toBe(true)
  const pane2Initial = ui.activeWorkspaceWindowId
  const pane2GroupId = ui.activeWorkspaceGroupId
  expect(pane2GroupId).toBeTruthy()
  expect(pane2GroupId).not.toBe(pane1GroupId)

  // Open chat session 20 and ACP session inside pane 2, and close the duplicated session 10 tab in pane 2
  const pane2Chat = ui.openWorkspaceWindow('chat', { path: '/chat', query: { sessionId: '20' } })
  const pane2Acp = ui.openWorkspaceWindow('acp', {
    path: '/acp',
    query: { sessionId: '4503599627370501', agent: 'antigravity' },
  })
  ui.closeWorkspaceWindow(pane2Initial)
  expect(groupOf(pane2Chat)).toBe(pane2GroupId)
  expect(groupOf(pane2Acp)).toBe(pane2GroupId)

  // Refocus pane 1 so pane 1 is the active group
  ui.selectWorkspaceWindow(pane1Chat)
  expect(ui.activeWorkspaceGroupId).toBe(pane1GroupId)
  expect(ui.activeWorkspaceWindowId).toBe(pane1Chat)

  return { ui, groupTabs, pane1GroupId, pane2GroupId, pane1Chat, pane2Chat, pane2Acp }
}

test('openWorkspaceWindow with reuseAcrossGroups focuses existing tab in pane 2 instead of opening a new tab in pane 1', () => {
  const { ui, groupTabs, pane1GroupId, pane2GroupId, pane1Chat, pane2Chat, pane2Acp } = setupSplitUi()
  const initialPane1Tabs = groupTabs(pane1GroupId)
  const initialWindowCount = ui.workspaceWindows.length

  // Reopen chat session 20 (already in pane 2, currently background tab behind pane2Acp)
  const focusedChat = ui.openWorkspaceWindow('chat', {
    path: '/chat',
    query: { sessionId: '20' },
    reuseExisting: true,
    reuseAcrossGroups: true,
  })
  expect(focusedChat).toBe(pane2Chat)
  expect(ui.activeWorkspaceGroupId).toBe(pane2GroupId)
  expect(ui.activeWorkspaceWindowId).toBe(pane2Chat)
  expect(ui.workspaceWindows.length).toBe(initialWindowCount)
  expect(groupTabs(pane1GroupId)).toEqual(initialPane1Tabs)

  // Switch focus back to pane 1, then reopen ACP session in pane 2
  ui.selectWorkspaceWindow(pane1Chat)
  expect(ui.activeWorkspaceGroupId).toBe(pane1GroupId)

  const focusedAcp = ui.openWorkspaceWindow('acp', {
    path: '/acp',
    query: { sessionId: '4503599627370501' },
    reuseExisting: true,
    reuseAcrossGroups: true,
  })
  expect(focusedAcp).toBe(pane2Acp)
  expect(ui.activeWorkspaceGroupId).toBe(pane2GroupId)
  expect(ui.activeWorkspaceWindowId).toBe(pane2Acp)
  expect(ui.workspaceWindows.length).toBe(initialWindowCount)
  expect(groupTabs(pane1GroupId)).toEqual(initialPane1Tabs)
})

test('openWorkspaceWindow with reuseAcrossGroups opens a new tab in active pane when session is not open anywhere', () => {
  const { ui, pane1GroupId, pane1Chat } = setupSplitUi()
  const initialWindowCount = ui.workspaceWindows.length

  const created = ui.openWorkspaceWindow('chat', {
    path: '/chat',
    query: { sessionId: '999' },
    reuseExisting: true,
    reuseAcrossGroups: true,
  })
  expect(created).toBeTruthy()
  expect(created).not.toBe(pane1Chat)
  expect(ui.activeWorkspaceGroupId).toBe(pane1GroupId)
  expect(ui.activeWorkspaceWindowId).toBe(created)
  expect(ui.workspaceWindows.length).toBe(initialWindowCount + 1)
})

test('browserNotifications store routes notification clicks through cross-group workspace window focus', () => {
  const src = readFileSync(new URL('../src/stores/browserNotifications.ts', import.meta.url), 'utf8')
  expect(src).toContain('findWorkspaceWindowByTabAndQuery')
  expect(src).toContain('navigateToWorkspaceWindow(existing.id)')
  expect(src).toContain('reuseAcrossGroups: true')
})
