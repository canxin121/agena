import { expect, test } from 'bun:test'
import { effectScope, ref } from 'vue'
import type { PluginSettingsContract, PluginSettingsNode } from '../src/lib/pluginOperations'
import {
  advanceAuthFlow,
  authFlowIsActive,
  authLink,
  browserAuthContinuation,
  compatibleAdapterIds,
  nextAuthPoll,
  publicAuthConfig,
  publicAuthConfigSchema,
  settingsFormDefaults,
  settingsFormValues,
  type AuthFlowResponse,
  type AuthMethodDescriptor,
  type CredentialSummary,
  type PublicAuthFlowStep,
} from '../src/components/settings/providerAuthStudio'
import { useProviderAuthFlow } from '../src/components/settings/useProviderAuthFlow'

function field(
  id: string,
  kind: PluginSettingsNode['kind'],
  properties: Partial<PluginSettingsNode> = {},
): PluginSettingsNode {
  return { id, path: `/${id}`, title: id, kind, ...properties }
}

function contract(fields: PluginSettingsNode[], defaults: Record<string, unknown> = {}): PluginSettingsContract {
  return { version: 1, root: field('root', 'object', { path: '', required: true, fields, default: defaults }) }
}

const method: AuthMethodDescriptor = {
  id: 'example.managed_gateway',
  display_name: 'Managed Gateway',
  description: 'Sign in to a managed gateway.',
  owner_plugin: 'example.gateway',
  requires_credential: true,
  config_schema: contract([]),
  login_flows: [{ id: 'gateway-login', label: 'Connect', kind: 'external_probe' }],
  compatible_protocols: ['example_protocol', 'anthropic', 'example_protocol'],
  supports_request_signing: true,
  supports_model_discovery: true,
  supports_refresh: true,
  allowed_auth_origins: ['https://login.example.test'],
  allowed_endpoint_hosts: ['api.example.test'],
}

const summary: CredentialSummary = {
  kind_label: 'Managed Gateway',
  account_label: 'Example account',
  account_id: 'example',
  enterprise_host: null,
  expires_at_ms: null,
  detail: null,
}

test('adapter compatibility comes from the descriptor, including plugin-defined protocols', () => {
  expect(compatibleAdapterIds(method)).toEqual(['example_protocol', 'anthropic'])
  expect(compatibleAdapterIds({ ...method, compatible_protocols: [] })).toEqual([
    'openai_responses',
    'openai_chat_completions',
    'anthropic',
    'gemini',
    'gemini_interactions',
    'ollama',
  ])
  expect(compatibleAdapterIds(undefined)).toEqual([])
})

test('nested settings use contract defaults and keep typed choices, lists, records, and variants', () => {
  const schema = contract(
    [
      field('tenant', 'text', { required: true }),
      field('limits', 'object', { required: true, fields: [field('retries', 'integer', { default: 3 })] }),
      field('locations', 'list', { item: field('location', 'text'), default: ['east'] }),
      field('weights', 'record', { value: field('weight', 'number') }),
      field('scopes', 'multi_choice', {
        default: [1],
        options: [
          { id: 'read', title: 'Read', value: 1 },
          { id: 'write', title: 'Write', value: 2 },
        ],
      }),
      field('source', 'tagged_variant', {
        discriminator: 'type',
        required: true,
        variants: [
          { id: 'managed', title: 'Managed', tag: 'managed', fields: [field('enabled', 'boolean', { default: true })] },
          { id: 'custom', title: 'Custom', tag: 'custom', fields: [field('url', 'url', { required: true })] },
        ],
      }),
    ],
    { tenant: 'operations' },
  )

  expect(settingsFormDefaults(schema)).toEqual({
    tenant: 'operations',
    limits: { retries: 3 },
    locations: ['east'],
    scopes: [1],
    source: { type: 'managed', enabled: true },
  })
  expect(
    settingsFormValues(schema, {
      tenant: 'engineering',
      limits: { retries: '0' },
      locations: ['west'],
      weights: { west: '0.5' },
      scopes: [2],
      source: { type: 'managed', enabled: 'false', url: 'https://stale.example.test' },
    }),
  ).toEqual({
    tenant: 'engineering',
    limits: { retries: 0 },
    locations: ['west'],
    weights: { west: 0.5 },
    scopes: [2],
    source: { type: 'managed', enabled: false },
  })
})

test('public config prunes secret form fields and deeply nested credential keys', () => {
  const schema = contract([
    field('tenant', 'text', { default: 'example' }),
    field('private_note', 'text', { sensitive: true, default: 'private' }),
    field('secret_ref', 'secret_reference', { secret: true }),
    field('accessToken', 'text', { default: 'private' }),
    field('options', 'json', { max_bytes: 1000, max_depth: 5, default: [{ region: 'east', flow_state: 'private' }] }),
    field('rules', 'list', {
      item: field('rule', 'object', { fields: [field('label', 'text'), field('key', 'text', { sensitive: true })] }),
    }),
  ])
  const publicSchema = publicAuthConfigSchema(schema)!
  expect(publicSchema.root.fields?.map(({ id }) => id)).toEqual(['tenant', 'options', 'rules'])
  expect(settingsFormDefaults(publicSchema)).toEqual({ tenant: 'example', options: [{ region: 'east' }] })
  expect(
    publicAuthConfig(
      {
        tenant: 'example',
        private_note: 'private',
        secret_ref: 'private',
        accessToken: 'private',
        options: [{ region: 'west', 'REFRESH-TOKEN': 'private', device_code: 'private' }],
        rules: [{ label: 'team', key: 'private' }],
      },
      publicSchema,
    ),
  ).toEqual({ tenant: 'example', options: [{ region: 'west' }], rules: [{ label: 'team' }] })
  expect(settingsFormValues(schema, { accessToken: 'one-time input', private_note: 'flow only' })).toEqual({
    accessToken: 'one-time input',
    private_note: 'flow only',
  })
})

test('public auth config scrubs camelCase, acronym, and separator spellings', () => {
  const publicConfig = { apiKeyEnv: 'PROVIDER_API_KEY', region: 'west' }
  const input = {
    apiKey: 'private',
    APIKey: 'private',
    accessToken: 'private',
    credentialPayload: 'private',
    flowState: 'private',
    ' \t__API.\u0085__Key-- ': 'private',
    ...publicConfig,
  }
  const schema = contract(Object.keys(input).map((key) => field(key, 'text')), input)
  const publicSchema = publicAuthConfigSchema(schema)!

  expect(publicSchema.root.fields?.map(({ id }) => id)).toEqual(['apiKeyEnv', 'region'])
  expect(settingsFormDefaults(publicSchema)).toEqual(publicConfig)
  expect(publicAuthConfig(input)).toEqual(publicConfig)
  expect(publicAuthConfig(input, publicSchema)).toEqual(publicConfig)
})

const flowId = 'flow-423'
const response = (step: PublicAuthFlowStep): AuthFlowResponse => ({ flow_id: flowId, method_id: method.id, step })
const deviceStep = {
  kind: 'show_device_code',
  verification_uri: 'https://login.example.test/activate',
  verification_uri_complete: 'https://login.example.test/activate?user_code=TEST-4321',
  user_code: 'TEST-4321',
  interval_secs: 1,
  expires_in_secs: 90,
} as const

test('flow transitions preserve the server session and the device deadline through pending steps', () => {
  const browser = {
    kind: 'open_browser',
    callback_mode: 'manual_paste',
    state: 'callback-state',
    authorize_url: 'https://login.example.test/authorize',
  } as const
  let flow = advanceAuthFlow(
    null,
    response({ kind: 'prompt_form', title: 'Choose a tenant', schema: method.config_schema }),
    1000,
  )
  expect(authFlowIsActive(flow)).toBe(true)
  expect(nextAuthPoll(flow, 0)).toBeNull()

  flow = advanceAuthFlow(flow, response(browser), 2000)
  expect(flow.browser).toEqual(browser)
  expect(nextAuthPoll(flow, 0)).toBeNull()
  expect(browserAuthContinuation(browser, ' https://callback.example.test/?code=one&state=callback-state ')).toEqual({
    callback_url: 'https://callback.example.test/?code=one&state=callback-state',
  })
  expect(browserAuthContinuation(browser, 'one')).toEqual({ code: 'one', state: 'callback-state' })
  expect(authLink('javascript:alert(1)')).toBeUndefined()

  flow = advanceAuthFlow(flow, response(deviceStep), 3000)
  expect(nextAuthPoll(flow, 0)).toEqual({ at: 4000, expire: false })
  flow = advanceAuthFlow(flow, response({ kind: 'pending', message: 'Approve the login.', interval_secs: 4 }), 4000)
  expect(flow).toMatchObject({ id: flowId, device: deviceStep, browser: null, expiresAt: 93000 })
  expect(nextAuthPoll(flow, 0)).toEqual({ at: 8000, expire: false })
  flow = advanceAuthFlow(flow, response({ kind: 'pending' }), 8000)
  expect(nextAuthPoll(flow, 0)).toEqual({ at: 12000, expire: false })
  expect(nextAuthPoll(flow, 95000)).toEqual({ at: 93000, expire: true })

  flow = advanceAuthFlow(flow, response({ kind: 'completed', credential_id: 'cred_gateway', summary }), 12000)
  expect(flow).toMatchObject({ device: null, step: { credential_id: 'cred_gateway', summary } })
  expect(authFlowIsActive(flow)).toBe(false)
  expect(nextAuthPoll(flow, 0)).toBeNull()
})

test('loopback browser flows keep the authorize link while polling and stop on failure', () => {
  const browser = {
    kind: 'open_browser',
    callback_mode: 'loopback',
    state: 'callback-state',
    authorize_url: 'https://login.example.test/authorize',
    callback_port_hint: 8765,
  } as const
  let flow = advanceAuthFlow(null, response(browser), 0)
  expect(nextAuthPoll(flow, 0)).toEqual({ at: 2000, expire: false })
  flow = advanceAuthFlow(flow, response({ kind: 'pending' }), 2000)
  expect(flow.browser).toEqual(browser)
  flow = advanceAuthFlow(flow, response({ kind: 'failed', retryable: true, message: 'Try again.' }), 4000)
  expect(flow.step).toEqual({ kind: 'failed', retryable: true, message: 'Try again.' })
  expect(authFlowIsActive(flow)).toBe(false)
  expect(nextAuthPoll(flow, 0)).toBeNull()
})

test('a device flow sends poll continuations and completes with the vault credential ID', async () => {
  const originalFetch = globalThis.fetch
  const scope = effectScope()
  const visible = ref(false)
  const requests: unknown[] = []
  const completed = Promise.withResolvers<unknown>()
  const flow = scope.run(() => useProviderAuthFlow({ visible, onCompleted: (...result) => completed.resolve(result) }))!
  globalThis.fetch = (async (input, init) => {
    const path = new URL(String(input), 'https://agena.test').pathname
    const body = JSON.parse(String(init?.body))
    requests.push({ path, method: init?.method, body })
    if (path === '/api/v1/provider-auth/flows/start') return Response.json(response(deviceStep))
    if (path === `/api/v1/provider-auth/flows/${flowId}/continue` && requests.length === 2) {
      return Response.json(response({ kind: 'pending', message: 'Still waiting.' }))
    }
    if (path === `/api/v1/provider-auth/flows/${flowId}/continue` && requests.length === 3) {
      return Response.json(response({ kind: 'completed', credential_id: 'cred_gateway', summary }))
    }
    throw new Error(`Unexpected auth request to ${path}`)
  }) as typeof fetch
  try {
    const start = { method_id: method.id, flow_id: 'gateway-login', config: {}, form_values: {}, staged: true }
    await flow.start(start)
    expect(requests).toEqual([{ path: '/api/v1/provider-auth/flows/start', method: 'POST', body: start }])
    expect(flow.flow.value?.device?.user_code).toBe('TEST-4321')
    visible.value = true
    const poll = { path: `/api/v1/provider-auth/flows/${flowId}/continue`, method: 'POST', body: { poll: true } }
    expect(await completed.promise).toEqual([
      method.id,
      { kind: 'completed', credential_id: 'cred_gateway', summary },
      undefined,
    ])
    expect(requests.slice(1)).toEqual([poll, poll])
    expect(flow.active.value).toBe(false)
  } finally {
    scope.stop()
    globalThis.fetch = originalFetch
  }
}, 7000)

test('leaving during auth startup cancels a late flow without applying it to the new editor', async () => {
  const originalFetch = globalThis.fetch
  const scope = effectScope()
  const started = Promise.withResolvers<Response>()
  const completed: unknown[] = []
  const requests: unknown[] = []
  const flow = scope.run(() =>
    useProviderAuthFlow({ visible: ref(true), onCompleted: (...result) => completed.push(result) }),
  )!
  globalThis.fetch = (async (input, init) => {
    const path = new URL(String(input), 'https://agena.test').pathname
    requests.push([init?.method, path])
    if (path === '/api/v1/provider-auth/flows/start') return started.promise
    if (path === `/api/v1/provider-auth/flows/${flowId}` && init?.method === 'DELETE')
      return Response.json({ cancelled: true })
    throw new Error(`Unexpected auth request to ${path}`)
  }) as typeof fetch
  try {
    const inFlight = flow.start({
      method_id: method.id,
      flow_id: 'gateway-login',
      config: {},
      form_values: {},
      staged: true,
    })
    await flow.reset()
    started.resolve(Response.json(response(deviceStep)))
    await inFlight
    expect(requests).toEqual([
      ['POST', '/api/v1/provider-auth/flows/start'],
      ['DELETE', `/api/v1/provider-auth/flows/${flowId}`],
    ])
    expect(flow.flow.value).toBeNull()
    expect(completed).toEqual([])
  } finally {
    scope.stop()
    globalThis.fetch = originalFetch
  }
})
