<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { RiResetLeftLine } from '@remixicon/vue'

import ProviderModelCatalogPicker from '@/components/settings/ProviderModelCatalogPicker.vue'
import type { CatalogPickerModel } from '@/components/settings/providerModelCatalogTypes'
import Button from '@/components/ui/Button.vue'
import Input from '@/components/ui/Input.vue'
import OptionPicker from '@/components/ui/OptionPicker.vue'
import { settingsText as st } from '@/i18n/settingsText'
import { effectiveProviderToolMode } from '@/lib/providerToolMode'
import { sortedThinkingModeNames } from '@/lib/thinkingModeOrdering'
import {
  EDITABLE_CATALOG_FIELD_KEYS,
  MODEL_CATALOG_DEFINITION_KEYS,
  cloneJson,
  cloneModelPath,
  csvTokens,
  deleteModelPath,
  modelFeatureTokens,
  modelInputTokens,
  rawModelPathValue,
  setModelPath,
  type LooseRecord,
  type ModelField,
} from './providerStudioModelConfig'

const props = defineProps<{
  adapterId: string
  modelId: string
  loading: boolean
  applying: boolean
  busy: boolean
  modelValue: LooseRecord | null
  catalogDefaults: LooseRecord | null
  catalogMatch: CatalogPickerModel | null
  automaticMatch: CatalogPickerModel | null
  catalogMatchIsManual: boolean
  catalogMatchesLoading: boolean
  catalogMatchesLoaded: boolean
  catalogMatchError: string
  modelError: string
  modelJson: string
  modelJsonDirty: boolean
  catalogPickerQuery: string
  toolCallingSupport?: unknown
}>()

const emit = defineEmits<{
  close: []
  'update:modelValue': [value: LooseRecord, updateSummary: boolean]
  'update:modelJson': [value: string]
  'update:modelError': [value: string]
  'apply-json': []
  'apply-catalog': [catalog: CatalogPickerModel]
  'clear-catalog': []
  'copy-catalog': []
  'reset-all-catalog': []
}>()

const catalogPickerOpen = ref(false)
const editingFieldDrafts = ref<Record<string, string>>({})

watch(
  () => [props.adapterId, props.modelId, props.catalogDefaults],
  () => {
    editingFieldDrafts.value = {}
  },
)

const modelToolModeOptions = computed(() => [
  {
    value: 'provider_protocol',
    label: st('Provider protocol'),
    description: st('Expose Agena tools through the provider protocol.'),
  },
  { value: 'disabled', label: st('Disabled'), description: st('Do not advertise Agena tools for this model.') },
])

const modelCompactionAutoOptions = computed(() => [
  {
    value: '',
    label: st('Inherit global'),
    description: st('Follow the global or workspace session auto-compaction switch.'),
  },
  { value: 'true', label: st('Enabled'), description: st('Always enable automatic compaction for this model.') },
  { value: 'false', label: st('Disabled'), description: st('Disable automatic compaction for this model.') },
])

const modelLifecycleOptions = computed(() => [
  { value: '', label: st('Default / unset') },
  { value: 'active', label: st('Active') },
  { value: 'preview', label: st('Preview') },
  { value: 'beta', label: st('Beta') },
  { value: 'alpha', label: st('Alpha') },
  { value: 'experimental', label: st('Experimental') },
  { value: 'deprecated', label: st('Deprecated') },
])

const modelFields = computed<ModelField[]>(() => [
  {
    key: 'model_id',
    label: st('Model ID'),
    kind: 'readonly',
    help: st('The provider model identifier is fixed by the route.'),
  },
  { key: 'enabled', label: st('Enabled'), kind: 'boolean' },
  {
    key: 'compaction.auto',
    label: st('Auto-compaction'),
    kind: 'select',
    options: modelCompactionAutoOptions.value,
  },
  {
    key: 'compaction.threshold_percent',
    label: st('Trigger at context (%)'),
    kind: 'number',
    placeholder: st('1–100 (optional)'),
    help: st('Proactively compact once prompt tokens reach this percentage of the model’s usable input budget.'),
  },
  {
    key: 'compaction.threshold_tokens',
    label: st('Trigger at tokens'),
    kind: 'number',
    placeholder: st('e.g. 200000'),
    help: st('Optional absolute token threshold for proactive compaction (capped by the model’s usable limit).'),
  },
  {
    key: 'compaction.reserved_tokens',
    label: st('Reserved headroom (tokens)'),
    kind: 'number',
    placeholder: st('Optional override'),
    help: st('Reserve this many tokens below the usable input limit before auto-compaction triggers.'),
  },
  { key: 'native_compaction', label: st('Native compaction'), kind: 'boolean' },
  {
    key: 'supports_parallel_tool_calls',
    label: st('Parallel tool calls'),
    kind: 'boolean',
    help: st('Allow the model to emit multiple tool calls in one response.'),
  },
  { key: 'agena_tools.mode', label: st('Agena tool mode'), kind: 'select', options: modelToolModeOptions.value },
  {
    key: 'display_name',
    label: st('Display name'),
    kind: 'text',
    placeholder: st('Friendly name shown in model pickers'),
  },
  { key: 'lifecycle', label: st('Lifecycle'), kind: 'select', options: modelLifecycleOptions.value },
  {
    key: 'context_window_tokens',
    label: st('Context window tokens'),
    kind: 'number',
    placeholder: st('Optional unsigned integer'),
  },
  {
    key: 'max_input_tokens',
    label: st('Max input tokens'),
    kind: 'number',
    placeholder: st('Optional unsigned integer'),
  },
  {
    key: 'max_output_tokens',
    label: st('Max output tokens'),
    kind: 'number',
    placeholder: st('Optional unsigned integer'),
  },
  { key: 'features', label: st('Features'), kind: 'csv', placeholder: st('tool_calling, reasoning, streaming') },
  { key: 'input', label: st('Input modalities'), kind: 'csv', placeholder: st('text, image, file') },
  { key: 'output_modalities', label: st('Output modalities'), kind: 'csv', placeholder: 'text' },
  {
    key: 'thinking_modes',
    label: st('Thinking modes'),
    kind: 'readonly',
    help: st('Advertised by the provider/catalog and preserved when saving.'),
  },
  {
    key: 'speed_modes',
    label: st('Speed modes'),
    kind: 'readonly',
    help: st('Advertised by the provider/catalog and preserved when saving.'),
  },
  { key: 'description', label: st('Description'), kind: 'textarea', placeholder: st('Optional model description') },
])

const modelFieldGroups = computed(() =>
  [
    { id: 'identity', title: st('Model identity'), keys: ['model_id', 'display_name', 'lifecycle', 'description'] },
    {
      id: 'limits',
      title: st('Token limits'),
      keys: ['context_window_tokens', 'max_input_tokens', 'max_output_tokens'],
    },
    {
      id: 'compaction',
      title: st('Context compaction'),
      keys: [
        'compaction.auto',
        'compaction.threshold_percent',
        'compaction.threshold_tokens',
        'compaction.reserved_tokens',
        'native_compaction',
      ],
    },
    {
      id: 'capabilities',
      title: st('Capabilities and behavior'),
      keys: [
        'enabled',
        'supports_parallel_tool_calls',
        'agena_tools.mode',
        'features',
        'input',
        'output_modalities',
        'thinking_modes',
        'speed_modes',
      ],
    },
  ].map((group) => ({
    ...group,
    fields: group.keys.flatMap((key) => modelFields.value.filter((field) => field.key === key)),
  })),
)

const hasCatalogDefinitionOverrides = computed(() =>
  Boolean(
    props.modelValue &&
    props.catalogDefaults &&
    MODEL_CATALOG_DEFINITION_KEYS.some((key) => rawModelPathValue(props.modelValue, key) !== undefined),
  ),
)

function modelPathValue(key: string): any {
  return rawModelPathValue(props.modelValue, key)
}

function effectiveModelPathValue(key: string): any {
  const own = rawModelPathValue(props.modelValue, key)
  if (own !== undefined) return own
  return rawModelPathValue(props.catalogDefaults, key)
}

function modelFieldSource(key: string): 'catalog' | 'custom' | null {
  if (!EDITABLE_CATALOG_FIELD_KEYS.has(key) || !props.catalogDefaults) return null
  if (rawModelPathValue(props.modelValue, key) !== undefined) return 'custom'
  return rawModelPathValue(props.catalogDefaults, key) !== undefined ? 'catalog' : null
}

function modelCapabilityValue(key: 'features' | 'input'): { supported: string[]; unsupported: string[] } {
  const value = effectiveModelPathValue(key)
  if (Array.isArray(value)) return { supported: value.map(String), unsupported: [] }
  if (value && typeof value === 'object') {
    return {
      supported: Array.isArray(value.supported) ? value.supported.map(String) : [],
      unsupported: Array.isArray(value.unsupported) ? value.unsupported.map(String) : [],
    }
  }
  return { supported: [], unsupported: [] }
}

function modelFieldValue(key: string): string {
  if (key === 'model_id') return props.modelId
  if (key === 'agena_tools.mode') {
    const explicit = modelPathValue(key)
    if (explicit === 'disabled' || explicit === 'provider_protocol') return explicit
    const catalogMode = rawModelPathValue(props.catalogDefaults, key)
    if (catalogMode === 'disabled' || catalogMode === 'provider_protocol') return catalogMode
    return effectiveProviderToolMode(props.modelValue, props.toolCallingSupport)
  }
  if (key === 'compaction.auto') {
    const value = modelPathValue(key)
    return value === true ? 'true' : value === false ? 'false' : ''
  }
  if (key === 'features' || key === 'input') return modelCapabilityValue(key).supported.join(', ')
  if (key === 'output_modalities') {
    const value = effectiveModelPathValue(key)
    return Array.isArray(value) ? value.map(String).join(', ') : ''
  }
  if (key === 'thinking_modes') {
    const value = effectiveModelPathValue(key)
    if (Array.isArray(value)) {
      const names = value.map((entry) => String(entry?.preset || entry?.display_name || '')).filter(Boolean)
      return names.length ? names.join(', ') : st('None')
    }
    if (!value || typeof value !== 'object') return st('None')
    const object = value as Record<string, unknown>
    const names = sortedThinkingModeNames(object)
    if (names.length > 0) return names.join(', ')
    return typeof object.default === 'string' && object.default ? object.default : st('None')
  }
  if (key === 'speed_modes') {
    const value = effectiveModelPathValue(key)
    if (!value || typeof value !== 'object' || Array.isArray(value)) return st('None')
    const object = value as Record<string, unknown>
    const names = Object.keys(object).filter((name) => name !== 'default')
    if (names.length > 0) return names.join(', ')
    return typeof object.default === 'string' && object.default ? object.default : st('None')
  }
  const value = effectiveModelPathValue(key)
  if (value == null) return ''
  return String(value)
}

function displayModelFieldValue(key: string): string {
  return Object.prototype.hasOwnProperty.call(editingFieldDrafts.value, key)
    ? editingFieldDrafts.value[key]
    : modelFieldValue(key)
}

function clearEditingFieldDraft(key: string) {
  if (!Object.prototype.hasOwnProperty.call(editingFieldDrafts.value, key)) return
  const next = { ...editingFieldDrafts.value }
  delete next[key]
  editingFieldDrafts.value = next
}

function onModelFieldInput(field: ModelField, rawValue: string | number) {
  const text = String(rawValue)
  if (field.kind === 'csv') {
    editingFieldDrafts.value = { ...editingFieldDrafts.value, [field.key]: text }
    return
  }
  if (field.kind === 'number') {
    editingFieldDrafts.value = { ...editingFieldDrafts.value, [field.key]: text }
    if (!text.trim() && modelFieldSource(field.key) !== null) return
    setModelFieldValue(field.key, text)
    return
  }
  setModelFieldValue(field.key, rawValue)
}

function onModelFieldBlur(field: ModelField) {
  if (!Object.prototype.hasOwnProperty.call(editingFieldDrafts.value, field.key)) return
  const text = editingFieldDrafts.value[field.key]
  if (field.kind === 'csv' || !text.trim()) {
    setModelFieldValue(field.key, text)
  }
  if (!props.modelError || !text.trim()) clearEditingFieldDraft(field.key)
}

function modelFieldBooleanValue(key: string): boolean {
  const value = effectiveModelPathValue(key)
  if (key === 'enabled' || key === 'native_compaction') return value !== false
  return Boolean(value)
}

const compactionTriggerPreview = computed(() => {
  const rawContext = Number(effectiveModelPathValue('context_window_tokens'))
  const rawMaxInput = Number(effectiveModelPathValue('max_input_tokens'))
  const rawMaxOutput = Number(effectiveModelPathValue('max_output_tokens'))
  const context = Number.isFinite(rawContext) && rawContext > 0 ? rawContext : null
  const maxInput = Number.isFinite(rawMaxInput) && rawMaxInput > 0 ? rawMaxInput : null
  const maxOutput = Number.isFinite(rawMaxOutput) && rawMaxOutput > 0 ? rawMaxOutput : null
  let usableInput: number | null = null
  if (context !== null) {
    const outputBudget = maxOutput !== null ? Math.min(maxOutput, Math.floor(context / 2)) : 0
    const fromWindow = Math.max(0, context - outputBudget)
    usableInput = maxInput !== null ? Math.min(fromWindow, maxInput) : fromWindow
  } else if (maxInput !== null) {
    usableInput = maxInput
  }
  const rawPercent = Number(modelPathValue('compaction.threshold_percent'))
  const percent = Number.isFinite(rawPercent) && rawPercent >= 1 && rawPercent <= 100 ? Math.floor(rawPercent) : null
  const rawTokens = Number(modelPathValue('compaction.threshold_tokens'))
  const tokens = Number.isFinite(rawTokens) && rawTokens > 0 ? Math.floor(rawTokens) : null
  const rawReserved = Number(modelPathValue('compaction.reserved_tokens'))
  const reserved = Number.isFinite(rawReserved) && rawReserved > 0 ? Math.floor(rawReserved) : 0
  if (usableInput === null || usableInput <= 0) {
    if (tokens !== null) {
      return st('Triggers at {tokens} prompt tokens.', { tokens: tokens.toLocaleString() })
    }
    return ''
  }
  const hardTrigger = Math.max(0, usableInput - reserved)
  const candidates = [hardTrigger]
  if (percent !== null) candidates.push(Math.floor((usableInput * percent) / 100))
  if (tokens !== null) candidates.push(tokens)
  const effective = Math.min(...candidates)
  const effectivePercent = Math.max(0, Math.min(100, Math.round((effective / usableInput) * 100)))
  return st('Effective auto-compaction trigger: ~{tokens} tokens ({percent}% of {usable} usable input).', {
    tokens: effective.toLocaleString(),
    percent: effectivePercent,
    usable: usableInput.toLocaleString(),
  })
})

function resetModelFieldToCatalog(key: string) {
  if (!props.modelValue || !props.catalogDefaults) return
  clearEditingFieldDraft(key)
  const next = cloneJson(props.modelValue)
  deleteModelPath(next, key)
  emit('update:modelValue', next, key === 'display_name' || key === 'native_compaction')
  emit('update:modelError', '')
}

function setModelFieldValue(key: string, value: string | number | boolean) {
  if (!props.modelValue) return
  const field = modelFields.value.find((item) => item.key === key)
  if (!field || field.kind === 'readonly') return
  const next = cloneModelPath(props.modelValue, key)
  if (key === 'agena_tools.mode') {
    const mode = String(value) === 'disabled' ? 'disabled' : 'provider_protocol'
    setModelPath(next, key, mode)
  } else if (key === 'compaction.auto') {
    const selected = String(value)
    if (selected === 'true') setModelPath(next, key, true)
    else if (selected === 'false') setModelPath(next, key, false)
    else deleteModelPath(next, key)
  } else if (field.kind === 'boolean') {
    setModelPath(next, key, Boolean(value))
  } else if (field.kind === 'number') {
    const trimmed = String(value).trim()
    if (!trimmed) {
      deleteModelPath(next, key)
    } else {
      const parsed = Number(trimmed)
      if (key === 'compaction.threshold_percent') {
        if (!Number.isSafeInteger(parsed) || parsed < 1 || parsed > 100) {
          emit('update:modelError', st('{label} must be an integer between 1 and 100.', { label: field.label }))
          return
        }
      } else if (key === 'compaction.threshold_tokens') {
        if (!Number.isSafeInteger(parsed) || parsed < 1) {
          emit('update:modelError', st('{label} must be a positive integer.', { label: field.label }))
          return
        }
      } else if (!Number.isSafeInteger(parsed) || parsed < 0) {
        emit('update:modelError', st('{label} must be an unsigned integer.', { label: field.label }))
        return
      }
      setModelPath(next, key, parsed)
    }
  } else if (field.kind === 'csv') {
    const tokens = csvTokens(String(value))
    if (key === 'features' || key === 'input') {
      const allowed = key === 'features' ? modelFeatureTokens : modelInputTokens
      const invalid = tokens.find((token) => !allowed.has(token))
      if (invalid) {
        emit(
          'update:modelError',
          st('Unsupported {field} token `{invalid}`.', { field: field.label.toLowerCase(), invalid }),
        )
        return
      }
      const previous = modelCapabilityValue(key)
      const unsupported = previous.unsupported.filter((token) => !tokens.includes(token))
      if (tokens.length || unsupported.length) {
        setModelPath(next, key, unsupported.length ? { supported: tokens, unsupported } : tokens)
      } else {
        deleteModelPath(next, key)
      }
    } else if (tokens.length) {
      setModelPath(next, key, tokens)
    } else {
      deleteModelPath(next, key)
    }
  } else if (field.kind === 'select' || field.kind === 'text' || field.kind === 'textarea') {
    const text = String(value)
    if (!text.trim() && field.kind !== 'select') deleteModelPath(next, key)
    else if (!text.trim() && key === 'lifecycle') deleteModelPath(next, key)
    else setModelPath(next, key, text)
  }
  if (
    next.compaction &&
    typeof next.compaction === 'object' &&
    !Array.isArray(next.compaction) &&
    Object.keys(next.compaction).length === 0
  ) {
    delete next.compaction
  }
  emit('update:modelValue', next, key === 'display_name' || key === 'native_compaction')
  emit('update:modelError', '')
}

function handleSelectCatalog(catalog: CatalogPickerModel) {
  catalogPickerOpen.value = false
  editingFieldDrafts.value = {}
  emit('apply-catalog', catalog)
}

function handleCatalogAction(action: 'reset-all-catalog' | 'copy-catalog' | 'clear-catalog') {
  catalogPickerOpen.value = false
  editingFieldDrafts.value = {}
  if (action === 'reset-all-catalog') emit('reset-all-catalog')
  else if (action === 'copy-catalog') emit('copy-catalog')
  else emit('clear-catalog')
}
</script>

<template>
  <div class="my-2 grid min-w-0 gap-4 rounded-xl border border-border/70 bg-background/80 p-3 sm:p-4">
    <div class="flex flex-wrap items-start justify-between gap-2">
      <div>
        <div class="break-all text-sm font-semibold">{{ $st('Model ·') }} {{ adapterId }}/{{ modelId }}</div>
        <div class="mt-1 text-xs text-muted-foreground">
          {{ $st('Customize this model’s name, limits, and capabilities. Changes are saved with the provider.') }}
        </div>
      </div>
      <Button variant="ghost" size="sm" @click.stop="emit('close')">{{ $st('Close') }}</Button>
    </div>

    <div v-if="loading" class="text-sm text-muted-foreground">
      {{ $st('Loading model configuration…') }}
    </div>
    <div v-else-if="!modelValue" class="text-sm text-destructive">{{ modelError }}</div>
    <template v-else>
      <div class="min-w-0 rounded-lg border border-border/60 bg-muted/20 p-3" :aria-busy="applying">
        <div class="flex flex-wrap items-center justify-between gap-3">
          <div class="min-w-0">
            <div class="text-xs font-medium text-muted-foreground">{{ $st('Catalog template') }}</div>
            <div v-if="catalogMatch" class="mt-1 truncate text-sm font-medium">
              {{ catalogMatch.display_name || catalogMatch.model_id }}
              <code class="ml-1 font-mono text-[11px] text-muted-foreground">{{ catalogMatch.model_id }}</code>
            </div>
            <div v-else class="mt-1 text-sm text-muted-foreground">
              {{
                catalogMatchesLoading
                  ? $st('Finding catalog match…')
                  : catalogMatchesLoaded
                    ? $st('No catalog match yet')
                    : $st('Catalog match unavailable')
              }}
            </div>
            <p class="mt-1 text-xs text-muted-foreground">
              {{
                catalogDefaults
                  ? $st(
                      'Fields below are pre-filled from this catalog entry. Edit any field to override it, or copy all values into a standalone custom definition.',
                    )
                  : $st('Choose a catalog model to pre-fill limits and capabilities, or fill in custom values below.')
              }}
            </p>
            <p v-if="applying" class="mt-1 text-xs font-medium text-primary" role="status">
              {{ $st('Applying catalog template…') }}
            </p>
          </div>
          <div class="flex min-w-0 flex-wrap gap-2">
            <Button
              v-if="catalogDefaults && hasCatalogDefinitionOverrides"
              variant="ghost"
              size="sm"
              :disabled="applying"
              @click.stop="handleCatalogAction('reset-all-catalog')"
              >{{ $st('Reset overrides to catalog') }}</Button
            >
            <Button
              v-if="catalogDefaults"
              variant="ghost"
              size="sm"
              :disabled="applying"
              @click.stop="handleCatalogAction('copy-catalog')"
              >{{ $st('Copy to custom') }}</Button
            >
            <Button
              v-if="catalogMatchIsManual && automaticMatch"
              variant="ghost"
              size="sm"
              :disabled="applying"
              @click.stop="handleCatalogAction('clear-catalog')"
              >{{ $st('Use suggested match') }}</Button
            >
            <Button
              variant="outline"
              size="sm"
              :disabled="applying"
              @click.stop="catalogPickerOpen = !catalogPickerOpen"
            >
              {{ catalogMatch ? $st('Change catalog model') : $st('Choose catalog model') }}
            </Button>
          </div>
        </div>
        <div v-if="catalogMatchError" class="mt-2 text-xs text-destructive">
          {{ catalogMatchError }}
        </div>
      </div>

      <ProviderModelCatalogPicker
        v-if="catalogPickerOpen"
        :key="`${adapterId}/${modelId}`"
        :initial-query="catalogPickerQuery"
        :selected-id="catalogMatch?.model_id"
        :suggested-id="automaticMatch?.model_id"
        :disabled="applying"
        @select="handleSelectCatalog"
        @close="catalogPickerOpen = false"
      />

      <section v-for="group in modelFieldGroups" :key="group.id" class="min-w-0">
        <h3 class="mb-3 border-b border-border/60 pb-2 text-sm font-medium">{{ group.title }}</h3>
        <div class="settings-control-grid">
          <div
            v-for="field in group.fields"
            :key="field.key"
            class="min-w-0"
            :class="field.kind === 'textarea' ? 'sm:col-span-2 xl:col-span-3' : ''"
          >
            <div class="grid min-w-0 gap-1.5">
              <div class="flex items-center justify-between gap-2">
                <label
                  v-if="field.kind === 'boolean'"
                  class="flex items-center gap-2 text-xs font-medium text-foreground"
                >
                  <input
                    type="checkbox"
                    :checked="modelFieldBooleanValue(field.key)"
                    :disabled="applying"
                    @change="setModelFieldValue(field.key, ($event.target as HTMLInputElement).checked)"
                  />
                  {{ field.label }}
                </label>
                <span v-else class="text-xs font-medium text-muted-foreground">{{ field.label }}</span>
                <span v-if="modelFieldSource(field.key)" class="flex shrink-0 items-center gap-1">
                  <span
                    class="rounded-full px-1.5 py-0.5 text-[10px]"
                    :class="
                      modelFieldSource(field.key) === 'custom'
                        ? 'bg-primary/10 text-primary'
                        : 'bg-muted text-muted-foreground'
                    "
                  >
                    {{ modelFieldSource(field.key) === 'custom' ? $st('Custom') : $st('Catalog') }}
                  </span>
                  <button
                    v-if="modelFieldSource(field.key) === 'custom'"
                    type="button"
                    class="rounded p-0.5 text-muted-foreground hover:bg-muted/60 hover:text-foreground disabled:opacity-50"
                    :title="$st('Revert to catalog value')"
                    :aria-label="$st('Revert to catalog value')"
                    :disabled="applying"
                    @click.stop="resetModelFieldToCatalog(field.key)"
                  >
                    <RiResetLeftLine class="h-3 w-3" />
                  </button>
                </span>
              </div>
              <div
                v-if="field.kind === 'readonly'"
                class="min-w-0 break-all rounded-md border border-border/60 bg-muted/20 px-2.5 py-2 font-mono text-xs text-muted-foreground"
              >
                {{ modelFieldValue(field.key) }}
              </div>
              <OptionPicker
                v-else-if="field.kind === 'select'"
                :model-value="modelFieldValue(field.key)"
                :options="field.options || []"
                :include-empty="false"
                :title="field.label"
                :disabled="applying"
                @update:model-value="setModelFieldValue(field.key, $event)"
              />
              <textarea
                v-else-if="field.kind === 'textarea'"
                :value="modelFieldValue(field.key)"
                rows="3"
                :placeholder="field.placeholder"
                :disabled="applying"
                class="w-full rounded-md border border-input bg-transparent px-3 py-2 text-sm outline-none focus:border-ring disabled:opacity-50"
                @input="setModelFieldValue(field.key, ($event.target as HTMLTextAreaElement).value)"
              />
              <Input
                v-else-if="field.kind !== 'boolean'"
                :model-value="displayModelFieldValue(field.key)"
                :type="field.kind === 'number' ? 'number' : 'text'"
                :placeholder="field.placeholder"
                :disabled="applying"
                :class="field.kind === 'csv' || field.kind === 'number' ? 'font-mono' : ''"
                @update:model-value="onModelFieldInput(field, $event)"
                @blur="onModelFieldBlur(field)"
              />
              <div v-if="field.help" class="text-xs leading-relaxed text-muted-foreground">
                {{ field.help }}
              </div>
            </div>
          </div>
        </div>
        <p v-if="group.id === 'compaction' && compactionTriggerPreview" class="mt-2.5 text-xs text-muted-foreground">
          {{ compactionTriggerPreview }}
        </p>
      </section>

      <details class="min-w-0 rounded-lg border border-border/60" :open="modelJsonDirty || undefined">
        <summary class="cursor-pointer px-3 py-2.5 text-xs font-medium">
          {{ $st('Advanced model JSON') }}
        </summary>
        <div class="grid min-w-0 gap-3 border-t border-border/60 p-3">
          <label class="grid min-w-0 gap-1.5">
            <span class="text-xs text-muted-foreground">{{ $st('Persisted model JSON') }}</span>
            <textarea
              :value="modelJson"
              rows="14"
              spellcheck="false"
              :disabled="applying"
              class="w-full rounded-md border border-input bg-transparent p-3 font-mono text-xs outline-none focus:border-ring"
              @input="emit('update:modelJson', ($event.target as HTMLTextAreaElement).value)"
            />
          </label>
          <div class="flex flex-wrap items-center gap-2">
            <Button variant="outline" :disabled="busy || applying" @click.stop="emit('apply-json')">{{
              $st('Apply JSON to provider draft')
            }}</Button>
          </div>
        </div>
      </details>

      <div v-if="modelError" class="rounded-lg bg-destructive/5 p-3 text-xs text-destructive" role="alert">
        {{ modelError }}
      </div>
      <p class="text-xs leading-relaxed text-muted-foreground">
        {{ $st('Model field changes are staged automatically and saved with the Provider.') }}
      </p>
    </template>
  </div>
</template>
