import { afterEach, expect, test } from 'bun:test'
import { readFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { compileScript, compileTemplate, parse } from '@vue/compiler-sfc'
import { transformSync } from 'esbuild'
import * as vue from 'vue'
import { createI18n } from 'vue-i18n'
import enUS from '../src/i18n/messages/en-US'
import { ContentBuffer, type ContentRef } from '../src/lib/content'
import type { ContentFrame } from '../src/lib/contentSubscriptions'
import type { BrowserInput } from '../src/features/browser/api'

const {
  global: { t },
} = createI18n({ legacy: false, locale: 'en-US', messages: { 'en-US': enUS } })
const dispose: Array<() => void> = []
afterEach(() => {
  for (const callback of dispose.splice(0).reverse()) callback()
})

function allNodes(root: unknown): vue.VNode[] {
  if (Array.isArray(root)) return root.flatMap(allNodes)
  if (!vue.isVNode(root)) return []
  return [root, ...allNodes(root.children)]
}

function view(
  path: string,
  props: Record<string, unknown>,
  boundaries: Record<string, unknown>,
  emit: (event: string, payload: any) => void = () => {},
) {
  const file = new URL(`../src/${path}`, import.meta.url)
  const id = file.pathname
  const requireFromView = createRequire(file)
  const { descriptor } = parse(readFileSync(file, 'utf8'), { filename: id })
  const script = compileScript(descriptor, { id })
  const template = compileTemplate({
    source: descriptor.template!.content,
    filename: id,
    id,
    compilerOptions: { bindingMetadata: script.bindings },
  })
  if (template.errors.length) throw new Error(template.errors.map(String).join('\n'))

  const mounted: Array<() => void | Promise<void>> = []
  const load = (specifier: string) => {
    if (specifier === 'vue') {
      return {
        ...vue,
        useId: () => 'preview-test',
        onMounted: (callback: () => void) => mounted.push(callback),
        onBeforeUnmount: (callback: () => void) => dispose.push(callback),
      }
    }
    if (specifier === 'vue-i18n') return { useI18n: () => ({ t }) }
    if (specifier in boundaries) return boundaries[specifier]
    if (specifier.endsWith('.vue')) return { name: specifier.split('/').at(-1) }
    if (specifier.endsWith('.css')) return {}
    return requireFromView(specifier)
  }
  function execute(content: string) {
    const module = { exports: {} as Record<string, any> }
    const { code } = transformSync(content, { loader: 'ts', format: 'cjs' })
    new Function('require', 'module', 'exports', code)(load, module, module.exports)
    return module.exports
  }
  const component = execute(script.content).default
  const { render } = execute(template.code)
  const scope = vue.effectScope()
  dispose.push(() => scope.stop())
  const bindings = scope.run(() => component.setup(props, { emit, expose() {} }))!
  return {
    bindings,
    mount: () => Promise.all(mounted.map((callback) => callback())),
    nodes: () => allNodes(render({ $t: t }, [], props, vue.proxyRefs(bindings), {}, {})),
  }
}

function componentNodes(nodes: vue.VNode[], name: string) {
  return nodes.filter((node) => typeof node.type === 'object' && 'name' in node.type && node.type.name === name)
}

test('the Vue code block uses the same CR and CRLF line count for expansion and its preview', async () => {
  const lines = Array.from({ length: 27 }, (_, index) => `line ${index + 1}`)
  const code = lines.map((line, index) => line + (index % 2 ? '\r' : '\r\n')).join('')
  const block = view(
    'components/ui/CodeBlock.vue',
    { code, lang: 'text' },
    {
      '@/stores/toasts': { useToastsStore: () => ({ push() {} }) },
    },
  )
  const renderedCode = () => block.nodes().find((node) => node.type === 'code')?.props?.innerHTML
  const expand = block.nodes().find((node) => node.props?.['aria-expanded'] === false)
  expect(expand?.props?.title).toBe(t('codeBlock.expandLines', { lines: 28 }))
  expect(renderedCode()).toBe(lines.slice(0, 24).join('\n'))
  expand!.props!.onClick()
  await vue.nextTick()
  expect(renderedCode()).toBe(lines.join('\n') + '\n')
})

test('commit and working diffs keep each reported truncation visible until a complete response arrives', async () => {
  const staged: string[] = []
  const props = vue.reactive({
    directory: '/workspace',
    path: 'notes.txt',
    visible: true,
    commit: 'new',
    parentCommit: 'old',
    onStageHunk: (patch: string) => staged.push(patch),
  })
  const diff = '--- a/notes.txt\n+++ b/notes.txt\n@@ -1 +1 @@\n-before\n+after\n'
  let flags = { original: true, modified: true, patch: true }
  const viewer = view('components/git/GitEditorDiffViewer.vue', props, {
    '@/composables/usePaneVisibility': { usePaneVisibility: () => vue.ref(true) },
    '@/stores/ui': { useUiStore: () => ({}) },
    '@/lib/appConfirm': { confirmAction: async () => true },
    '@/lib/api': {
      async apiJson(input: string) {
        const url = new URL(input, 'http://agena.test')
        const endpoint = url.pathname.split('/').at(-1)
        if (endpoint === 'commit-file-diff' || endpoint === 'diff') return { diff, truncated: flags.patch }
        if (endpoint === 'commit-file-content') {
          const parent = url.searchParams.get('commit') === 'old'
          return {
            content: parent ? 'before' : 'after',
            exists: true,
            truncated: parent ? flags.original : flags.modified,
          }
        }
        if (endpoint === 'file-diff') return { original: 'before', modified: 'after' }
        throw new Error(`Unexpected diff endpoint ${endpoint}`)
      },
    },
  })
  const notices = () => componentNodes(viewer.nodes(), 'TruncatedNotice.vue').map((node) => node.props?.message)
  await viewer.bindings.refresh()
  expect(notices()).toEqual([
    [enUS.completeness.diffOriginal, enUS.completeness.diffModified, enUS.completeness.diffPatch].join(' '),
  ])

  props.commit = ''
  await vue.nextTick()
  await viewer.bindings.refresh()
  expect(notices()).toEqual([enUS.completeness.diffPatch])
  await viewer.bindings.handleEditorHunkAction({ id: '1', kind: 'stage' })
  expect(staged).toEqual([])

  flags = { original: false, modified: false, patch: false }
  props.path = 'next.txt'
  await vue.nextTick()
  await viewer.bindings.refresh()
  expect(notices()).toEqual([])
  await viewer.bindings.handleEditorHunkAction({ id: '1', kind: 'stage' })
  expect(staged).toEqual([diff])
})

test('windowed text renders one notice when shown in the output wrapper', async () => {
  const originalDocument = Object.getOwnPropertyDescriptor(globalThis, 'document')
  Object.defineProperty(globalThis, 'document', {
    configurable: true,
    value: { getSelection: () => null, addEventListener() {}, removeEventListener() {} },
  })
  dispose.push(() =>
    originalDocument
      ? Object.defineProperty(globalThis, 'document', originalDocument)
      : Reflect.deleteProperty(globalThis, 'document'),
  )

  const buffer = new ContentBuffer()
  buffer.windowed = true
  const observeContent = (_id: string, _resource: ContentRef, observer: (frame: ContentFrame) => void) => {
    observer({ buffer, appended: [], reset: false, text: 'Recent text', error: '' })
    return () => {}
  }
  const props = { sessionId: '1', resource: { resource_id: 'text-1', kind: 'text' }, format: 'plain' }
  const boundaries = {
    '@/lib/contentSubscriptions': { observeContent },
    '@/app/workspace/workspacePaneContext': { useWorkspacePaneContext: () => null },
    '@xterm/xterm': {},
    '@xterm/addon-fit': {},
  }
  const text = view('components/chat/AgenaContentText.vue', props, boundaries)
  const output = view('components/chat/AgenaContentOutput.vue', props, boundaries)
  await text.mount()
  await output.mount()
  const notice = (nodes: vue.VNode[]) => componentNodes(nodes, 'TruncatedNotice.vue').map((node) => node.props?.message)
  expect(notice(text.nodes())).toEqual([enUS.completeness.textWindow])
  expect(notice(output.nodes())).toEqual([])

  const nestedProps = componentNodes(output.nodes(), 'AgenaContentText.vue')[0]!.props!
  const nested = view(
    'components/chat/AgenaContentText.vue',
    {
      sessionId: nestedProps['session-id'],
      resource: nestedProps.resource,
      format: nestedProps.format,
      windowNotice: nestedProps['window-notice'],
    },
    boundaries,
  )
  await nested.mount()
  expect(notice(nested.nodes())).toEqual([enUS.content.window])
})

test('browser paste sends whole code-point chunks and warns only when it drops the excess', () => {
  const messages: string[] = []
  const events: BrowserInput[] = []
  const browser = view(
    'features/browser/BrowserViewport.vue',
    { interactive: true, frame: null },
    {
      '@/stores/toasts': {
        useToastsStore: () => ({ push: (_kind: string, message: string) => messages.push(message) }),
      },
      './copy': { useBrowserCopy: () => t },
    },
    (event, payload) => {
      expect(event).toBe('input')
      events.push(payload)
    },
  )
  const limit = 16_384
  const text = '𠮷'.repeat(limit)
  const paste = (value: string) =>
    browser.bindings.paste({
      preventDefault() {},
      clipboardData: { getData: () => value },
    })
  paste(text)
  expect(messages).toEqual([])
  const event = { kind: 'text', text: '𠮷'.repeat(4096) }
  expect(events.splice(0)).toEqual([event, event, event, event])

  paste(text + 'e\u0301')
  expect(events).toEqual([event, event, event, event])
  expect(messages).toEqual([t('completeness.browserTextInput', { limit })])
})
