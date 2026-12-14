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

const source = readFileSync(
  new URL('../src/features/browser/BrowserPageSidebar.vue', import.meta.url),
  'utf8',
)
const script = compileScript(parse(source).descriptor, {
  id: 'browser-page-sidebar',
  inlineTemplate: true,
}).content
const compiled = transformSync(script, { loader: 'ts', format: 'cjs' }).code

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
        slots.default?.(),
        slots.actions?.(),
      ])
  },
})

function loadSidebarComponent() {
  const mod = { exports: {} as { default?: vue.Component } }
  const icons = {
    RiAddLine: makeIconStub('RiAddLine'),
    RiArrowDownSLine: makeIconStub('RiArrowDownSLine'),
    RiArrowRightSLine: makeIconStub('RiArrowRightSLine'),
    RiCloseLine: makeIconStub('RiCloseLine'),
    RiEditLine: makeIconStub('RiEditLine'),
    RiGlobalLine: makeIconStub('RiGlobalLine'),
    RiHand: makeIconStub('RiHand'),
    RiPushpinFill: makeIconStub('RiPushpinFill'),
    RiPushpinLine: makeIconStub('RiPushpinLine'),
    RiRefreshLine: makeIconStub('RiRefreshLine'),
  }
  const req = (id: string) => {
    if (id === 'vue') return vue
    if (id === 'vue-i18n') return { useI18n: () => i18n.global }
    if (id === '@remixicon/vue') return icons
    if (id === '@/stores/ui') return { useUiStore }
    if (id === './copy') return { useBrowserCopy }
    if (
      id === '@/components/ui/ConfirmPopover.vue' ||
      id === '@/components/ui/IconButton.vue' ||
      id === '@/components/ui/InlineNameEditor.vue' ||
      id === '@/components/ui/SearchInput.vue' ||
      id === '@/components/ui/SidebarIconButton.vue' ||
      id === '@/components/ui/SidebarListItem.vue'
    ) {
      return { __esModule: true, default: slotPassThrough }
    }
    throw new Error(`Unexpected import in BrowserPageSidebar test: ${id}`)
  }
  new Function('require', 'module', 'exports', compiled)(req, mod, mod.exports)
  return mod.exports.default!
}

test('pinning a browser context does not render tab pin badges on unpinned tabs', async () => {
  const Sidebar = loadSidebarComponent()
  const overview: BrowserOverview = {
    human_control: false,
    contexts: [
      {
        context_id: 'ctx-pinned',
        name: 'Pinned Context',
        persistent: false,
        keep_alive: true,
        human_control: false,
        tabs: [
          {
            page_id: 'tab-unpinned',
            title: 'Unpinned Tab',
            url: 'https://example.com/unpinned',
            keep_alive: false,
            help: false,
            active: false,
          },
          {
            page_id: 'tab-pinned',
            title: 'Pinned Tab',
            url: 'https://example.com/pinned',
            keep_alive: true,
            help: false,
            active: false,
          },
        ],
      },
    ],
  }

  const app = vue.createSSRApp({
    render() {
      return vue.h(Sidebar, {
        overview,
        selectedContextId: 'ctx-pinned',
        selectedPageId: 'tab-unpinned',
        loading: false,
        busy: false,
        error: '',
      })
    },
  })
  app.use(createPinia())
  app.use(i18n)

  const html = await renderToString(app)
  const unpinnedIdx = html.indexOf('Unpinned Tab')
  const pinnedIdx = html.indexOf('Pinned Tab')
  expect(unpinnedIdx).toBeGreaterThan(-1)
  expect(pinnedIdx).toBeGreaterThan(unpinnedIdx)

  // Extract the rendered slice for each tab row (preceding its title span).
  const unpinnedRow = html.slice(Math.max(0, unpinnedIdx - 500), unpinnedIdx)
  const pinnedRow = html.slice(unpinnedIdx, pinnedIdx)

  // Only the explicitly pinned tab should carry the RiPushpinFill badge.
  expect(unpinnedRow).not.toContain('data-icon="RiPushpinFill"')
  expect(pinnedRow).toContain('data-icon="RiPushpinFill"')
})
