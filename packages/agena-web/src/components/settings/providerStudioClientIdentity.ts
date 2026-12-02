import { settingsText as st } from '@/i18n/settingsText'
import { ApiError, apiErrorBodyRecord } from '@/lib/api'

export type ClientIdentityProfile = 'agena' | 'codex' | 'claude_code' | 'gemini_cli'

export interface ProviderConfiguredAdapterIdentity {
  client_identity?: ClientIdentityProfile
  user_agent?: string
  effective_client_identity: ClientIdentityProfile
  supported_client_identities: ClientIdentityProfile[]
  has_extra_user_agent_header: boolean
}

export type ProviderDraftAdapterIdentityEdit =
  | { mode: 'default' }
  | { mode: 'preset'; profile: ClientIdentityProfile }
  | { mode: 'custom'; user_agent: string }

interface AdapterIdentityOption {
  value: ClientIdentityProfile | 'default' | 'custom'
  label: string
  disabled?: boolean
}

export interface ProviderAdapterValidation {
  code: string
  field: string
  adapter_id: string
  message: string
}

const httpAdapterPresets = new Map<string, readonly ClientIdentityProfile[]>([
  ['openai_responses', ['agena', 'codex']],
  ['openai_chat_completions', ['agena', 'codex']],
  ['anthropic', ['agena', 'claude_code']],
  ['gemini', ['agena', 'gemini_cli']],
  ['gemini_interactions', ['agena']],
])

const profileNames: Record<ClientIdentityProfile, string> = {
  agena: 'Agena',
  codex: 'Codex',
  claude_code: 'Claude Code',
  gemini_cli: 'Gemini CLI',
}

export function configuredAdapterIdentityEdit(
  configured: ProviderConfiguredAdapterIdentity | undefined,
): ProviderDraftAdapterIdentityEdit {
  if (typeof configured?.user_agent === 'string') return { mode: 'custom', user_agent: configured.user_agent }
  if (configured?.client_identity) return { mode: 'preset', profile: configured.client_identity }
  return { mode: 'default' }
}

export function adapterClientIdentityView(
  adapterId: string,
  authSubtype: string,
  configured?: ProviderConfiguredAdapterIdentity,
  edit?: ProviderDraftAdapterIdentityEdit,
) {
  const fallback = httpAdapterPresets.get(adapterId)
  if (!fallback) return null

  let supported = configured?.supported_client_identities ?? fallback
  if (adapterId === 'openai_responses' && authSubtype === 'openai_chatgpt') supported = ['codex']
  if (adapterId === 'openai_chat_completions' && authSubtype === 'google_adc') {
    supported = ['agena', 'codex', 'gemini_cli']
  }
  // The server projects presets in route-default order.
  const defaultProfile = supported[0] ?? fallback[0]
  const selection = edit ?? configuredAdapterIdentityEdit(configured)
  const value = selection.mode === 'preset' ? selection.profile : selection.mode
  const defaultLabel = st('{identity} (default)', { identity: profileNames[defaultProfile] })
  const customLabel = st('Custom User-Agent')
  const presetLabels: Record<ClientIdentityProfile, string> = {
    agena: profileNames.agena,
    codex: st('Codex CLI compatibility'),
    claude_code: st('Claude Code compatibility'),
    gemini_cli: st('Gemini CLI compatibility'),
  }
  const options: AdapterIdentityOption[] = [
    { value: 'default', label: defaultLabel },
    ...supported.map((profile) => ({ value: profile, label: presetLabels[profile] })),
  ]
  if (selection.mode === 'preset' && !supported.includes(selection.profile)) {
    options.push({ value: selection.profile, label: presetLabels[selection.profile], disabled: true })
  }
  options.push({ value: 'custom', label: customLabel })

  let effective = defaultProfile
  if (edit?.mode === 'preset') effective = edit.profile
  else if (
    configured &&
    !edit &&
    (configured.client_identity || configured.supported_client_identities[0] === defaultProfile)
  ) {
    effective = configured.effective_client_identity
  }
  const effectiveLabel =
    selection.mode === 'custom'
      ? customLabel
      : selection.mode === 'default' && effective === defaultProfile
        ? defaultLabel
        : profileNames[effective]

  return {
    value,
    options,
    effectiveLabel,
    userAgent: selection.mode === 'custom' ? selection.user_agent : undefined,
    hasExtraUserAgentHeader: configured?.has_extra_user_agent_header === true,
  }
}

export function providerAdapterValidation(reason: unknown): ProviderAdapterValidation | null {
  if (!(reason instanceof ApiError) || reason.status !== 400) return null
  const validation = apiErrorBodyRecord(reason)?.validation as Partial<ProviderAdapterValidation> | undefined
  if (
    typeof validation?.code !== 'string' ||
    typeof validation.field !== 'string' ||
    typeof validation.adapter_id !== 'string' ||
    !validation.adapter_id ||
    typeof validation.message !== 'string' ||
    !validation.message
  )
    return null
  return {
    code: validation.code,
    field: validation.field,
    adapter_id: validation.adapter_id,
    message: validation.message,
  }
}
