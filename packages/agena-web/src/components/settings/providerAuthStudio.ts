import { clonePluginJson, type PluginSettingsContract, type PluginSettingsNode } from '@/lib/pluginOperations'

export const providerAuthPath = '/api/v1/provider-auth'

export type AuthValues = Record<string, unknown>

export interface ProviderProtocolPaths {
  openai: string
  anthropic: string
  gemini: string
}

export interface AdapterDialectPatch {
  default_base_url?: string | null
  lock_base_url?: boolean | null
  default_protocol_paths?: ProviderProtocolPaths | null
  default_models_url?: string | null
  capability_family?: string | null
  openai_responses_backend?: string | null
  openai_profile?: string | null
  anthropic_profile?: string | null
  gateway_driver?: string | null
  request_rules?: Record<string, unknown>
}

export interface AuthFlowDescriptor {
  id: string
  label: string
  description?: string | null
  kind: 'form' | 'oauth_browser' | 'oauth_device' | 'external_probe'
  input_schema?: PluginSettingsContract | null
}

export interface AuthMethodDescriptor {
  id: string
  display_name: string
  description: string
  owner_plugin: string | null
  requires_credential: boolean
  config_schema: PluginSettingsContract
  login_flows: AuthFlowDescriptor[]
  compatible_protocols: string[]
  supports_request_signing: boolean
  supports_model_discovery: boolean
  supports_refresh: boolean
  dialect?: AdapterDialectPatch | null
  allowed_auth_origins: string[]
  allowed_endpoint_hosts: string[]
}

export interface CredentialSummary {
  kind_label: string
  account_label: string | null
  account_id: string | null
  enterprise_host: string | null
  expires_at_ms: number | null
  detail: string | null
}

export interface ProviderAuthCredentialResource {
  credential_id: string
  method_id: string
  owner_plugin?: string
  state: { state: 'active' } | { state: 'staged'; expires_at_ms: number }
  summary: CredentialSummary
  bound_providers?: string[]
  refresh_supported: boolean
  created_at_ms: number
  updated_at_ms: number
}

type BrowserStep = {
  kind: 'open_browser'
  authorize_url: string
  state: string
  callback_mode: 'loopback' | 'manual_paste'
  callback_port_hint?: number | null
  instructions?: string | null
}

type DeviceCodeStep = {
  kind: 'show_device_code'
  verification_uri: string
  verification_uri_complete?: string | null
  user_code: string
  interval_secs: number
  expires_in_secs: number
}

export type CompletedAuthStep = { kind: 'completed'; credential_id: string; summary: CredentialSummary }

export type PublicAuthFlowStep =
  | { kind: 'prompt_form'; title: string; description?: string | null; schema: PluginSettingsContract }
  | BrowserStep
  | DeviceCodeStep
  | { kind: 'pending'; interval_secs?: number | null; message?: string | null }
  | CompletedAuthStep
  | { kind: 'failed'; message: string; retryable: boolean }

export interface AuthFlowStartRequest {
  method_id: string
  flow_id: string
  config: AuthValues
  form_values: AuthValues
  redirect_uri?: string
  target_provider_id?: string
  staged: boolean
}

export interface AuthFlowContinueRequest {
  form_values?: AuthValues
  callback_url?: string
  code?: string
  state?: string
  poll?: boolean
}

export interface AuthFlowResponse {
  flow_id: string
  method_id: string
  step: PublicAuthFlowStep
  credential?: ProviderAuthCredentialResource
}

export function providerCredentialPath(id: string): string {
  return `${providerAuthPath}/credentials/${encodeURIComponent(id)}`
}

// Keep the empty compatibility list in sync with AuthMethodDescriptor::supports_protocol.
const standardProtocols = [
  'openai_responses',
  'openai_chat_completions',
  'anthropic',
  'gemini',
  'gemini_interactions',
  'ollama',
]

export function compatibleAdapterIds(method: AuthMethodDescriptor | undefined): string[] {
  if (!method) return []
  return [...new Set(method.compatible_protocols.length ? method.compatible_protocols : standardProtocols)]
}

function record(value: unknown): AuthValues {
  return value && typeof value === 'object' && !Array.isArray(value) ? (value as AuthValues) : {}
}

function fieldDefaults(fields: PluginSettingsNode[] = []): AuthValues {
  return Object.fromEntries(
    fields
      .filter((field) => field.required || field.default !== undefined)
      .map((field) => [field.id, defaultValue(field)]),
  )
}

function defaultValue(node: PluginSettingsNode): unknown {
  if (node.kind === 'object') return { ...fieldDefaults(node.fields), ...record(node.default) }
  if (node.default !== undefined) return node.default
  switch (node.kind) {
    case 'tagged_variant': {
      const variant = node.variants?.[0]
      return variant && node.discriminator
        ? { ...fieldDefaults(variant.fields), [node.discriminator]: variant.tag }
        : {}
    }
    case 'list':
    case 'multi_choice':
      return []
    case 'record':
      return {}
    case 'choice':
      return node.options?.[0]?.value ?? null
    case 'boolean':
      return false
    case 'integer':
    case 'number':
      return 0
    case 'json':
      return null
    default:
      return ''
  }
}

function formFields(fields: PluginSettingsNode[] | undefined, value: AuthValues): AuthValues {
  return Object.fromEntries(
    (fields ?? [])
      .filter((field) => Object.hasOwn(value, field.id))
      .map((field) => [field.id, formValue(field, value[field.id])]),
  )
}

function formValue(node: PluginSettingsNode, value: unknown): unknown {
  switch (node.kind) {
    case 'object':
      return formFields(node.fields, record(value))
    case 'tagged_variant': {
      const source = record(value)
      if (!node.discriminator) return source
      const tag = source[node.discriminator]
      const variant = node.variants?.find((candidate) => JSON.stringify(candidate.tag) === JSON.stringify(tag))
      return variant ? { ...formFields(variant.fields, source), [node.discriminator]: tag } : source
    }
    case 'list': {
      const child = node.item
      return child && Array.isArray(value) ? value.map((item) => formValue(child, item)) : value
    }
    case 'record': {
      const child = node.value
      return child
        ? Object.fromEntries(Object.entries(record(value)).map(([key, item]) => [key, formValue(child, item)]))
        : value
    }
    case 'boolean':
      if (typeof value !== 'string') return value
      if (['true', 'on', 'yes', '1'].includes(value.toLowerCase())) return true
      if (['false', 'off', 'no', '0'].includes(value.toLowerCase())) return false
      return value
    case 'integer':
    case 'number': {
      if (typeof value !== 'string' || !value.trim()) return value
      const number = Number(value)
      return (node.kind === 'integer' ? Number.isSafeInteger(number) : Number.isFinite(number)) ? number : value
    }
    default:
      return value
  }
}

export function settingsFormValues(schema: PluginSettingsContract, value: unknown): AuthValues {
  return record(formValue(schema.root, value))
}

export function settingsFormDefaults(schema: PluginSettingsContract): AuthValues {
  return clonePluginJson(settingsFormValues(schema, defaultValue(schema.root)))
}

// Public draft configuration has the same reserved keys as the Rust wire contract.
// Credential material belongs in flow form_values, whose schema is kept intact.
const privateConfigKeys = new Set([
  'inline_api_key',
  'api_key',
  'access_key_id',
  'secret_access_key',
  'session_token',
  'access_token',
  'refresh_token',
  'id_token',
  'client_secret',
  'clientsecret',
  'password',
  'secret',
  'token',
  'private_key',
  'authorization',
  'authorization_code',
  'bearer_token',
  'oauth_token',
  'device_code',
  'code_verifier',
  'pkce',
  'pkce_verifier',
  'pkce_state',
  'flow_state',
  'credential_payload',
])

function privateKey(key: string): boolean {
  return privateConfigKeys.has(
    key
      .replace(/([A-Z])([A-Z][a-z])/g, '$1_$2')
      .replace(/([a-z0-9])([A-Z])/g, '$1_$2')
      .replace(/[-_.\p{White_Space}]+/gu, '_')
      .replace(/^_|_$/g, '')
      .replace(/[A-Z]/g, (letter) => letter.toLowerCase()),
  )
}

function scrubPrivateKeys(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(scrubPrivateKeys)
  if (!value || typeof value !== 'object') return value
  return Object.fromEntries(
    Object.entries(value)
      .filter(([key]) => !privateKey(key))
      .map(([key, item]) => [key, scrubPrivateKeys(item)]),
  )
}

function publicConfigNode(node: PluginSettingsNode): PluginSettingsNode | null {
  if (node.sensitive || node.secret || privateKey(node.id) || (node.discriminator && privateKey(node.discriminator)))
    return null
  const fields = (nodes: PluginSettingsNode[] = []) => nodes.map(publicConfigNode).filter((field) => field !== null)
  const next = { ...node }
  if (node.fields) next.fields = fields(node.fields)
  if (node.variants) next.variants = node.variants.map((variant) => ({ ...variant, fields: fields(variant.fields) }))
  if (node.item) {
    const item = publicConfigNode(node.item)
    if (!item) return null
    next.item = item
  }
  if (node.value) {
    const value = publicConfigNode(node.value)
    if (!value) return null
    next.value = value
  }
  if (node.default !== undefined) next.default = formValue(next, scrubPrivateKeys(node.default))
  return next
}

export function publicAuthConfigSchema(schema: PluginSettingsContract): PluginSettingsContract | null {
  const root = publicConfigNode(schema.root)
  return root ? { ...schema, root } : null
}

export function publicAuthConfig(value: unknown, schema?: PluginSettingsContract | null): AuthValues {
  if (schema === null) return {}
  const safeValue = scrubPrivateKeys(value)
  return schema ? settingsFormValues(schema, safeValue) : record(safeValue)
}

export interface AuthFlowState {
  id: string
  methodId: string
  stepNumber: number
  step: PublicAuthFlowStep
  browser: BrowserStep | null
  device: DeviceCodeStep | null
  pollAt: number | null
  intervalMs: number
  expiresAt: number | null
}

export function advanceAuthFlow(
  previous: AuthFlowState | null,
  response: AuthFlowResponse,
  now: number,
): AuthFlowState {
  const { step } = response
  const prior = previous?.id === response.flow_id && previous.methodId === response.method_id ? previous : null
  const browser =
    step.kind === 'open_browser'
      ? step
      : step.kind === 'pending' && prior?.browser?.callback_mode === 'loopback'
        ? prior.browser
        : null
  const device = step.kind === 'show_device_code' ? step : step.kind === 'pending' ? (prior?.device ?? null) : null
  const interval = step.kind === 'show_device_code' || step.kind === 'pending' ? step.interval_secs : null
  const intervalMs = interval == null ? (prior?.intervalMs ?? 2000) : Math.max(1, interval) * 1000
  const poll = Boolean(device || step.kind === 'pending' || browser?.callback_mode === 'loopback')
  let expiresAt = device ? (prior?.expiresAt ?? null) : null
  if (step.kind === 'show_device_code') {
    const deadline = now + step.expires_in_secs * 1000
    expiresAt =
      step.user_code === prior?.device?.user_code && expiresAt !== null ? Math.min(deadline, expiresAt) : deadline
  }
  return {
    id: response.flow_id,
    methodId: response.method_id,
    stepNumber: (prior?.stepNumber ?? 0) + 1,
    step,
    browser,
    device,
    pollAt: poll ? now + intervalMs : null,
    intervalMs,
    expiresAt,
  }
}

export function authFlowIsActive(flow: AuthFlowState | null): boolean {
  return flow !== null && flow.step.kind !== 'completed' && flow.step.kind !== 'failed'
}

export function nextAuthPoll(flow: AuthFlowState, retryAt: number) {
  if (flow.pollAt === null) return null
  const at = Math.max(flow.pollAt, retryAt)
  return flow.expiresAt !== null && flow.expiresAt <= at ? { at: flow.expiresAt, expire: true } : { at, expire: false }
}

export function browserAuthContinuation(step: BrowserStep, input: string): AuthFlowContinueRequest | null {
  const value = input.trim()
  if (!value) return null
  return URL.canParse(value) ? { callback_url: value } : { code: value, state: step.state }
}

export function authLink(value: string | null | undefined): string | undefined {
  if (!value || !URL.canParse(value)) return undefined
  const url = new URL(value)
  return (url.protocol === 'https:' || url.protocol === 'http:') && !url.username && !url.password
    ? url.href
    : undefined
}
