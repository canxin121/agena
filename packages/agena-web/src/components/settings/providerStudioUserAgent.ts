import { ApiError, apiErrorBodyRecord } from '@/lib/api'

export interface ProviderConfiguredAdapterUserAgent {
  user_agent?: string
  has_extra_user_agent_header?: boolean
}

export type ProviderDraftUserAgentEdit = { mode: 'default' } | { mode: 'custom'; user_agent: string }

export interface ProviderDraftValidation {
  code: string
  field: string
  adapter_id?: string
  message: string
}

const httpAdapters = new Set([
  'openai_responses',
  'openai_chat_completions',
  'anthropic',
  'gemini',
  'gemini_interactions',
])

export function adapterUserAgentView(
  adapterId: string,
  configured?: ProviderConfiguredAdapterUserAgent,
  edit?: ProviderDraftUserAgentEdit,
) {
  if (!httpAdapters.has(adapterId)) return null
  let value = configured?.user_agent ?? ''
  if (edit) value = edit.mode === 'custom' ? edit.user_agent : ''
  return { value, hasExtraUserAgentHeader: configured?.has_extra_user_agent_header === true }
}

export function providerDraftValidation(reason: unknown): ProviderDraftValidation | null {
  if (!(reason instanceof ApiError) || reason.status !== 400) return null
  const validation = apiErrorBodyRecord(reason)?.validation
  if (!validation || typeof validation !== 'object' || Array.isArray(validation)) return null
  const { code, field, adapter_id, message } = validation
  if (typeof code !== 'string' || typeof field !== 'string' || typeof message !== 'string' || !message.trim()) {
    return null
  }
  return { code, field, adapter_id: typeof adapter_id === 'string' ? adapter_id : undefined, message }
}
