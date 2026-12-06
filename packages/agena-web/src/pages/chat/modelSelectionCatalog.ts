import { getCurrentScope, onScopeDispose, ref, watch } from 'vue'
import { useWorkspacePaneContext } from '../../app/workspace/workspacePaneContext'

import { apiJson } from '../../lib/api'
import {
  modelConfigurationGeneration,
  modelInventoryGeneration,
  subscribeModelConfiguration,
} from '../../lib/modelConfigurationApi'
import { captureResourceObservation } from '../../lib/resourceSync'
import { createRevalidator } from '../../lib/revalidation'
import { isDocumentVisible } from '../../lib/backgroundReads'
import type { JsonValue } from '../../types/json'
import { compareThinkingModes, thinkingModeSelector } from '../../lib/thinkingModeOrdering'
export { thinkingModeSelector } from '../../lib/thinkingModeOrdering'

export type ThinkingRequest = {
  type?: string
  effort?: string | null
  budget_tokens?: number
  display?: string
}

export type ProviderModelThinkingMode = {
  default?: boolean
  display_name?: string | null
  description?: string | null
  preset?: string | null
  thinking?: ThinkingRequest | null
}

export type ProviderModelSpeedMode = {
  default?: boolean
  display_name?: string | null
  description?: string | null
}

export type ProviderModel = {
  provider_id: string
  adapter_id?: string | null
  id: string
  catalog_model_id?: string | null
  display_name?: string | null
  native_compaction?: boolean
  capabilities?: Record<string, JsonValue>
  metadata?: Record<string, JsonValue>
  thinking_modes?: ProviderModelThinkingMode[]
  speed_modes?: Record<string, ProviderModelSpeedMode>
  [key: string]: JsonValue
}

export type Provider = {
  id: string
  name: string
  models: ProviderModel[]
}

export type RuntimeDefaultSelection = {
  provider: string
  adapter: string
  model: string
  thinkingMode: string
  speedMode: string
  verbosity: string
}

export type ModelMetaRecord = ProviderModel

export type ModelModeOption = {
  value: string
  label: string
  description: string
  isDefault: boolean
}

type ProviderSummary = {
  provider_id?: string
  adapters?: Array<{ adapter_id?: string; enabled?: boolean; configured_model_count?: number }>
}

type RuntimeStatus = {
  default_selection?: {
    provider?: string | null
    adapter?: string | null
    model?: string | null
    thinking_mode?: string | null
    speed_mode?: string | null
    verbosity?: string | null
  } | null
}

type ProviderAdapterModels = {
  adapter_id: string
  enabled: boolean
  models: ProviderModel[]
  failure?: JsonValue
}

// Share initial reads across panes for 30 seconds. Configuration generations
// invalidate them immediately; an explicit reload of an existing picker only
// reuses the same scheduling window.
const sharedReads = new Map<string, { promise: Promise<unknown>; completedAt: number }>()
async function catalogJson<T>(path: string, scope: number, generation: number, reuse: boolean): Promise<T> {
  const key = `${scope}:${generation}:${path}`
  const existing = sharedReads.get(key)
  if (existing && (existing.completedAt === Infinity || Date.now() - existing.completedAt < (reuse ? 30_000 : 250)))
    return existing.promise as Promise<T>
  const entry = { promise: apiJson<T>(path, { signal: AbortSignal.timeout(15_000) }), completedAt: Infinity }
  sharedReads.set(key, entry)
  if (sharedReads.size > 128)
    for (const [oldKey, value] of sharedReads) {
      if (value.completedAt !== Infinity) sharedReads.delete(oldKey)
      if (sharedReads.size <= 128) break
    }
  try {
    const result = await entry.promise
    entry.completedAt = Date.now()
    return result
  } catch (error) {
    if (sharedReads.get(key) === entry) sharedReads.delete(key)
    throw error
  }
}

function readString(value: unknown): string {
  return typeof value === 'string' ? value.trim() : ''
}

function normalizeModel(model: ProviderModel, providerId: string, adapterId: string): ProviderModel | null {
  const id = readString(model?.id)
  if (!id) return null
  return {
    ...model,
    provider_id: readString(model.provider_id) || providerId,
    adapter_id: readString(model.adapter_id) || adapterId || undefined,
    id,
    thinking_modes: Array.isArray(model.thinking_modes) ? model.thinking_modes : [],
    speed_modes:
      model.speed_modes && typeof model.speed_modes === 'object' && !Array.isArray(model.speed_modes)
        ? model.speed_modes
        : {},
  }
}

export function modelIdsFromProviderModels(models: ProviderModel[] | null | undefined): string[] {
  return Array.isArray(models) ? models.map((model) => readString(model.id)).filter(Boolean) : []
}

/**
 * Whether the loaded catalog still offers exactly this route. Adapter-aware: a
 * model listed under one adapter is not offered through another, and disabled
 * adapters never reach the catalog at all. Used to reject cached session model
 * choices that no longer exist in the running configuration.
 */
export function modelSelectionIsConfigured(
  providers: Provider[],
  selection: { provider?: string; adapter?: string; model?: string },
): boolean {
  const providerId = readString(selection.provider)
  const modelId = readString(selection.model)
  if (!providerId || !modelId) return false
  const adapterId = readString(selection.adapter)
  const provider = (Array.isArray(providers) ? providers : []).find((item) => item.id === providerId)
  if (!provider) return false
  return (provider.models || []).some(
    (model) => readString(model.id) === modelId && (!adapterId || readString(model.adapter_id) === adapterId),
  )
}

export function thinkingModeOptionsForModel(model: ProviderModel | null | undefined): ModelModeOption[] {
  const out: ModelModeOption[] = []
  const seen = new Set<string>()
  const modes = (Array.isArray(model?.thinking_modes) ? model.thinking_modes : [])
    .map((mode) => ({ mode, selector: thinkingModeSelector(mode) }))
    .filter((item) => Boolean(item.selector))
    .sort(compareThinkingModes)
  for (const { mode, selector: value } of modes) {
    if (!value || seen.has(value)) continue
    seen.add(value)
    out.push({
      value,
      label: readString(mode.display_name) || value,
      description: readString(mode.description),
      isDefault: mode.default === true,
    })
  }
  return out
}

export function speedModeOptionsForModel(model: ProviderModel | null | undefined): ModelModeOption[] {
  const modes = model?.speed_modes
  if (!modes || typeof modes !== 'object' || Array.isArray(modes)) return []
  return Object.entries(modes)
    .map(([key, mode]) => {
      const value = readString(key)
      if (!value) return null
      return {
        value,
        label: readString(mode?.display_name) || value,
        description: readString(mode?.description),
        isDefault: mode?.default === true,
      }
    })
    .filter((item): item is ModelModeOption => Boolean(item))
}

function modelMetadataValue(model: ProviderModel | null | undefined, key: string): JsonValue {
  if (!model) return null
  if (Object.prototype.hasOwnProperty.call(model, key)) return model[key] ?? null
  const metadata = model.metadata
  if (metadata && Object.prototype.hasOwnProperty.call(metadata, key)) return metadata[key] ?? null
  return null
}

export function verbosityOptionsForModel(model: ProviderModel | null | undefined): ModelModeOption[] {
  const support = modelMetadataValue(model, 'supports_verbosity')
  if (support === false) return []
  const supported = support === true
  const configuredDefault = readString(modelMetadataValue(model, 'default_verbosity'))
  const rawLevels = modelMetadataValue(model, 'verbosity_levels')
  const values = Array.isArray(rawLevels)
    ? rawLevels.map(readString).filter((value, index, list) => value.length > 0 && list.indexOf(value) === index)
    : []
  if (!supported && values.length === 0 && !configuredDefault) return []
  if (values.length === 0 && configuredDefault) values.push(configuredDefault)
  if (configuredDefault && !values.includes(configuredDefault)) values.push(configuredDefault)
  return values.map((value) => ({
    value,
    label: value,
    description: value === configuredDefault ? 'Model default verbosity' : '',
    isDefault: value === configuredDefault,
  }))
}

export function supportsParallelToolCallsForModel(model: ProviderModel | null | undefined): boolean {
  return modelMetadataValue(model, 'supports_parallel_tool_calls') === true
}

export function defaultModeValue(options: ModelModeOption[]): string {
  return options.find((option) => option.isDefault)?.value || ''
}

/**
 * Resolve the catalog-facing label for a selected mode without turning an
 * empty selection into an arbitrary mode. An empty result means that the
 * provider/model native default should be used, or that the catalog has no
 * display name for the supplied value.
 */
export function modeOptionDisplayLabel(options: ModelModeOption[], value: string): string {
  const normalized = readString(value)
  if (!normalized) return ''
  return options.find((option) => option.value === normalized)?.label || ''
}

export function useModelSelectionCatalog() {
  const providers = ref<Provider[]>([])
  const runtimeDefaultSelection = ref<RuntimeDefaultSelection>({
    provider: '',
    adapter: '',
    model: '',
    thinkingMode: '',
    speedMode: '',
    verbosity: '',
  })
  const catalogLoading = ref(false)
  const catalogError = ref('')
  let loadPromise: Promise<void> | null = null
  let loadedGeneration = -1
  let loadedInventoryGeneration = -1
  let loadedScope = -1
  let disposed = false

  function modelMetaFor(providerId: string, modelId: string, adapterId?: string): ProviderModel | null {
    const provider = providers.value.find((item) => item.id === readString(providerId))
    if (!provider) return null
    const targetModel = readString(modelId)
    const targetAdapter = readString(adapterId)
    if (targetAdapter) {
      return (
        provider.models.find((model) => model.id === targetModel && readString(model.adapter_id) === targetAdapter) ||
        null
      )
    }
    return provider.models.find((model) => model.id === targetModel) || null
  }

  async function loadProvidersAndModels(changedOnly = false) {
    if (disposed) return
    if (loadPromise) {
      await loadPromise
      if (!disposed && loadedGeneration !== modelConfigurationGeneration()) await loadProvidersAndModels(changedOnly)
      return
    }
    const generation = modelConfigurationGeneration()
    const scope = captureResourceObservation('sessions').scope
    const inventoryGeneration = modelInventoryGeneration()
    const reuse = changedOnly || loadedGeneration < 0
    const isCurrent = () =>
      !disposed &&
      generation === modelConfigurationGeneration() &&
      scope === captureResourceObservation('sessions').scope
    loadPromise = (async () => {
      catalogLoading.value = true
      catalogError.value = ''
      try {
        const runtime = await catalogJson<RuntimeStatus>('/api/v1/runtime', scope, generation, reuse)
        if (!isCurrent()) return

        const selection = runtime?.default_selection || null
        const nextDefaultSelection: RuntimeDefaultSelection = {
          provider: readString(selection?.provider),
          adapter: readString(selection?.adapter),
          model: readString(selection?.model),
          thinkingMode: readString(selection?.thinking_mode),
          speedMode: readString(selection?.speed_mode),
          verbosity: readString(selection?.verbosity),
        }

        if (
          changedOnly &&
          loadedScope === scope &&
          loadedInventoryGeneration === inventoryGeneration &&
          (!nextDefaultSelection.model ||
            modelMetaFor(nextDefaultSelection.provider, nextDefaultSelection.model, nextDefaultSelection.adapter))
        ) {
          runtimeDefaultSelection.value = nextDefaultSelection
          loadedGeneration = generation
          return
        }
        const summaries = await catalogJson<ProviderSummary[]>('/api/v1/providers', scope, generation, reuse)

        const summaryList = Array.isArray(summaries) ? summaries : []
        const results = await Promise.allSettled(
          summaryList.map(async (summary) => {
            const providerId = readString(summary.provider_id)
            if (!providerId) return null
            const configured = await catalogJson<{ adapters?: ProviderAdapterModels[] } | ProviderAdapterModels[]>(
              `/api/v1/providers/${encodeURIComponent(providerId)}/configured-models`,
              scope,
              generation,
              reuse,
            )
            const adapters = Array.isArray(configured)
              ? configured
              : Array.isArray(configured?.adapters)
                ? configured.adapters
                : []
            const models: ProviderModel[] = []
            for (const adapter of adapters) {
              if (!Array.isArray(adapter.models)) {
                throw new TypeError(
                  `Provider adapter ${readString(adapter.adapter_id) || '<unknown>'} is missing its models array`,
                )
              }
              if (!adapter.enabled) continue
              const adapterId = readString(adapter.adapter_id)
              for (const rawModel of adapter.models) {
                const model = normalizeModel(rawModel, providerId, adapterId)
                if (model) models.push(model)
              }
            }
            return {
              id: providerId,
              name: providerId,
              models,
            } satisfies Provider
          }),
        )

        const next: Provider[] = []
        for (let index = 0; index < results.length; index += 1) {
          const result = results[index]
          if (result?.status === 'fulfilled' && result.value) {
            next.push(result.value)
            continue
          }
          const summary = summaryList[index]
          const providerId = readString(summary?.provider_id)
          if (providerId) {
            next.push({
              id: providerId,
              name: providerId,
              models: [],
            })
          }
        }

        const configuredDefault = nextDefaultSelection
        if (configuredDefault.provider && configuredDefault.model) {
          let provider = next.find((item) => item.id === configuredDefault.provider)
          if (!provider) {
            provider = {
              id: configuredDefault.provider,
              name: configuredDefault.provider,
              models: [],
            }
            next.push(provider)
          }
          const exists = provider.models.some(
            (model) =>
              model.id === configuredDefault.model &&
              (!configuredDefault.adapter || readString(model.adapter_id) === configuredDefault.adapter),
          )
          if (!exists) {
            provider.models.push({
              provider_id: configuredDefault.provider,
              adapter_id: configuredDefault.adapter || undefined,
              id: configuredDefault.model,
              thinking_modes: [],
              speed_modes: {},
            })
          }
        }

        if (!isCurrent()) return
        runtimeDefaultSelection.value = nextDefaultSelection
        providers.value = next.sort((a, b) => a.id.localeCompare(b.id))
        loadedGeneration = generation
        loadedInventoryGeneration = inventoryGeneration
        loadedScope = scope
      } catch (error) {
        if (!isCurrent()) return
        catalogError.value = error instanceof Error ? error.message : String(error)
      } finally {
        catalogLoading.value = false
      }
    })()

    try {
      await loadPromise
    } finally {
      loadPromise = null
    }
  }

  if (getCurrentScope()) {
    const pane = useWorkspacePaneContext()
    const visible = () => isDocumentVisible() && (!pane || pane.isVisible.value)
    const queue = createRevalidator(
      async () => {
        await loadProvidersAndModels(true)
        if (catalogError.value) throw new Error(catalogError.value)
      },
      { intervalMs: 250, retryMs: 5000, enabled: () => !disposed && visible() },
    )
    const release = subscribeModelConfiguration(() => {
      if (loadPromise || loadedGeneration >= 0) queue.invalidate(0)
    })
    const visibility = () => (visible() ? queue.resume() : queue.pause())
    if (pane) watch(pane.isVisible, visibility, { flush: 'sync' })
    document.addEventListener('visibilitychange', visibility)
    onScopeDispose(() => {
      disposed = true
      release()
      queue.dispose()
      document.removeEventListener('visibilitychange', visibility)
    })
  }

  return {
    providers,
    runtimeDefaultSelection,
    catalogLoading,
    catalogError,
    modelMetaFor,
    loadProvidersAndModels,
  }
}
