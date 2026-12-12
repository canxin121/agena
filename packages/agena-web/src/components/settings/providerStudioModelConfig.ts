import { effectiveProviderToolMode } from '@/lib/providerToolMode'
import type { JsonValue } from '@/types/json'

export type LooseRecord = Record<string, any>

export type ProviderModel = {
  provider_id?: string
  adapter_id?: string | null
  id: string
  catalog_model_id?: string | null
  pinned_catalog_model_id?: string | null
  display_name?: string | null
  native_compaction?: boolean
  capabilities?: LooseRecord
  metadata?: LooseRecord
  thinking_modes?: LooseRecord[]
  speed_modes?: LooseRecord
  [key: string]: any
}

export type ModelFieldKind = 'boolean' | 'text' | 'number' | 'select' | 'csv' | 'readonly' | 'textarea'

export type ModelField = {
  key: string
  label: string
  kind: ModelFieldKind
  options?: Array<{ value: string; label: string; description?: string }>
  placeholder?: string
  help?: string
}

export const MODEL_CATALOG_DEFINITION_KEYS = [
  'display_name',
  'lifecycle',
  'description',
  'context_window_tokens',
  'max_input_tokens',
  'max_output_tokens',
  'supports_parallel_tool_calls',
  'features',
  'input',
  'output_modalities',
  'thinking_modes',
  'speed_modes',
  'supports_verbosity',
  'default_verbosity',
  'verbosity_levels',
  'provider_default_verbosity',
  'default_temperature',
  'default_top_p',
  'default_top_k',
  'assistant_reasoning_interleaved',
  'assistant_reasoning_field',
  'knowledge_cutoff',
  'release_date',
  'last_updated',
  'open_weights',
  'pricing',
] as const

export const EDITABLE_CATALOG_FIELD_KEYS = new Set<string>([
  'display_name',
  'lifecycle',
  'description',
  'context_window_tokens',
  'max_input_tokens',
  'max_output_tokens',
  'supports_parallel_tool_calls',
  'features',
  'input',
  'output_modalities',
])

export const modelFeatureTokens = new Set(['tool_calling', 'streaming', 'reasoning', 'structured_output', 'temperature'])
export const modelInputTokens = new Set(['text', 'image', 'document', 'audio', 'video', 'file'])

export function cloneJson<T>(value: T): T {
  return JSON.parse(JSON.stringify(value))
}

export function asRecord(value: unknown): LooseRecord {
  return value && typeof value === 'object' && !Array.isArray(value) ? (value as LooseRecord) : {}
}

export function canonicalizeModelConfig(value: JsonValue): LooseRecord {
  const next = cloneJson(asRecord(value))
  const mode = effectiveProviderToolMode(next)
  if (mode === 'disabled') next.agena_tools = { mode: 'disabled' }
  else delete next.agena_tools
  return next
}

export function rawModelPathValue(target: LooseRecord | null, key: string): any {
  let cursor: any = target
  for (const segment of key.split('.')) {
    if (!cursor || typeof cursor !== 'object' || Array.isArray(cursor)) return undefined
    cursor = cursor[segment]
  }
  return cursor
}

export function deleteModelPath(target: LooseRecord, key: string) {
  const segments = key.split('.')
  let cursor: LooseRecord = target
  for (const segment of segments.slice(0, -1)) {
    if (!cursor[segment] || typeof cursor[segment] !== 'object' || Array.isArray(cursor[segment])) return
    cursor = cursor[segment]
  }
  delete cursor[segments[segments.length - 1]]
}

export function setModelPath(target: LooseRecord, key: string, value: unknown) {
  const segments = key.split('.')
  let cursor: LooseRecord = target
  for (const segment of segments.slice(0, -1)) {
    if (!cursor[segment] || typeof cursor[segment] !== 'object' || Array.isArray(cursor[segment])) cursor[segment] = {}
    cursor = cursor[segment]
  }
  cursor[segments[segments.length - 1]] = value
}

export function cloneModelPath(value: LooseRecord, key: string): LooseRecord {
  const next = cloneJson(value)
  const segments = key.split('.')
  let cursor = next
  for (const segment of segments.slice(0, -1)) {
    if (!cursor[segment] || typeof cursor[segment] !== 'object' || Array.isArray(cursor[segment])) cursor[segment] = {}
    cursor = cursor[segment]
  }
  return next
}

export function csvTokens(value: string): string[] {
  const out: string[] = []
  for (const raw of value.split(',')) {
    const token = raw.trim().toLowerCase()
    if (token && !out.includes(token)) out.push(token)
  }
  return out
}
