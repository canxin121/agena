import { afterEach, beforeEach, expect, test } from 'bun:test'
import { readFileSync } from 'node:fs'
import { compileScript, parse } from '@vue/compiler-sfc'
import { transformSync } from 'esbuild'
import * as vue from 'vue'
import * as userAgents from '../src/components/settings/providerStudioUserAgent'
import * as modelLists from '../src/components/settings/providerStudioModelLists'
import { i18n } from '../src/i18n'
import { settingsTextForLocale, type SettingsTextParams } from '../src/i18n/settingsTextCatalog'
import * as api from '../src/lib/api'
import { mutateModelConfiguration } from '../src/lib/modelConfigurationApi'
import { effectiveProviderToolMode } from '../src/lib/providerToolMode'
import { sortedThinkingModeNames } from '../src/lib/thinkingModeOrdering'

const source = readFileSync(new URL('../src/components/settings/ProviderStudioPanel.vue', import.meta.url), 'utf8')
const script = compileScript(parse(source).descriptor, { id: 'provider-studio', inlineTemplate: true }).content
const compiled = transformSync(script, { loader: 'ts', format: 'cjs' }).code
const st = (key: string, params?: SettingsTextParams) => settingsTextForLocale('en-US', key, params)
const originalFetch = globalThis.fetch
const scopes: vue.EffectScope[] = []
let originalLocale = i18n.global.locale.value

beforeEach(() => {
  originalLocale = i18n.global.locale.value
  i18n.global.locale.value = 'en-US'
})

afterEach(() => {
  globalThis.fetch = originalFetch
  i18n.global.locale.value = originalLocale
  for (const scope of scopes.splice(0)) scope.stop()
})

type StudioDraft = {
  provider_id: string
  source_provider_id: string
  auth_kind: string | { Credential: string }
  auth: Record<string, unknown>
  credential_drafts: Record<string, unknown>
  request_timeout_secs: number
  connect_timeout_secs: number
  configured_adapter_user_agents?: Record<string, userAgents.ProviderConfiguredAdapterUserAgent>
  adapter_user_agents?: Record<string, userAgents.ProviderDraftUserAgentEdit>
}

function provider(
  providerId: string,
  authKind: StudioDraft['auth_kind'],
  configured: Record<string, userAgents.ProviderConfiguredAdapterUserAgent>,
  adapterIds = Object.keys(configured),
) {
  const draft: StudioDraft = {
    provider_id: providerId,
    source_provider_id: providerId,
    auth_kind: authKind,
    auth: {},
    credential_drafts: {},
    request_timeout_secs: 60,
    connect_timeout_secs: 10,
    configured_adapter_user_agents: configured,
  }
  return { draft, adapterIds }
}

function componentName(node: vue.VNode) {
  return (node.type as { name?: string }).name
}

function children(node: vue.VNode, slot = 'default'): vue.VNode[] {
  if (Array.isArray(node.children)) return slot === 'default' ? node.children.filter(vue.isVNode) : []
  return (node.children as vue.Slots | null)?.[slot]?.() ?? []
}

function nodes(root: vue.VNode): vue.VNode[] {
  const nested = componentName(root) === 'SettingsDisclosureRow' && !root.props?.open ? [] : children(root)
  return [root, ...nested.flatMap(nodes), ...children(root, 'actions').flatMap(nodes)]
}

async function openStudio(
  providers: ReturnType<typeof provider>[],
  handlers: {
    save?: (draft: StudioDraft) => Response
    auth?: (draft: StudioDraft) => Promise<Response>
    list?: (draft: StudioDraft) => Response | Promise<Response>
  } = {},
) {
  const saved: StudioDraft[] = []
  globalThis.fetch = (async (input, init) => {
    const url = new URL(String(input), 'https://agena.test')
    const payload = init?.body ? JSON.parse(String(init.body)) : undefined
    if (url.pathname === '/api/v1/providers') {
      return Response.json(
        providers.map(({ draft, adapterIds }) => ({
          provider_id: draft.provider_id,
          adapters: adapterIds.map((adapter_id) => ({ adapter_id, enabled: true, configured_model_count: 0 })),
        })),
      )
    }
    if (url.pathname === '/api/v1/providers/aws-profiles') return Response.json({ profiles: [] })
    if (url.pathname === '/api/v1/provider-studio/draft') {
      return Response.json(
        providers.find(({ draft }) => draft.provider_id === url.searchParams.get('provider_id'))!.draft,
      )
    }
    const configured = providers.find(
      ({ draft }) => url.pathname === `/api/v1/providers/${draft.provider_id}/configured-models`,
    )
    if (configured) {
      return Response.json(configured.adapterIds.map((adapter_id) => ({ adapter_id, enabled: true, models: [] })))
    }
    if (url.pathname === '/api/v1/provider-studio/save') {
      saved.push(payload.draft)
      return (
        handlers.save?.(payload.draft) ??
        Response.json({ ProviderDraftSaved: { provider_id: payload.draft.provider_id } })
      )
    }
    if (url.pathname === '/api/v1/provider-studio/auth/start' && handlers.auth) return handlers.auth(payload.draft)
    if (url.pathname === '/api/v1/provider-studio/draft/models' && handlers.list) return handlers.list(payload.draft)
    if (url.pathname === '/api/v1/model-catalog/match') return Response.json({ items: [] })
    throw new Error(`Unexpected Provider Studio request ${url.pathname}`)
  }) as typeof fetch

  const mounted: (() => Promise<void>)[] = []
  const scope = vue.effectScope()
  scopes.push(scope)
  const imports: Record<string, unknown> = {
    vue: {
      ...vue,
      useId: () => 'studio',
      onMounted: (fn: () => Promise<void>) => mounted.push(fn),
      onBeforeUnmount() {},
    },
    '@remixicon/vue': new Proxy({}, { get: (_, name) => ({ name }) }),
    '@/i18n/settingsText': { settingsText: st },
    '@/lib/api': api,
    '@/lib/appConfirm': { confirmAction: async () => true },
    '@/lib/modelConfigurationApi': { mutateModelConfiguration },
    '@/lib/providerToolMode': { effectiveProviderToolMode },
    '@/lib/thinkingModeOrdering': { sortedThinkingModeNames },
    '@/stores/toasts': { useToastsStore: () => ({ push() {} }) },
    '@/composables/usePaneVisibility': { usePaneVisibility: () => vue.ref(false) },
    '@/components/settings/providerStudioModelLists': modelLists,
    './providerStudioUserAgent': userAgents,
    './useSettingsDraftGuard': { useSettingsDraftGuard() {} },
  }
  type Render = (context: { $st: typeof st }, cache: unknown[]) => vue.VNode
  const module = { exports: {} as { default: { setup: (props: object, context: { expose: () => void }) => Render } } }
  new Function('require', 'module', 'exports', compiled)(
    (id: string) => {
      if (id.endsWith('.vue')) return { __esModule: true, default: { name: id.split('/').at(-1)!.slice(0, -4) } }
      if (!(id in imports)) throw new Error(`Unexpected Provider Studio import ${id}`)
      return imports[id]
    },
    module,
    module.exports,
  )
  const render = scope.run(() => module.exports.default.setup({}, { expose() {} }))!
  await Promise.all(mounted.map((onMounted) => onMounted()))
  function panelNodes() {
    return nodes(render({ $st: st }, []))
  }
  function row(label: string) {
    return panelNodes().find((node) => componentName(node) === 'SettingsDisclosureRow' && node.props?.label === label)!
  }
  function userAgentInput(adapterId: string) {
    return nodes(row(adapterId)).find((node) => componentName(node) === 'Input')
  }
  function reset(adapterId: string) {
    return nodes(row(adapterId)).find((node) => node.props?.['aria-label'] === 'Reset User-Agent')
  }
  return {
    saved,
    row,
    userAgentInput,
    reset,
    expand(adapterId: string) {
      const target = row(adapterId)
      if (!target.props?.open) target.props!.onToggle()
    },
    type: (adapterId: string, value: string) => userAgentInput(adapterId)!.props!['onUpdate:modelValue'](value),
    setAuth: (title: 'Auth mode' | 'Auth subtype', value: string) =>
      panelNodes()
        .find((node) => node.props?.title === title)!
        .props!['onUpdate:modelValue'](value),
    rename: (value: string) =>
      panelNodes()
        .find((node) => node.props?.placeholder === 'openai')!
        .props!['onUpdate:modelValue'](value),
    action: (title: string) =>
      panelNodes().find(
        (node) =>
          componentName(node) === 'Button' &&
          children(node).some((child) => typeof child.children === 'string' && child.children.trim() === title),
      )!,
    saveBar: () => panelNodes().find((node) => componentName(node) === 'SettingsSaveBar'),
  }
}

const responsesUserAgent = { user_agent: 'Saved/1.0', has_extra_user_agent_header: true }

test('expanded HTTP adapters with zero listed models offer one optional User-Agent field', async () => {
  const httpAdapters = ['openai_responses', 'openai_chat_completions', 'anthropic', 'gemini', 'gemini_interactions']
  const nonHttpAdapters = ['ollama', 'gitlab', 'amazon_bedrock']
  const ui = await openStudio([provider('example', 'Api', { openai_responses: responsesUserAgent }, nonHttpAdapters)])

  for (const adapterId of httpAdapters) {
    ui.expand(adapterId)
    const adapter = ui.row(adapterId)
    expect(adapter.props?.summary).toBe('0 models')
    const body = nodes(adapter)
    expect(body.filter((node) => componentName(node) === 'Input')).toHaveLength(1)
    expect(body.some((node) => node.type === 'select')).toBe(false)
    const input = ui.userAgentInput(adapterId)!
    expect(input.props).toMatchObject({ type: 'text', class: 'font-mono', placeholder: 'agena/<version>' })
    expect(body.find((node) => node.type === 'label' && node.props?.for === input.props?.id)?.children).toBe(
      'User-Agent',
    )
    expect(body.find((node) => node.props?.id === input.props?.['aria-describedby'])?.children).toBe(
      adapterId === 'openai_responses'
        ? 'Leave blank to use the User-Agent header from extra_headers.'
        : 'Leave blank to use the default User-Agent (agena/<version>).',
    )
  }

  for (const adapterId of nonHttpAdapters) {
    ui.expand(adapterId)
    expect(ui.userAgentInput(adapterId)).toBeUndefined()
    expect(ui.reset(adapterId)).toBeUndefined()
  }
  expect(ui.saveBar()).toBeUndefined()
})

test('typing and reset stage only User-Agent changes relative to the saved configuration', async () => {
  const adapterId = 'openai_responses'
  const newAdapterId = 'gemini_interactions'
  const ui = await openStudio([
    provider('example', 'Api', {
      [adapterId]: responsesUserAgent,
      openai_chat_completions: { user_agent: 'Retained/1.0' },
    }),
  ])
  expect(ui.userAgentInput(adapterId)?.props?.['model-value']).toBe('Saved/1.0')
  expect(ui.saveBar()).toBeUndefined()

  ui.type(adapterId, 'Different/2.0')
  expect(ui.saveBar()?.props?.dirty).toBe(true)
  ui.type(adapterId, '  Saved/1.0  ')
  expect(ui.saveBar()).toBeUndefined()

  ui.type(adapterId, '')
  expect(ui.saveBar()?.props?.dirty).toBe(true)
  expect(ui.userAgentInput(adapterId)?.props?.['model-value']).toBe('')
  expect(ui.reset(adapterId)).toBeUndefined()
  ui.type(adapterId, 'Saved/1.0')
  expect(ui.saveBar()).toBeUndefined()
  ui.reset(adapterId)!.props!.onClick()
  expect(ui.userAgentInput(adapterId)?.props?.['model-value']).toBe('')

  ui.expand(newAdapterId)
  expect(ui.userAgentInput(newAdapterId)?.props?.['model-value']).toBe('')
  expect(ui.reset(newAdapterId)).toBeUndefined()
  ui.type(newAdapterId, 'Example/1.0')
  ui.reset(newAdapterId)!.props!.onClick()
  expect(ui.userAgentInput(newAdapterId)?.props?.['model-value']).toBe('')
  ui.type(newAdapterId, '   ')

  await ui.saveBar()!.props!.onSave()
  expect(ui.saved).toHaveLength(1)
  expect(ui.saved[0].adapter_user_agents).toEqual({ [adapterId]: { mode: 'default' } })
  expect(ui.saved[0]).not.toHaveProperty('configured_adapter_user_agents')
  expect(ui.saveBar()).toBeUndefined()
})

test('save sends a trimmed custom User-Agent for the edited adapter', async () => {
  const adapterId = 'gemini_interactions'
  const ui = await openStudio([provider('example', 'Api', { [adapterId]: {} }, [adapterId])])

  ui.type(adapterId, '  Example/1.0 (Studio)  ')
  expect(ui.saveBar()?.props?.dirty).toBe(true)
  await ui.saveBar()!.props!.onSave()
  expect(ui.saved[0].adapter_user_agents).toEqual({
    [adapterId]: { mode: 'custom', user_agent: 'Example/1.0 (Studio)' },
  })
  expect(ui.saved[0]).not.toHaveProperty('configured_adapter_user_agents')
})

test('OAuth and model listing preserve the latest staged User-Agent', async () => {
  const adapterId = 'openai_responses'
  const savedProvider = provider('chatgpt', { Credential: 'openai_chatgpt' }, { [adapterId]: responsesUserAgent })
  const another = provider('another', 'Api', {})
  const oauth = Promise.withResolvers<Response>()
  const ui = await openStudio([savedProvider, another], {
    auth: (draft) => {
      expect(draft).not.toHaveProperty('adapter_user_agents')
      expect(draft).not.toHaveProperty('configured_adapter_user_agents')
      return oauth.promise
    },
    list: (draft) => {
      expect(draft.adapter_user_agents).toEqual({ [adapterId]: { mode: 'custom', user_agent: 'Latest/2.0' } })
      expect(draft).not.toHaveProperty('configured_adapter_user_agents')
      expect(draft.credential_drafts.openai_chatgpt).toMatchObject({ account_id: 'example-account' })
      return Response.json({
        adapters: [{ adapter_id: adapterId, enabled: true, models: [{ id: 'new-model' }] }],
      })
    },
  })
  ui.type(adapterId, 'Earlier/1.0')
  const authorization = ui.action('Start auth').props!.onClick()
  ui.type(adapterId, ' Latest/2.0 ')
  oauth.resolve(
    Response.json({
      draft: {
        ...savedProvider.draft,
        configured_adapter_user_agents: undefined,
        credential_drafts: { openai_chatgpt: { account_id: 'example-account' } },
      },
    }),
  )
  await authorization
  expect(ui.userAgentInput(adapterId)?.props?.['model-value']).toBe(' Latest/2.0 ')
  expect(nodes(ui.row(adapterId)).map((node) => node.children)).toContain(
    'Leave blank to use the User-Agent header from extra_headers.',
  )
  await ui.action('List provider models').props!.onClick()
  expect(ui.row(adapterId).props?.summary).toBe('1 models')
  expect(ui.userAgentInput(adapterId)?.props?.['model-value']).toBe(' Latest/2.0 ')
  await ui.saveBar()!.props!.onDiscard()
  expect(ui.userAgentInput(adapterId)?.props?.['model-value']).toBe('Saved/1.0')
  expect(ui.saveBar()).toBeUndefined()

  ui.type(adapterId, 'Another edit')
  await ui.row('another').props!.onToggle()
  await ui.row('chatgpt').props!.onToggle()
  expect(ui.userAgentInput(adapterId)?.props?.['model-value']).toBe('Saved/1.0')
  expect(ui.saveBar()).toBeUndefined()
})

test('changing a User-Agent discards in-flight model discovery and releases the busy state when it settles', async () => {
  const adapterId = 'openai_responses'
  const oldListing = Promise.withResolvers<Response>()
  const listedDrafts: StudioDraft[] = []
  const modelList = (modelId: string) =>
    Response.json({ adapters: [{ adapter_id: adapterId, enabled: true, models: [{ id: modelId }] }] })
  const ui = await openStudio([provider('example', 'Api', { [adapterId]: responsesUserAgent })], {
    list: (draft) => {
      listedDrafts.push(draft)
      return listedDrafts.length === 1 ? oldListing.promise : modelList('fresh-model')
    },
  })
  const listButton = () => ui.action('List provider models')
  const isListing = () => children(listButton()).some((node) => String(node.props?.class).includes('animate-spin'))

  const inFlight = listButton().props!.onClick()
  expect(isListing()).toBe(true)
  ui.type(adapterId, '  Saved/1.0  ')
  expect(isListing()).toBe(true)

  ui.type(adapterId, 'Changed/2.0')
  expect(isListing()).toBe(false)
  expect(listButton().props?.disabled).toBe(true)

  oldListing.resolve(modelList('stale-model'))
  await inFlight
  expect(ui.row(adapterId).props?.summary).toBe('0 models')
  expect(listButton().props?.disabled).toBe(false)

  await listButton().props!.onClick()
  expect(listedDrafts).toHaveLength(2)
  expect(listedDrafts[0].adapter_user_agents).toBeUndefined()
  expect(listedDrafts[1].adapter_user_agents).toEqual({
    [adapterId]: { mode: 'custom', user_agent: 'Changed/2.0' },
  })
  expect(ui.row(adapterId).props?.summary).toBe('1 models')
})

test('auth selection prunes User-Agent edits only after choosing a concrete incompatible kind', async () => {
  const adapterId = 'openai_responses'
  const ui = await openStudio([
    provider('example', 'Api', {
      [adapterId]: responsesUserAgent,
      gemini: { user_agent: 'Gemini/1.0' },
    }),
  ])
  ui.type(adapterId, 'Keep/2.0')
  ui.expand('gemini')
  ui.type('gemini', 'Remove/2.0')

  for (const mode of ['unset', 'api', 'credential']) {
    ui.setAuth('Auth mode', mode)
    expect(ui.userAgentInput(adapterId)?.props).toMatchObject({ 'model-value': 'Keep/2.0', disabled: true })
    expect(ui.userAgentInput('gemini')?.props).toMatchObject({ 'model-value': 'Remove/2.0', disabled: true })
  }

  ui.setAuth('Auth subtype', 'openai_chatgpt')
  expect(ui.userAgentInput(adapterId)?.props).toMatchObject({ 'model-value': 'Keep/2.0', disabled: false })
  expect(ui.userAgentInput('gemini')?.props).toMatchObject({ 'model-value': 'Gemini/1.0', disabled: true })
  await ui.saveBar()!.props!.onSave()
  expect(ui.saved[0].adapter_user_agents).toEqual({ [adapterId]: { mode: 'custom', user_agent: 'Keep/2.0' } })
})

function validationError(validation: userAgents.ProviderDraftValidation) {
  return Response.json({ problem: { user: { fallback: 'Invalid provider draft.' } }, validation }, { status: 400 })
}

test.each([
  ['save', 'unsupported_adapter_user_agent'],
  ['save', 'invalid_user_agent'],
  ['list', 'unsupported_adapter_user_agent'],
  ['list', 'invalid_user_agent'],
] as const)('%s expands the affected adapter and renders %s inline', async (operation, code) => {
  const adapterId = 'openai_responses'
  const message = code === 'invalid_user_agent' ? 'Enter a printable User-Agent.' : 'User-Agent is unavailable.'
  const ui = await openStudio([provider('example', 'Api', { [adapterId]: responsesUserAgent })], {
    [operation]: () => validationError({ code, field: 'user_agent', adapter_id: adapterId, message }),
  })
  ui.type(adapterId, 'Example/1.0')
  ui.row(adapterId).props!.onToggle()
  expect(ui.row(adapterId).props?.open).toBe(false)
  if (operation === 'save') await ui.saveBar()!.props!.onSave()
  else await ui.action('List provider models').props!.onClick()

  expect(ui.row(adapterId).props).toMatchObject({ open: true, tone: 'error' })
  const alert = nodes(ui.row(adapterId)).find((node) => node.props?.role === 'alert')
  expect(alert?.children).toBe(message)
  const input = ui.userAgentInput(adapterId)!
  expect(input.props?.['aria-invalid']).toBe(true)
  expect(String(input.props?.['aria-describedby']).split(' ')).toContain(alert?.props?.id)
  expect(ui.saveBar()?.props).toMatchObject({ error: '', dirty: true })

  ui.type(adapterId, 'Saved/1.0')
  expect(nodes(ui.row(adapterId)).some((node) => node.props?.role === 'alert')).toBe(false)
  expect(ui.userAgentInput(adapterId)?.props?.['aria-invalid']).toBeUndefined()
  expect(ui.saveBar()).toBeUndefined()
})

test.each(['save', 'list'] as const)('%s shows a pending provider rename in the save area', async (operation) => {
  const adapterId = 'openai_responses'
  const message = 'Save provider changes to rename the provider.'
  const ui = await openStudio([provider('example', 'Api', { [adapterId]: responsesUserAgent })], {
    [operation]: () => validationError({ code: 'rename_requires_provider_save', field: 'provider_id', message }),
  })
  ui.rename('renamed')
  if (operation === 'save') await ui.saveBar()!.props!.onSave()
  else await ui.action('List provider models').props!.onClick()
  expect(ui.saveBar()?.props?.error).toBe(message)
  expect(nodes(ui.row(adapterId)).some((node) => node.props?.role === 'alert')).toBe(false)
})
