import { expect, test } from 'bun:test'
import { readFileSync } from 'node:fs'
import { compileScript, parse } from '@vue/compiler-sfc'
import { transformSync } from 'esbuild'
import * as vue from 'vue'
import { renderToString } from 'vue/server-renderer'
import { createPinia } from 'pinia'
import { i18n } from '../src/i18n'
import { useBrowserCopy } from '../src/features/browser/copy'
import { useUiStore } from '../src/stores/ui'
import type { BrowserOverview } from '../src/features/browser/api'

function compileVueComponent(relativePath: string, id: string) {
  const source = readFileSync(new URL(relativePath, import.meta.url), 'utf8')
  const script = compileScript(parse(source).descriptor, {
    id,
    inlineTemplate: true,
  }).content
  return transformSync(script, { loader: 'ts', format: 'cjs' }).code
}

function makeIconStub(name: string) {
  return vue.defineComponent({
    name,
    props: { title: String },
    setup(props, { attrs }) {
      return () =>
        vue.h('span', {
          'data-icon': name,
          title: props.title ?? (attrs.title as string | undefined),
        })
    },
  })
}

const slotPassThrough = vue.defineComponent({
  setup(_, { slots, attrs }) {
    return () =>
      vue.h('div', attrs, [
        slots.leading?.(),
        slots.icon?.(),
        slots.default?.(),
        slots.actions?.(),
      ])
  },
})

const buttonStub = vue.defineComponent({
  props: { disabled: Boolean },
  setup(props, { slots, attrs }) {
    return () => vue.h('button', { ...attrs, disabled: props.disabled }, slots.default?.())
  },
})

const sidebarCode = compileVueComponent('../src/features/browser/BrowserPageSidebar.vue', 'browser-sidebar-global')
const pageCode = compileVueComponent('../src/pages/BrowserPage.vue', 'browser-page-global')

function loadSidebarComponent() {
  const mod = { exports: {} as { default?: vue.Component } }
  const icons = new Proxy(
    {},
    {
      get: (_target, prop) => makeIconStub(String(prop)),
    },
  )
  const req = (id: string) => {
    if (id === 'vue') return vue
    if (id === 'vue-i18n') return { useI18n: () => i18n.global }
    if (id === '@remixicon/vue') return icons
    if (id === '@/stores/ui') return { useUiStore }
    if (id === './copy') return { useBrowserCopy }
    if (id === '@/components/ui/SidebarIconButton.vue') return { __esModule: true, default: buttonStub }
    if (
      id === '@/components/ui/ConfirmPopover.vue' ||
      id === '@/components/ui/IconButton.vue' ||
      id === '@/components/ui/InlineNameEditor.vue' ||
      id === '@/components/ui/SearchInput.vue' ||
      id === '@/components/ui/SidebarListItem.vue'
    ) {
      return { __esModule: true, default: slotPassThrough }
    }
    throw new Error(`Unexpected import in BrowserPageSidebar test: ${id}`)
  }
  new Function('require', 'module', 'exports', sidebarCode)(req, mod, mod.exports)
  return mod.exports.default!
}

function loadBrowserPageComponent(opts: {
  overview: BrowserOverview
  commands: Array<Record<string, unknown>>
}) {
  const mod = { exports: {} as { default?: vue.Component } }
  const icons = new Proxy(
    {},
    {
      get: (_target, prop) => makeIconStub(String(prop)),
    },
  )
  const req = (id: string) => {
    if (id === 'vue') return vue
    if (id === 'vue-router') return { useRoute: () => ({ query: {} }) }
    if (id === 'vue-i18n') return { useI18n: () => i18n.global }
    if (id === '@vueuse/core') return { useDocumentVisibility: () => vue.ref('visible') }
    if (id === '@remixicon/vue') return icons
    if (id === '@/app/workspace/workspacePaneContext') return { useWorkspacePaneContext: () => null }
    if (id === '@/components/ui/Button.vue') return { __esModule: true, default: buttonStub }
    if (
      id === '@/layout/WorkspacePageSidebar.vue' ||
      id === '@/features/browser/BrowserPageSidebar.vue' ||
      id === '@/features/browser/BrowserViewport.vue'
    ) {
      return { __esModule: true, default: slotPassThrough }
    }
    if (id === '@/lib/api') return { apiUrl: (p: string) => p }
    if (id === '@/lib/persistence/storageKeys') {
      return { sessionStorageKeys: { browser: { control: 'test.browser.control' } } }
    }
    if (id === '@/lib/serverAuthToken') {
      return {
        readServerAuthTokenVersion: () => 1,
        subscribeServerAuthTokenVersion: () => () => {},
      }
    }
    if (id === '@/stores/ui') return { useUiStore }
    if (id === '@/features/browser/popupSwitch') return { findNewlyOpenedPopup: () => null }
    if (id === '@/features/browser/stream') {
      return {
        BrowserStreamClient: class {
          isOpen = false
          subscribe() {}
          resize() {}
          sendInput() {
            return false
          }
          close() {}
        },
      }
    }
    if (id === '@/features/browser/api') {
      return {
        readAllBrowsers: async () => opts.overview,
        globalBrowserCommand: async (command: Record<string, unknown>) => {
          opts.commands.push(command)
          if (command.kind === 'take_control') return { kind: 'control', control_id: 'ctrl-1' }
          return { kind: 'done' }
        },
      }
    }
    if (id === '@/features/browser/copy') return { useBrowserCopy }
    throw new Error(`Unexpected import in BrowserPage test: ${id}`)
  }
  new Function('require', 'module', 'exports', pageCode)(req, mod, mod.exports)
  return mod.exports.default!
}

test('global control enables operating all contexts in sidebar regardless of tab count', async () => {
  const Sidebar = loadSidebarComponent()
  const overview: BrowserOverview = {
    kind: 'overview',
    browser_running: true,
    human_control: true,
    contexts: [
      {
        context_id: 'ctx-tsinghua',
        name: 'tsinghua-thukit',
        scope: 'workspace',
        default: false,
        persistent: true,
        running: true,
        keep_alive: false,
        human_control: true,
        owner_session_id: null,
        tabs: [
          {
            page_id: 'tab-1',
            opener_page_id: null,
            title: 'Tab 1',
            url: '',
            owner_session_id: null,
            keep_alive: false,
            help: null,
          },
        ],
      },
      {
        context_id: 'ctx-library',
        name: 'library',
        scope: 'global',
        default: false,
        persistent: true,
        running: false,
        keep_alive: false,
        human_control: true,
        owner_session_id: null,
        tabs: [],
      },
    ],
  }

  const controlledApp = vue.createSSRApp({
    render() {
      return vue.h(Sidebar, {
        overview,
        selectedContextId: 'ctx-library',
        selectedPageId: '',
        hasGlobalControl: true,
        loading: false,
        busy: false,
        error: '',
      })
    },
  })
  controlledApp.use(createPinia())
  controlledApp.use(i18n)
  const controlledHtml = await renderToString(controlledApp)
  expect(controlledHtml).toContain('tsinghua-thukit')
  expect(controlledHtml).toContain('library')
  expect(controlledHtml).toContain('当前视图接管中')
  expect(controlledHtml).not.toMatch(/\bdisabled(?:=""|(?=[>\s]))/)

  const otherViewApp = vue.createSSRApp({
    render() {
      return vue.h(Sidebar, {
        overview,
        selectedContextId: 'ctx-library',
        selectedPageId: '',
        hasGlobalControl: false,
        loading: false,
        busy: false,
        error: '',
      })
    },
  })
  otherViewApp.use(createPinia())
  otherViewApp.use(i18n)
  const otherViewHtml = await renderToString(otherViewApp)
  expect(otherViewHtml).toContain('手动操作中')
  expect(otherViewHtml).toMatch(/\bdisabled(?:=""|(?=[>\s]))/)
})

test('global BrowserPage exposes take-control and return-control buttons even with zero contexts or tabs', async () => {
  const prevStorage = (globalThis as Record<string, unknown>).sessionStorage
  const store = new Map<string, string>()
  ;(globalThis as Record<string, unknown>).sessionStorage = {
    getItem: (k: string) => store.get(k) ?? null,
    setItem: (k: string, v: string) => store.set(k, v),
    removeItem: (k: string) => store.delete(k),
  }

  try {
    const emptyOverview: BrowserOverview = {
      kind: 'overview',
      browser_running: false,
      human_control: false,
      contexts: [],
    }

    const PageNoControl = loadBrowserPageComponent({ overview: emptyOverview, commands: [] })
    const app1 = vue.createSSRApp({ render: () => vue.h(PageNoControl) })
    app1.use(createPinia())
    app1.use(i18n)
    const html1 = await renderToString(app1)
    expect(html1).toContain('data-testid="browser-page-take-control"')
    expect(html1).not.toContain('data-testid="browser-page-return-control"')

    // With an active global control token in storage, return-control stays rendered even with 0 contexts/tabs.
    store.set('test.browser.control', JSON.stringify([['/#global', 'ctrl-active']]))
    const PageControlled = loadBrowserPageComponent({
      overview: { ...emptyOverview, human_control: true },
      commands: [],
    })
    const app2 = vue.createSSRApp({ render: () => vue.h(PageControlled) })
    app2.use(createPinia())
    app2.use(i18n)
    const html2 = await renderToString(app2)
    expect(html2).toContain('data-testid="browser-page-return-control"')
    expect(html2).not.toContain('data-testid="browser-page-take-control"')
  } finally {
    ;(globalThis as Record<string, unknown>).sessionStorage = prevStorage
  }
})
