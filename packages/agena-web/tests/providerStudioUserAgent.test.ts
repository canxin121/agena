import { afterEach, beforeEach, expect, test } from 'bun:test'
import { readFileSync } from 'node:fs'
import { compileScript, parse } from '@vue/compiler-sfc'
import { transformSync } from 'esbuild'
import * as vue from 'vue'
import * as authStudio from '../src/components/settings/providerAuthStudio'
import * as userAgents from '../src/components/settings/providerStudioUserAgent'
import * as modelLists from '../src/components/settings/providerStudioModelLists'
import type {
  ProviderConfigDraft,
  ProviderStudioSaveDraftRequest,
  ProviderSummary,
} from '../src/components/settings/providerStudioContract'
import { useProviderAuthFlow } from '../src/components/settings/useProviderAuthFlow'
import { i18n } from '../src/i18n'
import { settingsTextForLocale, type SettingsTextParams } from '../src/i18n/settingsTextCatalog'
import * as api from '../src/lib/api'
import { mutateModelConfiguration, mutateModelConfigurationNoContent } from '../src/lib/modelConfigurationApi'
import { effectiveProviderToolMode } from '../src/lib/providerToolMode'
import { sortedThinkingModeNames } from '../src/lib/thinkingModeOrdering'
import type { PluginSettingsContract, PluginSettingsNode } from '../src/lib/pluginOperations'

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

const gatewayMethod: authStudio.AuthMethodDescriptor = {
  id: 'test.gateway',
  display_name: 'Test Gateway',
  description: 'Connect to the test gateway.',
  owner_plugin: 'test.gateway',
  requires_credential: false,
  config_schema: { version: 1, root: { id: 'root', path: '', title: 'Settings', kind: 'object', fields: [] } },
  login_flows: [],
  compatible_protocols: [],
  supports_request_signing: false,
  supports_model_discovery: false,
  supports_refresh: false,
  allowed_auth_origins: [],
  allowed_endpoint_hosts: [],
}

const ssoMethod: authStudio.AuthMethodDescriptor = {
  ...gatewayMethod,
  id: 'test.sso',
  display_name: 'Test SSO',
  owner_plugin: 'test.sso',
  requires_credential: true,
  login_flows: [{ id: 'sign-in', label: 'Sign in to Test SSO', kind: 'oauth_browser' }],
  compatible_protocols: ['openai_responses'],
  supports_refresh: true,
}

const ssoSummary: authStudio.CredentialSummary = {
  kind_label: 'Test SSO',
  account_label: 'Example account',
  account_id: 'example-account',
  enterprise_host: null,
  expires_at_ms: null,
  detail: null,
}

function provider(
  providerId: string,
  method: authStudio.AuthMethodDescriptor,
  configured: Record<string, userAgents.ProviderConfiguredAdapterUserAgent>,
  adapterIds = Object.keys(configured),
  availability: ProviderSummary['availability'] = { state: 'available' },
) {
  const draft: ProviderConfigDraft = {
    provider_id: providerId,
    source_provider_id: providerId,
    enabled: true,
    endpoint: { base_url: null, protocol_paths: { openai: '/v1', anthropic: '/v1', gemini: '/v1beta' } },
    auth: { method: method.id, credential_id: null, credential_summary: null, config: {} },
    dialect: null,
    network: { request_timeout_secs: 60, connect_timeout_secs: 10 },
    adapters: Object.fromEntries(
      Object.entries(configured).map(([id, configured_user_agent]) => [id, { settings: {}, configured_user_agent }]),
    ),
  }
  return { draft, adapterIds, availability }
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
    methods?: authStudio.AuthMethodDescriptor[]
    credentials?: authStudio.ProviderAuthCredentialResource[]
    credential?: (path: string, method: string) => Response
    save?: (draft: ProviderConfigDraft) => Response
    auth?: (request: authStudio.AuthFlowStartRequest) => Response | Promise<Response>
    continueAuth?: (id: string, request: authStudio.AuthFlowContinueRequest) => Response
    list?: (draft: ProviderConfigDraft) => Response | Promise<Response>
  } = {},
) {
  const saved: ProviderStudioSaveDraftRequest<unknown>[] = []
  globalThis.fetch = (async (input, init) => {
    const url = new URL(String(input), 'https://agena.test')
    const payload = init?.body ? JSON.parse(String(init.body)) : undefined
    if (url.pathname === '/api/v1/providers') {
      return Response.json(
        providers.map(({ draft, adapterIds, availability }) => ({
          provider_id: draft.provider_id,
          auth_method: draft.auth.method,
          availability,
          adapters: adapterIds.map((adapter_id) => ({ adapter_id, enabled: true, configured_model_count: 0 })),
        })),
      )
    }
    if (url.pathname === '/api/v1/provider-auth/methods')
      return Response.json({ methods: handlers.methods ?? [gatewayMethod, ssoMethod] })
    if (url.pathname === '/api/v1/provider-auth/credentials')
      return Response.json({ credentials: handlers.credentials ?? [] })
    if (url.pathname.startsWith('/api/v1/provider-auth/credentials/') && handlers.credential) {
      return handlers.credential(url.pathname, init?.method ?? 'GET')
    }
    if (url.pathname === '/api/v1/provider-studio/draft') {
      const requestedId = url.searchParams.get('provider_id')
      if (!requestedId) {
        return Response.json({
          provider_id: '',
          source_provider_id: null,
          enabled: true,
          endpoint: { base_url: null, protocol_paths: { openai: '/v1', anthropic: '/v1', gemini: '/v1beta' } },
          auth: { method: 'core.none', credential_id: null, credential_summary: null, config: {} },
          dialect: null,
          network: { request_timeout_secs: 60, connect_timeout_secs: 10 },
          adapters: {},
        } satisfies ProviderConfigDraft)
      }
      return Response.json(providers.find(({ draft }) => draft.provider_id === requestedId)!.draft)
    }
    const configured = providers.find(
      ({ draft }) => url.pathname === `/api/v1/providers/${draft.provider_id}/configured-models`,
    )
    if (configured) {
      return Response.json({
        provider_id: configured.draft.provider_id,
        adapters: configured.adapterIds.map((adapter_id) => ({ adapter_id, enabled: true, models: [] })),
      })
    }
    if (url.pathname === '/api/v1/provider-studio/save') {
      saved.push(payload)
      return (
        handlers.save?.(payload.draft) ??
        Response.json({ kind: 'provider_draft_saved', provider_id: payload.draft.provider_id })
      )
    }
    if (url.pathname === '/api/v1/provider-auth/flows/start' && handlers.auth) return handlers.auth(payload)
    const continuation = url.pathname.match(/^\/api\/v1\/provider-auth\/flows\/([^/]+)\/continue$/)
    if (continuation && handlers.continueAuth) return handlers.continueAuth(continuation[1], payload)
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
    '@/lib/modelConfigurationApi': { mutateModelConfiguration, mutateModelConfigurationNoContent },
    '@/lib/providerToolMode': { effectiveProviderToolMode },
    '@/lib/thinkingModeOrdering': { sortedThinkingModeNames },
    '@/stores/toasts': { useToastsStore: () => ({ push() {} }) },
    '@/composables/usePaneVisibility': { usePaneVisibility: () => vue.ref(false) },
    '@/components/settings/providerStudioModelLists': modelLists,
    './providerAuthStudio': authStudio,
    './useProviderAuthFlow': { useProviderAuthFlow },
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
    panelNodes,
    userAgentInput,
    reset,
    expand(adapterId: string) {
      const target = row(adapterId)
      if (!target.props?.open) target.props!.onToggle()
    },
    type: (adapterId: string, value: string) => userAgentInput(adapterId)!.props!['onUpdate:modelValue'](value),
    select: (title: string, value: string) =>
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
  const ui = await openStudio([
    provider('example', gatewayMethod, { openai_responses: responsesUserAgent }, nonHttpAdapters),
  ])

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
    provider('example', gatewayMethod, {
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
  expect(ui.saved[0].draft.adapters[adapterId].user_agent_edit).toEqual({ mode: 'default' })
  expect(ui.saved[0].draft.adapters[adapterId]).not.toHaveProperty('configured_user_agent')
  expect(ui.saveBar()).toBeUndefined()
})

test('save sends a trimmed custom User-Agent for the edited adapter', async () => {
  const adapterId = 'gemini_interactions'
  const ui = await openStudio([provider('example', gatewayMethod, { [adapterId]: {} }, [adapterId])])

  ui.type(adapterId, '  Example/1.0 (Studio)  ')
  expect(ui.saveBar()?.props?.dirty).toBe(true)
  await ui.saveBar()!.props!.onSave()
  expect(ui.saved[0].draft.adapters[adapterId].user_agent_edit).toEqual({
    mode: 'custom',
    user_agent: 'Example/1.0 (Studio)',
  })
  expect(ui.saved[0].draft.adapters[adapterId]).not.toHaveProperty('configured_user_agent')
})

test('OAuth and model listing preserve the latest staged User-Agent', async () => {
  const adapterId = 'openai_responses'
  const savedProvider = provider('sso-provider', ssoMethod, { [adapterId]: responsesUserAgent })
  const another = provider('another', gatewayMethod, {})
  const oauth = Promise.withResolvers<Response>()
  const ui = await openStudio([savedProvider, another], {
    auth: (request) => {
      expect(request).toEqual({
        method_id: ssoMethod.id,
        flow_id: 'sign-in',
        config: {},
        form_values: {},
        target_provider_id: 'sso-provider',
        staged: true,
      })
      return oauth.promise
    },
    list: (draft) => {
      expect(draft.adapters[adapterId]).toEqual({
        settings: {},
        user_agent_edit: { mode: 'custom', user_agent: 'Latest/2.0' },
      })
      expect(draft.auth.credential_id).toBe('cred_sso')
      expect(draft.auth.credential_summary).toEqual(ssoSummary)
      return Response.json({
        provider_id: 'sso-provider',
        adapters: [{ adapter_id: adapterId, enabled: true, models: [{ id: 'new-model' }] }],
      })
    },
  })
  ui.type(adapterId, 'Earlier/1.0')
  const authorization = ui.action('Sign in to Test SSO').props!.onClick()
  ui.type(adapterId, ' Latest/2.0 ')
  oauth.resolve(
    Response.json({
      flow_id: 'flow_sso',
      method_id: ssoMethod.id,
      step: { kind: 'completed', credential_id: 'cred_sso', summary: ssoSummary },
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
  await ui.row('sso-provider').props!.onToggle()
  expect(ui.userAgentInput(adapterId)?.props?.['model-value']).toBe('Saved/1.0')
  expect(ui.saveBar()).toBeUndefined()
})

test('changing a User-Agent discards in-flight model discovery and releases the busy state when it settles', async () => {
  const adapterId = 'openai_responses'
  const oldListing = Promise.withResolvers<Response>()
  const listedDrafts: ProviderConfigDraft[] = []
  const modelList = (modelId: string) =>
    Response.json({
      provider_id: 'example',
      adapters: [{ adapter_id: adapterId, enabled: true, models: [{ id: modelId }] }],
    })
  const ui = await openStudio([provider('example', gatewayMethod, { [adapterId]: responsesUserAgent })], {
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
  expect(listedDrafts[0].adapters[adapterId].user_agent_edit).toBeUndefined()
  expect(listedDrafts[1].adapters[adapterId].user_agent_edit).toEqual({
    mode: 'custom',
    user_agent: 'Changed/2.0',
  })
  expect(ui.row(adapterId).props?.summary).toBe('1 models')
})

test('changing authentication methods prunes only incompatible User-Agent edits', async () => {
  const adapterId = 'openai_responses'
  const ui = await openStudio([
    provider('example', gatewayMethod, {
      [adapterId]: responsesUserAgent,
      gemini: { user_agent: 'Gemini/1.0' },
    }),
  ])
  ui.type(adapterId, 'Keep/2.0')
  ui.expand('gemini')
  ui.type('gemini', 'Remove/2.0')

  ui.select('Authentication method', ssoMethod.id)
  expect(ui.userAgentInput(adapterId)?.props).toMatchObject({ 'model-value': 'Keep/2.0', disabled: false })
  expect(ui.userAgentInput('gemini')?.props).toMatchObject({ 'model-value': 'Gemini/1.0', disabled: true })
  await ui.saveBar()!.props!.onSave()
  expect(ui.saved[0].draft.adapters[adapterId].user_agent_edit).toEqual({ mode: 'custom', user_agent: 'Keep/2.0' })
  expect(ui.saved[0].draft.adapters.gemini).toBeUndefined()
})

function validationError(validation: userAgents.ProviderDraftValidation) {
  return Response.json({ problem: { user: { fallback: 'Invalid provider draft.' } }, validation }, { status: 400 })
}

test.each([
  ['save', 'Enter a printable User-Agent.'],
  ['save', 'User-Agent is unavailable.'],
  ['list', 'Enter a printable User-Agent.'],
  ['list', 'User-Agent is unavailable.'],
] as const)('%s expands the affected adapter for %s', async (operation, message) => {
  const adapterId = 'openai_responses'
  const ui = await openStudio([provider('example', gatewayMethod, { [adapterId]: responsesUserAgent })], {
    [operation]: () =>
      validationError({ field: 'user_agent', path: `/adapters/${adapterId}/user_agent_edit`, message }),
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
  const ui = await openStudio([provider('example', gatewayMethod, { [adapterId]: responsesUserAgent })], {
    [operation]: () => validationError({ field: 'provider_id', message }),
  })
  ui.rename('renamed')
  if (operation === 'save') await ui.saveBar()!.props!.onSave()
  else await ui.action('List provider models').props!.onClick()
  expect(ui.saveBar()?.props?.error).toBe(message)
  expect(nodes(ui.row(adapterId)).some((node) => node.props?.role === 'alert')).toBe(false)
})

function authContract(title: string, fields: PluginSettingsNode[]): PluginSettingsContract {
  return { version: 1, root: { id: 'root', path: '', title, required: true, kind: 'object', fields } }
}

test('Studio renders a contributed contract and saves the credential from a multistep flow', async () => {
  const providerId = 'example'
  const configured = provider(providerId, gatewayMethod, {}, [], {
    state: 'unavailable',
    reason: 'Gateway plugin disabled',
  })
  const inputSchema = authContract('Login inputs', [
    { id: 'passcode', path: '/passcode', title: 'Passcode', kind: 'text', required: true, sensitive: true },
  ])
  const promptSchema = authContract('Workspace', [
    { id: 'region', path: '/region', title: 'Region', kind: 'text', default: 'east' },
  ])
  const contributed: authStudio.AuthMethodDescriptor = {
    ...ssoMethod,
    id: 'test.corporate_gateway',
    display_name: 'Corporate Gateway',
    config_schema: authContract('Gateway settings', [
      { id: 'tenant', path: '/tenant', title: 'Tenant', kind: 'text', default: 'default-tenant' },
      { id: 'depth', path: '/depth', title: 'Depth', kind: 'integer', default: 2 },
      { id: 'private_input', path: '/private_input', title: 'Private input', kind: 'text', sensitive: true },
    ]),
    compatible_protocols: ['custom_protocol'],
    login_flows: [
      { id: 'probe', label: 'Check session', kind: 'external_probe' },
      { id: 'corporate', label: 'Corporate sign-in', kind: 'form', input_schema: inputSchema },
    ],
  }
  const flowId = 'session-4'
  const callbackUrl = 'http://localhost/callback?code=example&state=expected'
  let continued = 0
  const ui = await openStudio([configured], {
    methods: [contributed],
    auth: (request) => {
      expect(request).toEqual({
        method_id: contributed.id,
        flow_id: 'corporate',
        config: { tenant: 'engineering', depth: 5 },
        form_values: { passcode: 'session-passcode' },
        staged: true,
        target_provider_id: providerId,
      })
      return Response.json({
        flow_id: flowId,
        method_id: contributed.id,
        step: { kind: 'prompt_form', title: 'Choose a region', schema: promptSchema },
      })
    },
    continueAuth: (id, request) => {
      expect(id).toBe(flowId)
      const step =
        ++continued === 1
          ? {
              kind: 'open_browser',
              authorize_url: 'https://login.example.test/authorize',
              state: 'expected',
              callback_mode: 'manual_paste',
            }
          : { kind: 'completed', credential_id: 'cred_contributed', summary: ssoSummary }
      expect(request).toEqual(continued === 1 ? { form_values: { region: 'west' } } : { callback_url: callbackUrl })
      return Response.json({ flow_id: id, method_id: contributed.id, step })
    },
    save: (draft) => {
      configured.draft.auth = draft.auth
      return Response.json({
        kind: 'provider_draft_saved',
        provider_id: providerId,
        promoted_credential_id: 'cred_contributed',
      })
    },
  })
  expect(
    children(ui.row(providerId), 'badges').find((node) => node.props?.title === 'Gateway plugin disabled'),
  ).toBeDefined()
  expect(
    ui.panelNodes().some((node) => node.props?.role === 'status' && node.children === 'Gateway plugin disabled'),
  ).toBe(true)
  expect(ui.panelNodes().find((node) => node.props?.title === 'Authentication method')?.props?.options).toEqual([
    { value: contributed.id, label: 'Corporate Gateway', description: contributed.description },
  ])
  ui.select('Authentication method', contributed.id)
  expect(ui.row('custom_protocol')).toBeDefined()
  expect(ui.row('gemini')).toBeUndefined()
  const editor = (title: string) =>
    ui.panelNodes().find((node) => componentName(node) === 'PluginContractEditor' && node.props?.node.title === title)!
  expect(editor('Gateway settings').props?.node.fields.map((field: PluginSettingsNode) => field.id)).toEqual([
    'tenant',
    'depth',
  ])
  expect(editor('Gateway settings').props?.['model-value']).toEqual({ tenant: 'default-tenant', depth: 2 })
  editor('Gateway settings').props!['onUpdate:modelValue']({
    tenant: 'engineering',
    depth: '5',
    private_input: 'omit',
    flow_state: 'omit',
  })
  ui.select('Auth login method', 'corporate')
  expect(editor('Login inputs').props?.node).toEqual(inputSchema.root)
  editor('Login inputs').props!['onUpdate:modelValue']({ passcode: 'session-passcode' })
  await ui.action('Corporate sign-in').props!.onClick()
  expect(editor('Workspace').props?.['model-value']).toEqual({ region: 'east' })
  editor('Workspace').props!['onUpdate:modelValue']({ region: 'west' })
  await ui.action('Continue auth').props!.onClick()
  expect(
    ui.panelNodes().find((node) => node.type === 'a' && node.props?.href === 'https://login.example.test/authorize'),
  ).toBeDefined()
  ui.panelNodes()
    .find((node) => componentName(node) === 'Input' && node.props?.type === 'password')!
    .props!['onUpdate:modelValue'](callbackUrl)
  await ui.action('Complete sign-in').props!.onClick()
  expect(continued).toBe(2)
  expect(ui.saveBar()?.props?.dirty).toBe(true)
  expect(ui.panelNodes().some((node) => node.children === 'Example account')).toBe(true)
  await ui.saveBar()!.props!.onSave()
  expect(ui.saved[0]).toEqual({
    draft: {
      ...configured.draft,
      auth: {
        method: contributed.id,
        credential_id: 'cred_contributed',
        credential_summary: ssoSummary,
        config: { tenant: 'engineering', depth: 5 },
      },
    },
    adapter_models: [],
    selected_adapter_ids: [],
    selected_model_keys: [],
    model_config_values: {},
  })
  expect(ui.saveBar()).toBeUndefined()
})

test('saved credentials are scoped to the method and can be refreshed and disconnected', async () => {
  const configured = provider('example', ssoMethod, {})
  const credential: authStudio.ProviderAuthCredentialResource = {
    credential_id: 'cred_existing',
    method_id: ssoMethod.id,
    state: { state: 'active' },
    summary: ssoSummary,
    created_at_ms: 1000,
    updated_at_ms: 1000,
    refresh_supported: true,
  }
  const requests: string[] = []
  const path = '/api/v1/provider-auth/credentials/cred_existing'
  const ui = await openStudio([configured], {
    credentials: [
      credential,
      { ...credential, credential_id: 'cred_other_method', method_id: gatewayMethod.id },
      { ...credential, credential_id: 'cred_staged', state: { state: 'staged', expires_at_ms: 2000 } },
    ],
    credential: (url, method) => {
      requests.push(`${method} ${url}`)
      if (url === path && method === 'GET') return Response.json(credential)
      if (url === `${path}/refresh` && method === 'POST') {
        return Response.json({ ...credential, summary: { ...credential.summary, account_label: 'Refreshed account' } })
      }
      if (url === path && method === 'DELETE') return new Response(null, { status: 204 })
      throw new Error(`Unexpected credential request ${method} ${url}`)
    },
  })
  const picker = ui.panelNodes().find((node) => node.props?.title === 'Use a saved credential')!
  expect(picker.props?.options.map((option: { value: string }) => option.value)).toEqual(['cred_existing'])
  await ui.select('Use a saved credential', 'cred_existing')
  expect(ui.panelNodes().some((node) => node.children === 'Example account')).toBe(true)
  await ui.action('Refresh credential').props!.onClick()
  expect(ui.panelNodes().some((node) => node.children === 'Refreshed account')).toBe(true)
  await ui.action('Disconnect').props!.onClick()
  expect(requests).toEqual([`GET ${path}`, `POST ${path}/refresh`, `DELETE ${path}`])
  await ui.saveBar()!.props!.onSave()
  expect(ui.saved[0].draft.auth).toEqual({
    method: ssoMethod.id,
    credential_id: null,
    credential_summary: null,
    config: {},
  })
})

const coreNoneMethod: authStudio.AuthMethodDescriptor = {
  ...gatewayMethod,
  id: 'core.none',
  display_name: 'No authentication',
  description: 'Connect to a server that accepts unauthenticated requests.',
  owner_plugin: null,
}

const coreApiKeyMethod: authStudio.AuthMethodDescriptor = {
  ...gatewayMethod,
  id: 'core.api_key',
  display_name: 'API Key',
  description: 'Use a saved API key or an environment variable.',
  owner_plugin: null,
  config_schema: authContract('API key settings', [
    { id: 'env_var', path: '/env_var', title: 'Environment variable', kind: 'text' },
    { id: 'inline_api_key', path: '/inline_api_key', title: 'Inline API key', kind: 'text', sensitive: true },
  ]),
  login_flows: [
    {
      id: 'api_key',
      label: 'API Key',
      kind: 'form',
      input_schema: authContract('API Key', [
        { id: 'api_key', path: '/api_key', title: 'API key', kind: 'text', required: true, sensitive: true },
      ]),
    },
  ],
}

const apiKeySummary: authStudio.CredentialSummary = {
  kind_label: 'API Key',
  account_label: null,
  account_id: null,
  enterprise_host: null,
  expires_at_ms: null,
  detail: null,
}

test('new provider defaults to API Key with mutually exclusive source tabs and auto-stages the key on save', async () => {
  const authStarts: authStudio.AuthFlowStartRequest[] = []
  const savedProviders: ReturnType<typeof provider>[] = []
  const credentials: authStudio.ProviderAuthCredentialResource[] = []
  const ui = await openStudio(savedProviders, {
    methods: [coreNoneMethod, coreApiKeyMethod],
    credentials,
    auth: (request) => {
      authStarts.push(request)
      const staged: authStudio.ProviderAuthCredentialResource = {
        credential_id: 'cred_api_1',
        method_id: coreApiKeyMethod.id,
        state: { state: 'staged', expires_at_ms: 999999 },
        summary: apiKeySummary,
        created_at_ms: 1000,
        updated_at_ms: 1000,
        refresh_supported: false,
      }
      credentials.push(staged)
      return Response.json({
        flow_id: 'flow_api_1',
        method_id: coreApiKeyMethod.id,
        step: { kind: 'completed', credential_id: staged.credential_id, summary: apiKeySummary },
        credential: staged,
      })
    },
    save: (draft) => {
      credentials[0] = { ...credentials[0], state: { state: 'active' } }
      savedProviders.push({
        draft: { ...draft, source_provider_id: draft.provider_id },
        adapterIds: [],
        availability: { state: 'available' },
      })
      return Response.json({
        kind: 'provider_draft_saved',
        provider_id: draft.provider_id,
        promoted_credential_id: 'cred_api_1',
      })
    },
  })

  await ui.action('New provider').props!.onClick()
  // Defaults to core.api_key, renders ONLY the API Key input without PluginContractEditor or a confusing "API Key" button.
  expect(ui.panelNodes().find((node) => node.props?.title === 'Authentication method')?.props?.['model-value']).toBe(
    'core.api_key',
  )
  expect(ui.panelNodes().some((node) => componentName(node) === 'PluginContractEditor')).toBe(false)
  expect(ui.action('API Key')).toBeUndefined()
  expect(ui.panelNodes().find((node) => node.props?.placeholder === 'OPENAI_API_KEY')).toBeUndefined()

  const apiKeyInput = () => ui.panelNodes().find((node) => node.props?.placeholder === 'Paste your API key')!
  expect(apiKeyInput().props?.type).toBe('password')

  ui.rename('deepseek')
  apiKeyInput().props!['onUpdate:modelValue']('sk-live-secret')
  await ui.saveBar()!.props!.onSave()

  expect(authStarts).toEqual([
    {
      method_id: 'core.api_key',
      flow_id: 'api_key',
      config: {},
      form_values: { api_key: 'sk-live-secret' },
      target_provider_id: 'deepseek',
      staged: true,
    },
  ])
  expect(ui.saved[0].draft.auth).toEqual({
    method: 'core.api_key',
    credential_id: 'cred_api_1',
    credential_summary: apiKeySummary,
    config: {},
  })
  // After reload, shows configured status card instead of an empty API key input.
  expect(
    ui.panelNodes().some((node) => typeof node.children === 'string' && node.children.trim() === 'API key configured'),
  ).toBe(true)
  expect(ui.panelNodes().find((node) => node.props?.placeholder === 'Paste your API key')).toBeUndefined()
  expect(ui.action('Replace API key')).toBeDefined()
})

test('listDraftModels auto-stages a newly typed API key before discovering models and reuses it on save', async () => {
  let authStartCount = 0
  const listedDrafts: ProviderConfigDraft[] = []
  const ui = await openStudio([], {
    methods: [coreNoneMethod, coreApiKeyMethod],
    auth: (request) => {
      authStartCount += 1
      expect(request.form_values).toEqual({ api_key: 'sk-discover' })
      return Response.json({
        flow_id: 'flow_discover',
        method_id: 'core.api_key',
        step: { kind: 'completed', credential_id: 'cred_staged', summary: apiKeySummary },
        credential: {
          credential_id: 'cred_staged',
          method_id: 'core.api_key',
          state: { state: 'staged', expires_at_ms: 999999 },
          summary: apiKeySummary,
          created_at_ms: 1000,
          updated_at_ms: 1000,
          refresh_supported: false,
        },
      })
    },
    list: (draft) => {
      listedDrafts.push(draft)
      return Response.json({
        provider_id: draft.provider_id,
        adapters: [{ adapter_id: 'openai_responses', enabled: true, models: [{ id: 'gpt-5' }] }],
      })
    },
  })

  await ui.action('New provider').props!.onClick()
  ui.rename('openai')
  ui.panelNodes()
    .find((node) => node.props?.placeholder === 'Paste your API key')!
    .props!['onUpdate:modelValue']('sk-discover')
  // Enable openai_responses adapter via its checkbox.
  const adapterCheckbox = nodes(ui.row('openai_responses')).find(
    (node) => node.type === 'input' && node.props?.type === 'checkbox',
  )!
  adapterCheckbox.props!.onChange()

  await ui.action('List provider models').props!.onClick()
  expect(authStartCount).toBe(1)
  expect(listedDrafts).toHaveLength(1)
  expect(listedDrafts[0].auth.credential_id).toBe('cred_staged')
  expect(
    ui
      .panelNodes()
      .some((node) => typeof node.children === 'string' && node.children.trim() === 'API key ready to save'),
  ).toBe(true)

  await ui.saveBar()!.props!.onSave()
  expect(authStartCount).toBe(1)
  expect(ui.saved[0].draft.auth.credential_id).toBe('cred_staged')
})

test('switching between API Key and Environment variable detaches vault key, warns on raw secrets, and trims env var', async () => {
  const configured = provider('openai', coreApiKeyMethod, {})
  configured.draft.auth = {
    method: 'core.api_key',
    credential_id: 'cred_existing',
    credential_summary: apiKeySummary,
    config: {},
  }
  const ui = await openStudio([configured], {
    methods: [coreNoneMethod, coreApiKeyMethod],
    save: (draft) => {
      configured.draft.auth = draft.auth
      return Response.json({ kind: 'provider_draft_saved', provider_id: draft.provider_id })
    },
  })
  const hasText = (text: string) =>
    ui.panelNodes().some((node) => typeof node.children === 'string' && node.children.trim() === text)
  const tab = (label: string) =>
    ui
      .panelNodes()
      .find(
        (node) =>
          componentName(node) === 'SegmentedButton' &&
          children(node).some((child) => typeof child.children === 'string' && child.children.trim() === label),
      )!

  expect(hasText('API key configured')).toBe(true)
  expect(ui.panelNodes().find((node) => node.props?.placeholder === 'OPENAI_API_KEY')).toBeUndefined()

  // Switch to Environment variable tab -> directly shows monospace input, detaches vault credential.
  tab('Environment variable').props!.onClick()
  const envInput = () => ui.panelNodes().find((node) => node.props?.placeholder === 'OPENAI_API_KEY')!
  expect(envInput()).toBeDefined()
  expect(hasText('API key configured')).toBe(false)

  // Pasting a raw key triggers the helpful warning.
  envInput().props!['onUpdate:modelValue']('sk-pasted-secret')
  expect(
    ui
      .panelNodes()
      .some((node) => node.props?.role === 'status' && String(node.children).includes('Switch to API Key')),
  ).toBe(true)

  // Switching back to API Key before saving restores the stashed vault credential.
  tab('API Key').props!.onClick()
  expect(hasText('API key configured')).toBe(true)

  // Switch back to Environment variable, enter a valid name with spaces, and save.
  tab('Environment variable').props!.onClick()
  envInput().props!['onUpdate:modelValue']('  DEEPSEEK_API_KEY  ')
  expect(
    ui
      .panelNodes()
      .some((node) => node.props?.role === 'status' && String(node.children).includes('Switch to API Key')),
  ).toBe(false)

  await ui.saveBar()!.props!.onSave()
  expect(ui.saved[0].draft.auth).toEqual({
    method: 'core.api_key',
    credential_id: null,
    credential_summary: null,
    config: { env_var: 'DEEPSEEK_API_KEY' },
  })
})

test('replacing an existing API key keeps the typed key on staging failure and succeeds on retry', async () => {
  const configured = provider('openai', coreApiKeyMethod, {})
  configured.draft.auth = {
    method: 'core.api_key',
    credential_id: 'cred_old',
    credential_summary: apiKeySummary,
    config: {},
  }
  let attempt = 0
  const ui = await openStudio([configured], {
    methods: [coreNoneMethod, coreApiKeyMethod],
    auth: () => {
      attempt += 1
      if (attempt === 1) {
        return Response.json({
          flow_id: 'flow_fail',
          method_id: 'core.api_key',
          step: { kind: 'failed', message: 'Vault is temporarily unavailable', retryable: true },
        })
      }
      return Response.json({
        flow_id: 'flow_ok',
        method_id: 'core.api_key',
        step: { kind: 'completed', credential_id: 'cred_new', summary: apiKeySummary },
      })
    },
    save: (draft) => {
      configured.draft.auth = draft.auth
      return Response.json({
        kind: 'provider_draft_saved',
        provider_id: draft.provider_id,
        promoted_credential_id: 'cred_new',
      })
    },
  })

  ui.action('Replace API key').props!.onClick()
  const keyInput = () => ui.panelNodes().find((node) => node.props?.placeholder === 'Paste your API key')!
  keyInput().props!['onUpdate:modelValue']('sk-replacement')
  expect(ui.saveBar()?.props?.dirty).toBe(true)

  // First save fails during staging -> provider is NOT saved and input keeps the typed key.
  await ui.saveBar()!.props!.onSave()
  expect(ui.saved).toHaveLength(0)
  expect(keyInput().props?.['model-value']).toBe('sk-replacement')

  // Second save succeeds and updates the provider to the new credential.
  await ui.saveBar()!.props!.onSave()
  expect(ui.saved).toHaveLength(1)
  expect(ui.saved[0].draft.auth.credential_id).toBe('cred_new')
})

test('built-in non-API-key auth uses verb button labels and collapses login form behind Re-authenticate when connected', async () => {
  const awsMethod: authStudio.AuthMethodDescriptor = {
    ...gatewayMethod,
    id: 'builtin.aws_sigv4',
    display_name: 'AWS Signature Version 4',
    description: 'Sign Amazon Bedrock requests using static credentials or the AWS credential chain.',
    owner_plugin: null,
    compatible_protocols: ['amazon_bedrock'],
    config_schema: authContract('AWS settings', [
      { id: 'region', path: '/region', title: 'AWS region', kind: 'text', default: 'us-east-1' },
    ]),
    login_flows: [
      {
        id: 'static_keys',
        label: 'AWS Static Credentials',
        kind: 'form',
        input_schema: authContract('AWS credentials', [
          { id: 'access_key_id', path: '/access_key_id', title: 'Access key ID', kind: 'text', required: true },
        ]),
      },
    ],
  }
  const configured = provider('bedrock', awsMethod, {})
  const ui = await openStudio([configured], {
    methods: [awsMethod],
    auth: () =>
      Response.json({
        flow_id: 'flow_aws',
        method_id: awsMethod.id,
        step: {
          kind: 'completed',
          credential_id: 'cred_aws',
          summary: { ...apiKeySummary, kind_label: 'AWS Static Credentials' },
        },
      }),
  })

  expect(ui.action('Save AWS credentials')).toBeDefined()
  expect(ui.action('AWS Static Credentials')).toBeUndefined()
  await ui.action('Save AWS credentials').props!.onClick()

  // Once connected, the login form collapses behind a Re-authenticate button.
  expect(ui.action('Save AWS credentials')).toBeUndefined()
  expect(ui.action('Re-authenticate')).toBeDefined()

  ui.action('Re-authenticate').props!.onClick()
  expect(ui.action('Save AWS credentials')).toBeDefined()
})
