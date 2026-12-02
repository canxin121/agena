import { expect, test } from 'bun:test'
import { readFileSync } from 'node:fs'
import { compileScript, parse } from '@vue/compiler-sfc'
import { transformSync } from 'esbuild'
import * as vue from 'vue'
import { pluginStateLabel } from '../src/components/settings/pluginLabels'

const Button = { name: 'Button' }
const IconButton = { name: 'IconButton' }
const SearchInput = { name: 'SearchInput' }
const SettingsToggle = { name: 'SettingsToggle' }
const translate = (key: string) => key
const dependencies: Record<string, unknown> = {
  vue,
  '@remixicon/vue': { RiPlugLine: { name: 'RiPlugLine' }, RiResetLeftLine: { name: 'RiResetLeftLine' } },
  '@/components/ui/Button.vue': Button,
  '@/components/ui/IconButton.vue': IconButton,
  '@/components/ui/SearchInput.vue': SearchInput,
  '@/i18n/settingsText': { settingsText: translate },
  '../SettingsToggle.vue': SettingsToggle,
  '../pluginLabels': { pluginStateLabel },
}
const defaults = {
  plugins: [
    { plugin_id: 'agena.shell', kind: 'static', display_name: 'Terminal tools', state: 'running' },
    { plugin_id: 'agena.fs', kind: 'static', display_name: 'File tools', state: 'failed' },
  ],
  local: { 'agena.shell': true, 'removed.local': false },
  inherited: { 'agena.shell': false, 'removed.parent': false },
  scope: 'workspace',
  inheritedSource: 'Global layer',
  expanded: false,
  editable: true,
  disabled: false,
  loadFailed: false,
}
type EditorEvent = ['change', string, boolean | undefined] | ['retry']

const file = '../src/components/settings/permissions/PluginPermissionEditor.vue'
const { descriptor } = parse(readFileSync(new URL(file, import.meta.url), 'utf8'), { filename: file })
const script = compileScript(descriptor, { id: 'plugin-permission-editor-test', inlineTemplate: true })
const compiled = transformSync(script.content, { loader: 'ts', format: 'cjs' }).code
const component = {
  exports: {} as {
    default: {
      setup(
        props: typeof defaults,
        context: { emit: (...event: EditorEvent) => void; expose: () => void },
      ): (context: { $st: typeof translate }, cache: unknown[]) => vue.VNode
    }
  },
}
new Function('require', 'module', 'exports', compiled)(
  (id: string) => {
    if (!(id in dependencies)) throw new Error('Unexpected component dependency: ' + id)
    return dependencies[id]
  },
  component,
  component.exports,
)

function children(node: vue.VNode) {
  const content = node.children
  if (content && typeof content === 'object' && 'default' in content && typeof content.default === 'function')
    return content.default()
  return content
}
function nodes(root: unknown): vue.VNode[] {
  if (Array.isArray(root)) return root.flatMap(nodes)
  return vue.isVNode(root) ? [root, ...nodes(children(root))] : []
}
function text(root: unknown): string {
  if (Array.isArray(root)) return root.map(text).join('')
  if (vue.isVNode(root)) return root.type === vue.Comment ? '' : text(children(root))
  return typeof root === 'string' ? root : ''
}
function editor(overrides: Partial<typeof defaults> = {}) {
  const props = vue.reactive({ ...defaults, ...overrides })
  const events: EditorEvent[] = []
  const render = component.exports.default.setup(props, {
    emit: (...event) => events.push(event),
    expose() {},
  })
  return { props, events, render: () => nodes(render({ $st: translate }, [])) }
}
function headers(tree: vue.VNode[]) {
  return tree.filter((node) => node.type === 'th').map(text)
}
function rows(tree: vue.VNode[]) {
  return tree.filter((node) => node.type === 'tr' && node.props?.['data-permission-plugin'])
}
function row(tree: vue.VNode[], id: string) {
  return rows(tree).find((node) => node.props?.['data-permission-plugin'] === id)!
}
function cells(row: vue.VNode) {
  return nodes(row)
    .filter((node) => node.type === 'td')
    .map(text)
}

test('global shows plugin identities, statuses, and a reset to defaults for local overrides', () => {
  const { render, events } = editor({ scope: 'global' })
  const tree = render()
  expect(tree[0].type).toBe('section')
  expect(tree[0].props).toHaveProperty('data-permission-plugin-access')
  expect(headers(tree)).toEqual(['Plugin', 'Status', 'Actions'])
  const files = row(tree, 'agena.fs')
  expect(cells(files)[0]).toContain('File tools')
  expect(cells(files)[0]).toContain(pluginStateLabel('failed'))
  expect(nodes(files).find((node) => node.type === 'code')?.children).toBe('agena.fs')
  const terminal = row(tree, 'agena.shell')
  expect(cells(terminal)[0]).not.toContain(pluginStateLabel('running'))
  expect(cells(terminal)[1]).toBe('Enabled')
  expect(cells(row(tree, 'removed.local'))[1]).toBe('Disabled')
  const reset = nodes(terminal).find((node) => node.type === IconButton)!
  expect(reset.props).toMatchObject({
    'aria-label': 'Reset to defaults · Terminal tools',
    tooltip: 'Reset to defaults',
  })
  reset.props!.onClick()
  expect(events).toEqual([['change', 'agena.shell', undefined]])
})

test.each([
  ['workspace', 'Global layer', 'This scope'],
  ['profile', '', 'This profile'],
] as const)(
  '%s shows override sources and allows toggling inherited plugin access',
  (scope, inheritedSource, localSource) => {
    const { render, events, props } = editor({ scope, inheritedSource })
    const tree = render()
    expect(headers(tree)).toEqual(['Plugin', 'Status', 'Source', 'Actions'])
    const terminal = row(tree, 'agena.shell')
    const parent = row(tree, 'removed.parent')
    expect(cells(terminal).slice(1, 3)).toEqual(['Enabled', localSource])
    expect(cells(parent).slice(1, 3)).toEqual(['Disabled', inheritedSource || 'Parent configuration'])
    expect(parent.props?.class).toContain('is-inherited')
    expect(nodes(parent).some((node) => node.type === IconButton)).toBe(false)
    const toggle = nodes(parent).find((node) => node.type === SettingsToggle)!
    expect(toggle.props).toMatchObject({ 'model-value': false, disabled: false })
    toggle.props!['onUpdate:modelValue'](true)
    const reset = nodes(terminal).find((node) => node.type === IconButton)!
    expect(reset.props).toMatchObject({
      'aria-label': 'Use inherited value · Terminal tools',
      tooltip: 'Use inherited value',
    })
    reset.props!.onClick()
    expect(events).toEqual([
      ['change', 'removed.parent', true],
      ['change', 'agena.shell', undefined],
    ])
    props.disabled = true
    expect(
      render()
        .filter((node) => node.type === SettingsToggle || node.type === IconButton)
        .every((node) => node.props?.disabled),
    ).toBe(true)
  },
)

test('effective shows resolved plugin badges and sources without edit controls', () => {
  const { render } = editor({ scope: 'effective', editable: false, expanded: true })
  const tree = render()
  expect(headers(tree)).toEqual(['Plugin', 'Status', 'Source'])
  expect(tree.some((node) => node.type === SettingsToggle || node.type === IconButton)).toBe(false)
  expect(cells(row(tree, 'agena.shell')).slice(1)).toEqual(['Enabled', 'Effective'])
  expect(cells(row(tree, 'removed.parent')).slice(1)).toEqual(['Disabled', 'Effective'])
  expect(rows(tree).map((node) => cells(node)[2])).toEqual(['Effective', 'Effective', 'Effective', 'Effective'])
})

test('searches by title and ID, filters disabled rows, and clears both filters from the empty state', () => {
  const { render } = editor()
  const search = () => render().find((node) => node.type === SearchInput)!
  const disabledOnly = () =>
    render().find((node) => node.type === Button && node.props?.['aria-pressed'] !== undefined)!
  const rowIds = () => rows(render()).map((node) => node.props?.['data-permission-plugin'])
  const heading = () => render().find((node) => node.type === 'h3')!
  expect(nodes(heading()).find((node) => node.type === 'span')?.children).toBe('4')
  expect(nodes(disabledOnly()).find((node) => node.type === 'span')?.children).toBe('2')
  expect(search().props?.['clear-aria-label']).toBe('Clear search')
  search().props!['onUpdate:modelValue']('  FILE  ')
  expect(rowIds()).toEqual(['agena.fs'])
  expect(nodes(heading()).find((node) => node.type === 'span')?.children).toBe('4')
  disabledOnly().props!.onClick()
  expect(rowIds()).toEqual([])
  expect(render().some((node) => node.type === 'span' && node.children === 'No matching plugins.')).toBe(true)
  const clear = render().find((node) => node.type === Button && text(node).trim() === 'Clear filters')!
  clear.props!.onClick()
  expect(search().props?.modelValue).toBe('')
  expect(disabledOnly().props?.['aria-pressed']).toBe(false)
  expect(rowIds()).toHaveLength(4)
  disabledOnly().props!.onClick()
  expect(rowIds()).toEqual(['removed.local', 'removed.parent'])
  search().props!['onUpdate:modelValue']('REMOVED.PARENT')
  expect(rowIds()).toEqual(['removed.parent'])
})

test('keeps permission rows available when the catalog fails and offers retry', () => {
  const { render, events } = editor({ plugins: [], loadFailed: true })
  const tree = render()
  expect(rows(tree)).toHaveLength(3)
  const status = tree.find((node) => node.props?.role === 'status')!
  expect(text(status)).toContain('The installed plugin list is unavailable.')
  const retry = nodes(status).find((node) => node.type === Button)!
  expect(text(retry).trim()).toBe('Retry')
  retry.props!.onClick()
  expect(events).toEqual([['retry']])
})
