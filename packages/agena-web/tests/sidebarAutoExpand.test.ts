import { afterEach, describe, expect, mock, test } from 'bun:test'
import { readFileSync } from 'node:fs'
import { compileScript, parse } from '@vue/compiler-sfc'
import { transformSync } from 'esbuild'
import { createPinia, disposePinia, setActivePinia } from 'pinia'
import * as vue from 'vue'
import * as vueRouter from 'vue-router'
import * as mainTabs from '../src/app/navigation/mainTabs'
import { normalizeRememberedSettingsRoute } from '../src/components/settings/sidebar/settingsSidebarNavigation'
import { localStorageKeys } from '../src/lib/persistence/storageKeys'
import { useUiStore } from '../src/stores/ui'

const cleanups: Array<() => void> = []

afterEach(() => {
  for (const cleanup of cleanups.splice(0).reverse()) cleanup()
  mock.restore()
  setActivePinia(undefined)
})

function compileSfcSetup(relativePath: string, id: string): string {
  const source = readFileSync(new URL(relativePath, import.meta.url), 'utf8')
  const { descriptor } = parse(source)
  return transformSync(compileScript(descriptor, { id }).content, {
    loader: 'ts',
    format: 'cjs',
  }).code
}

const desktopSidebarCode = compileSfcSetup('../src/layout/AppDesktopSidebar.vue', 'app-desktop-sidebar-test')
const bottomNavCode = compileSfcSetup('../src/layout/BottomNav.vue', 'bottom-nav-test')
const appHeaderCode = compileSfcSetup('../src/layout/AppHeader.vue', 'app-header-test')

function setupPiniaAndRouter(initialPath = '/chat') {
  const storage = Object.getOwnPropertyDescriptor(globalThis, 'localStorage')
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: undefined })
  cleanups.push(() => {
    if (storage) Object.defineProperty(globalThis, 'localStorage', storage)
    else Reflect.deleteProperty(globalThis, 'localStorage')
  })

  const pinia = createPinia()
  setActivePinia(pinia)
  const ui = useUiStore(pinia)

  const router = vueRouter.createRouter({
    history: vueRouter.createMemoryHistory(),
    routes: [
      '/',
      '/bot',
      '/chat',
      '/acp',
      '/files',
      '/preview',
      '/browser',
      '/terminal',
      '/git',
      '/settings/:section?',
    ].map((path) => ({ path, component: { render: () => null } })),
  })

  const scope = vue.effectScope()
  // Mirror MainLayout's mobile route.fullPath watcher that closes the mobile
  // sidebar on navigation.
  scope.run(() => {
    vue.watch(
      () => router.currentRoute.value.fullPath,
      (next, prev) => {
        if (!ui.isCompactLayout) return
        if (!ui.isSessionSwitcherOpen) return
        if (next === prev) return
        ui.setSessionSwitcherOpen(false)
      },
    )
  })

  cleanups.push(() => {
    scope.stop()
    disposePinia(pinia)
  })

  const reactiveRoute = vue.reactive({
    get path() {
      return router.currentRoute.value.path
    },
    get fullPath() {
      return router.currentRoute.value.fullPath
    },
    get query() {
      return router.currentRoute.value.query
    },
    get hash() {
      return router.currentRoute.value.hash
    },
    get meta() {
      return router.currentRoute.value.meta
    },
  })

  return {
    ui,
    router,
    route: reactiveRoute,
    ready: router.replace(initialPath),
  }
}

function runCompiledSetup(compiled: string, modules: Record<string, unknown>, props: Record<string, unknown> = {}) {
  const mod = { exports: {} as { default?: { setup: (p: unknown, ctx: unknown) => Record<string, unknown> } } }
  new Function('require', 'module', 'exports', compiled)(
    (name: string) => {
      if (!(name in modules)) throw new Error(`Unexpected dependency: ${name}`)
      return modules[name]
    },
    mod,
    mod.exports,
  )
  return mod.exports.default!.setup(props, { expose: () => {}, attrs: {}, slots: {}, emit: () => {} })
}

function makeClickEvent(overrides: Partial<MouseEvent> = {}) {
  let defaultPrevented = false
  const event = {
    metaKey: false,
    altKey: false,
    ctrlKey: false,
    shiftKey: false,
    button: 0,
    preventDefault: () => {
      defaultPrevented = true
    },
    ...overrides,
  } as unknown as MouseEvent
  return {
    event,
    isDefaultPrevented: () => defaultPrevented,
  }
}

describe('desktop sidebar rail auto-expand', () => {
  test('clicking any rail tab while collapsed expands the desktop sidebar', async () => {
    const prevDocument = Object.getOwnPropertyDescriptor(globalThis, 'document')
    Object.defineProperty(globalThis, 'document', {
      configurable: true,
      value: {
        visibilityState: 'visible',
        addEventListener: () => {},
        removeEventListener: () => {},
      },
    })
    cleanups.push(() => {
      if (prevDocument) Object.defineProperty(globalThis, 'document', prevDocument)
      else Reflect.deleteProperty(globalThis, 'document')
    })

    const { ui, route, ready } = setupPiniaAndRouter('/chat')
    await ready

    const openMainTabCalls: Array<{ tab: mainTabs.MainTabId; path?: string }> = []
    const openWorkspaceLocationCalls: Array<{ tab: mainTabs.MainTabId }> = []
    const chatState = { selectedSessionId: '' }
    const directoryState = { currentDirectory: '/workspace/demo', homeDirectory: '/home/demo' }
    const iconStub = {}

    const exposed = runCompiledSetup(desktopSidebarCode, {
      '@remixicon/vue': {
        RiRobot2Line: iconStub,
        RiArrowLeftSLine: iconStub,
        RiArrowRightSLine: iconStub,
        RiChat4Line: iconStub,
        RiFolder6Line: iconStub,
        RiGitMergeLine: iconStub,
        RiGlobalLine: iconStub,
        RiPlugLine: iconStub,
        RiSettings3Line: iconStub,
        RiTerminalBoxLine: iconStub,
        RiWindowLine: iconStub,
      },
      vue: {
        ...vue,
        onMounted: () => {},
        onBeforeUnmount: () => {},
      },
      'vue-router': {
        ...vueRouter,
        useRoute: () => route,
      },
      'vue-i18n': { useI18n: () => ({ t: (k: string) => k }) },
      '@/layout/ChatSidebar.vue': {},
      '@/layout/AcpSidebar.vue': {},
      '@/layout/BotSidebar.vue': {},
      '@/app/navigation/mainTabs': mainTabs,
      '@/layout/workspaceSidebarHost': {
        useWorkspaceSidebarHost: () => vue.ref(null),
        WORKSPACE_SIDEBAR_PANEL_HOST_ID: 'sidebar-host',
      },
      '@/lib/utils': { cn: (...parts: string[]) => parts.filter(Boolean).join(' ') },
      '@/stores/ui': { useUiStore: () => ui },
      '@/stores/directory': { useDirectoryStore: () => directoryState },
      '@/stores/chat': { useChatStore: () => chatState },
      '@/stores/settings': { useSettingsStore: () => ({ data: { projects: [] } }) },
      '@/composables/git/useGitWatchSse': {
        useGitWatchSse: () => ({ startWatch: () => {}, stopWatch: () => {} }),
      },
      '@/lib/persistence/storageKeys': { localStorageKeys },
      '@/components/settings/sidebar/settingsSidebarNavigation': { normalizeRememberedSettingsRoute },
      '@/app/navigation/useWorkspaceNavigation': {
        useWorkspaceNavigation: () => ({
          openMainTab: async (tab: mainTabs.MainTabId, opts?: { path?: string }) => {
            openMainTabCalls.push({ tab, path: opts?.path })
            ui.setActiveMainTab(tab)
            return ''
          },
          openWorkspaceLocation: async (tab: mainTabs.MainTabId) => {
            openWorkspaceLocationCalls.push({ tab })
            ui.setActiveMainTab(tab)
            return ''
          },
        }),
      },
    })

    const activateRailItem = exposed.activateRailItem as (tab: mainTabs.MainTabId) => Promise<void>
    const tabsToCheck: mainTabs.PrimaryMainTabId[] = [
      'bot',
      'chat',
      'acp',
      'files',
      'preview',
      'browser',
      'terminal',
      'git',
      'settings',
    ]

    for (const tab of tabsToCheck) {
      ui.setSidebarOpen(false)
      expect(ui.isSidebarOpen).toBe(false)

      await activateRailItem(tab)
      expect(ui.isSidebarOpen).toBe(true)
    }

    // Re-clicking the currently active tab while collapsed also expands the sidebar.
    ui.setSidebarTab('files')
    ui.setSidebarOpen(false)
    await activateRailItem('files')
    expect(ui.isSidebarOpen).toBe(true)

    // Clicking chat from bot with an active selected session also expands the sidebar.
    chatState.selectedSessionId = 'session-123'
    ui.setSidebarTab('bot')
    ui.setSidebarOpen(false)
    await activateRailItem('chat')
    expect(ui.isSidebarOpen).toBe(true)
    expect(openMainTabCalls.length).toBeGreaterThan(0)
    expect(openWorkspaceLocationCalls.length).toBe(0)
  })
})

describe('mobile bottom nav and header auto-expand', () => {
  test('tapping active or different BottomNav items opens mobile sidebar and survives route watcher', async () => {
    const { ui, router, route, ready } = setupPiniaAndRouter('/chat?sessionId=42')
    await ready
    ui.setIsCompactLayout(true)
    ui.setSessionSwitcherOpen(false)

    const iconStub = {}
    const exposed = runCompiledSetup(bottomNavCode, {
      '@remixicon/vue': {
        RiPlugLine: iconStub,
        RiRobot2Line: iconStub,
        RiChat4Line: iconStub,
        RiFolder6Line: iconStub,
        RiTerminalBoxLine: iconStub,
        RiGitMergeLine: iconStub,
        RiGlobalLine: iconStub,
        RiWindowLine: iconStub,
      },
      vue,
      'vue-router': {
        ...vueRouter,
        useRoute: () => route,
        useRouter: () => router,
      },
      'vue-i18n': { useI18n: () => ({ t: (k: string) => k }) },
      '@/lib/utils': { cn: (...parts: string[]) => parts.filter(Boolean).join(' ') },
      '@/app/navigation/mainTabs': mainTabs,
      '@/stores/ui': { useUiStore: () => ui },
    })

    const activateNavItem = exposed.activateNavItem as (
      event: MouseEvent,
      item: { id: mainTabs.NavigationMainTabId; to: string; label: string; icon: unknown },
    ) => Promise<void>

    // 1. Tapping the currently active tab while collapsed opens the mobile sidebar
    //    and preserves existing route query parameters.
    const sameTabClick = makeClickEvent()
    await activateNavItem(sameTabClick.event, { id: 'chat', to: '/chat', label: 'Chat', icon: iconStub })
    expect(sameTabClick.isDefaultPrevented()).toBe(true)
    expect(ui.isSessionSwitcherOpen).toBe(true)
    expect(router.currentRoute.value.fullPath).toBe('/chat?sessionId=42')

    // 2. Switching to another tab while collapsed navigates AND leaves the mobile
    //    sidebar open after MainLayout's route.fullPath watcher flushes.
    for (const tab of mainTabs.MAIN_TABS.filter((item) => item.id !== 'chat')) {
      ui.setSessionSwitcherOpen(false)
      const click = makeClickEvent()
      await activateNavItem(click.event, { id: tab.id, to: tab.path, label: tab.id, icon: iconStub })
      await vue.nextTick()
      expect(router.currentRoute.value.path).toBe(tab.path)
      expect(ui.isSessionSwitcherOpen).toBe(true)
    }

    // 3. Switching from one tab to another when the sidebar is already open keeps it open.
    ui.setSessionSwitcherOpen(true)
    const switchWhileOpen = makeClickEvent()
    await activateNavItem(switchWhileOpen.event, { id: 'chat', to: '/chat', label: 'Chat', icon: iconStub })
    await vue.nextTick()
    expect(router.currentRoute.value.path).toBe('/chat')
    expect(ui.isSessionSwitcherOpen).toBe(true)

    // 4. Modified click (e.g. Ctrl+click) does not hijack native link behavior.
    ui.setSessionSwitcherOpen(false)
    const ctrlClick = makeClickEvent({ ctrlKey: true })
    await activateNavItem(ctrlClick.event, { id: 'files', to: '/files', label: 'Files', icon: iconStub })
    expect(ctrlClick.isDefaultPrevented()).toBe(false)
    expect(ui.isSessionSwitcherOpen).toBe(false)
  })

  test('tapping Settings in AppHeader on mobile opens the settings sidebar', async () => {
    const { ui, router, route, ready } = setupPiniaAndRouter('/chat')
    await ready
    ui.setIsCompactLayout(true)
    ui.setSessionSwitcherOpen(false)

    const iconStub = {}
    const exposed = runCompiledSetup(appHeaderCode, {
      vue: {
        ...vue,
        onMounted: () => {},
        onBeforeUnmount: () => {},
      },
      'vue-router': {
        ...vueRouter,
        useRoute: () => route,
        useRouter: () => router,
      },
      'vue-i18n': { useI18n: () => ({ t: (k: string) => k }) },
      '@remixicon/vue': {
        RiArrowLeftSLine: iconStub,
        RiPlayListAddLine: iconStub,
        RiQuestionLine: iconStub,
        RiSettings3Line: iconStub,
      },
      '@/lib/utils': { cn: (...parts: string[]) => parts.filter(Boolean).join(' ') },
      '@/app/navigation/useWorkspaceNavigation': {
        useWorkspaceNavigation: () => ({ openMainTab: async () => '' }),
      },
      '@/stores/ui': { useUiStore: () => ui },
      '@/stores/health': { useHealthStore: () => ({ serverConnected: true }) },
      '@/layout/mobileHeaderHost': { useMobileHeaderHost: () => null },
      '@/lib/persistence/storageKeys': { localStorageKeys },
      '@/components/settings/sidebar/settingsSidebarNavigation': { normalizeRememberedSettingsRoute },
      '@/components/ui/IconButton.vue': {},
    })

    const openSettings = exposed.openSettings as () => Promise<void>
    await openSettings()
    await vue.nextTick()

    expect(router.currentRoute.value.path).toBe('/settings/models-providers')
    expect(ui.isSessionSwitcherOpen).toBe(true)
  })
})
