export type ProviderAdapterModelsRecord<TModel> = {
  adapter_id: string
  enabled: boolean
  resolved_base_url?: string | null
  models: TModel[]
  failure?: Record<string, any> | null
}

export interface ProviderAdapterModelsResponse<TModel> {
  provider_id: string
  adapters: ProviderAdapterModelsRecord<TModel>[]
}

export function providerAdapterModels<TModel>(response: ProviderAdapterModelsResponse<TModel>) {
  if (!Array.isArray(response?.adapters)) throw new TypeError('Provider response is missing its adapters array')
  for (const adapter of response.adapters) {
    if (!Array.isArray(adapter.models)) {
      throw new TypeError(`Provider adapter ${adapter.adapter_id} is missing its models array`)
    }
  }
  return response.adapters
}
