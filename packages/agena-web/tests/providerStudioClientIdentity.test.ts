import { afterEach, beforeEach, expect, test } from 'bun:test'
import { readFileSync } from 'node:fs'
import { compileScript, parse } from '@vue/compiler-sfc'
import { transformSync } from 'esbuild'
import * as vue from 'vue'
import * as identities from '../src/components/settings/providerStudioClientIdentity'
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

type Identity = identities.ProviderConfiguredAdapterIdentity
type StudioDraft = {
  provider_id: string
  source_provider_id: string
  auth_kind: string | { Credential: string }
  auth: Record<string, unknown>
  credential_drafts: Record<string, unknown>
  request_timeout_secs: number
  connect_timeout_secs: number
  configured_adapter_identities?: Record<string, Identity>
  adapter_identities?: Record<string, identities.ProviderDraftAdapterIdentityEdit>
}

function provider(providerId: string, authKind: StudioDraft['auth_kind'], configured: Record<string, Identity>) {
  const draft: StudioDraft = {
    provider_id: providerId,
    source_provider_id: providerId,
    auth_kind: authKind,
    auth: {},
    credential_drafts: {},
    request_timeout_secs: 60,
    connect_timeout_secs: 10,
    configured_adapter_identities: configured,
  }
  return { draft, adapterIds: Object.keys(configured) }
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
    list?: (draft: StudioDraft) => Response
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
    './providerStudioClientIdentity': identities,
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
  function select(adapterId: string) {
    return nodes(row(adapterId)).find((node) => node.type === 'select')
  }
  function customInput(adapterId: string) {
    return nodes(row(adapterId)).find((node) => componentName(node) === 'Input')
  }
  return {
    saved,
    row,
    select,
    customInput,
    choose: (adapterId: string, value: string) => select(adapterId)!.props!.onChange({ target: { value } }),
    type: (adapterId: string, value: string) => customInput(adapterId)!.props!['onUpdate:modelValue'](value),
    action: (title: string) =>
      panelNodes().find(
        (node) =>
          componentName(node) === 'Button' &&
          children(node).some((child) => typeof child.children === 'string' && child.children.trim() === title),
      )!,
    saveBar: () => panelNodes().find((node) => componentName(node) === 'SettingsSaveBar'),
  }
}

test.each([
  ['openai_responses', '', ['agena', 'codex'], 'Agena (default)'],
  ['openai_responses', 'openai_chatgpt', ['codex'], 'Codex (default)'],
  ['openai_chat_completions', '', ['agena', 'codex'], 'Agena (default)'],
  ['openai_chat_completions', 'google_adc', ['agena', 'codex', 'gemini_cli'], 'Agena (default)'],
  ['anthropic', '', ['agena', 'claude_code'], 'Agena (default)'],
  ['gemini', '', ['agena', 'gemini_cli'], 'Agena (default)'],
  ['gemini_interactions', '', ['agena'], 'Agena (default)'],
] as const)('%s with auth subtype %s offers only its supported presets', (adapterId, auth, presets, label) => {
  const view = identities.adapterClientIdentityView(adapterId, auth)!
  expect(view.options.map((option) => option.value)).toEqual(['default', ...presets, 'custom'])
  expect(view.options[0].label).toBe(label)
  expect(view.effectiveLabel).toBe(label)
})

test('non-HTTP adapters have no client identity controls', () => {
  for (const adapterId of ['ollama', 'gitlab', 'amazon_bedrock']) {
    expect(identities.adapterClientIdentityView(adapterId, '')).toBeNull()
  }
})

test('configured adapters use the server projection for effective identity and supported presets', () => {
  const view = identities.adapterClientIdentityView('openai_chat_completions', '', {
    client_identity: 'gemini_cli',
    effective_client_identity: 'gemini_cli',
    supported_client_identities: ['agena', 'codex', 'gemini_cli'],
    has_extra_user_agent_header: false,
  })!
  expect(view.options.map((option) => option.value)).toEqual(['default', 'agena', 'codex', 'gemini_cli', 'custom'])
  expect(view.value).toBe('gemini_cli')
  expect(view.effectiveLabel).toBe('Gemini CLI')
})

const responsesIdentity: Identity = {
  effective_client_identity: 'codex',
  supported_client_identities: ['agena', 'codex'],
  has_extra_user_agent_header: true,
  client_identity: 'codex',
}

test('zero-model adapters render identity controls and save only explicit identity edits', async () => {
  const initial = provider('example', 'Api', {
    openai_responses: responsesIdentity,
    openai_chat_completions: { ...responsesIdentity, client_identity: undefined, user_agent: 'Retained/1.0' },
  })
  const ui = await openStudio([initial])
  const responses = ui.row('openai_responses')
  expect(responses.props?.summary).toBe('0 models')
  expect(children(responses, 'badges').map((node) => node.children)).toContain('Codex')
  expect(nodes(responses).map((node) => node.children)).toContain('extra_headers also defines a User-Agent header.')
  expect(ui.select('openai_responses')?.props?.value).toBe('codex')
  expect(ui.customInput('openai_responses')).toBeUndefined()
  ui.row('openai_chat_completions').props!.onToggle()
  expect(ui.customInput('openai_chat_completions')?.props?.['model-value']).toBe('Retained/1.0')
  expect(ui.saveBar()).toBeUndefined()
  ui.choose('openai_responses', 'default')
  expect(ui.saveBar()?.props?.dirty).toBe(true)
  ui.choose('openai_responses', 'codex')
  expect(ui.saveBar()).toBeUndefined()

  ui.choose('openai_responses', 'default')
  ui.row('anthropic').props!.onToggle()
  ui.choose('anthropic', 'claude_code')
  ui.row('gemini_interactions').props!.onToggle()
  expect(ui.select('gemini_interactions')?.props?.value).toBe('default')
  ui.choose('gemini_interactions', 'custom')
  expect(ui.customInput('gemini_interactions')?.props?.class).toBe('font-mono')
  ui.type('gemini_interactions', '  Example/1.0 (Studio)  ')
  await ui.saveBar()!.props!.onSave()
  expect(ui.saved).toHaveLength(1)
  expect(ui.saved[0].adapter_identities).toEqual({
    openai_responses: { mode: 'default' },
    anthropic: { mode: 'preset', profile: 'claude_code' },
    gemini_interactions: { mode: 'custom', user_agent: 'Example/1.0 (Studio)' },
  })
  expect(ui.saved[0]).not.toHaveProperty('configured_adapter_identities')
  expect(ui.saveBar()).toBeUndefined()
})

test('a pending OAuth response and model listing preserve the current identity edit', async () => {
  const savedProvider = provider('chatgpt', { Credential: 'openai_chatgpt' }, { openai_responses: responsesIdentity })
  const another = provider('another', 'Api', {})
  const oauth = Promise.withResolvers<Response>()
  const ui = await openStudio([savedProvider, another], {
    auth: (draft) => {
      expect(draft).not.toHaveProperty('adapter_identities')
      return oauth.promise
    },
    list: (draft) => {
      expect(draft.adapter_identities).toEqual({
        openai_responses: { mode: 'custom', user_agent: 'Latest/2.0' },
      })
      expect(draft).not.toHaveProperty('configured_adapter_identities')
      expect(draft.credential_drafts.openai_chatgpt).toMatchObject({ account_id: 'example-account' })
      return Response.json({
        adapters: [{ adapter_id: 'openai_responses', enabled: true, models: [{ id: 'new-model' }] }],
      })
    },
  })
  const authorization = ui.action('Start auth').props!.onClick()
  ui.choose('openai_responses', 'custom')
  ui.type('openai_responses', ' Latest/2.0 ')
  oauth.resolve(
    Response.json({
      draft: {
        ...savedProvider.draft,
        configured_adapter_identities: undefined,
        credential_drafts: { openai_chatgpt: { account_id: 'example-account' } },
      },
    }),
  )
  await authorization
  expect(ui.customInput('openai_responses')?.props?.['model-value']).toBe(' Latest/2.0 ')
  expect(nodes(ui.row('openai_responses')).map((node) => node.children)).toContain(
    'extra_headers also defines a User-Agent header.',
  )
  await ui.action('List provider models').props!.onClick()
  expect(ui.row('openai_responses').props?.summary).toBe('1 models')
  expect(ui.customInput('openai_responses')?.props?.['model-value']).toBe(' Latest/2.0 ')
  await ui.saveBar()!.props!.onDiscard()
  expect(ui.select('openai_responses')?.props?.value).toBe('codex')
  expect(ui.saveBar()).toBeUndefined()

  ui.choose('openai_responses', 'custom')
  ui.type('openai_responses', 'Another edit')
  await ui.row('another').props!.onToggle()
  await ui.row('chatgpt').props!.onToggle()
  expect(ui.select('openai_responses')?.props?.value).toBe('codex')
  expect(ui.saveBar()).toBeUndefined()
})

test.each([
  ['unsupported_adapter_identity', 'adapter_id'],
  ['unsupported_client_identity', 'client_identity'],
  ['invalid_user_agent', 'user_agent'],
])('expands the affected adapter and renders %s there', async (code, field) => {
  const adapter_id = 'openai_responses'
  const message = `Validation failed for ${field}.`
  const ui = await openStudio([provider('example', 'Api', { [adapter_id]: responsesIdentity })], {
    save: () =>
      Response.json(
        {
          problem: { user: { fallback: 'Save failed' } },
          validation: { code, field, adapter_id, message },
        },
        { status: 400 },
      ),
  })
  ui.choose(adapter_id, field === 'user_agent' ? 'custom' : 'agena')
  ui.row(adapter_id).props!.onToggle()
  await ui.saveBar()!.props!.onSave()
  expect(ui.row(adapter_id).props).toMatchObject({ open: true, tone: 'error' })
  const alert = nodes(ui.row(adapter_id)).find((node) => node.props?.role === 'alert')
  expect(alert?.children).toBe(message)
  if (field === 'user_agent') expect(ui.customInput(adapter_id)?.props?.['aria-describedby']).toBe(alert?.props?.id)
  if (field === 'client_identity') expect(ui.select(adapter_id)?.props?.['aria-describedby']).toBe(alert?.props?.id)
  expect(ui.saveBar()?.props).toMatchObject({ error: '', dirty: true })
  ui.choose(adapter_id, 'default')
  expect(nodes(ui.row(adapter_id)).some((node) => node.props?.role === 'alert')).toBe(false)
})

test('validation without an adapter stays in the provider save error', async () => {
  const ui = await openStudio([provider('example', 'Api', { openai_responses: responsesIdentity })], {
    save: () =>
      Response.json(
        {
          problem: { user: { fallback: 'The provider ID is invalid.' } },
          validation: { code: 'field_required', field: 'provider_id', message: 'The provider ID is invalid.' },
        },
        { status: 400 },
      ),
  })
  ui.choose('openai_responses', 'default')
  await ui.saveBar()!.props!.onSave()
  expect(ui.saveBar()?.props?.error).toBe('The provider ID is invalid.')
  expect(nodes(ui.row('openai_responses')).some((node) => node.props?.role === 'alert')).toBe(false)
})
