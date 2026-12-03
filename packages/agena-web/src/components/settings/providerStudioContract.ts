import type { AdapterDialectPatch, AuthValues, CredentialSummary, ProviderProtocolPaths } from './providerAuthStudio'
import type { ProviderAdapterModelsRecord } from './providerStudioModelLists'
import type { ProviderConfiguredAdapterUserAgent, ProviderDraftUserAgentEdit } from './providerStudioUserAgent'

export interface ProviderSummary {
  provider_id: string
  adapters?: Array<{ adapter_id: string; enabled: boolean; configured_model_count: number }>
  auth_method?: string
  availability: { state: 'available' } | { state: 'unavailable'; reason: string }
}

export interface ProviderAdapterDraft {
  settings: Record<string, unknown>
  user_agent_edit?: ProviderDraftUserAgentEdit
  configured_user_agent?: ProviderConfiguredAdapterUserAgent
}

export interface ProviderConfigDraft {
  provider_id: string
  source_provider_id: string | null
  enabled: boolean
  endpoint: { base_url: string | null; protocol_paths: ProviderProtocolPaths }
  auth: {
    method: string
    credential_id: string | null
    credential_summary: CredentialSummary | null
    config: AuthValues
  }
  dialect: AdapterDialectPatch | null
  network: { request_timeout_secs: number; connect_timeout_secs: number }
  adapters: Record<string, ProviderAdapterDraft>
}

export interface ProviderStudioModelDraftResponse {
  value: unknown
  catalog_defaults?: unknown
  catalog_model_id?: string
}

export interface ProviderStudioSaveDraftRequest<TModel> {
  draft: ProviderConfigDraft
  adapter_models: ProviderAdapterModelsRecord<TModel>[]
  selected_adapter_ids: string[]
  selected_model_keys: string[]
  model_config_values: Record<string, unknown>
}

export type ProviderStudioSaveResult = { provider_id: string } & (
  | { kind: 'provider_draft_saved'; promoted_credential_id?: string }
  | { kind: 'adapter_saved' | 'adapter_deleted'; adapter_id: string }
  | { kind: 'model_saved' | 'model_deleted'; adapter_id: string; model_id: string }
  | { kind: 'provider_deleted' }
)
