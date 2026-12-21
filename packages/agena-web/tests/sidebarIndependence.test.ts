import { afterEach, describe, expect, mock, test } from 'bun:test'
import { readFileSync } from 'node:fs'
import { compileScript, parse } from '@vue/compiler-sfc'
import { transformSync } from 'esbuild'
import { createPinia, disposePinia, setActivePinia } from 'pinia'
import * as vue from 'vue'
import * as mainTabs from '../src/app/navigation/mainTabs'
import { localStorageKeys } from '../src/lib/persistence/storageKeys'
import { useUiStore } from '../src/stores/ui'

const cleanups: Array<() => void> = []

afterEach(() => {
  for (const cleanup of cleanups.splice(0).reverse()) cleanup()
  mock.restore()
  setActivePinia(undefined)
})

function installMemoryLocalStorage() {
  const map = new Map<string, string>()
  const storage = {
    getItem: (key: string) => map.get(key) ?? null,
    setItem: (key: string, value: string) => {
      map.set(key, String(value))
    },
    removeItem: (key: string) => {
      map.delete(key)
    },
    clear: () => {
      map.clear()
    },
  }
  const prev = Object.getOwnPropertyDescriptor(globalThis, 'localStorage')
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: storage })
  cleanups.push(() => {
    if (prev) Object.defineProperty(globalThis, 'localStorage', prev)
    else Reflect.deleteProperty(globalThis, 'localStorage')
  })
  return map
}

function createStore() {
  const storage = installMemoryLocalStorage()
  const pinia = createPinia()
  setActivePinia(pinia)
  const ui = useUiStore(pinia)
  cleanups.push(() => disposePinia(pinia))
  return { ui, storage }
}

function compileSfcSetup(relativePath: string, id: string) {
  const source = readFileSync(new URL(relativePath, import.meta.url), 'utf8')
  const { descriptor } = parse(source)
  return transformSync(compileScript(descriptor, { id }).content, {
    loader: 'ts',
    format: 'cjs',
  }).code
}

const appDesktopSidebarCode = compileSfcSetup('../src/layout/AppDesktopSidebar.vue', 'app-desktop-sidebar-test')
const workspacePageSidebarCode = compileSfcSetup(
  '../src/layout/WorkspacePageSidebar.vue',
  'workspace-page-sidebar-test',
)

describe('desktop sidebar independence from tab switching and closing', () => {
  test('closing the active tab does not jump a shell-owned sidebar to the fallback tab type', () => {
    const { ui } = createStore()
    const filesId = ui.openWorkspaceWindow('files', { path: '/files', query: { directory: '/repo' } })
    const chatId = ui.openWorkspaceWindow('chat', { path: '/chat', query: { sessionId: '1' } })

    ui.setSidebarTab('chat')
    expect(ui.activeWorkspaceWindowId).toBe(chatId)
    expect(ui.sidebarTab).toBe('chat')

    ui.closeWorkspaceWindow(chatId)
    expect(ui.activeWorkspaceWindowId).toBe(filesId)
    expect(ui.activeWorkspaceWindow?.mainTab).toBe('files')
    expect(ui.sidebarTab).toBe('chat')
  })

  test('closing an ACP or Bot tab preserves the independent sidebar section even when focus falls to Chat or empty workspace', () => {
    const { ui } = createStore()
    const chatId = ui.openWorkspaceWindow('chat', { path: '/chat', query: { sessionId: '1' } })
    const acpId = ui.openWorkspaceWindow('acp', { path: '/acp', query: { sessionId: 'acp-1' } })

    ui.setSidebarTab('acp')
    ui.closeWorkspaceWindow(acpId)
    expect(ui.activeWorkspaceWindowId).toBe(chatId)
    expect(ui.sidebarTab).toBe('acp')

    ui.setSidebarTab('bot')
    ui.closeWorkspaceWindow(chatId)
    expect(ui.workspaceWindows).toHaveLength(0)
    expect(ui.sidebarTab).toBe('bot')
  })

  test('switching tabs and syncing routes never overrides the selected sidebar section', () => {
    const { ui } = createStore()
    const gitId = ui.openWorkspaceWindow('git', { path: '/git', query: { directory: '/repo' } })
    const chatId = ui.openWorkspaceWindow('chat', { path: '/chat', query: { sessionId: '2' } })

    ui.setSidebarTab('chat')
    ui.selectWorkspaceWindow(gitId)
    ui.syncActiveWorkspaceWindowFromRoute('git', { windowId: gitId, directory: '/repo' }, { path: '/git' })
    expect(ui.activeWorkspaceWindow?.mainTab).toBe('git')
    expect(ui.sidebarTab).toBe('chat')

    ui.setFocusedWorkspaceWindow(chatId)
    expect(ui.sidebarTab).toBe('chat')
  })

  test('page-hosted sidebar stays active while another tab is focused and falls back to the last shell sidebar when its last tab closes', () => {
    const { ui } = createStore()
    const gitId = ui.openWorkspaceWindow('git', { path: '/git', query: { directory: '/repo' } })
    const filesId = ui.openWorkspaceWindow('files', { path: '/files', query: { directory: '/repo' } })
    const chatId = ui.openWorkspaceWindow('chat', { path: '/chat', query: { sessionId: '3' } })

    ui.setSidebarTab('acp')
    ui.setSidebarTab('files')
    expect(ui.sidebarTab).toBe('files')
    expect(ui.sidebarOwnerWindowId).toBe(filesId)

    // Closing an unrelated tab leaves the Files sidebar owned by the open Files window.
    ui.closeWorkspaceWindow(chatId)
    expect(ui.sidebarTab).toBe('files')
    expect(ui.sidebarOwnerWindowId).toBe(filesId)

    // Focusing Git still keeps the Files sidebar active and owned by the Files window.
    ui.selectWorkspaceWindow(gitId)
    expect(ui.activeWorkspaceWindowId).toBe(gitId)
    expect(ui.sidebarTab).toBe('files')
    expect(ui.sidebarOwnerWindowId).toBe(filesId)

    // Closing the only Files tab falls back to the previous shell sidebar ('acp'),
    // not to the newly focused 'git' tab.
    ui.closeWorkspaceWindow(filesId)
    expect(ui.activeWorkspaceWindowId).toBe(gitId)
    expect(ui.sidebarTab).toBe('acp')
    expect(ui.sidebarOwnerWindowId).toBe('')

    // Later opening a Files tab does not hijack the sidebar back to Files.
    ui.openWorkspaceWindow('files', { path: '/files', query: { directory: '/repo' } })
    expect(ui.sidebarTab).toBe('acp')
  })

  test('AppDesktopSidebar stays on its selected section across tab closes and updates only on explicit rail clicks', async () => {
    const { ui, storage } = createStore()
    const filesId = ui.openWorkspaceWindow('files', { path: '/files', query: { directory: '/repo' } })
    const chatId = ui.openWorkspaceWindow('chat', { path: '/chat', query: { sessionId: '10' } })
    ui.setSidebarTab('chat')

    const openMainTabCalls: Array<{ tab: string; path?: string }> = []
    const scope = vue.effectScope()
    cleanups.push(() => scope.stop())

    const prevDocument = Object.getOwnPropertyDescriptor(globalThis, 'document')
    Object.defineProperty(globalThis, 'document', {
      configurable: true,
      value: { visibilityState: 'visible', addEventListener: () => {}, removeEventListener: () => {} },
    })
    cleanups.push(() => {
      if (prevDocument) Object.defineProperty(globalThis, 'document', prevDocument)
      else Reflect.deleteProperty(globalThis, 'document')
    })

    const stubComponent = { name: 'Stub', render: () => null }
    const modules: Record<string, unknown> = {
      vue: {
        ...vue,
        onMounted: () => {},
        onBeforeUnmount: () => {},
      },
      'vue-i18n': { useI18n: () => ({ t: (k: string) => k }) },
      '@remixicon/vue': new Proxy({}, { get: () => stubComponent }),
      '@/layout/ChatSidebar.vue': stubComponent,
      '@/layout/AcpSidebar.vue': stubComponent,
      '@/layout/BotSidebar.vue': stubComponent,
      '@/app/navigation/mainTabs': mainTabs,
      '@/layout/workspaceSidebarHost': {
        WORKSPACE_SIDEBAR_PANEL_HOST_ID: 'workspace-sidebar-panel-host',
        useWorkspaceSidebarHost: () => vue.shallowRef(null),
      },
      '@/lib/utils': { cn: (...parts: unknown[]) => parts.filter(Boolean).join(' ') },
      '@/stores/ui': { useUiStore: () => ui },
      '@/stores/directory': { useDirectoryStore: () => ({ currentDirectory: '/repo', homeDirectory: '/home' }) },
      '@/stores/chat': { useChatStore: () => ({ selectedSessionId: '' }) },
      '@/stores/settings': { useSettingsStore: () => ({ data: { projects: [{ path: '/repo' }] } }) },
      '@/composables/git/useGitWatchSse': {
        useGitWatchSse: () => ({ startWatch: () => {}, stopWatch: () => {} }),
      },
      '@/lib/persistence/storageKeys': { localStorageKeys },
      '@/components/settings/sidebar/settingsSidebarNavigation': {
        normalizeRememberedSettingsRoute: () => '/settings/models-providers',
      },
      '@/app/navigation/useWorkspaceNavigation': {
        useWorkspaceNavigation: () => ({
          openMainTab: async (tab: mainTabs.MainTabId, opts?: { path?: string }) => {
            openMainTabCalls.push({ tab, path: opts?.path })
            return ui.openWorkspaceWindow(tab, { path: opts?.path })
          },
          openWorkspaceLocation: async (tab: mainTabs.MainTabId) => ui.openWorkspaceWindow(tab),
        }),
      },
    }

    const mod = { exports: {} as { default?: { setup: (props: unknown, ctx: unknown) => Record<string, unknown> } } }
    new Function('require', 'module', 'exports', appDesktopSidebarCode)(
      (name: string) => {
        if (!(name in modules)) throw new Error(`Unexpected dependency: ${name}`)
        return modules[name]
      },
      mod,
      mod.exports,
    )

    const setupResult = scope.run(() =>
      mod.exports.default!.setup(vue.reactive({ expanded: true, resizing: false }), { expose() {} }),
    ) as {
      activeTab: vue.ComputedRef<mainTabs.MainTabId>
      isTabActive: (tab: mainTabs.MainTabId) => boolean
      activateRailItem: (tab: mainTabs.MainTabId) => Promise<void>
    }

    expect(setupResult.activeTab.value).toBe('chat')
    expect(setupResult.isTabActive('chat')).toBe(true)

    // Closing the active Chat tab focuses Files, but the sidebar stays on Chat.
    ui.closeWorkspaceWindow(chatId)
    expect(ui.activeWorkspaceWindowId).toBe(filesId)
    expect(setupResult.activeTab.value).toBe('chat')
    expect(setupResult.isTabActive('chat')).toBe(true)
    expect(setupResult.isTabActive('files')).toBe(false)

    // Explicitly clicking the Files rail item switches the sidebar to Files.
    await setupResult.activateRailItem('files')
    expect(ui.sidebarTab).toBe('files')
    expect(setupResult.activeTab.value).toBe('files')
    expect(storage.get(localStorageKeys.ui.sidebarTab)).toBe('files')
    expect(openMainTabCalls).toContainEqual({ tab: 'files', path: '/files' })
  })

  test('WorkspacePageSidebar teleports the selected sidebar owner even when another tab is focused', () => {
    const { ui } = createStore()
    const filesId = ui.openWorkspaceWindow('files', { path: '/files', query: { directory: '/repo' } })
    const gitId = ui.openWorkspaceWindow('git', { path: '/git', query: { directory: '/repo' } })
    ui.setSidebarTab('files')
    ui.selectWorkspaceWindow(gitId)

    const hostEl = { id: 'workspace-sidebar-panel-host' } as unknown as HTMLElement
    const hostRef = vue.shallowRef<HTMLElement | null>(hostEl)
    const scope = vue.effectScope()
    cleanups.push(() => scope.stop())

    function mountPageSidebar(panel: 'files' | 'git', windowId: string) {
      const modules: Record<string, unknown> = {
        vue,
        'vue-router': { useRoute: () => ({ query: {} }) },
        '@/app/windowScope': { isEmbeddedWorkspacePaneContext: () => false },
        '@/app/workspace/workspacePaneContext': {
          useWorkspacePaneContext: () => ({
            windowId: vue.computed(() => windowId),
            isFocused: vue.computed(() => ui.focusedWorkspaceWindowId === windowId),
          }),
        },
        '@/stores/ui': { useUiStore: () => ui },
        '@/lib/utils': { cn: (...parts: unknown[]) => parts.filter(Boolean).join(' ') },
        './DesktopSidebarResizeHandle.vue': { render: () => null },
        './workspaceSidebarHost': { useWorkspaceSidebarHost: () => hostRef },
      }
      const mod = { exports: {} as { default?: { setup: (props: unknown, ctx: unknown) => Record<string, unknown> } } }
      new Function('require', 'module', 'exports', workspacePageSidebarCode)(
        (name: string) => {
          if (!(name in modules)) throw new Error(`Unexpected dependency: ${name}`)
          return modules[name]
        },
        mod,
        mod.exports,
      )
      return scope.run(() =>
        mod.exports.default!.setup(vue.reactive({ panel, mode: 'page', visible: true }), { expose() {} }),
      ) as {
        eligible: vue.ComputedRef<boolean>
        target: vue.ComputedRef<HTMLElement | undefined>
        shown: vue.ComputedRef<boolean>
      }
    }

    const filesSidebar = mountPageSidebar('files', filesId)
    const gitSidebar = mountPageSidebar('git', gitId)

    // Git is focused, but Files owns the desktop sidebar host.
    expect(ui.focusedWorkspaceWindowId).toBe(gitId)
    expect(filesSidebar.eligible.value).toBe(true)
    expect(filesSidebar.target.value).toBe(hostEl)
    expect(filesSidebar.shown.value).toBe(true)

    expect(gitSidebar.eligible.value).toBe(false)
    expect(gitSidebar.target.value).toBeUndefined()
    expect(gitSidebar.shown.value).toBe(false)
  })
})
