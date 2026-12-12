import { afterEach, describe, expect, spyOn, test } from 'bun:test'
import { readFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { basename, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { compileScript, parse } from '@vue/compiler-sfc'
import { renderToString } from '@vue/server-renderer'
import { transformSync } from 'esbuild'
import { createPinia, disposePinia } from 'pinia'
import { createRenderer, createSSRApp, defineComponent, h, nextTick, shallowReactive, type Component } from 'vue'
import { createI18n } from 'vue-i18n'

import { i18n } from '../src/i18n'
import { formatNumber } from '../src/i18n/intl'
import type { MessagePartLike } from '../src/components/chat/messageList.types'
import { projectLocalPart } from '../src/pages/chat/transcriptProjection'
import * as transcriptDiff from '../src/pages/chat/transcriptDiff'
import * as chatApi from '../src/stores/chat/api'

const sourceDir = fileURLToPath(new URL('../src', import.meta.url))
const components = new Map<string, Component>()
const copied: string[] = []
let resizeChart: ((width: number) => void) | undefined
const t = i18n.global.t
const icons = new Proxy(
  {},
  {
    get: (_, name: string) => () => h('svg', { 'data-icon': name }),
  },
)
const leafComponents: Record<string, Component> = {
  'Button.vue': (_, { slots }) => h('button', slots.default?.()),
  'AgenaContentOutput.vue': () => h('div', { 'data-content-output': true }),
  'AgenaContentText.vue': () => h('div'),
  'McpAppCard.vue': () => h('iframe', { title: 'MCP App' }),
  'ProcessControls.vue': () => h('div', { 'data-process-controls': true }),
  'MarkdownRenderer.vue': defineComponent({
    props: ['content', 'stream'],
    setup: (props) => () => h('div', { 'data-stream': props.stream }, props.content),
  }),
}

function component(filename: string): Component {
  const cached = components.get(filename)
  if (cached) return cached
  const leaf = leafComponents[basename(filename)]
  if (leaf) return leaf
  const { descriptor } = parse(readFileSync(filename, 'utf8'), { filename })
  const script = compileScript(descriptor, { id: filename, inlineTemplate: true })
  const code = transformSync(script.content, { loader: 'ts', format: 'cjs' }).code
  const module = { exports: {} as { default: Component } }
  const require = createRequire(filename)
  new Function('require', 'module', 'exports', code)(
    (id: string) => {
      if (id === '@remixicon/vue') return icons
      if (id === '@vueuse/core') {
        return {
          useResizeObserver: (_: unknown, onResize: (entries: Array<{ contentRect: { width: number } }>) => void) => {
            resizeChart = (width) => onResize([{ contentRect: { width } }])
          },
        }
      }
      if (id === '@/lib/clipboard') {
        return {
          copyTextToClipboard: async (value: string) => {
            copied.push(value)
            return true
          },
        }
      }
      const target = id.startsWith('@/') ? resolve(sourceDir, id.slice(2)) : id
      return id.endsWith('.vue') ? component(require.resolve(target)) : require(target)
    },
    module,
    module.exports,
  )
  components.set(filename, module.exports.default)
  return module.exports.default
}

type Node = {
  tag: string
  text: string
  props: Record<string, unknown>
  style: { display?: string }
  children: Node[]
  parent: Node | null
}

function node(tag: string, text = ''): Node {
  return { tag, text, props: {}, style: {}, children: [], parent: null }
}

function remove(node: Node) {
  if (!node.parent) return
  node.parent.children.splice(node.parent.children.indexOf(node), 1)
  node.parent = null
}

const renderer = createRenderer<Node, Node>({
  createElement: (tag) => node(tag),
  createText: (text) => node('#text', text),
  createComment: () => node('#comment'),
  patchProp: (node, key, _, value) => {
    node.props[key] = value
  },
  insert: (node, parent, anchor) => {
    remove(node)
    parent.children.splice(anchor ? parent.children.indexOf(anchor) : parent.children.length, 0, node)
    node.parent = parent
  },
  remove,
  setText: (node, text) => {
    node.text = text
  },
  setElementText: (node, text) => {
    node.text = text
    node.children = []
  },
  parentNode: (node) => node.parent,
  nextSibling: (node) => node.parent?.children[node.parent.children.indexOf(node) + 1] ?? null,
})

function testI18n() {
  const locale = i18n.global.locale.value
  return createI18n({ legacy: false, locale, messages: { [locale]: i18n.global.getLocaleMessage(locale) } })
}

const cleanup: (() => void)[] = []
afterEach(() => {
  for (const dispose of cleanup.splice(0).reverse()) dispose()
  copied.length = 0
  resizeChart = undefined
})

function mount(name: string, initial: Record<string, unknown>) {
  const props = shallowReactive(initial)
  const root = node('root')
  const child = component(resolve(sourceDir, name.includes('/') ? name + '.vue' : `components/chat/${name}.vue`))
  const pinia = createPinia()
  const app = renderer.createApp({ render: () => h(child, props) })
  app.use(pinia).use(testI18n()).mount(root)
  cleanup.push(() => {
    app.unmount()
    disposePinia(pinia)
  })
  return { root, props }
}

async function renderInteraction(props: Record<string, unknown>) {
  const pinia = createPinia()
  const app = createSSRApp(component(resolve(sourceDir, 'components/chat/AgenaInteractionPart.vue')), props)
  app.use(pinia).use(testI18n())
  try {
    return await renderToString(app)
  } finally {
    disposePinia(pinia)
  }
}

function nodes(node: Node, predicate: (item: Node) => boolean): Node[] {
  return [...(predicate(node) ? [node] : []), ...node.children.flatMap((child) => nodes(child, predicate))]
}

function textContent(node: Node): string {
  return node.text + node.children.map(textContent).join('')
}

function button(root: Node, label: string) {
  const match = nodes(root, (node) => node.tag === 'button' && textContent(node).trim() === label)[0]
  if (!match) throw new Error('Missing button ' + label)
  return match
}

async function click(node: Node) {
  await (node.props.onClick as () => unknown)()
  await nextTick()
}

function renderedCode(root: Node): string[] {
  const entities: Record<string, string> = { amp: '&', quot: '"', lt: '<', gt: '>' }
  return nodes(root, (node) => node.tag === 'code').map((node) =>
    String(node.props.innerHTML)
      .replace(/<[^>]*>/g, '')
      .replace(/&(#\d+|\w+);/g, (_, entity: string) =>
        entity.startsWith('#') ? String.fromCodePoint(Number(entity.slice(1))) : (entities[entity] ?? ''),
      ),
  )
}

function operation(source: Partial<MessagePartLike>) {
  return projectLocalPart({ id: '42', agenaKind: 'tool_call', partState: 'completed', ...source }, 'assistant')
}

describe('human part rendering', () => {
  test('renders JSON and custom fields literally even when keys resemble wire envelopes', () => {
    const value = {
      kind: 'text',
      value: '`ok` | <literal>',
      fields: [{ name: '`|field', value: { kind: 'text', value: 'first\nsecond' } }],
      elapsed_ms: 15,
    }
    const json = mount('AgenaOperationBlock', { block: { type: 'json', value } })
    expect(JSON.parse(renderedCode(json.root)[0]!)).toEqual(value)
    const presentation = { kind: 'text', value: value.value, fields: 'line one\nline two' }
    const custom = mount('AgenaOperationBlock', { block: { type: 'custom', kind: 'example', presentation } })
    expect(JSON.parse(renderedCode(custom.root)[0]!)).toEqual(presentation)
  })

  test('timed-out requests show a clock and their status exactly once', async () => {
    const html = await renderInteraction({
      interaction: {
        title: 'Question',
        kind: 'ask_user',
        requestId: 'request-42',
        pending: false,
        reply: { kind: 'timeout' },
        questions: [{ questionId: '0', question: 'Should we proceed?', options: [] }],
      },
    })
    expect(html).toContain('data-icon="RiTimeLine"')
    expect(html).not.toContain('data-icon="RiCheckLine"')
    expect(html).not.toContain(t('chat.attention.ui.answered'))
    expect(html.split(t('chat.operations.status.timed_out'))).toHaveLength(2)
    expect(html).toContain('Should we proceed?')
  })

  test('rename-only diffs count file headers in both preview and virtualized output', async () => {
    const diff = Array.from(
      { length: 500 },
      (_, index) =>
        `diff --git a/old-${index}.ts b/new-${index}.ts\nsimilarity index 100%\nrename from old-${index}.ts\nrename to new-${index}.ts\n`,
    ).join('')
    const { root } = mount('AgenaDiffBlock', { diff })
    expect(nodes(root, (node) => node.tag === 'section')).toHaveLength(80)
    expect(textContent(root)).toContain('new-79.ts')
    expect(textContent(root)).not.toContain('new-80.ts')
    await click(button(root, t('chat.toolDetails.copyDiff')))
    expect(copied).toEqual([diff])
    await click(button(root, t('chat.toolDetails.expandDiff', { count: 420 })))
    expect(nodes(root, (node) => node.props['data-diff-viewport'] !== undefined)).toHaveLength(1)
    expect(nodes(root, (node) => /^new-\d+\.ts$/.test(String(node.props.title)))).toHaveLength(36)
    expect(nodes(root, (node) => node.tag === 'section')).toHaveLength(0)
  })

  const labels = Array.from({ length: 45 }, (_, index) => 'Entry ' + String(index + 1).padStart(2, '0'))
  test.each([
    { type: 'table', columns: ['Name'], rows: labels.map((label) => [label]) },
    { type: 'search_results', items: labels.map((title) => ({ title, url: 'https://example.test/search' })) },
    { type: 'file_changes', changes: labels.map((path) => ({ path, kind: 'modified' })) },
  ])('$type pages its rows while copy retains the full result', async (block) => {
    const { root } = mount('AgenaOperationBlock', { block })
    const rowTag = block.type === 'table' ? 'td' : 'li'
    const renderedRows = () => nodes(root, (node) => node.tag === rowTag).map(textContent)
    expect(renderedRows()).toHaveLength(20)
    expect(renderedRows().join(' ')).toContain(labels[19]!)
    expect(renderedRows().join(' ')).not.toContain(labels[20]!)
    await click(button(root, t('chat.toolDetails.copyAll')))
    expect(JSON.parse(copied[0]!)).toEqual(block)
    await click(button(root, t('chat.toolDetails.showMore')))
    expect(renderedRows()).toHaveLength(20)
    expect(renderedRows().join(' ')).toContain(labels[20]!)
    expect(renderedRows().join(' ')).not.toContain(labels[19]!)
    await click(button(root, t('chat.toolDetails.showMore')))
    expect(renderedRows()).toHaveLength(5)
    expect(renderedRows().join(' ')).toContain(labels[44]!)
    expect(button(root, t('chat.toolDetails.showMore')).props.disabled).toBe(true)
    await click(button(root, t('common.previousPage')))
    expect(renderedRows()).toHaveLength(20)
    expect(renderedRows().join(' ')).toContain(labels[20]!)
  })

  test('merges attachment cards by hash and filename across different URLs', async () => {
    const uri = 'data:image/png;base64,AA=='
    const artifact = { uri, mime: 'image/png', sha256: 'artifact-hash', name: 'chart.png' }
    const descriptor = {
      kind: 'image',
      mime: artifact.mime,
      sha256: artifact.sha256,
      filename: artifact.name,
      title: 'Generated chart',
      width: 120,
      height: 80,
      source: { source: 'url', url: 'https://example.test/artifacts/chart.png' },
    }
    const part = operation({
      agenaContent: { output: { payload: null, attachments: [descriptor] } },
      agenaPresentation: { blocks: [{ type: 'media', artifact }] },
    })
    const collapsed = mount('AgenaOperationPart', { part, expanded: false, sessionId: '7', collapseSignal: 0 })
    expect(nodes(collapsed.root, (node) => node.tag === 'img')).toHaveLength(0)
    expect(textContent(collapsed.root)).not.toContain(descriptor.title)
    const { root } = mount('AgenaOperationPart', { part, expanded: true, sessionId: '7', collapseSignal: 0 })
    await Promise.resolve()
    await nextTick()
    expect(nodes(root, (node) => node.tag === 'img')).toHaveLength(1)
    expect(nodes(root, (node) => node.tag === 'img')[0]?.props.src).toBe(uri)
    expect(textContent(root)).toContain('120×80')
    const openLabel = `${t('common.open')}: ${descriptor.title}`
    expect(nodes(root, (node) => node.tag === 'button' && node.props['aria-label'] === openLabel)).toHaveLength(1)
  })

  test('PolicyDenied previews the public reason and shows it once when expanded', async () => {
    const reason = 'This path is read-only.\nChoose another directory.'
    const part = operation({
      partState: 'policy_denied',
      agenaContent: {
        name: 'fs.write',
        error: {
          failure: { code: 'tool.permission_denied', recovery: 'choose_alternative', user: { fallback: reason } },
        },
      },
      agenaPresentation: { summary: reason, blocks: [{ type: 'text', text: reason }] },
    })
    const collapsed = mount('AgenaOperationPart', { part, expanded: false, sessionId: '7', collapseSignal: 0 })
    expect(textContent(collapsed.root)).toContain('This path is read-only.')
    expect(textContent(collapsed.root)).not.toContain('Choose another directory.')
    expect(
      nodes(collapsed.root, (node) => node.props['aria-label'] === t('chat.partStatus.policyDenied')),
    ).toHaveLength(1)

    const { root } = mount('AgenaOperationPart', { part, expanded: true, sessionId: '7', collapseSignal: 0 })
    await click(button(root, t('chat.toolDetails.label')))
    expect(nodes(root, (node) => node.props['data-tool-error'] !== undefined)).toHaveLength(1)
    expect(textContent(root).split(reason)).toHaveLength(2)
    expect(textContent(root)).toContain(t('chat.toolDetails.outcome'))
    expect(JSON.parse(renderedCode(root)[0]!)).toEqual({
      code: 'tool.permission_denied',
      recovery: 'choose_alternative',
    })
  })

  test.each(['input', 'metadata', 'output'] as const)(
    'reading %s leaves the projected diff intact',
    async (section) => {
      const value = { marker: 'Technical section loaded' }
      const read = spyOn(chatApi, 'getToolPartDetail').mockResolvedValue({
        part_id: 42,
        revision: 0,
        updated_at_ms: 0,
        section,
        value,
      })
      const parseDiff = spyOn(transcriptDiff, 'transcriptDiffFiles')
      cleanup.push(
        () => read.mockRestore(),
        () => parseDiff.mockRestore(),
      )
      const part = operation({
        agenaPresentation: {
          blocks: [
            {
              type: 'diff',
              id: 'diff',
              diff: 'diff --git a/folder/old.txt b/folder/new.txt\nrename from folder/old.txt\nrename to folder/new.txt\n',
            },
            { type: 'file_changes', changes: [{ path: 'folder/old.txt', kind: 'modified' }] },
          ],
        },
      })
      const { root } = mount('AgenaOperationPart', { part, expanded: true, sessionId: '7', collapseSignal: 0 })
      expect(textContent(root)).toContain('folder/new.txt')
      expect(textContent(root)).not.toContain('modified')
      expect(parseDiff).toHaveBeenCalledTimes(1)
      await click(button(root, t('chat.toolDetails.label')))
      await click(button(root, t(`chat.toolDetails.${section}`)))
      expect(read).toHaveBeenCalledTimes(1)
      expect(textContent(root) + renderedCode(root).join(' ')).toContain(value.marker)
      expect(parseDiff).toHaveBeenCalledTimes(1)
    },
  )

  test('command and log blocks identify their streams and ineligible native controls provide a readable fallback', () => {
    const command = mount('AgenaOperationBlock', {
      block: { type: 'command', command: 'example', stdout: 'normal\n', stderr: 'diagnostic\n' },
    })
    expect(nodes(command.root, (node) => node.tag === 'pre').map((node) => node.props['aria-label'])).toEqual([
      t('chat.toolDetails.stdout'),
      t('chat.toolDetails.stderr'),
    ])
    expect(renderedCode(command.root)).toEqual(['normal\n', 'diagnostic\n'])
    const log = mount('AgenaOperationBlock', { block: { type: 'log', stream: 'stderr', text: 'log line' } })
    expect(textContent(log.root)).toContain(t('chat.toolDetails.stderr'))
    const control = mount('AgenaOperationBlock', {
      block: { type: 'shell_process', process_id: 'unavailable-process-id' },
      ownerSessionId: 7,
      sessionId: '8',
    })
    expect(textContent(control.root)).toContain(t('chat.operations.process'))
    expect(textContent(control.root)).toContain(t('chat.partStatus.unavailable'))
    expect(renderedCode(control.root)).toEqual([])
  })

  test('standalone retry parts present the reason and attempt count once alongside localized guidance and collapsible technical details', async () => {
    const reason = 'The provider rejected the request.'
    const localizedReason = t('chat.failure.messages.providerInvalidRequest')
    const part = projectLocalPart(
      {
        id: '51',
        agenaKind: 'error',
        partState: 'failed',
        agenaContent: {
          problem: {
            code: 'provider.invalid_request',
            category: 'invalid_input',
            user: { fallback: reason },
            retry: 'correct_input',
            recovery: 'choose_alternative',
          },
          retry: { outcome: 'failed', attempt: 1, max_retries: 3 },
        },
      },
      'assistant',
    )
    const progress = t('chat.errorPart.retryCount', { attempt: formatNumber(1), max: formatNumber(3) })
    const collapsed = mount('AgenaTranscriptPart', { part, expanded: false, collapseSignal: 0 })
    const collapsedText = textContent(collapsed.root)
    expect(collapsedText.split(localizedReason)).toHaveLength(2)
    expect(collapsedText.split(progress)).toHaveLength(2)
    expect(nodes(collapsed.root, (node) => node.tag === 'dd')).toEqual([])

    const expanded = mount('AgenaTranscriptPart', { part, expanded: true, collapseSignal: 0 })
    const expandedText = textContent(expanded.root)
    expect(expandedText.split(localizedReason)).toHaveLength(2)
    expect(expandedText.split(progress)).toHaveLength(2)
    expect(expandedText).toContain(t('chat.failure.recovery.choose_alternative'))
    expect(expandedText).toContain(t('chat.failure.retry.correct_input'))
    // Technical details stay collapsed by default and never dump raw snake_case enum tokens.
    expect(nodes(expanded.root, (node) => node.tag === 'dd')).toEqual([])
    expect(expandedText).not.toContain('choose_alternative')
    expect(expandedText).not.toContain('correct_input')

    await click(button(expanded.root, t('chat.failure.detailsLabel')))
    const ddValues = nodes(expanded.root, (node) => node.tag === 'dd').map(textContent)
    expect(ddValues).toEqual([
      t('chat.failure.category.invalid_input'),
      t('chat.failure.recovery.choose_alternative'),
      t('chat.failure.retry.correct_input'),
      'provider.invalid_request',
    ])
  })

  test('charts automatically display their data when labels cannot fit', async () => {
    const previousStyle = Object.getOwnPropertyDescriptor(globalThis, 'getComputedStyle')
    Object.defineProperty(globalThis, 'getComputedStyle', {
      configurable: true,
      value: () => ({ fontSize: '13px' }),
    })
    cleanup.push(() => {
      if (previousStyle) Object.defineProperty(globalThis, 'getComputedStyle', previousStyle)
      else Reflect.deleteProperty(globalThis, 'getComputedStyle')
    })
    const { root } = mount('features/inlineUi/InlineChart', {
      spec: { type: 'line', labels: ['January', 'February', 'March'], series: [{ name: 'Total', values: [1, 2, 3] }] },
      source: '',
    })
    const plot = () => nodes(root, (node) => node.tag === 'svg' && node.props.role === 'img')
    const table = () => nodes(root, (node) => node.tag === 'table')
    expect(plot()).toHaveLength(1)
    expect(table()).toHaveLength(0)
    resizeChart!(175)
    await nextTick()
    expect(plot()).toHaveLength(0)
    expect(table().map(textContent).join(' ')).toContain('February')
    resizeChart!(420)
    await nextTick()
    expect(plot()).toHaveLength(1)
    expect(table()).toHaveLength(0)
  })

  test('a synthesized command or retained resource suppresses the fallback summary', () => {
    const agenaPresentation = { title: 'Shell operation', summary: 'Already presented as content', blocks: [] }
    const command = operation({ agenaPresentation, agenaContent: { input: { command: 'printf test' } } })
    const collapsed = mount('AgenaOperationPart', { part: command, expanded: false, collapseSignal: 0 })
    expect(textContent(collapsed.root)).not.toContain('printf test')
    const expanded = mount('AgenaOperationPart', { part: command, expanded: true, collapseSignal: 0 })
    expect(textContent(expanded.root)).toContain('printf test')
    expect(textContent(expanded.root)).not.toContain(agenaPresentation.summary)
    const resource = operation({
      agenaPresentation,
      agenaContent: { resources: [{ kind: 'text', resource_id: 'text-result' }] },
    })
    const result = mount('AgenaOperationPart', { part: resource, expanded: true, sessionId: '7', collapseSignal: 0 })
    expect(nodes(result.root, (node) => node.props['data-content-output'] === true)).toHaveLength(1)
    expect(textContent(result.root)).not.toContain(agenaPresentation.summary)
  })

  test('running Markdown coalesces, and an MCP App follows the operation disclosure', async () => {
    const part = operation({
      partState: 'running',
      originSessionId: 7,
      agenaPresentation: {
        title: 'Live output',
        summary: 'Live output',
        blocks: [
          { type: 'markdown', text: 'Streaming text' },
          { type: 'custom', kind: 'mcp_app' },
        ],
      },
    })
    const { root, props } = mount('AgenaOperationPart', { part, expanded: true, sessionId: '7', collapseSignal: 0 })
    expect(nodes(root, (node) => node.props['data-stream'] === true).map(textContent)).toEqual(['Streaming text'])
    expect(nodes(root, (node) => node.tag === 'iframe')).toHaveLength(1)
    props.expanded = false
    await nextTick()
    expect(nodes(root, (node) => node.tag === 'iframe')).toHaveLength(0)
    expect(textContent(root).split('Live output')).toHaveLength(2)
  })
})
