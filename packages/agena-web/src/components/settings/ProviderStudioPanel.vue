<script setup lang="ts">
import { useSettingsDraftGuard } from './useSettingsDraftGuard'
import { computed, onBeforeUnmount, onMounted, ref, useId, watch } from 'vue'
import {
  RiAddLine,
  RiCheckLine,
  RiCloudLine,
  RiDeleteBinLine,
  RiEditLine,
  RiErrorWarningLine,
  RiEyeLine,
  RiEyeOffLine,
  RiPlugLine,
  RiRefreshLine,
  RiResetLeftLine,
  RiKey2Line,
  RiSettings3Line,
} from '@remixicon/vue'

import SettingsCard from './SettingsCard.vue'
import PluginContractEditor from './PluginContractEditor.vue'
import SettingsDisclosureRow from '@/components/settings/SettingsDisclosureRow.vue'
import SettingsSaveBar from '@/components/settings/SettingsSaveBar.vue'
import ProviderModelCatalogPicker from '@/components/settings/ProviderModelCatalogPicker.vue'
import type { CatalogPickerModel } from '@/components/settings/providerModelCatalogTypes'
import Button from '@/components/ui/Button.vue'
import IconButton from '@/components/ui/IconButton.vue'
import Input from '@/components/ui/Input.vue'
import OptionPicker from '@/components/ui/OptionPicker.vue'
import SearchInput from '@/components/ui/SearchInput.vue'
import SegmentedButton from '@/components/ui/SegmentedButton.vue'
import SegmentedControl from '@/components/ui/SegmentedControl.vue'
import { apiJson, apiResponse } from '@/lib/api'
import { mutateModelConfiguration, mutateModelConfigurationNoContent } from '@/lib/modelConfigurationApi'
import { effectiveProviderToolMode } from '@/lib/providerToolMode'
import { confirmAction } from '@/lib/appConfirm'
import { useToastsStore } from '@/stores/toasts'
import type { JsonValue } from '@/types/json'
import { settingsText as st } from '@/i18n/settingsText'
import { sortedThinkingModeNames } from '@/lib/thinkingModeOrdering'
import { usePaneVisibility } from '@/composables/usePaneVisibility'
import {
  providerAdapterModels,
  type ProviderAdapterModelsRecord,
  type ProviderAdapterModelsResponse,
} from '@/components/settings/providerStudioModelLists'
import {
  adapterUserAgentView,
  providerDraftValidation,
  validationAdapterId,
  type ProviderDraftValidation,
} from './providerStudioUserAgent'
import {
  apiKeyEnvPlaceholder,
  apiKeyEnvVarValue,
  apiKeySourceForDraft,
  authLink,
  compatibleAdapterIds,
  isApiKeyAuthMethod,
  isInvalidEnvVarName,
  localizeAuthFlowActionLabel,
  localizeAuthFlowLabel,
  localizeAuthMethod,
  localizeAuthSchema,
  normalizedApiKeyConfig,
  providerAuthPath,
  providerCredentialPath,
  publicAuthConfig,
  publicAuthConfigSchema,
  settingsFormDefaults,
  settingsFormValues,
  withApiKeyEnvVar,
  withoutApiKeyEnvVar,
  type ApiKeySourceMode,
  type AuthFlowResponse,
  type AuthFlowStartRequest,
  type AuthMethodDescriptor,
  type AuthValues,
  type CredentialSummary,
  type ProviderAuthCredentialResource,
  type ProviderProtocolPaths,
} from './providerAuthStudio'
import type {
  ProviderConfigDraft,
  ProviderStudioModelDraftResponse,
  ProviderStudioSaveDraftRequest,
  ProviderStudioSaveResult,
  ProviderSummary,
} from './providerStudioContract'
import { useProviderAuthFlow } from './useProviderAuthFlow'

type LooseRecord = Record<string, any>

type ProviderModel = {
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

type AdapterModels = ProviderAdapterModelsRecord<ProviderModel>

type AdapterRow = AdapterModels & {
  userAgent: ReturnType<typeof adapterUserAgentView>
  validation?: ProviderDraftValidation
}

type AdapterModelsResponse = ProviderAdapterModelsResponse<ProviderModel>

type ModelFieldKind = 'boolean' | 'text' | 'number' | 'select' | 'csv' | 'readonly' | 'textarea'

type ModelField = {
  key: string
  label: string
  kind: ModelFieldKind
  options?: Array<{ value: string; label: string; description?: string }>
  placeholder?: string
  help?: string
}

const toasts = useToastsStore()
const visible = usePaneVisibility()

const loading = ref(false)
const saving = ref(false)
const error = ref('')
const adapterValidation = ref<ProviderDraftValidation | null>(null)
const userAgentId = useId()
const providers = ref<ProviderSummary[]>([])
const selectedProviderId = ref('')
const draft = ref<ProviderConfigDraft | null>(null)
const adapterModels = ref<AdapterModels[]>([])
const selectedAdapterIds = ref<Set<string>>(new Set())
const selectedModelKeys = ref<Set<string>>(new Set())
const listingModels = ref(false)
const newModelId = ref('')
const providerQuery = ref('')
const modelQuery = ref('')
const manualModelAdapterId = ref('')
const authMethods = ref<AuthMethodDescriptor[]>([])
const credentials = ref<ProviderAuthCredentialResource[]>([])
const authMethodsError = ref('')
const credentialsError = ref('')
const credentialActionError = ref('')
const selectedFlowId = ref('')
const startFormValues = ref<AuthValues>({})
const apiKeySourceMode = ref<ApiKeySourceMode>('vault')
const pendingApiKey = ref('')
const showApiKey = ref(false)
const replacingApiKey = ref(false)
const reauthenticating = ref(false)
const stashedVaultCredential = ref<{ credential_id: string; credential_summary: CredentialSummary | null } | null>(null)
const stashedEnvVar = ref('')

const editingModel = ref<{ adapterId: string; modelId: string } | null>(null)
const modelValue = ref<LooseRecord | null>(null)
const modelCatalogDefaults = ref<LooseRecord | null>(null)
const modelCatalogDefaultsByKey = ref<Record<string, LooseRecord | null>>({})
const editingFieldDrafts = ref<Record<string, string>>({})
const modelJson = ref('')
const modelJsonDirty = ref(false)
const modelLoading = ref(false)
const modelError = ref('')
const modelConfigValues = ref<Record<string, LooseRecord>>({})
const catalogMatches = ref<Record<string, CatalogPickerModel | null>>({})
const manualCatalogSelections = ref<Record<string, CatalogPickerModel>>({})
/**
 * Routes on which this session chose "Use suggested match". Their stored pin is
 * stale until the route is re-saved, so the saved-match map must not resurrect
 * the selection the user just cleared.
 */
const clearedCatalogSelections = ref<Set<string>>(new Set())
const catalogMatchesLoading = ref(false)
const catalogMatchesLoaded = ref(false)
const catalogMatchError = ref('')
const catalogPickerOpen = ref(false)
const catalogApplying = ref(false)
const configuredAdapterIds = ref<Set<string>>(new Set())
const configuredModelKeys = ref<Set<string>>(new Set())
const mutationBusy = ref(false)
const expandedProviderKey = ref('')
const expandedAdapterIds = ref<Set<string>>(new Set())
const editorDirty = ref(false)
const pendingDeletedAdapterIds = ref<Set<string>>(new Set())
const pendingDeletedModelKeys = ref<Set<string>>(new Set())
const NEW_PROVIDER_ROW_KEY = '__new_provider__'
const defaultUserAgent = 'agena/<version>'
const protocolPaths: (keyof ProviderProtocolPaths)[] = ['openai', 'anthropic', 'gemini']
const credentialExpiryFormat = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'short' })
let modelJsonSyncTimer: ReturnType<typeof setTimeout> | null = null
let draftRequestGeneration = 0
let modelListingGeneration = 0
let modelEditorGeneration = 0
let catalogMatchGeneration = 0
let catalogApplyGeneration = 0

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

const MODEL_CATALOG_DEFINITION_KEYS = [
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

const EDITABLE_CATALOG_FIELD_KEYS = new Set<string>([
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
    label: st('Parallel tools'),
    kind: 'boolean',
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

function visibleAdapterModels(adapter: AdapterModels) {
  const query = modelQuery.value.trim().toLowerCase()
  return adapter.models.filter(
    (model) =>
      !query ||
      `${model.id} ${model.display_name || ''}`.toLowerCase().includes(query) ||
      (editingModel.value?.adapterId === adapter.adapter_id && editingModel.value?.modelId === model.id),
  )
}

const modelFeatureTokens = new Set(['tool_calling', 'streaming', 'reasoning', 'structured_output', 'temperature'])
const modelInputTokens = new Set(['text', 'image', 'document', 'audio', 'video', 'file'])

function clone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T
}

function record(value: unknown): LooseRecord {
  return value && typeof value === 'object' && !Array.isArray(value) ? (value as LooseRecord) : {}
}

function canonicalizeModelConfig(value: JsonValue): LooseRecord {
  return record(clone(value))
}

const authMethod = computed(() => authMethods.value.find((method) => method.id === draft.value?.auth.method))
const authMethodInfo = computed(() => (authMethod.value ? localizeAuthMethod(authMethod.value, st) : null))
const authMethodOptions = computed(() =>
  authMethods.value.map((method) => {
    const info = localizeAuthMethod(method, st)
    return {
      value: method.id,
      label: info.label,
      description: info.description,
    }
  }),
)
const configSchema = computed(() =>
  authMethod.value ? publicAuthConfigSchema(authMethod.value.config_schema) : undefined,
)
const localizedConfigSchema = computed(() => localizeAuthSchema(authMethod.value, configSchema.value, st))
const isApiKeyMethod = computed(() => isApiKeyAuthMethod(authMethod.value, configSchema.value))
const apiKeyEnvVar = computed(() => apiKeyEnvVarValue(draft.value?.auth.config))
const apiKeyEnvVarInvalid = computed(() => isInvalidEnvVarName(apiKeyEnvVar.value))
const apiKeyEnvVarPlaceholder = computed(() => apiKeyEnvPlaceholder(authMethod.value?.id))
const hasAuthConfigFields = computed(() => {
  const root = configSchema.value?.root
  return root && (root.kind !== 'object' || Boolean(root.fields?.length))
})
const loginFlowOptions = computed(() =>
  (authMethod.value?.login_flows ?? []).map((flow) => ({
    value: flow.id,
    label: localizeAuthFlowLabel(authMethod.value, flow, st),
    description: flow.description ?? undefined,
  })),
)
const selectedLoginFlow = computed(() => {
  const flows = authMethod.value?.login_flows ?? []
  return flows.find((flow) => flow.id === selectedFlowId.value) ?? flows[0]
})
const localizedLoginFlowSchema = computed(() =>
  localizeAuthSchema(authMethod.value, selectedLoginFlow.value?.input_schema, st),
)
const authFlow = useProviderAuthFlow({
  visible: computed(() => visible.value && Boolean(expandedProviderKey.value)),
  onCompleted(methodId, step, credential) {
    if (draft.value?.auth.method !== methodId) return
    if (credential) rememberCredential(credential)
    reauthenticating.value = false
    attachCredential(step.credential_id, step.summary)
  },
})
const {
  flow: authFlowState,
  active: authFlowActive,
  busy: authFlowBusy,
  error: authFlowError,
  promptValues: authPromptValues,
  callbackInput: authCallbackInput,
} = authFlow
const authStep = computed(() => authFlowState.value?.step)
const loginFlowActionLabel = computed(() =>
  selectedLoginFlow.value
    ? localizeAuthFlowActionLabel(
        authMethod.value,
        selectedLoginFlow.value,
        Boolean(authStep.value?.kind === 'failed' && authStep.value.retryable),
        st,
      )
    : '',
)
const browserStep = computed(() => authFlowState.value?.browser)
const deviceStep = computed(() => authFlowState.value?.device)
const authorizeLink = computed(() => authLink(browserStep.value?.authorize_url))
const verificationLink = computed(
  () => authLink(deviceStep.value?.verification_uri_complete) ?? authLink(deviceStep.value?.verification_uri),
)
const currentCredential = computed(() =>
  credentials.value.find((item) => item.credential_id === draft.value?.auth.credential_id),
)
const isStagedCredential = computed(
  () => currentCredential.value?.state.state === 'staged' || authStep.value?.kind === 'completed',
)
const hasPendingApiKey = computed(
  () => isApiKeyMethod.value && apiKeySourceMode.value === 'vault' && Boolean(pendingApiKey.value.trim()),
)
const showApiKeyInput = computed(() => !draft.value?.auth.credential_id || replacingApiKey.value)
const showGeneralLoginFlow = computed(
  () =>
    Boolean(selectedLoginFlow.value) &&
    (!draft.value?.auth.credential_id || reauthenticating.value || authStep.value?.kind === 'failed'),
)
const credentialSummary = computed(() => draft.value?.auth.credential_summary)
const credentialExpiry = computed(() => {
  const expiry = credentialSummary.value?.expires_at_ms
  if (expiry == null) return ''
  const date = new Date(expiry)
  return Number.isFinite(date.getTime()) ? credentialExpiryFormat.format(date) : ''
})
const savedCredentialOptions = computed(() =>
  credentials.value
    .filter(
      (item) =>
        item.method_id === authMethod.value?.id &&
        item.state.state === 'active' &&
        item.credential_id !== draft.value?.auth.credential_id,
    )
    .map((item) => ({
      value: item.credential_id,
      label: credentialLabel(item.summary),
      description: item.summary.enterprise_host || item.summary.detail || item.summary.kind_label,
    })),
)
const endpointBaseUrlLocked = computed(
  () => draft.value?.dialect?.lock_base_url ?? authMethod.value?.dialect?.lock_base_url,
)
const endpointBaseUrlDefault = computed(
  () => draft.value?.dialect?.default_base_url ?? authMethod.value?.dialect?.default_base_url ?? undefined,
)
const supportedAdapterIds = computed(() => new Set(compatibleAdapterIds(authMethod.value)))

function resetStartForm() {
  const schema = selectedLoginFlow.value?.input_schema
  startFormValues.value = schema ? settingsFormDefaults(schema) : {}
}

watch(selectedLoginFlow, resetStartForm, { flush: 'sync' })

const manualModelAdapterOptions = computed(() =>
  [...selectedAdapterIds.value]
    .filter((adapterId) => supportedAdapterIds.value.has(adapterId))
    .map((adapterId) => ({
      value: adapterId,
      label: adapterId,
      description: adapterModels.value.find((adapter) => adapter.adapter_id === adapterId)?.resolved_base_url || '',
    }))
    .sort((left, right) => left.label.localeCompare(right.label)),
)

function providerLabel(provider: ProviderSummary): string {
  return provider.provider_id
}

function modelKey(adapterId: string, modelId: string): string {
  return `${adapterId}\u001f${modelId}`
}

function catalogMatch(adapterId: string, modelId: string): CatalogPickerModel | null {
  const key = modelKey(adapterId, modelId)
  return manualCatalogSelections.value[key] || catalogMatches.value[key] || null
}

function catalogMatchIsManual(adapterId: string, modelId: string): boolean {
  return Boolean(manualCatalogSelections.value[modelKey(adapterId, modelId)])
}

function editingCatalogMatch(): CatalogPickerModel | null {
  const editing = editingModel.value
  return editing ? catalogMatch(editing.adapterId, editing.modelId) : null
}

function editingAutomaticMatch(): CatalogPickerModel | null {
  const editing = editingModel.value
  return editing ? catalogMatches.value[modelKey(editing.adapterId, editing.modelId)] || null : null
}

function catalogPickerQuery(): string {
  return editingCatalogMatch()?.model_id || editingModel.value?.modelId.split('/').pop() || ''
}

async function refreshCatalogMatches() {
  const models = adapterModels.value.flatMap((adapter) =>
    adapter.models.map((model) => ({ key: modelKey(adapter.adapter_id, model.id), id: model.id })),
  )
  const request = ++catalogMatchGeneration
  catalogMatches.value = {}
  catalogMatchesLoaded.value = false
  catalogMatchError.value = ''
  if (models.length === 0) {
    catalogMatches.value = {}
    catalogMatchesLoading.value = false
    catalogMatchesLoaded.value = true
    return
  }
  catalogMatchesLoading.value = true
  try {
    const savedMatches = savedCatalogMatches()
    const pinnedIds = [...new Set(Object.values(savedMatches).map((catalog) => catalog.model_id))]
    const ids = [...new Set(models.map((model) => model.id))]
    const response = await apiJson<{ items?: Array<{ model_id: string; catalog?: CatalogPickerModel | null }> }>(
      '/api/v1/model-catalog/match',
      {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ model_ids: [...ids, ...pinnedIds] }),
      },
    )
    if (request !== catalogMatchGeneration) return
    const byId = new Map((response.items || []).map((item) => [item.model_id, item.catalog || null]))
    catalogMatches.value = Object.fromEntries(models.map((model) => [model.key, byId.get(model.id) || null]))
    // A route with a stored match keeps showing it as its own selection rather
    // than the automatic suggestion, even though this session made no choice.
    const selections = { ...manualCatalogSelections.value }
    for (const [key, catalog] of Object.entries(savedMatches)) {
      if (!clearedCatalogSelections.value.has(key)) selections[key] = catalog
    }
    manualCatalogSelections.value = selections
    catalogMatchesLoaded.value = true
  } catch (reason) {
    if (request !== catalogMatchGeneration) return
    catalogMatchError.value = reason instanceof Error ? reason.message : String(reason)
  } finally {
    if (request === catalogMatchGeneration) catalogMatchesLoading.value = false
  }
}

/**
 * Catalog matches stored on the routes themselves. These survive a reload, so
 * a corrected match reads back as the route's selection instead of reverting
 * to the catalog's id-derived suggestion.
 */
function savedCatalogMatches(): Record<string, CatalogPickerModel> {
  const saved: Record<string, CatalogPickerModel> = {}
  for (const adapter of adapterModels.value) {
    for (const model of adapter.models) {
      const pinned = String(model.pinned_catalog_model_id || '').trim()
      if (pinned) saved[modelKey(adapter.adapter_id, model.id)] = { model_id: pinned }
    }
  }
  return saved
}

type ProviderRow = {
  key: string
  providerId: string
  summary: ProviderSummary | null
  isNew: boolean
}

const providerRows = computed<ProviderRow[]>(() => {
  const rows: ProviderRow[] = providers.value.map((provider) => ({
    key: provider.provider_id,
    providerId: provider.provider_id,
    summary: provider,
    isNew: false,
  }))
  if (draft.value && !String(draft.value.source_provider_id || '').trim()) {
    rows.unshift({ key: NEW_PROVIDER_ROW_KEY, providerId: '', summary: null, isNew: true })
  }
  return rows
})

const providerDirty = computed(() => {
  if (!draft.value) return false
  if (!String(draft.value.source_provider_id || '').trim()) return true
  return Boolean(
    editorDirty.value ||
    pendingApiKey.value.trim() ||
    Object.values(draft.value.adapters).some((adapter) => adapter.user_agent_edit) ||
    modelJsonDirty.value ||
    pendingDeletedAdapterIds.value.size ||
    pendingDeletedModelKeys.value.size,
  )
})

function markEditorDirty() {
  editorDirty.value = true
}

const adapterRows = computed<AdapterRow[]>(() => {
  const byId = new Map(adapterModels.value.map((adapter) => [adapter.adapter_id, adapter]))
  const adapterDrafts = draft.value?.adapters ?? {}
  const ids = new Set([
    ...supportedAdapterIds.value,
    ...configuredAdapterIds.value,
    ...byId.keys(),
    ...Object.keys(adapterDrafts),
  ])
  return [...ids].map((adapterId) => {
    const existing = byId.get(adapterId)
    const staged = adapterDrafts[adapterId]
    const validation = adapterValidation.value
    return {
      adapter_id: adapterId,
      enabled: selectedAdapterIds.value.has(adapterId),
      resolved_base_url: existing?.resolved_base_url,
      failure: existing?.failure,
      models: existing?.models || [],
      userAgent: adapterUserAgentView(adapterId, staged?.configured_user_agent, staged?.user_agent_edit),
      validation: validation && validationAdapterId(validation) === adapterId ? validation : undefined,
    }
  })
})

function stageAdapterUserAgent(adapterId: string, value?: string) {
  if (!draft.value) return
  const adapters = { ...draft.value.adapters }
  const { user_agent_edit: previousEdit, ...adapter } = adapters[adapterId] ?? { settings: {} }
  const configured = adapter.configured_user_agent?.user_agent?.trim() ?? ''
  const trimmed = value?.trim() ?? ''
  if (value !== undefined && trimmed !== configured) {
    adapters[adapterId] = {
      ...adapter,
      user_agent_edit: trimmed ? { mode: 'custom', user_agent: value } : { mode: 'default' },
    }
  } else if (adapter.configured_user_agent || Object.keys(adapter.settings).length) {
    adapters[adapterId] = adapter
  } else {
    delete adapters[adapterId]
  }
  draft.value = { ...draft.value, adapters }
  const nextEdit = adapters[adapterId]?.user_agent_edit
  if (
    previousEdit?.mode !== nextEdit?.mode ||
    (previousEdit?.mode === 'custom' && nextEdit?.mode === 'custom' && previousEdit.user_agent !== nextEdit.user_agent)
  ) {
    invalidateModelListing()
  }
  if (adapterValidation.value && validationAdapterId(adapterValidation.value) === adapterId)
    adapterValidation.value = null
}

function providerRowLabel(row: ProviderRow): string {
  if (row.isNew) return String(draft.value?.provider_id || '').trim() || st('New provider')
  return row.summary ? providerLabel(row.summary) : row.providerId
}

function providerRowSummary(row: ProviderRow): string {
  if (row.isNew) return st('Not saved yet')
  const adapters = row.summary?.adapters || []
  const enabled = adapters.filter((adapter) => adapter.enabled).length
  return st('{models} models · {enabled} enabled adapters', {
    models: adapters.reduce((total, adapter) => total + (adapter.configured_model_count || 0), 0),
    enabled,
  })
}

// Provider create/read/update/delete is scoped by one query box, mirroring the
// Model Catalog page: it filters the already loaded rows by provider id, their
// adapters, and the models configured on the open provider. The open row stays
// visible even when it does not match, so filtering can never hide the edits a
// user is still making.
function providerSearchText(row: ProviderRow): string {
  if (row.isNew)
    return String(draft.value?.provider_id || '')
      .trim()
      .toLowerCase()
  const adapters = row.summary?.adapters || []
  const openModels =
    row.providerId === selectedProviderId.value
      ? adapterModels.value.flatMap((adapter) => [
          adapter.adapter_id,
          ...adapter.models.flatMap((model) => [model.id, model.display_name || '']),
        ])
      : []
  return [row.providerId, ...adapters.map((adapter) => adapter.adapter_id), ...openModels].join('\n').toLowerCase()
}

const filteredProviderRows = computed<ProviderRow[]>(() => {
  const query = providerQuery.value.trim().toLowerCase()
  if (!query) return providerRows.value
  return providerRows.value.filter(
    (row) => row.key === expandedProviderKey.value || providerSearchText(row).includes(query),
  )
})

// Filtering is live, so the search button and Enter only normalize the box: a
// stray leading or trailing space can never hide an exact provider id.
function applyProviderSearch(value: string) {
  providerQuery.value = value.trim()
}

function adapterRowSummary(adapter: AdapterModels): string {
  if (adapterFailure(adapter)) return adapterFailure(adapter)
  const route = adapter.resolved_base_url ? ` · ${adapter.resolved_base_url}` : ''
  return st('{count} models{route}', { count: adapter.models.length, route: route })
}

function toggleAdapterRow(adapterId: string) {
  const next = new Set(expandedAdapterIds.value)
  if (next.has(adapterId)) {
    if (editingModel.value?.adapterId === adapterId && !closeModelEditor()) return
    next.delete(adapterId)
  } else next.add(adapterId)
  expandedAdapterIds.value = next
}

function providerDraftIdentity(value: ProviderConfigDraft | null): string {
  if (!value) return ''
  return `${String(value.source_provider_id || '').trim()}\u001f${String(value.provider_id || '').trim()}`
}

function providerDraftForRequest(value: ProviderConfigDraft, includeUserAgentEdits = false): ProviderConfigDraft {
  const method = authMethods.value.find((candidate) => candidate.id === value.auth.method)
  const schema = method ? publicAuthConfigSchema(method.config_schema) : undefined
  const supported = method ? new Set(compatibleAdapterIds(method)) : null
  const rawConfig = publicAuthConfig(value.auth.config, schema)
  const config = isApiKeyAuthMethod(method, schema) ? normalizedApiKeyConfig(rawConfig) : rawConfig
  return {
    provider_id: value.provider_id,
    source_provider_id: value.source_provider_id,
    enabled: value.enabled,
    endpoint: value.endpoint,
    auth: {
      method: value.auth.method,
      credential_id: value.auth.credential_id,
      credential_summary: value.auth.credential_summary,
      config,
    },
    dialect: value.dialect,
    network: value.network,
    adapters: Object.fromEntries(
      Object.entries(value.adapters)
        .filter(([id]) => !supported || supported.has(id))
        .map(([id, { settings, user_agent_edit: edit }]) => [
          id,
          {
            settings,
            ...(includeUserAgentEdits && edit
              ? { user_agent_edit: edit.mode === 'custom' ? { ...edit, user_agent: edit.user_agent.trim() } : edit }
              : {}),
          },
        ]),
    ),
  }
}

function showDraftValidation(reason: unknown): boolean {
  const validation = providerDraftValidation(reason)
  if (!validation) return false
  const adapterId = validationAdapterId(validation)
  if (!adapterId || !adapterRows.value.some((adapter) => adapter.adapter_id === adapterId)) {
    error.value = validation.message
    return true
  }
  adapterValidation.value = validation
  expandedProviderKey.value = selectedProviderId.value || NEW_PROVIDER_ROW_KEY
  expandedAdapterIds.value = new Set([...expandedAdapterIds.value, adapterId])
  return true
}

function providerEditorStateFingerprint(
  draftValue: ProviderConfigDraft | null = draft.value,
  adapterList: AdapterModels[] = adapterModels.value,
  adapterSelection: Set<string> = selectedAdapterIds.value,
  modelSelection: Set<string> = selectedModelKeys.value,
  modelConfigs: Record<string, LooseRecord> = modelConfigValues.value,
  pendingKey: string = pendingApiKey.value,
): string {
  return JSON.stringify({
    draft: draftValue,
    adapter_list: adapterList,
    selected_adapter_ids: [...adapterSelection].sort(),
    selected_model_keys: [...modelSelection].sort(),
    model_config_values: modelConfigs,
    pending_api_key: pendingKey,
  })
}

function invalidateModelListing() {
  ++modelListingGeneration
  listingModels.value = false
}

function selectedAdaptersAreSupported(): boolean {
  return [...selectedAdapterIds.value].every((adapterId) => supportedAdapterIds.value.has(adapterId))
}

function syncManualModelAdapter() {
  if (manualModelAdapterOptions.value.some(({ value }) => value === manualModelAdapterId.value)) return
  manualModelAdapterId.value = manualModelAdapterOptions.value[0]?.value ?? ''
}

function clearModelJsonSyncTimer() {
  if (modelJsonSyncTimer !== null) {
    clearTimeout(modelJsonSyncTimer)
    modelJsonSyncTimer = null
  }
}

function setModelJsonText(value: string) {
  clearModelJsonSyncTimer()
  modelJson.value = value
  modelJsonDirty.value = false
}

function scheduleModelJsonSync() {
  if (modelJsonDirty.value) return
  clearModelJsonSyncTimer()
  modelJsonSyncTimer = setTimeout(() => {
    modelJsonSyncTimer = null
    if (!modelJsonDirty.value && modelValue.value) {
      modelJson.value = JSON.stringify(modelValue.value, null, 2)
    }
  }, 150)
}

function markModelJsonDirty() {
  modelJsonDirty.value = true
  clearModelJsonSyncTimer()
}

function clearModelStudioState() {
  ++modelListingGeneration
  ++modelEditorGeneration
  ++catalogMatchGeneration
  ++catalogApplyGeneration
  clearModelJsonSyncTimer()
  listingModels.value = false
  adapterModels.value = []
  selectedModelKeys.value = new Set()
  modelConfigValues.value = {}
  modelCatalogDefaults.value = null
  modelCatalogDefaultsByKey.value = {}
  catalogMatches.value = {}
  manualCatalogSelections.value = {}
  clearedCatalogSelections.value = new Set()
  catalogMatchesLoading.value = false
  catalogMatchesLoaded.value = false
  catalogMatchError.value = ''
  catalogPickerOpen.value = false
  catalogApplying.value = false
  manualModelAdapterId.value = ''
  editingModel.value = null
  modelLoading.value = false
  modelValue.value = null
  setModelJsonText('')
  modelError.value = ''
  configuredAdapterIds.value = new Set()
  configuredModelKeys.value = new Set()
}

function adapterFailure(adapter: AdapterModels): string {
  return String(adapter.failure?.user?.fallback || adapter.failure?.rendered || adapter.failure?.message || '').trim()
}

const canListDraftModels = computed(
  () =>
    Boolean(draft.value?.provider_id.trim()) &&
    selectedAdapterIds.value.size > 0 &&
    selectedAdaptersAreSupported() &&
    Boolean(authMethod.value && (!authMethod.value.requires_credential || draft.value?.auth.credential_id)),
)

const modelListingDescription = computed(() => {
  if (canListDraftModels.value) return st('Fetch current models from the provider using the draft credentials.')
  return st('Configure the provider and select an adapter to list models.')
})

function updateDraft(patch: Partial<ProviderConfigDraft>) {
  if (!draft.value) return
  draft.value = { ...draft.value, ...patch }
  adapterValidation.value = null
  error.value = ''
  markEditorDirty()
  invalidateModelListing()
}

function setProviderId(value: string | number) {
  void authFlow.reset()
  updateDraft({ provider_id: String(value) })
}

function setBaseUrl(value: string | number) {
  if (!draft.value) return
  updateDraft({ endpoint: { ...draft.value.endpoint, base_url: String(value).trim() || null } })
}

function setProtocolPath(protocol: keyof ProviderProtocolPaths, value: string | number) {
  if (!draft.value) return
  const { endpoint } = draft.value
  updateDraft({ endpoint: { ...endpoint, protocol_paths: { ...endpoint.protocol_paths, [protocol]: String(value) } } })
}

function setNetworkTimeout(key: keyof ProviderConfigDraft['network'], value: string | number) {
  if (!draft.value || value === '') return
  const seconds = Number(value)
  if (Number.isSafeInteger(seconds) && seconds >= 0) {
    updateDraft({ network: { ...draft.value.network, [key]: seconds } })
  }
}

function setAuthConfig(value: unknown) {
  if (!draft.value) return
  void authFlow.reset()
  updateDraft({ auth: { ...draft.value.auth, config: publicAuthConfig(value, configSchema.value) } })
}

function credentialLabel(summary: CredentialSummary) {
  return summary.account_label || summary.account_id || summary.kind_label
}

function rememberCredential(credential: ProviderAuthCredentialResource) {
  credentials.value = [
    ...credentials.value.filter((item) => item.credential_id !== credential.credential_id),
    credential,
  ]
}

function attachCredential(id: string | null, summary: CredentialSummary | null) {
  if (draft.value) updateDraft({ auth: { ...draft.value.auth, credential_id: id, credential_summary: summary } })
}

async function runCredentialAction(action: (generation: number) => Promise<void>) {
  if (!draft.value || mutationBusy.value || authFlowActive.value || authFlowBusy.value) return
  const generation = draftRequestGeneration
  mutationBusy.value = true
  credentialActionError.value = ''
  try {
    await action(generation)
  } catch (reason) {
    if (generation === draftRequestGeneration) {
      credentialActionError.value = reason instanceof Error ? reason.message : String(reason)
    }
  } finally {
    mutationBusy.value = false
  }
}

function resetAuthEditorState(mode: ApiKeySourceMode = 'vault', envVar = '') {
  apiKeySourceMode.value = mode
  pendingApiKey.value = ''
  showApiKey.value = false
  replacingApiKey.value = false
  reauthenticating.value = false
  stashedVaultCredential.value = null
  stashedEnvVar.value = envVar
}

function setApiKeySourceMode(mode: ApiKeySourceMode) {
  if (!draft.value || !isApiKeyMethod.value || apiKeySourceMode.value === mode) return
  void authFlow.reset()
  credentialActionError.value = ''
  showApiKey.value = false
  if (mode === 'env') {
    if (draft.value.auth.credential_id) {
      stashedVaultCredential.value = {
        credential_id: draft.value.auth.credential_id,
        credential_summary: draft.value.auth.credential_summary,
      }
    }
    pendingApiKey.value = ''
    replacingApiKey.value = false
    apiKeySourceMode.value = 'env'
    const envVar = stashedEnvVar.value || apiKeyEnvVarValue(draft.value.auth.config)
    updateDraft({
      auth: {
        ...draft.value.auth,
        credential_id: null,
        credential_summary: null,
        config: withApiKeyEnvVar(draft.value.auth.config, envVar),
      },
    })
    return
  }
  stashedEnvVar.value = apiKeyEnvVarValue(draft.value.auth.config)
  apiKeySourceMode.value = 'vault'
  replacingApiKey.value = false
  const restored = stashedVaultCredential.value
  stashedVaultCredential.value = null
  updateDraft({
    auth: {
      ...draft.value.auth,
      credential_id: restored?.credential_id ?? draft.value.auth.credential_id,
      credential_summary: restored?.credential_summary ?? draft.value.auth.credential_summary,
      config: withoutApiKeyEnvVar(draft.value.auth.config),
    },
  })
}

function setApiKeyEnvVar(value: string | number) {
  if (!draft.value) return
  const next = String(value)
  stashedEnvVar.value = next
  credentialActionError.value = ''
  updateDraft({
    auth: {
      ...draft.value.auth,
      credential_id: null,
      credential_summary: null,
      config: withApiKeyEnvVar(draft.value.auth.config, next),
    },
  })
}

function setPendingApiKey(value: string | number) {
  pendingApiKey.value = String(value)
  credentialActionError.value = ''
  error.value = ''
  invalidateModelListing()
}

function startReplaceApiKey() {
  replacingApiKey.value = true
  pendingApiKey.value = ''
  showApiKey.value = false
  credentialActionError.value = ''
}

function cancelReplaceApiKey() {
  replacingApiKey.value = false
  pendingApiKey.value = ''
  showApiKey.value = false
  credentialActionError.value = ''
}

async function stagePendingApiKey(): Promise<boolean> {
  if (!draft.value || !isApiKeyMethod.value || apiKeySourceMode.value !== 'vault') return false
  const rawKey = pendingApiKey.value.trim()
  if (!rawKey) return false
  const method = authMethod.value
  const loginFlow = method?.login_flows[0]
  if (!method || !loginFlow) return false
  const targetProviderId = draft.value.provider_id.trim()
  const request: AuthFlowStartRequest = {
    method_id: method.id,
    flow_id: loginFlow.id,
    config: publicAuthConfig(withoutApiKeyEnvVar(draft.value.auth.config), configSchema.value),
    form_values: { api_key: rawKey },
    ...(targetProviderId ? { target_provider_id: targetProviderId } : {}),
    staged: true,
  }
  const response = await apiJson<AuthFlowResponse>(`${providerAuthPath}/flows/start`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(request),
    signal: AbortSignal.timeout(60_000),
  })
  if (response.step.kind === 'failed') {
    throw new Error(response.step.message)
  }
  if (response.step.kind !== 'completed') {
    if (response.flow_id) {
      void apiResponse(`${providerAuthPath}/flows/${encodeURIComponent(response.flow_id)}`, { method: 'DELETE' }).catch(
        () => {},
      )
    }
    throw new Error(st('Failed to store API key.'))
  }
  if (response.credential) rememberCredential(response.credential)
  if (!draft.value || draft.value.auth.method !== method.id) return false
  draft.value = {
    ...draft.value,
    auth: {
      ...draft.value.auth,
      credential_id: response.step.credential_id,
      credential_summary: response.step.summary,
      config: withoutApiKeyEnvVar(draft.value.auth.config),
    },
  }
  pendingApiKey.value = ''
  showApiKey.value = false
  replacingApiKey.value = false
  stashedVaultCredential.value = null
  credentialActionError.value = ''
  markEditorDirty()
  return true
}

function chooseCredential(id: string) {
  return runCredentialAction(async (generation) => {
    const credential = await apiJson<ProviderAuthCredentialResource>(providerCredentialPath(id))
    if (generation !== draftRequestGeneration) return
    if (credential.method_id !== draft.value?.auth.method || credential.state.state !== 'active') {
      throw new Error(st('The selected credential is unavailable.'))
    }
    rememberCredential(credential)
    if (draft.value && isApiKeyMethod.value) {
      apiKeySourceMode.value = 'vault'
      pendingApiKey.value = ''
      showApiKey.value = false
      replacingApiKey.value = false
      stashedVaultCredential.value = null
      updateDraft({
        auth: {
          ...draft.value.auth,
          credential_id: credential.credential_id,
          credential_summary: credential.summary,
          config: withoutApiKeyEnvVar(draft.value.auth.config),
        },
      })
      return
    }
    reauthenticating.value = false
    attachCredential(credential.credential_id, credential.summary)
  })
}

function refreshCredential() {
  const id = draft.value?.auth.credential_id
  if (!id || !authMethod.value?.supports_refresh) return
  return runCredentialAction(async (generation) => {
    const credential = await mutateModelConfiguration<ProviderAuthCredentialResource>(
      `${providerCredentialPath(id)}/refresh`,
      {
        method: 'POST',
      },
    )
    if (generation !== draftRequestGeneration || draft.value?.auth.credential_id !== id) return
    rememberCredential(credential)
    draft.value.auth.credential_summary = credential.summary
    invalidateModelListing()
    await loadProviders()
  })
}

function disconnectCredential() {
  const id = draft.value?.auth.credential_id
  if (!id) return
  const staged = currentCredential.value?.state.state === 'staged'
  return runCredentialAction(async (generation) => {
    if (!staged) {
      const confirmed = await confirmAction({
        title: st('Disconnect credential?'),
        description: st('This removes the credential from every provider that uses it.'),
        confirmText: st('Disconnect'),
      })
      if (!confirmed || generation !== draftRequestGeneration) return
    }
    await mutateModelConfigurationNoContent(providerCredentialPath(id), { method: 'DELETE' })
    if (generation !== draftRequestGeneration || draft.value?.auth.credential_id !== id) return
    credentials.value = credentials.value.filter((item) => item.credential_id !== id)
    replacingApiKey.value = false
    pendingApiKey.value = ''
    showApiKey.value = false
    reauthenticating.value = false
    stashedVaultCredential.value = null
    attachCredential(null, null)
    if (!staged) await loadProviders()
  })
}

async function loadProviders() {
  providers.value = await apiJson<ProviderSummary[]>('/api/v1/providers')
}

async function loadAuthMethods() {
  authMethodsError.value = ''
  try {
    authMethods.value = (await apiJson<{ methods: AuthMethodDescriptor[] }>(`${providerAuthPath}/methods`)).methods
  } catch (reason) {
    authMethodsError.value = reason instanceof Error ? reason.message : String(reason)
  }
}

async function loadCredentials() {
  credentialsError.value = ''
  try {
    credentials.value = (
      await apiJson<{ credentials: ProviderAuthCredentialResource[] }>(`${providerAuthPath}/credentials`)
    ).credentials
  } catch (reason) {
    credentialsError.value = reason instanceof Error ? reason.message : String(reason)
  }
}

async function loadDraft(providerId?: string) {
  const requestGeneration = ++draftRequestGeneration
  loading.value = true
  error.value = ''
  adapterValidation.value = null
  clearModelStudioState()
  modelQuery.value = ''
  void authFlow.reset()
  credentialActionError.value = ''
  selectedFlowId.value = ''
  resetAuthEditorState()
  resetStartForm()
  try {
    const query = providerId ? `?provider_id=${encodeURIComponent(providerId)}` : ''
    const nextDraft = await apiJson<ProviderConfigDraft>(`/api/v1/provider-studio/draft${query}`)
    if (requestGeneration !== draftRequestGeneration) return
    if (
      !providerId &&
      nextDraft.auth.method === 'core.none' &&
      authMethods.value.some((candidate) => candidate.id === 'core.api_key')
    ) {
      nextDraft.auth.method = 'core.api_key'
    }
    const method = authMethods.value.find((candidate) => candidate.id === nextDraft.auth.method)
    const schema = method ? publicAuthConfigSchema(method.config_schema) : undefined
    const defaults = !providerId && schema ? settingsFormDefaults(schema) : {}
    nextDraft.auth.config = publicAuthConfig({ ...defaults, ...nextDraft.auth.config }, schema)
    draft.value = nextDraft
    resetAuthEditorState(apiKeySourceForDraft(nextDraft.auth), apiKeyEnvVarValue(nextDraft.auth.config))
    selectedProviderId.value = providerId || ''
    const summary = providers.value.find((item) => item.provider_id === providerId)
    let configuredAdapters: AdapterModels[] = []
    let configuredModelsError = ''
    if (providerId) {
      try {
        const configuredResponse = await apiJson<AdapterModelsResponse>(
          `/api/v1/providers/${encodeURIComponent(providerId)}/configured-models`,
        )
        configuredAdapters = providerAdapterModels(configuredResponse)
      } catch (reason) {
        configuredModelsError = reason instanceof Error ? reason.message : String(reason)
      }
    }
    if (requestGeneration !== draftRequestGeneration) return
    const enabled = new Set(
      configuredAdapters.length
        ? configuredAdapters.filter((item) => item.enabled).map((item) => item.adapter_id)
        : (summary?.adapters || []).filter((item) => item.enabled).map((item) => item.adapter_id),
    )
    // Match the TUI restore semantics: only adapters that are actually
    // enabled in the saved provider are selected. An empty configured set is
    // meaningful; silently selecting every candidate would make a later
    // Save provider create routes the user never chose.
    selectedAdapterIds.value = enabled
    adapterModels.value = configuredAdapters
    void refreshCatalogMatches()
    configuredAdapterIds.value = new Set([
      ...(summary?.adapters ?? []).map((adapter) => adapter.adapter_id),
      ...configuredAdapters.map((adapter) => adapter.adapter_id),
    ])
    configuredModelKeys.value = new Set(
      configuredAdapters.flatMap((adapter) => adapter.models.map((model) => modelKey(adapter.adapter_id, model.id))),
    )
    selectedModelKeys.value = new Set(
      configuredAdapters
        .filter((adapter) => adapter.enabled)
        .flatMap((adapter) => adapter.models.map((model) => modelKey(adapter.adapter_id, model.id))),
    )
    syncManualModelAdapter()
    expandedAdapterIds.value = new Set([...selectedAdapterIds.value].slice(0, 1))
    pendingDeletedAdapterIds.value = new Set()
    pendingDeletedModelKeys.value = new Set()
    editorDirty.value = false
    expandedProviderKey.value = providerId || NEW_PROVIDER_ROW_KEY
    if (configuredModelsError) error.value = configuredModelsError
  } catch (reason) {
    if (requestGeneration !== draftRequestGeneration) return
    error.value = reason instanceof Error ? reason.message : String(reason)
    draft.value = null
    editorDirty.value = false
  } finally {
    if (requestGeneration === draftRequestGeneration) loading.value = false
  }
}

async function listDraftModels() {
  if (listingModels.value || mutationBusy.value || authFlowActive.value || authFlowBusy.value) return
  if (!draft.value || !canListDraftModels.value) {
    error.value = modelListingDescription.value
    return
  }
  const requestGeneration = ++modelListingGeneration
  listingModels.value = true
  mutationBusy.value = true
  error.value = ''
  credentialActionError.value = ''
  adapterValidation.value = null
  try {
    if (hasPendingApiKey.value) {
      await stagePendingApiKey()
      if (requestGeneration !== modelListingGeneration || !draft.value) return
    }
    const adapterIds = [...selectedAdapterIds.value]
    const draftSnapshot = providerDraftForRequest(draft.value, true)
    const response = await apiJson<AdapterModelsResponse>('/api/v1/provider-studio/draft/models', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ draft: draftSnapshot, adapter_ids: adapterIds }),
    })
    if (requestGeneration !== modelListingGeneration) return
    const refreshed = providerAdapterModels(response)
      .filter((adapter) => !pendingDeletedAdapterIds.value.has(adapter.adapter_id))
      .map((adapter) => ({
        ...adapter,
        models: adapter.models.filter(
          (model) => !pendingDeletedModelKeys.value.has(modelKey(adapter.adapter_id, model.id)),
        ),
      }))
    const byAdapter = new Map(adapterModels.value.map((adapter) => [adapter.adapter_id, adapter]))
    for (const adapter of refreshed) byAdapter.set(adapter.adapter_id, adapter)
    adapterModels.value = [...byAdapter.values()]
    void refreshCatalogMatches()

    // Match the TUI restore behavior: keep configured routes, discard routes
    // that are no longer available, and select every model only when a
    // selected adapter has no surviving route at all.
    const availableKeys = new Set(
      adapterModels.value.flatMap((adapter) => adapter.models.map((model) => modelKey(adapter.adapter_id, model.id))),
    )
    const nextKeys = new Set([...selectedModelKeys.value].filter((key) => availableKeys.has(key)))
    for (const adapter of adapterModels.value) {
      if (!selectedAdapterIds.value.has(adapter.adapter_id) || adapter.failure) continue
      const hasSelectedModel = adapter.models.some((model) => nextKeys.has(modelKey(adapter.adapter_id, model.id)))
      if (!hasSelectedModel) {
        for (const model of adapter.models) nextKeys.add(modelKey(adapter.adapter_id, model.id))
      }
    }
    selectedModelKeys.value = nextKeys
    markEditorDirty()
  } catch (reason) {
    if (requestGeneration !== modelListingGeneration) return
    if (!showDraftValidation(reason)) error.value = reason instanceof Error ? reason.message : String(reason)
  } finally {
    if (requestGeneration === modelListingGeneration) listingModels.value = false
    mutationBusy.value = false
  }
}

function toggleAdapter(adapterId: string) {
  if (mutationBusy.value || listingModels.value || saving.value) return
  const next = new Set(selectedAdapterIds.value)
  if (next.has(adapterId)) next.delete(adapterId)
  else {
    if (!supportedAdapterIds.value.has(adapterId)) return
    next.add(adapterId)
    const deleted = new Set(pendingDeletedAdapterIds.value)
    deleted.delete(adapterId)
    pendingDeletedAdapterIds.value = deleted
  }
  selectedAdapterIds.value = next
  markEditorDirty()
  syncManualModelAdapter()
  // Adapter selection is a local draft edit. Model discovery is an explicit
  // action, matching the TUI and avoiding a provider request for every click.
  ++modelListingGeneration
  listingModels.value = false
  error.value = ''
}

function toggleModel(adapterId: string, modelId: string) {
  if (mutationBusy.value || listingModels.value || saving.value) return
  const key = modelKey(adapterId, modelId)
  const next = new Set(selectedModelKeys.value)
  if (next.has(key)) next.delete(key)
  else next.add(key)
  selectedModelKeys.value = next
  markEditorDirty()
}

function setAdapterModelSelection(adapter: AdapterModels, selected: boolean) {
  if (mutationBusy.value || listingModels.value || saving.value || !selectedAdapterIds.value.has(adapter.adapter_id))
    return
  const next = new Set(selectedModelKeys.value)
  for (const model of visibleAdapterModels(adapter)) {
    const key = modelKey(adapter.adapter_id, model.id)
    if (selected) next.add(key)
    else next.delete(key)
  }
  if (next.size === selectedModelKeys.value.size && [...next].every((key) => selectedModelKeys.value.has(key))) return
  selectedModelKeys.value = next
  markEditorDirty()
}

function setAuthMethod(id: string) {
  const method = authMethods.value.find((candidate) => candidate.id === id)
  if (!draft.value || !method || draft.value.auth.method === method.id) return
  void authFlow.reset()
  credentialActionError.value = ''
  selectedFlowId.value = ''
  resetAuthEditorState('vault', '')
  const schema = publicAuthConfigSchema(method.config_schema)
  const supported = new Set(compatibleAdapterIds(method))
  const adapters = Object.fromEntries(
    Object.entries(draft.value.adapters).map(([adapterId, adapter]) => {
      if (supported.has(adapterId)) return [adapterId, adapter]
      const { user_agent_edit: _edit, ...savedAdapter } = adapter
      return [adapterId, savedAdapter]
    }),
  )
  updateDraft({
    auth: {
      method: method.id,
      config: schema ? publicAuthConfig(settingsFormDefaults(schema), schema) : {},
      credential_id: null,
      credential_summary: null,
    },
    adapters,
  })
  selectedAdapterIds.value = new Set([...selectedAdapterIds.value].filter((id) => supported.has(id)))
  selectedModelKeys.value = new Set([...selectedModelKeys.value].filter((key) => supported.has(key.split('\u001f')[0])))
  syncManualModelAdapter()
}

function startAuth() {
  const method = authMethod.value
  const flow = selectedLoginFlow.value
  if (!draft.value || !method || !flow || mutationBusy.value || authFlowBusy.value || authFlowActive.value) return
  const targetProviderId = draft.value.provider_id.trim()
  const submitted = authFlow.start({
    method_id: method.id,
    flow_id: flow.id,
    config: publicAuthConfig(draft.value.auth.config, configSchema.value),
    form_values: flow.input_schema ? settingsFormValues(flow.input_schema, startFormValues.value) : {},
    ...(targetProviderId ? { target_provider_id: targetProviderId } : {}),
    staged: true,
  })
  resetStartForm()
  return submitted
}

function cancelAuth() {
  resetStartForm()
  return authFlow.reset(true)
}

async function saveDraft() {
  if (
    !draft.value ||
    saving.value ||
    mutationBusy.value ||
    listingModels.value ||
    catalogApplying.value ||
    authFlowBusy.value ||
    authFlowActive.value
  )
    return
  if (modelJsonDirty.value) {
    applyModelJson()
    if (modelJsonDirty.value) {
      error.value = modelError.value
      return
    }
  }
  const submittedDraftGeneration = draftRequestGeneration
  const adapterModelsSnapshot = clone(adapterModels.value)
  const selectedAdapterIdsSnapshot = [...selectedAdapterIds.value]
  const selectedModelKeysSnapshot = [...selectedModelKeys.value]
  const modelConfigValuesSnapshot = clone(modelConfigValues.value)
  const deletedAdapterIdsSnapshot = [...pendingDeletedAdapterIds.value]
  const deletedModelKeysSnapshot = [...pendingDeletedModelKeys.value]
  saving.value = true
  mutationBusy.value = true
  error.value = ''
  credentialActionError.value = ''
  adapterValidation.value = null
  try {
    if (hasPendingApiKey.value) {
      await stagePendingApiKey()
      if (!draft.value || submittedDraftGeneration !== draftRequestGeneration) return
    }
    const draftSnapshot = clone(draft.value)
    const submittedDraftJson = JSON.stringify(draftSnapshot)
    const submittedEditorState = providerEditorStateFingerprint(
      draftSnapshot,
      adapterModelsSnapshot,
      new Set(selectedAdapterIdsSnapshot),
      new Set(selectedModelKeysSnapshot),
      modelConfigValuesSnapshot,
      '',
    )
    const response = await mutateModelConfiguration<ProviderStudioSaveResult>('/api/v1/provider-studio/save', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        draft: providerDraftForRequest(draftSnapshot, true),
        adapter_models: adapterModelsSnapshot,
        selected_adapter_ids: selectedAdapterIdsSnapshot,
        selected_model_keys: selectedModelKeysSnapshot,
        model_config_values: modelConfigValuesSnapshot,
      } satisfies ProviderStudioSaveDraftRequest<ProviderModel>),
    })
    if (response.kind !== 'provider_draft_saved')
      throw new Error(st('The server returned an unexpected provider save result.'))
    const savedId = response.provider_id
    const persistedDraftSnapshot = {
      ...providerDraftForRequest(draftSnapshot),
      provider_id: savedId,
      source_provider_id: savedId,
    }
    for (const key of deletedModelKeysSnapshot) {
      const [adapterId, modelId] = key.split('\u001f')
      if (!adapterId || !modelId || deletedAdapterIdsSnapshot.includes(adapterId)) continue
      await mutateModelConfiguration('/api/v1/provider-studio/delete-model', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ draft: persistedDraftSnapshot, adapter_id: adapterId, model_id: modelId }),
      })
    }
    for (const adapterId of deletedAdapterIdsSnapshot) {
      await mutateModelConfiguration('/api/v1/provider-studio/delete-adapter', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ draft: persistedDraftSnapshot, adapter_id: adapterId }),
      })
    }
    toasts.push('success', st('Provider configuration saved'))
    await Promise.all([loadProviders(), loadCredentials()])
    // Keep edits made while the request was in flight in the editor. A late
    // save response must not replace a newer local draft with the old server
    // snapshot.
    if (
      submittedDraftGeneration !== draftRequestGeneration ||
      providerDraftIdentity(draft.value) !== providerDraftIdentity(draftSnapshot) ||
      JSON.stringify(draft.value) !== submittedDraftJson ||
      providerEditorStateFingerprint() !== submittedEditorState
    ) {
      return
    }
    await loadDraft(savedId)
  } catch (reason) {
    if (showDraftValidation(reason)) return
    error.value = reason instanceof Error ? reason.message : String(reason)
    toasts.push('error', error.value)
  } finally {
    saving.value = false
    mutationBusy.value = false
  }
}

async function deleteProvider() {
  if (!draft.value || mutationBusy.value) return
  const draftSnapshot = clone(draft.value)
  const providerId = String(draftSnapshot.source_provider_id || draftSnapshot.provider_id || '').trim()
  if (!providerId || !(await confirmAction(st('Delete provider {providerId}?', { providerId: providerId })))) return
  const submittedDraftGeneration = draftRequestGeneration
  const submittedDraftIdentity = providerDraftIdentity(draftSnapshot)
  const submittedEditorState = providerEditorStateFingerprint(
    draftSnapshot,
    clone(adapterModels.value),
    new Set(selectedAdapterIds.value),
    new Set(selectedModelKeys.value),
    clone(modelConfigValues.value),
  )
  mutationBusy.value = true
  try {
    await mutateModelConfiguration<ProviderStudioSaveResult>('/api/v1/provider-studio/delete-provider', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ provider_id: providerId, delete_credential: false }),
    })
    if (submittedDraftGeneration !== draftRequestGeneration) return
    toasts.push('success', st('Provider deleted'))
    await loadProviders()
    // A provider deletion can race with a local edit or a provider switch.
    // Refresh the editor only when the exact state submitted for deletion is
    // still on screen; otherwise the user's newer draft must remain intact.
    if (
      submittedDraftGeneration === draftRequestGeneration &&
      providerDraftIdentity(draft.value) === submittedDraftIdentity &&
      providerEditorStateFingerprint() === submittedEditorState
    ) {
      const nextProviderId = providers.value[0]?.provider_id
      if (nextProviderId) await loadDraft(nextProviderId)
      else {
        void authFlow.reset()
        resetAuthEditorState()
        draft.value = null
        adapterValidation.value = null
        expandedProviderKey.value = ''
        editorDirty.value = false
      }
    }
  } catch (reason) {
    error.value = reason instanceof Error ? reason.message : String(reason)
  } finally {
    mutationBusy.value = false
  }
}

function addManualModel() {
  if (mutationBusy.value || listingModels.value || saving.value) return
  const adapterId = String(manualModelAdapterId.value || '').trim()
  const modelId = newModelId.value.trim()
  if (
    !draft.value ||
    !adapterId ||
    !modelId ||
    !selectedAdapterIds.value.has(adapterId) ||
    !supportedAdapterIds.value.has(adapterId)
  ) {
    error.value = st('Select an adapter before adding a model.')
    return
  }
  const adapter = adapterModels.value.find((item) => item.adapter_id === adapterId)
  if (adapter?.models.some((item) => item.id === modelId)) {
    error.value = st('Model {adapterId}/{modelId} is already in the draft.', { adapterId: adapterId, modelId: modelId })
    return
  }
  const model: ProviderModel = {
    provider_id: draft.value.provider_id,
    adapter_id: adapterId,
    id: modelId,
    native_compaction: true,
    capabilities: {},
    metadata: {},
    thinking_modes: [],
    speed_modes: {},
  }
  if (adapter) adapter.models = [...adapter.models.filter((item) => item.id !== modelId), model]
  else adapterModels.value = [...adapterModels.value, { adapter_id: adapterId, enabled: true, models: [model] }]
  selectedAdapterIds.value = new Set([...selectedAdapterIds.value, adapterId])
  const key = modelKey(adapterId, modelId)
  selectedModelKeys.value = new Set([...selectedModelKeys.value, key])
  const deleted = new Set(pendingDeletedModelKeys.value)
  deleted.delete(key)
  pendingDeletedModelKeys.value = deleted
  markEditorDirty()
  newModelId.value = ''
  void refreshCatalogMatches()
}

async function openModelEditor(adapterId: string, model: ProviderModel) {
  if (!draft.value || mutationBusy.value || listingModels.value) return
  if (editingModel.value?.adapterId === adapterId && editingModel.value?.modelId === model.id) {
    closeModelEditor()
    return
  }
  if (editingModel.value && !closeModelEditor()) return
  const requestGeneration = ++modelEditorGeneration
  ++catalogApplyGeneration
  catalogApplying.value = false
  editingModel.value = { adapterId, modelId: model.id }
  modelLoading.value = true
  modelError.value = ''
  catalogPickerOpen.value = false
  modelValue.value = null
  modelCatalogDefaults.value = null
  clearEditingFieldDrafts()
  setModelJsonText('')
  const key = modelKey(adapterId, model.id)
  const staged = modelConfigValues.value[key]
  if (staged && Object.prototype.hasOwnProperty.call(modelCatalogDefaultsByKey.value, key)) {
    modelValue.value = canonicalizeModelConfig(staged)
    modelCatalogDefaults.value = modelCatalogDefaultsByKey.value[key]
      ? canonicalizeModelConfig(modelCatalogDefaultsByKey.value[key]!)
      : null
    setModelJsonText(JSON.stringify(modelValue.value, null, 2))
    modelLoading.value = false
    return
  }
  try {
    const response = await apiJson<ProviderStudioModelDraftResponse>('/api/v1/provider-studio/draft/model', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        draft: providerDraftForRequest(draft.value, true),
        adapter_id: adapterId,
        model_id: model.id,
        provider_model: model,
      }),
    })
    if (requestGeneration !== modelEditorGeneration) return
    const loadedDefaults =
      response?.catalog_defaults &&
      typeof response.catalog_defaults === 'object' &&
      !Array.isArray(response.catalog_defaults)
        ? canonicalizeModelConfig(response.catalog_defaults)
        : null
    modelCatalogDefaults.value = loadedDefaults
    modelCatalogDefaultsByKey.value = {
      ...modelCatalogDefaultsByKey.value,
      [key]: loadedDefaults ? clone(loadedDefaults) : null,
    }
    modelValue.value = staged ? canonicalizeModelConfig(staged) : canonicalizeModelConfig(response?.value ?? {})
    setModelJsonText(JSON.stringify(modelValue.value, null, 2))
  } catch (reason) {
    if (requestGeneration !== modelEditorGeneration) return
    modelError.value = reason instanceof Error ? reason.message : String(reason)
    modelValue.value = null
    modelCatalogDefaults.value = null
    setModelJsonText('')
  } finally {
    if (requestGeneration === modelEditorGeneration) modelLoading.value = false
  }
}

function closeModelEditor(discardPending = false) {
  if (modelJsonDirty.value && !discardPending) {
    applyModelJson()
    if (modelJsonDirty.value) return false
  }
  ++modelEditorGeneration
  ++catalogApplyGeneration
  catalogApplying.value = false
  editingModel.value = null
  catalogPickerOpen.value = false
  modelLoading.value = false
  modelValue.value = null
  modelCatalogDefaults.value = null
  clearEditingFieldDrafts()
  setModelJsonText('')
  modelError.value = ''
  return true
}

async function applyCatalogTemplate(catalog: CatalogPickerModel) {
  const editing = editingModel.value
  if (!editing || !modelValue.value || catalogApplying.value) return
  const editorGeneration = modelEditorGeneration
  const applyGeneration = ++catalogApplyGeneration
  let current: LooseRecord
  try {
    current = modelJsonDirty.value ? syncModelValueFromJson() : modelValue.value
  } catch (reason) {
    modelError.value = reason instanceof Error ? reason.message : String(reason)
    return
  }
  catalogApplying.value = true
  modelError.value = ''
  try {
    const providerId = String(draft.value?.source_provider_id || draft.value?.provider_id || '').trim() || undefined
    const response = await apiJson<ProviderStudioModelDraftResponse>(
      '/api/v1/provider-studio/draft/model/catalog-template',
      {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({
          catalog_model_id: catalog.model_id,
          model_value: current,
          provider_id: providerId,
          model_id: editing.modelId,
          clear: false,
        }),
      },
    )
    if (editorGeneration !== modelEditorGeneration || applyGeneration !== catalogApplyGeneration) return
    const next = canonicalizeModelConfig(response.value ?? {})
    const nextDefaults =
      response.catalog_defaults &&
      typeof response.catalog_defaults === 'object' &&
      !Array.isArray(response.catalog_defaults)
        ? canonicalizeModelConfig(response.catalog_defaults)
        : null
    modelValue.value = next
    modelCatalogDefaults.value = nextDefaults
    clearEditingFieldDrafts()
    setModelJsonText(JSON.stringify(next, null, 2))
    stageCurrentModelValue(next, true)
    // The route now names this entry, which becomes its base. Any field left
    // unset keeps following that entry, including through catalog refreshes.
    const key = modelKey(editing.adapterId, editing.modelId)
    modelCatalogDefaultsByKey.value = {
      ...modelCatalogDefaultsByKey.value,
      [key]: nextDefaults ? clone(nextDefaults) : null,
    }
    selectModelRoute(editing.adapterId, editing.modelId)
    const cleared = new Set(clearedCatalogSelections.value)
    cleared.delete(key)
    clearedCatalogSelections.value = cleared
    const selections = { ...manualCatalogSelections.value }
    selections[key] = catalog
    manualCatalogSelections.value = selections
    catalogPickerOpen.value = false
  } catch (reason) {
    if (editorGeneration !== modelEditorGeneration || applyGeneration !== catalogApplyGeneration) return
    modelError.value = reason instanceof Error ? reason.message : String(reason)
  } finally {
    if (applyGeneration === catalogApplyGeneration) catalogApplying.value = false
  }
}

/** Drop the route's catalog match so it resolves the catalog automatically. */
async function clearCatalogTemplate() {
  const editing = editingModel.value
  if (!editing || !modelValue.value || catalogApplying.value) return
  const editorGeneration = modelEditorGeneration
  const applyGeneration = ++catalogApplyGeneration
  let current: LooseRecord
  try {
    current = modelJsonDirty.value ? syncModelValueFromJson() : modelValue.value
  } catch (reason) {
    modelError.value = reason instanceof Error ? reason.message : String(reason)
    return
  }
  catalogApplying.value = true
  modelError.value = ''
  try {
    const providerId = String(draft.value?.source_provider_id || draft.value?.provider_id || '').trim() || undefined
    const response = await apiJson<ProviderStudioModelDraftResponse>(
      '/api/v1/provider-studio/draft/model/catalog-template',
      {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({
          model_value: current,
          clear: true,
          provider_id: providerId,
          model_id: editing.modelId,
        }),
      },
    )
    if (editorGeneration !== modelEditorGeneration || applyGeneration !== catalogApplyGeneration) return
    const next = canonicalizeModelConfig(response.value ?? {})
    const nextDefaults =
      response.catalog_defaults &&
      typeof response.catalog_defaults === 'object' &&
      !Array.isArray(response.catalog_defaults)
        ? canonicalizeModelConfig(response.catalog_defaults)
        : null
    modelValue.value = next
    modelCatalogDefaults.value = nextDefaults
    clearEditingFieldDrafts()
    setModelJsonText(JSON.stringify(next, null, 2))
    stageCurrentModelValue(next, true)
    const key = modelKey(editing.adapterId, editing.modelId)
    modelCatalogDefaultsByKey.value = {
      ...modelCatalogDefaultsByKey.value,
      [key]: nextDefaults ? clone(nextDefaults) : null,
    }
    const cleared = new Set(clearedCatalogSelections.value)
    cleared.add(key)
    clearedCatalogSelections.value = cleared
    const selections = { ...manualCatalogSelections.value }
    delete selections[key]
    manualCatalogSelections.value = selections
    catalogPickerOpen.value = false
  } catch (reason) {
    if (editorGeneration !== modelEditorGeneration || applyGeneration !== catalogApplyGeneration) return
    modelError.value = reason instanceof Error ? reason.message : String(reason)
  } finally {
    if (applyGeneration === catalogApplyGeneration) catalogApplying.value = false
  }
}

const hasCatalogDefinitionOverrides = computed(() =>
  Boolean(
    modelValue.value &&
    MODEL_CATALOG_DEFINITION_KEYS.some((key) => rawModelPathValue(modelValue.value, key) !== undefined),
  ),
)

/** Copy all matched catalog values into the route as independent custom settings. */
function copyCatalogToCustom() {
  const editing = editingModel.value
  if (!editing || !modelValue.value || !modelCatalogDefaults.value || catalogApplying.value) return
  let base: LooseRecord
  try {
    base = modelJsonDirty.value ? syncModelValueFromJson() : modelValue.value
  } catch (reason) {
    modelError.value = reason instanceof Error ? reason.message : String(reason)
    return
  }
  const next = clone(base)
  for (const key of MODEL_CATALOG_DEFINITION_KEYS) {
    if (next[key] === undefined && modelCatalogDefaults.value[key] !== undefined) {
      next[key] = clone(modelCatalogDefaults.value[key])
    }
  }
  delete next.catalog_model_id
  modelValue.value = next
  clearEditingFieldDrafts()
  setModelJsonText(JSON.stringify(next, null, 2))
  selectModelRoute(editing.adapterId, editing.modelId)
  stageCurrentModelValue(next, true)
  const key = modelKey(editing.adapterId, editing.modelId)
  const cleared = new Set(clearedCatalogSelections.value)
  cleared.add(key)
  clearedCatalogSelections.value = cleared
  const selections = { ...manualCatalogSelections.value }
  delete selections[key]
  manualCatalogSelections.value = selections
  modelError.value = ''
}

/** Clear custom definition overrides so the route follows the catalog entry again. */
function resetAllCatalogOverrides() {
  const editing = editingModel.value
  if (!editing || !modelValue.value || catalogApplying.value) return
  let base: LooseRecord
  try {
    base = modelJsonDirty.value ? syncModelValueFromJson() : modelValue.value
  } catch (reason) {
    modelError.value = reason instanceof Error ? reason.message : String(reason)
    return
  }
  const next = clone(base)
  for (const key of MODEL_CATALOG_DEFINITION_KEYS) {
    delete next[key]
  }
  modelValue.value = next
  clearEditingFieldDrafts()
  setModelJsonText(JSON.stringify(next, null, 2))
  selectModelRoute(editing.adapterId, editing.modelId)
  stageCurrentModelValue(next, true)
  modelError.value = ''
}

function resetModelFieldToCatalog(key: string) {
  const editing = editingModel.value
  if (!editing || !modelValue.value || catalogApplying.value) return
  let base: LooseRecord
  try {
    base = modelJsonDirty.value ? syncModelValueFromJson() : modelValue.value
  } catch (reason) {
    modelError.value = reason instanceof Error ? reason.message : String(reason)
    return
  }
  const next = cloneModelPath(base, key)
  deleteModelPath(next, key)
  clearEditingFieldDraft(key)
  modelValue.value = next
  modelJsonDirty.value = false
  scheduleModelJsonSync()
  selectModelRoute(editing.adapterId, editing.modelId)
  stageCurrentModelValue(next, key === 'display_name' || key === 'native_compaction')
  modelError.value = ''
}

/** Ensure the edited route is part of the saved selection. */
function selectModelRoute(adapterId: string, modelId: string) {
  selectedAdapterIds.value = new Set([...selectedAdapterIds.value, adapterId])
  const key = modelKey(adapterId, modelId)
  if (!selectedModelKeys.value.has(key)) {
    selectedModelKeys.value = new Set([...selectedModelKeys.value, key])
  }
  const deleted = new Set(pendingDeletedModelKeys.value)
  if (deleted.delete(key)) pendingDeletedModelKeys.value = deleted
}

function rawModelPathValue(target: LooseRecord | null, key: string): any {
  if (!target) return undefined
  const parts = key.split('.')
  let current: any = target
  for (const part of parts) current = current?.[part]
  return current
}

function modelPathValue(key: string): any {
  return rawModelPathValue(modelValue.value, key)
}

function effectiveModelPathValue(key: string): any {
  const explicit = rawModelPathValue(modelValue.value, key)
  if (explicit !== undefined) return explicit
  return rawModelPathValue(modelCatalogDefaults.value, key)
}

function modelFieldSource(key: string): 'catalog' | 'custom' | null {
  if (!EDITABLE_CATALOG_FIELD_KEYS.has(key) || !modelCatalogDefaults.value) return null
  if (rawModelPathValue(modelCatalogDefaults.value, key) === undefined) return null
  return rawModelPathValue(modelValue.value, key) !== undefined ? 'custom' : 'catalog'
}

function modelCapabilityValue(key: 'features' | 'input'): { supported: string[]; unsupported: string[] } {
  const value = effectiveModelPathValue(key)
  if (Array.isArray(value)) return { supported: value.map(String), unsupported: [] }
  const object = record(value)
  return {
    supported: Array.isArray(object.supported) ? object.supported.map(String) : [],
    unsupported: Array.isArray(object.unsupported) ? object.unsupported.map(String) : [],
  }
}

function modelFieldValue(key: string): string {
  if (key === 'model_id') return editingModel.value?.modelId || ''
  if (key === 'compaction.auto') {
    const current = modelPathValue(key)
    if (current === true) return 'true'
    if (current === false) return 'false'
    return ''
  }
  if (key === 'agena_tools.mode' && modelPathValue(key) === undefined) {
    const catalogMode = rawModelPathValue(modelCatalogDefaults.value, key)
    if (typeof catalogMode === 'string' && catalogMode) return catalogMode
    const editing = editingModel.value
    const model = adapterModels.value
      .find((adapter) => adapter.adapter_id === editing?.adapterId)
      ?.models.find((candidate) => candidate.id === editing?.modelId)
    return effectiveProviderToolMode(modelValue.value, model?.capabilities?.tool_calling)
  }
  if (key === 'features' || key === 'input') return modelCapabilityValue(key).supported.join(', ')
  if (key === 'thinking_modes' || key === 'speed_modes') {
    const value = effectiveModelPathValue(key)
    if (!value || typeof value !== 'object' || Array.isArray(value)) return ''
    const object = record(value)
    const names =
      key === 'thinking_modes'
        ? sortedThinkingModeNames(object)
        : Object.keys(object).filter((name) => name !== 'default')
    if (names.length > 0) return names.join(', ')
    return typeof object.default === 'string' ? object.default : ''
  }
  const current = key.startsWith('compaction.') ? modelPathValue(key) : effectiveModelPathValue(key)
  if (current === undefined || current === null) return ''
  if (typeof current === 'boolean') return current ? 'true' : 'false'
  if (Array.isArray(current)) return current.map(String).join(', ')
  return typeof current === 'string' ? current : JSON.stringify(current)
}

function clearEditingFieldDrafts() {
  editingFieldDrafts.value = {}
}

function clearEditingFieldDraft(key: string) {
  if (!(key in editingFieldDrafts.value)) return
  const next = { ...editingFieldDrafts.value }
  delete next[key]
  editingFieldDrafts.value = next
}

function displayModelFieldValue(key: string): string {
  return key in editingFieldDrafts.value ? editingFieldDrafts.value[key] : modelFieldValue(key)
}

function onModelFieldInput(field: ModelField, rawValue: string | number) {
  const text = String(rawValue)
  editingFieldDrafts.value = { ...editingFieldDrafts.value, [field.key]: text }
  if (field.kind === 'csv') return
  if (!text.trim() && modelFieldSource(field.key) !== null) return
  setModelFieldValue(field.key, text)
}

function onModelFieldBlur(field: ModelField) {
  if (!(field.key in editingFieldDrafts.value)) return
  const text = editingFieldDrafts.value[field.key]
  if (field.kind === 'csv' || !text.trim()) {
    setModelFieldValue(field.key, text)
  }
  if (!modelError.value || !text.trim()) {
    clearEditingFieldDraft(field.key)
  }
}

function modelFieldBooleanValue(key: string): boolean {
  if (key === 'enabled' || key === 'native_compaction') {
    return modelPathValue(key) !== false
  }
  const current = effectiveModelPathValue(key)
  return current === true
}

const compactionTriggerPreview = computed(() => {
  if (!modelValue.value) return ''
  const compaction = record(modelValue.value.compaction)
  if (compaction.auto === false) {
    return st('Automatic compaction is disabled for this model.')
  }
  const positiveInt = (value: unknown): number | null =>
    typeof value === 'number' && Number.isFinite(value) && value > 0 ? Math.floor(value) : null
  const contextWindow = positiveInt(effectiveModelPathValue('context_window_tokens'))
  const maxInput = positiveInt(effectiveModelPathValue('max_input_tokens'))
  const maxOutput = positiveInt(effectiveModelPathValue('max_output_tokens'))
  let usableInput: number | null = null
  if (contextWindow) {
    const outputReserve = maxOutput
      ? Math.min(maxOutput, Math.floor(contextWindow / 2))
      : Math.min(4096, Math.floor(contextWindow / 2))
    const byWindow = Math.max(1, contextWindow - outputReserve)
    usableInput = maxInput ? Math.min(maxInput, byWindow) : byWindow
  } else if (maxInput) {
    usableInput = maxInput
  }
  if (!usableInput) return ''

  const percent =
    typeof compaction.threshold_percent === 'number' &&
    compaction.threshold_percent >= 1 &&
    compaction.threshold_percent <= 100
      ? Math.floor(compaction.threshold_percent)
      : null
  const thresholdTokens = positiveInt(compaction.threshold_tokens)
  const reservedOverride =
    typeof compaction.reserved_tokens === 'number' && compaction.reserved_tokens >= 0
      ? Math.floor(compaction.reserved_tokens)
      : null
  const hasModelTrigger = percent !== null || thresholdTokens !== null || reservedOverride !== null
  if (!hasModelTrigger) {
    return st('Inherits global compaction settings (model usable input budget: ~{limit} tokens).', {
      limit: usableInput.toLocaleString(),
    })
  }
  const defaultHeadroom = Math.min(
    Math.max(4096, Math.min(20000, Math.floor(((contextWindow ?? usableInput) * 5) / 100))),
    Math.floor(usableInput / 8),
  )
  const headroom = reservedOverride ?? defaultHeadroom
  const safeLimit = Math.max(Math.min(512, usableInput), Math.max(0, usableInput - headroom))
  let target = safeLimit
  if (percent !== null) target = Math.min(target, Math.floor((usableInput * percent) / 100))
  if (thresholdTokens !== null) target = Math.min(target, thresholdTokens)
  target = Math.max(Math.min(512, usableInput), target)
  return st('Triggers auto-compaction around {trigger} tokens (model usable input budget: ~{limit} tokens).', {
    trigger: target.toLocaleString(),
    limit: usableInput.toLocaleString(),
  })
})

function csvTokens(value: string): string[] {
  return [
    ...new Set(
      value
        .split(',')
        .map((token) => token.trim())
        .filter(Boolean),
    ),
  ]
}

function deleteModelPath(target: LooseRecord, key: string) {
  const parts = key.split('.')
  let cursor: any = target
  for (const part of parts.slice(0, -1)) {
    if (!cursor || typeof cursor !== 'object') return
    cursor = cursor[part]
  }
  if (cursor && typeof cursor === 'object') delete cursor[parts[parts.length - 1]]
}

function setModelPath(target: LooseRecord, key: string, value: unknown) {
  const parts = key.split('.')
  let cursor: LooseRecord = target
  for (const part of parts.slice(0, -1)) {
    if (!cursor[part] || typeof cursor[part] !== 'object' || Array.isArray(cursor[part])) cursor[part] = {}
    cursor = cursor[part] as LooseRecord
  }
  cursor[parts[parts.length - 1]] = value
}

function cloneModelPath(value: LooseRecord, key: string): LooseRecord {
  const next = { ...value }
  let source: any = value
  let target: LooseRecord = next
  for (const part of key.split('.').slice(0, -1)) {
    const sourceChild = source?.[part]
    const targetChild = Array.isArray(sourceChild)
      ? [...sourceChild]
      : sourceChild && typeof sourceChild === 'object'
        ? { ...sourceChild }
        : {}
    target[part] = targetChild
    source = sourceChild
    target = targetChild
  }
  return next
}

function setModelFieldValue(key: string, value: string | number | boolean) {
  if (!modelValue.value || key === 'model_id' || key === 'thinking_modes' || key === 'speed_modes') return
  const field = modelFields.value.find((item) => item.key === key)
  if (!field) return
  let base: LooseRecord
  try {
    base = modelJsonDirty.value ? syncModelValueFromJson() : modelValue.value
  } catch (reason) {
    modelError.value = reason instanceof Error ? reason.message : String(reason)
    return
  }
  const next = cloneModelPath(base, key)
  if (key === 'compaction.auto') {
    const text = String(value).trim()
    if (!text) deleteModelPath(next, key)
    else setModelPath(next, key, text === 'true')
  } else if (field.kind === 'boolean') {
    setModelPath(next, key, Boolean(value))
  } else if (field.kind === 'number') {
    const text = String(value).trim()
    if (!text) deleteModelPath(next, key)
    else {
      const parsed = Number(text)
      if (key === 'compaction.threshold_percent') {
        if (!Number.isSafeInteger(parsed) || parsed < 1 || parsed > 100) {
          modelError.value = st('{label} must be an integer between 1 and 100.', { label: field.label })
          return
        }
      } else if (key === 'compaction.threshold_tokens') {
        if (!Number.isSafeInteger(parsed) || parsed < 1) {
          modelError.value = st('{label} must be a positive integer.', { label: field.label })
          return
        }
      } else if (!Number.isSafeInteger(parsed) || parsed < 0) {
        modelError.value = st('{label} must be an unsigned integer.', { label: field.label })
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
        modelError.value = st('Unsupported {field} token `{invalid}`.', {
          field: field.label.toLowerCase(),
          invalid: invalid,
        })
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
  modelValue.value = next
  modelJsonDirty.value = false
  scheduleModelJsonSync()
  // Editing a field is an intentional change to this route; keep it selected
  // so saving the provider cannot drop the row the user is editing.
  const editing = editingModel.value
  if (editing) selectModelRoute(editing.adapterId, editing.modelId)
  stageCurrentModelValue(next, key === 'display_name' || key === 'native_compaction')
  modelError.value = ''
}

function syncModelValueFromJson(): LooseRecord {
  const parsed = JSON.parse(modelJson.value) as JsonValue
  if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed))
    throw new Error(st('Model config must be a JSON object.'))
  const next = canonicalizeModelConfig(parsed)
  modelValue.value = next
  return next
}

function applyModelJson() {
  try {
    const next = syncModelValueFromJson()
    clearEditingFieldDrafts()
    setModelJsonText(JSON.stringify(next, null, 2))
    stageCurrentModelValue(next, true)
    modelError.value = ''
  } catch (reason) {
    modelError.value = reason instanceof Error ? reason.message : String(reason)
  }
}

function stageCurrentModelValue(value: LooseRecord, updateSummary = true) {
  const editing = editingModel.value
  if (!editing) return
  const key = modelKey(editing.adapterId, editing.modelId)
  modelConfigValues.value = { ...modelConfigValues.value, [key]: clone(value) }
  if (updateSummary) updateModelRowFromValue(editing.adapterId, editing.modelId, value)
  markEditorDirty()
}

function updateModelRowFromValue(adapterId: string, modelId: string, value: LooseRecord) {
  adapterModels.value = adapterModels.value.map((adapter) => {
    if (adapter.adapter_id !== adapterId) return adapter
    return {
      ...adapter,
      models: adapter.models.map((model) => {
        if (model.id !== modelId) return model
        const next = { ...model }
        if (typeof value.display_name === 'string') next.display_name = value.display_name
        else if (value.display_name === null) next.display_name = null
        if (typeof value.native_compaction === 'boolean') next.native_compaction = value.native_compaction
        return next
      }),
    }
  })
}

async function deleteModel(adapterId: string, modelId: string) {
  if (
    !draft.value ||
    mutationBusy.value ||
    !(await confirmAction(st('Delete model {adapterId}/{modelId}?', { adapterId: adapterId, modelId: modelId })))
  )
    return
  const key = modelKey(adapterId, modelId)
  if (configuredModelKeys.value.has(key)) {
    pendingDeletedModelKeys.value = new Set([...pendingDeletedModelKeys.value, key])
  }
  if (editingModel.value?.adapterId === adapterId && editingModel.value?.modelId === modelId) closeModelEditor(true)
  const nextValues = { ...modelConfigValues.value }
  delete nextValues[key]
  modelConfigValues.value = nextValues
  const nextDefaults = { ...modelCatalogDefaultsByKey.value }
  delete nextDefaults[key]
  modelCatalogDefaultsByKey.value = nextDefaults
  const nextSelections = { ...manualCatalogSelections.value }
  delete nextSelections[key]
  manualCatalogSelections.value = nextSelections
  const nextCleared = new Set(clearedCatalogSelections.value)
  nextCleared.delete(key)
  clearedCatalogSelections.value = nextCleared
  adapterModels.value = adapterModels.value.map((adapter) =>
    adapter.adapter_id === adapterId
      ? { ...adapter, models: adapter.models.filter((model) => model.id !== modelId) }
      : adapter,
  )
  const next = new Set(selectedModelKeys.value)
  next.delete(key)
  selectedModelKeys.value = next
  markEditorDirty()
  toasts.push('success', st('Model removal staged; save the Provider to apply it'))
}
async function deleteAdapter(adapterId: string) {
  if (
    !draft.value ||
    mutationBusy.value ||
    !(await confirmAction(st('Delete adapter {adapterId}?', { adapterId: adapterId })))
  )
    return
  if (configuredAdapterIds.value.has(adapterId)) {
    pendingDeletedAdapterIds.value = new Set([...pendingDeletedAdapterIds.value, adapterId])
  }
  if (editingModel.value?.adapterId === adapterId) closeModelEditor(true)
  stageAdapterUserAgent(adapterId)
  selectedAdapterIds.value = new Set([...selectedAdapterIds.value].filter((id) => id !== adapterId))
  if (manualModelAdapterId.value === adapterId) syncManualModelAdapter()
  adapterModels.value = adapterModels.value.filter((adapter) => adapter.adapter_id !== adapterId)
  const nextValues = { ...modelConfigValues.value }
  for (const key of Object.keys(nextValues)) if (key.startsWith(`${adapterId}\u001f`)) delete nextValues[key]
  modelConfigValues.value = nextValues
  manualCatalogSelections.value = Object.fromEntries(
    Object.entries(manualCatalogSelections.value).filter(([key]) => !key.startsWith(`${adapterId}\u001f`)),
  )
  clearedCatalogSelections.value = new Set(
    [...clearedCatalogSelections.value].filter((key) => !key.startsWith(`${adapterId}\u001f`)),
  )
  selectedModelKeys.value = new Set([...selectedModelKeys.value].filter((key) => !key.startsWith(`${adapterId}\u001f`)))
  markEditorDirty()
  const nextExpanded = new Set(expandedAdapterIds.value)
  nextExpanded.delete(adapterId)
  expandedAdapterIds.value = nextExpanded
  toasts.push('success', st('Adapter removal staged; save the Provider to apply it'))
}
async function openProviderRow(row: ProviderRow) {
  if (mutationBusy.value || loading.value) return
  if (expandedProviderKey.value === row.key) {
    if (!closeModelEditor()) return
    expandedProviderKey.value = ''
    return
  }
  const currentKey = selectedProviderId.value || (draft.value ? NEW_PROVIDER_ROW_KEY : '')
  if (providerDirty.value && currentKey && currentKey !== row.key) {
    const discard = await confirmAction(st('Discard unsaved provider changes and open another provider?'))
    if (!discard) return
  }
  expandedProviderKey.value = row.key
  if (row.isNew) return
  if (selectedProviderId.value !== row.providerId || !draft.value) await loadDraft(row.providerId)
}

async function discardProviderChanges() {
  if (!draft.value || mutationBusy.value) return
  const sourceProviderId = String(draft.value.source_provider_id || '').trim()
  if (sourceProviderId) {
    await loadDraft(sourceProviderId)
    return
  }
  const firstProviderId = providers.value[0]?.provider_id
  if (firstProviderId) await loadDraft(firstProviderId)
  else {
    void authFlow.reset()
    resetAuthEditorState()
    draft.value = null
    adapterValidation.value = null
    expandedProviderKey.value = ''
    editorDirty.value = false
  }
}

async function refreshActiveProvider() {
  if (mutationBusy.value || loading.value) return
  try {
    await Promise.all([loadProviders(), loadAuthMethods(), loadCredentials()])
    // Refresh the inventory while keeping the complete provider draft intact.
    if (providerDirty.value || authFlowActive.value || authFlowBusy.value) return
    const sourceProviderId = String(
      draft.value?.source_provider_id || selectedProviderId.value || providers.value[0]?.provider_id || '',
    ).trim()
    if (sourceProviderId) await loadDraft(sourceProviderId)
  } catch (reason) {
    error.value = reason instanceof Error ? reason.message : String(reason)
  }
}

useSettingsDraftGuard({
  dirty: () => providerDirty.value,
  busy: () => mutationBusy.value,
  unload: () => providerDirty.value || saving.value,
  dialog: () => ({ title: st('Discard unsaved provider changes?') }),
  sameTarget: (to, from) => {
    const viewOf = (value: unknown) => {
      const raw = String((Array.isArray(value) ? value[0] : value) || '')
        .trim()
        .toLowerCase()
      return !raw || ['default-models', 'provider-studio', 'model-settings', 'defaults', 'approval-model'].includes(raw)
        ? 'default-models'
        : raw
    }
    return to.path === from.path && viewOf(to.query.view) === viewOf(from.query.view)
  },
})
defineExpose({ refresh: refreshActiveProvider })

async function deleteProviderRow(row: ProviderRow) {
  if (row.isNew) {
    await discardProviderChanges()
    return
  }
  if (selectedProviderId.value !== row.providerId || !draft.value) {
    if (!(await confirmAction(st('Delete provider {providerId}?', { providerId: row.providerId })))) return
    mutationBusy.value = true
    try {
      await mutateModelConfiguration<ProviderStudioSaveResult>('/api/v1/provider-studio/delete-provider', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ provider_id: row.providerId, delete_credential: false }),
      })
      toasts.push('success', st('Provider deleted'))
      await loadProviders()
      if (expandedProviderKey.value === row.key) expandedProviderKey.value = ''
    } catch (reason) {
      error.value = reason instanceof Error ? reason.message : String(reason)
    } finally {
      mutationBusy.value = false
    }
    return
  }
  await deleteProvider()
}

async function createProvider() {
  if (mutationBusy.value || loading.value) return
  if (providerDirty.value && !(await confirmAction(st('Discard unsaved provider changes and create a new provider?'))))
    return
  await loadDraft()
}

onMounted(async () => {
  try {
    await Promise.all([loadProviders(), loadAuthMethods(), loadCredentials()])
    const firstProviderId = providers.value[0]?.provider_id
    if (firstProviderId) await loadDraft(firstProviderId)
  } catch (reason) {
    error.value = reason instanceof Error ? reason.message : String(reason)
  }
})

onBeforeUnmount(() => {
  clearModelJsonSyncTimer()
  ++draftRequestGeneration
  ++modelListingGeneration
  ++modelEditorGeneration
})
</script>

<template>
  <section class="settings-stack">
    <div class="settings-toolbar rounded-lg border border-border/70 bg-card/30 p-2.5">
      <SearchInput
        v-model="providerQuery"
        class="settings-toolbar-search"
        :placeholder="$st('Search providers by ID, adapter, or configured model')"
        :input-aria-label="$st('Search providers')"
        @search="applyProviderSearch"
      />
      <span class="shrink-0 text-xs text-muted-foreground">
        {{
          $st('{visible} of {total} providers', {
            visible: filteredProviderRows.length,
            total: providerRows.length,
          })
        }}
      </span>
      <IconButton
        variant="ghost"
        size="sm"
        :disabled="loading || mutationBusy"
        :tooltip="$st('Refresh providers')"
        :aria-label="$st('Refresh providers')"
        @click="refreshActiveProvider"
        ><RiRefreshLine class="h-4 w-4" :class="loading ? 'animate-spin' : ''"
      /></IconButton>
      <Button size="sm" :disabled="loading || mutationBusy" @click="createProvider">
        <RiAddLine class="mr-2 h-4 w-4" />
        {{ $st('New provider') }}
      </Button>
    </div>

    <div
      v-if="error"
      class="rounded-md border border-destructive/30 bg-destructive/10 px-3 py-2 text-sm text-destructive"
    >
      {{ error }}
    </div>

    <div
      v-if="loading && !draft"
      class="rounded-xl border border-border/60 p-5 text-sm text-muted-foreground"
      role="status"
    >
      {{ $st('Loading provider draft…') }}
    </div>
    <div class="grid min-w-0 gap-2">
      <SettingsDisclosureRow
        v-for="row in filteredProviderRows"
        :key="row.key"
        class="min-w-0 rounded-lg bg-card/30"
        body-class="p-2.5"
        :disabled="loading || mutationBusy"
        :open="expandedProviderKey === row.key"
        :label="providerRowLabel(row)"
        :summary="providerRowSummary(row)"
        :tone="expandedProviderKey === row.key && providerDirty ? 'dirty' : 'default'"
        @toggle="openProviderRow(row)"
      >
        <template #leading>
          <span
            class="hidden h-9 w-9 shrink-0 items-center justify-center rounded-lg border border-border/60 bg-muted/30 sm:flex"
            ><RiCloudLine class="h-4 w-4 text-muted-foreground"
          /></span>
        </template>
        <template #badges>
          <span
            v-if="row.summary?.availability?.state === 'unavailable'"
            :title="row.summary.availability.reason"
            class="inline-flex shrink-0 items-center gap-1 rounded-full bg-amber-500/10 px-1.5 py-0.5 text-[10px] text-amber-700 dark:text-amber-300"
          >
            <RiErrorWarningLine class="h-3 w-3" aria-hidden="true" />
            {{ $st('Unavailable') }}
          </span>
          <span
            v-if="(row.isNew || row.providerId === selectedProviderId) && providerDirty"
            class="rounded-full bg-amber-500/10 px-1.5 py-0.5 text-[10px] text-amber-700 dark:text-amber-300"
            >{{ $st('Unsaved') }}</span
          >
          <span v-else-if="row.isNew" class="rounded-full bg-primary/10 px-1.5 py-0.5 text-[10px] text-primary">{{
            $st('New')
          }}</span>
        </template>
        <template #actions>
          <IconButton
            v-if="expandedProviderKey === row.key"
            variant="ghost"
            size="sm"
            :tooltip="$st('Refresh provider')"
            :aria-label="$st('Refresh provider')"
            :disabled="loading || mutationBusy"
            @click="refreshActiveProvider"
          >
            <RiRefreshLine class="h-4 w-4" :class="loading ? 'animate-spin' : ''" />
          </IconButton>
          <IconButton
            variant="ghost"
            size="sm"
            :tooltip="row.isNew ? $st('Discard new provider') : $st('Delete provider')"
            :aria-label="row.isNew ? $st('Discard new provider') : $st('Delete provider')"
            :disabled="mutationBusy"
            @click="deleteProviderRow(row)"
          >
            <RiDeleteBinLine class="h-4 w-4 text-destructive" />
          </IconButton>
        </template>

        <fieldset
          v-if="draft && expandedProviderKey === row.key"
          :disabled="loading || mutationBusy"
          class="settings-stack"
        >
          <p
            v-if="row.summary?.availability?.state === 'unavailable'"
            class="rounded-md border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-xs text-amber-800 dark:text-amber-200"
            role="status"
          >
            {{ row.summary.availability.reason }}
          </p>
          <SettingsCard
            :title="$st('Provider configuration')"
            :description="$st('Set the provider identifier and connection time limits.')"
            :icon="RiSettings3Line"
          >
            <div class="settings-control-grid">
              <label class="grid min-w-0 gap-1.5">
                <span class="text-xs text-muted-foreground">{{ $st('Provider ID') }}</span>
                <Input
                  :model-value="draft.provider_id"
                  class="font-mono"
                  placeholder="openai"
                  @update:model-value="setProviderId"
                />
              </label>
              <label class="grid min-w-0 gap-1.5">
                <span class="text-xs text-muted-foreground">{{ $st('Base URL') }}</span>
                <Input
                  :model-value="(endpointBaseUrlLocked && endpointBaseUrlDefault) || draft.endpoint.base_url || ''"
                  :placeholder="endpointBaseUrlDefault"
                  :disabled="endpointBaseUrlLocked"
                  type="url"
                  class="font-mono"
                  @update:model-value="setBaseUrl"
                />
              </label>
              <label class="grid min-w-0 gap-1.5">
                <span class="text-xs text-muted-foreground">{{ $st('Request timeout (seconds)') }}</span>
                <Input
                  :model-value="draft.network.request_timeout_secs"
                  type="number"
                  min="0"
                  @update:model-value="setNetworkTimeout('request_timeout_secs', $event)"
                />
              </label>
              <label class="grid min-w-0 gap-1.5">
                <span class="text-xs text-muted-foreground">{{ $st('Connect timeout (seconds)') }}</span>
                <Input
                  :model-value="draft.network.connect_timeout_secs"
                  type="number"
                  min="0"
                  @update:model-value="setNetworkTimeout('connect_timeout_secs', $event)"
                />
              </label>
            </div>
            <label class="mt-3 flex w-fit items-center gap-2 text-xs text-muted-foreground">
              <input
                type="checkbox"
                :checked="draft.enabled"
                @change="updateDraft({ enabled: ($event.target as HTMLInputElement).checked })"
              />
              {{ $st('Enabled') }}
            </label>
            <details class="mt-3 rounded-lg border border-border/60 p-3">
              <summary class="cursor-pointer text-xs font-medium">{{ $st('Protocol paths') }}</summary>
              <div class="settings-control-grid mt-3">
                <label v-for="protocol in protocolPaths" :key="protocol" class="grid min-w-0 gap-1.5">
                  <span class="font-mono text-xs text-muted-foreground">{{ protocol }}</span>
                  <Input
                    :model-value="draft.endpoint.protocol_paths[protocol]"
                    class="font-mono"
                    @update:model-value="setProtocolPath(protocol, $event)"
                  />
                </label>
              </div>
            </details>
          </SettingsCard>

          <SettingsCard :title="$st('Authentication')" :icon="RiKey2Line">
            <div class="grid min-w-0 gap-4">
              <div class="grid min-w-0 gap-1.5">
                <span class="text-xs text-muted-foreground">{{ $st('Authentication method') }}</span>
                <OptionPicker
                  :model-value="draft.auth.method"
                  :options="authMethodOptions"
                  :include-empty="false"
                  :title="$st('Authentication method')"
                  :disabled="authMethodOptions.length === 0"
                  @update:model-value="setAuthMethod"
                />
                <p v-if="authMethodInfo?.description" class="text-xs text-muted-foreground">
                  {{ authMethodInfo.description }}
                </p>
                <p v-if="authMethodsError || !authMethod" class="text-xs text-destructive" role="alert">
                  {{ authMethodsError || $st('This authentication method is unavailable.') }}
                </p>
              </div>

              <template v-if="isApiKeyMethod">
                <div class="grid min-w-0 gap-1.5">
                  <span class="text-xs text-muted-foreground">{{ $st('Key source') }}</span>
                  <SegmentedControl class="grid-cols-2 sm:max-w-md" :aria-label="$st('Key source')">
                    <SegmentedButton
                      size="sm"
                      :active="apiKeySourceMode === 'vault'"
                      @click="setApiKeySourceMode('vault')"
                    >
                      {{ $st('API Key') }}
                    </SegmentedButton>
                    <SegmentedButton size="sm" :active="apiKeySourceMode === 'env'" @click="setApiKeySourceMode('env')">
                      {{ $st('Environment variable') }}
                    </SegmentedButton>
                  </SegmentedControl>
                </div>

                <div v-if="apiKeySourceMode === 'vault'" class="grid min-w-0 gap-3">
                  <div
                    v-if="!showApiKeyInput && draft.auth.credential_id"
                    class="flex flex-wrap items-start justify-between gap-3 rounded-lg border border-border/60 bg-muted/20 p-3"
                  >
                    <div class="min-w-0 space-y-1">
                      <div class="flex flex-wrap items-center gap-2">
                        <span class="inline-flex items-center gap-1.5 text-sm font-medium">
                          <RiCheckLine class="h-4 w-4 shrink-0 text-emerald-600 dark:text-emerald-400" />
                          {{ isStagedCredential ? $st('API key ready to save') : $st('API key configured') }}
                        </span>
                        <span
                          v-if="isStagedCredential"
                          class="rounded-full bg-amber-500/10 px-1.5 py-0.5 text-[10px] text-amber-700 dark:text-amber-300"
                        >
                          {{ $st('Pending save') }}
                        </span>
                      </div>
                      <p class="break-words text-xs text-muted-foreground">
                        {{
                          isStagedCredential
                            ? $st('Save the provider to activate this API key.')
                            : $st('Stored encrypted in Agena credential vault.')
                        }}
                      </p>
                      <p
                        v-if="
                          credentialSummary &&
                          (credentialSummary.account_label || credentialSummary.account_id || credentialSummary.detail)
                        "
                        class="break-words text-xs text-muted-foreground"
                      >
                        {{
                          [credentialSummary.account_label || credentialSummary.account_id, credentialSummary.detail]
                            .filter(Boolean)
                            .join(' · ')
                        }}
                      </p>
                    </div>
                    <div class="flex flex-wrap gap-2">
                      <Button variant="outline" size="sm" :disabled="mutationBusy" @click="startReplaceApiKey">
                        {{ $st('Replace API key') }}
                      </Button>
                      <Button variant="outline" size="sm" :disabled="mutationBusy" @click="disconnectCredential">
                        {{ isStagedCredential ? $st('Remove') : $st('Disconnect') }}
                      </Button>
                    </div>
                  </div>

                  <div v-else class="grid min-w-0 gap-1.5">
                    <div class="flex items-center justify-between gap-2">
                      <label :for="`${userAgentId}-api-key`" class="text-xs text-muted-foreground">
                        {{ replacingApiKey ? $st('New API key') : $st('API Key') }}
                      </label>
                      <Button
                        v-if="replacingApiKey"
                        variant="ghost"
                        size="sm"
                        class="h-6 px-2 text-xs"
                        :disabled="mutationBusy"
                        @click="cancelReplaceApiKey"
                      >
                        {{ $st('Cancel') }}
                      </Button>
                    </div>
                    <div class="relative flex min-w-0 items-center">
                      <Input
                        :id="`${userAgentId}-api-key`"
                        :model-value="pendingApiKey"
                        :type="showApiKey ? 'text' : 'password'"
                        autocomplete="new-password"
                        spellcheck="false"
                        class="pr-9 font-mono"
                        :placeholder="$st('Paste your API key')"
                        @update:model-value="setPendingApiKey"
                      />
                      <IconButton
                        variant="ghost"
                        size="sm"
                        class="absolute right-1"
                        :tooltip="showApiKey ? $st('Hide API key') : $st('Show API key')"
                        :aria-label="showApiKey ? $st('Hide API key') : $st('Show API key')"
                        @click="showApiKey = !showApiKey"
                      >
                        <RiEyeOffLine v-if="showApiKey" class="h-4 w-4" />
                        <RiEyeLine v-else class="h-4 w-4" />
                      </IconButton>
                    </div>
                    <p class="text-xs text-muted-foreground">
                      {{ $st('Stored encrypted in the credential vault and saved automatically with the provider.') }}
                    </p>
                  </div>

                  <div v-if="savedCredentialOptions.length" class="grid min-w-0 gap-1.5">
                    <span class="text-xs text-muted-foreground">{{ $st('Use a saved credential') }}</span>
                    <OptionPicker
                      model-value=""
                      :options="savedCredentialOptions"
                      :include-empty="false"
                      :placeholder="$st('Use a saved credential')"
                      :title="$st('Use a saved credential')"
                      :disabled="mutationBusy"
                      @update:model-value="chooseCredential"
                    />
                  </div>

                  <p v-if="credentialActionError || credentialsError" class="text-xs text-destructive" role="alert">
                    {{ credentialActionError || credentialsError }}
                  </p>
                </div>

                <div v-else class="grid min-w-0 gap-1.5">
                  <label :for="`${userAgentId}-api-key-env`" class="text-xs text-muted-foreground">
                    {{ $st('Environment variable') }}
                  </label>
                  <Input
                    :id="`${userAgentId}-api-key-env`"
                    :model-value="apiKeyEnvVar"
                    class="font-mono"
                    autocomplete="off"
                    spellcheck="false"
                    :placeholder="apiKeyEnvVarPlaceholder"
                    @update:model-value="setApiKeyEnvVar"
                  />
                  <p class="text-xs text-muted-foreground">
                    {{
                      $st(
                        'Reads the API key from this environment variable at runtime without saving the secret in config.',
                      )
                    }}
                  </p>
                  <p
                    v-if="apiKeyEnvVarInvalid"
                    class="rounded-md border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-xs text-amber-800 dark:text-amber-200"
                    role="status"
                  >
                    {{
                      $st(
                        'Enter the environment variable name rather than the secret itself. Switch to API Key to paste a key directly.',
                      )
                    }}
                  </p>
                </div>
              </template>

              <template v-else>
                <PluginContractEditor
                  v-if="hasAuthConfigFields && localizedConfigSchema"
                  :key="draft.auth.method"
                  :node="localizedConfigSchema.root"
                  :model-value="draft.auth.config"
                  :disabled="mutationBusy"
                  inline-optional
                  @update:model-value="setAuthConfig"
                />

                <div
                  v-if="draft.auth.credential_id || authMethod?.requires_credential || savedCredentialOptions.length"
                  class="grid min-w-0 gap-2 rounded-lg border border-border/60 p-3"
                >
                  <div
                    v-if="draft.auth.credential_id || authMethod?.requires_credential"
                    class="flex flex-wrap items-start justify-between gap-2"
                  >
                    <div class="min-w-0 space-y-1">
                      <p class="break-words text-sm font-medium">
                        {{
                          credentialSummary
                            ? credentialLabel(credentialSummary)
                            : draft.auth.credential_id || $st('Sign-in required')
                        }}
                      </p>
                      <p v-if="credentialSummary" class="break-words text-xs text-muted-foreground">
                        {{
                          [credentialSummary.kind_label, credentialSummary.enterprise_host, credentialSummary.detail]
                            .filter(Boolean)
                            .join(' · ')
                        }}
                      </p>
                      <p v-if="credentialExpiry" class="text-xs text-muted-foreground">
                        {{ $st('Expires {time}', { time: credentialExpiry }) }}
                      </p>
                      <p v-if="isStagedCredential" class="text-xs text-muted-foreground">
                        {{ $st('Save the provider to use this credential.') }}
                      </p>
                    </div>
                    <div v-if="draft.auth.credential_id" class="flex flex-wrap gap-2">
                      <Button
                        v-if="authMethod?.supports_refresh && currentCredential?.refresh_supported !== false"
                        variant="outline"
                        size="sm"
                        :disabled="authFlowActive || authFlowBusy || mutationBusy"
                        @click="refreshCredential"
                      >
                        {{ $st('Refresh credential') }}
                      </Button>
                      <Button
                        v-if="selectedLoginFlow && !authFlowActive && !authFlowBusy && !reauthenticating"
                        variant="outline"
                        size="sm"
                        :disabled="mutationBusy"
                        @click="reauthenticating = true"
                      >
                        {{ $st('Re-authenticate') }}
                      </Button>
                      <Button
                        variant="outline"
                        size="sm"
                        :disabled="authFlowActive || authFlowBusy || mutationBusy"
                        @click="disconnectCredential"
                      >
                        {{ $st('Disconnect') }}
                      </Button>
                    </div>
                  </div>
                  <OptionPicker
                    v-if="savedCredentialOptions.length"
                    model-value=""
                    :options="savedCredentialOptions"
                    :include-empty="false"
                    :placeholder="$st('Use a saved credential')"
                    :title="$st('Use a saved credential')"
                    :disabled="authFlowActive || authFlowBusy || mutationBusy"
                    @update:model-value="chooseCredential"
                  />
                  <p v-if="credentialActionError || credentialsError" class="text-xs text-destructive" role="alert">
                    {{ credentialActionError || credentialsError }}
                  </p>
                </div>

                <div
                  v-if="authFlowError || authStep?.kind === 'failed'"
                  class="rounded-md border border-destructive/30 bg-destructive/10 p-2 text-xs text-destructive"
                  role="alert"
                >
                  {{ authFlowError || (authStep?.kind === 'failed' ? authStep.message : '') }}
                </div>
                <div
                  v-if="authFlowActive || authFlowBusy"
                  class="grid min-w-0 gap-3 rounded-lg border border-border/60 p-3"
                  :aria-busy="authFlowBusy"
                >
                  <template v-if="authStep?.kind === 'prompt_form'">
                    <div class="space-y-1">
                      <p class="text-sm font-medium">{{ authStep.title }}</p>
                      <p v-if="authStep.description" class="text-xs text-muted-foreground">
                        {{ authStep.description }}
                      </p>
                    </div>
                    <PluginContractEditor
                      :key="authFlowState?.stepNumber"
                      :node="authStep.schema.root"
                      :model-value="authPromptValues"
                      :disabled="authFlowBusy"
                      inline-optional
                      hide-root-title
                      @update:model-value="authPromptValues = $event"
                    />
                  </template>
                  <div v-if="browserStep" class="grid min-w-0 gap-2">
                    <div class="space-y-1">
                      <p class="text-sm font-medium">{{ $st('Browser authorization is pending') }}</p>
                      <p
                        v-if="browserStep.instructions || browserStep.callback_mode === 'manual_paste'"
                        class="text-xs text-muted-foreground"
                      >
                        {{
                          browserStep.instructions ||
                          $st(
                            'Open the authorization link, finish signing in, then paste the complete callback URL here.',
                          )
                        }}
                      </p>
                    </div>
                    <a
                      v-if="authorizeLink"
                      :href="authorizeLink"
                      target="_blank"
                      rel="noopener noreferrer"
                      class="w-fit text-sm text-primary underline underline-offset-2"
                      >{{ $st('Open authorization page') }}</a
                    >
                    <p v-else class="text-xs text-destructive" role="alert">
                      {{ $st('The service returned an invalid authorization URL.') }}
                    </p>
                    <label
                      v-if="browserStep.callback_mode === 'manual_paste' && authStep?.kind === 'open_browser'"
                      class="grid min-w-0 gap-1.5"
                    >
                      <span class="text-xs text-muted-foreground">{{ $st('Callback URL or authorization code') }}</span>
                      <Input
                        :model-value="authCallbackInput"
                        type="password"
                        autocomplete="off"
                        spellcheck="false"
                        :disabled="authFlowBusy"
                        @update:model-value="authCallbackInput = String($event)"
                        @keydown.enter.prevent="authFlow.submitCallback"
                      />
                    </label>
                  </div>
                  <div v-if="deviceStep" class="grid min-w-0 gap-2">
                    <p class="text-sm font-medium">{{ $st('Device authorization is pending') }}</p>
                    <a
                      v-if="verificationLink"
                      :href="verificationLink"
                      target="_blank"
                      rel="noopener noreferrer"
                      class="w-fit text-sm text-primary underline underline-offset-2"
                      >{{ $st('Open verification page') }}</a
                    >
                    <p v-else class="text-xs text-destructive" role="alert">
                      {{ $st('The service returned an invalid authorization URL.') }}
                    </p>
                    <p class="text-xs text-muted-foreground">
                      {{ $st('Code:') }}
                      <code class="select-all font-mono text-sm text-foreground">{{ deviceStep.user_code }}</code>
                    </p>
                  </div>
                  <p
                    v-if="authStep?.kind === 'pending' || (!authStep && authFlowBusy)"
                    class="text-xs text-muted-foreground"
                    role="status"
                  >
                    {{ authStep?.kind === 'pending' ? authStep.message || $st('Waiting…') : $st('Working…') }}
                  </p>
                  <div class="flex flex-wrap gap-2">
                    <Button
                      v-if="authStep?.kind === 'prompt_form'"
                      size="sm"
                      :disabled="authFlowBusy"
                      @click="authFlow.submitPrompt"
                    >
                      {{ $st('Continue auth') }}
                    </Button>
                    <Button
                      v-if="authStep?.kind === 'open_browser' && browserStep?.callback_mode === 'manual_paste'"
                      size="sm"
                      :disabled="authFlowBusy || !authCallbackInput.trim()"
                      @click="authFlow.submitCallback"
                    >
                      {{ $st('Complete sign-in') }}
                    </Button>
                    <Button variant="ghost" size="sm" @click="cancelAuth">
                      {{ $st('Cancel sign-in') }}
                    </Button>
                  </div>
                </div>
                <div
                  v-else-if="showGeneralLoginFlow && selectedLoginFlow"
                  class="grid min-w-0 gap-3 rounded-lg border border-border/60 p-3"
                >
                  <div v-if="loginFlowOptions.length > 1" class="grid min-w-0 gap-1.5">
                    <span class="text-xs text-muted-foreground">{{ $st('Sign-in method') }}</span>
                    <OptionPicker
                      :model-value="selectedLoginFlow.id"
                      :options="loginFlowOptions"
                      :include-empty="false"
                      :title="$st('Auth login method')"
                      @update:model-value="selectedFlowId = $event"
                    />
                  </div>
                  <p v-if="selectedLoginFlow.description" class="text-xs text-muted-foreground">
                    {{ selectedLoginFlow.description }}
                  </p>
                  <PluginContractEditor
                    v-if="localizedLoginFlowSchema"
                    :key="selectedLoginFlow.id"
                    :node="localizedLoginFlowSchema.root"
                    :model-value="startFormValues"
                    inline-optional
                    hide-root-title
                    @update:model-value="startFormValues = $event"
                  />
                  <div class="flex flex-wrap items-center gap-2">
                    <Button size="sm" variant="outline" :disabled="mutationBusy" @click="startAuth">
                      {{ loginFlowActionLabel }}
                    </Button>
                    <Button
                      v-if="reauthenticating && draft.auth.credential_id"
                      size="sm"
                      variant="ghost"
                      :disabled="mutationBusy"
                      @click="reauthenticating = false"
                    >
                      {{ $st('Cancel') }}
                    </Button>
                  </div>
                </div>
              </template>
            </div>
          </SettingsCard>

          <SettingsCard
            :title="$st('Models and adapters')"
            :description="
              modelListingDescription + ' ' + $st('Selected routes are persisted when you save the Provider.')
            "
            :icon="RiPlugLine"
            :count="selectedModelKeys.size"
          >
            <template #actions>
              <Button
                variant="outline"
                size="sm"
                :disabled="mutationBusy || listingModels || !canListDraftModels || authFlowActive || authFlowBusy"
                @click="listDraftModels"
              >
                <RiRefreshLine class="mr-1.5 h-4 w-4" :class="listingModels ? 'animate-spin' : ''" />
                {{ $st('List provider models') }}
              </Button>
            </template>
            <div class="grid min-w-0 gap-3">
              <SearchInput
                v-if="adapterRows.some((adapter) => adapter.models.length)"
                v-model="modelQuery"
                :placeholder="$st('Search models by name or ID')"
                :input-aria-label="$st('Search provider models')"
              />
              <div v-if="adapterRows.length === 0 && !listingModels" class="text-xs text-muted-foreground">
                {{ $st('No adapter models loaded. Select an adapter and list live models.') }}
              </div>
              <SettingsDisclosureRow
                v-for="adapter in adapterRows"
                :key="adapter.adapter_id"
                class="min-w-0 rounded-lg"
                body-class="p-1.5 sm:p-3"
                :disabled="mutationBusy || listingModels"
                :open="expandedAdapterIds.has(adapter.adapter_id)"
                :label="adapter.adapter_id"
                :summary="adapterRowSummary(adapter)"
                :tone="
                  adapter.validation || adapterFailure(adapter)
                    ? 'error'
                    : selectedAdapterIds.has(adapter.adapter_id)
                      ? 'default'
                      : 'disabled'
                "
                nested
                @toggle="toggleAdapterRow(adapter.adapter_id)"
              >
                <template #leading>
                  <RiPlugLine class="h-4 w-4 shrink-0 text-muted-foreground" />
                </template>
                <template #badges>
                  <span
                    v-if="!supportedAdapterIds.has(adapter.adapter_id)"
                    class="rounded-full bg-muted px-1.5 py-0.5 text-[10px] text-muted-foreground"
                    >{{ $st('unsupported') }}</span
                  >
                  <span
                    v-else-if="selectedAdapterIds.has(adapter.adapter_id)"
                    class="rounded-full bg-emerald-500/10 px-1.5 py-0.5 text-[10px] text-emerald-700 dark:text-emerald-300"
                    >{{ $st('Enabled') }}</span
                  >
                </template>
                <template #actions>
                  <label
                    class="mr-1 inline-flex items-center gap-1.5 rounded-md px-1.5 py-1 text-[10px] text-muted-foreground hover:bg-muted/40"
                    :title="selectedAdapterIds.has(adapter.adapter_id) ? $st('Disable adapter') : $st('Enable adapter')"
                  >
                    <input
                      type="checkbox"
                      :checked="selectedAdapterIds.has(adapter.adapter_id)"
                      :disabled="
                        mutationBusy ||
                        listingModels ||
                        (!supportedAdapterIds.has(adapter.adapter_id) && !selectedAdapterIds.has(adapter.adapter_id))
                      "
                      @change="toggleAdapter(adapter.adapter_id)"
                    />
                    <span>{{ selectedAdapterIds.has(adapter.adapter_id) ? $st('On') : $st('Off') }}</span>
                  </label>
                  <IconButton
                    variant="ghost"
                    size="sm"
                    :tooltip="$st('Delete adapter')"
                    :aria-label="$st('Delete adapter')"
                    :disabled="mutationBusy"
                    @click="deleteAdapter(adapter.adapter_id)"
                  >
                    <RiDeleteBinLine class="h-4 w-4 text-destructive" />
                  </IconButton>
                </template>

                <div v-if="adapterFailure(adapter)" class="mb-2 text-xs text-destructive">
                  {{ adapterFailure(adapter) }}
                </div>
                <div v-if="adapter.userAgent" class="mb-2 grid min-w-0 gap-1.5 rounded-md bg-muted/20 p-2">
                  <label :for="`${userAgentId}-${adapter.adapter_id}`" class="text-xs text-muted-foreground">
                    {{ $st('User-Agent') }}
                  </label>
                  <div class="flex items-center gap-2">
                    <Input
                      :id="`${userAgentId}-${adapter.adapter_id}`"
                      :model-value="adapter.userAgent.value"
                      :disabled="
                        !supportedAdapterIds.has(adapter.adapter_id) || pendingDeletedAdapterIds.has(adapter.adapter_id)
                      "
                      :aria-invalid="adapter.validation?.field === 'user_agent' || undefined"
                      :aria-describedby="
                        [
                          `${userAgentId}-${adapter.adapter_id}-help`,
                          adapter.validation?.field === 'user_agent' && `${userAgentId}-${adapter.adapter_id}-error`,
                        ]
                          .filter(Boolean)
                          .join(' ')
                      "
                      class="font-mono"
                      type="text"
                      :placeholder="defaultUserAgent"
                      dir="ltr"
                      autocomplete="off"
                      :spellcheck="false"
                      @update:model-value="stageAdapterUserAgent(adapter.adapter_id, String($event))"
                    />
                    <Button
                      v-if="adapter.userAgent.value.trim()"
                      class="shrink-0"
                      variant="ghost"
                      size="sm"
                      :disabled="
                        !supportedAdapterIds.has(adapter.adapter_id) || pendingDeletedAdapterIds.has(adapter.adapter_id)
                      "
                      :aria-label="$st('Reset User-Agent')"
                      @click="stageAdapterUserAgent(adapter.adapter_id, '')"
                    >
                      {{ $st('Reset') }}
                    </Button>
                  </div>
                  <p :id="`${userAgentId}-${adapter.adapter_id}-help`" class="text-xs text-muted-foreground">
                    {{
                      adapter.userAgent.hasExtraUserAgentHeader
                        ? $st('Leave blank to use the {header} header from {setting}.', {
                            header: 'User-Agent',
                            setting: 'extra_headers',
                          })
                        : $st('Leave blank to use the default User-Agent ({userAgent}).', {
                            userAgent: defaultUserAgent,
                          })
                    }}
                  </p>
                </div>
                <p
                  v-if="adapter.validation"
                  :id="`${userAgentId}-${adapter.adapter_id}-error`"
                  class="mb-2 break-words rounded-md border border-destructive/30 bg-destructive/10 p-2 text-xs text-destructive"
                  role="alert"
                >
                  {{ adapter.validation.message }}
                </p>
                <div
                  v-if="adapter.models.length"
                  class="mb-2 flex flex-wrap items-center gap-2 rounded-md bg-muted/20 px-2 py-1.5"
                >
                  <span class="text-[10px] text-muted-foreground">
                    {{
                      $st('{count} selected', {
                        count: adapter.models.filter((model) =>
                          selectedModelKeys.has(modelKey(adapter.adapter_id, model.id)),
                        ).length,
                      })
                    }}
                  </span>
                  <div class="ml-auto flex items-center gap-1">
                    <Button
                      variant="ghost"
                      size="sm"
                      class="h-7 px-2 text-[10px]"
                      :disabled="mutationBusy || listingModels || saving || !selectedAdapterIds.has(adapter.adapter_id)"
                      @click="setAdapterModelSelection(adapter, true)"
                    >
                      {{ $st('Select all') }}
                    </Button>
                    <Button
                      variant="ghost"
                      size="sm"
                      class="h-7 px-2 text-[10px]"
                      :disabled="mutationBusy || listingModels || saving || !selectedAdapterIds.has(adapter.adapter_id)"
                      @click="setAdapterModelSelection(adapter, false)"
                    >
                      {{ $st('Select none') }}
                    </Button>
                  </div>
                </div>
                <div class="grid min-w-0 gap-1">
                  <template v-for="model in visibleAdapterModels(adapter)" :key="model.id">
                    <div class="flex min-w-0 items-center gap-2 rounded-md px-2 py-1.5 text-xs hover:bg-muted/40">
                      <input
                        type="checkbox"
                        :checked="selectedModelKeys.has(modelKey(adapter.adapter_id, model.id))"
                        :disabled="mutationBusy || listingModels || !selectedAdapterIds.has(adapter.adapter_id)"
                        @change="toggleModel(adapter.adapter_id, model.id)"
                      />
                      <button
                        type="button"
                        class="min-w-0 flex-1 text-left"
                        :disabled="mutationBusy || listingModels"
                        @click.stop="openModelEditor(adapter.adapter_id, model)"
                      >
                        <span class="block truncate">{{ model.display_name || model.id }}</span>
                        <code
                          v-if="model.display_name"
                          class="block truncate font-mono text-[10px] text-muted-foreground"
                          >{{ model.id }}</code
                        >
                        <span
                          class="mt-0.5 block truncate text-[10px]"
                          :class="
                            catalogMatch(adapter.adapter_id, model.id)
                              ? 'text-emerald-700 dark:text-emerald-300'
                              : 'text-muted-foreground'
                          "
                        >
                          <template v-if="catalogMatch(adapter.adapter_id, model.id)">
                            {{
                              catalogMatchIsManual(adapter.adapter_id, model.id)
                                ? $st('Selected catalog')
                                : $st('Suggested catalog')
                            }}:
                            {{
                              catalogMatch(adapter.adapter_id, model.id)?.display_name ||
                              catalogMatch(adapter.adapter_id, model.id)?.model_id
                            }}
                          </template>
                          <template v-else-if="catalogMatchesLoading">{{ $st('Finding catalog match…') }}</template>
                          <template v-else-if="!catalogMatchesLoaded">{{ $st('Catalog match unavailable') }}</template>
                          <template v-else>{{ $st('No catalog match · choose in model settings') }}</template>
                        </span>
                      </button>
                      <IconButton
                        variant="ghost"
                        size="sm"
                        :tooltip="$st('Edit model')"
                        :aria-label="$st('Edit model')"
                        :disabled="mutationBusy || listingModels"
                        @click.stop="openModelEditor(adapter.adapter_id, model)"
                      >
                        <RiEditLine class="h-3.5 w-3.5" />
                      </IconButton>
                      <IconButton
                        variant="ghost"
                        size="sm"
                        :tooltip="$st('Delete model')"
                        :aria-label="$st('Delete model')"
                        :disabled="mutationBusy"
                        @click.stop="deleteModel(adapter.adapter_id, model.id)"
                      >
                        <RiDeleteBinLine class="h-3.5 w-3.5 text-destructive" />
                      </IconButton>
                    </div>
                    <div
                      v-if="editingModel?.adapterId === adapter.adapter_id && editingModel?.modelId === model.id"
                      class="my-2 grid min-w-0 gap-4 rounded-xl border border-border/70 bg-background/70 p-3 sm:p-4"
                    >
                      <div class="flex flex-wrap items-start justify-between gap-2">
                        <div>
                          <div class="break-all text-sm font-semibold">
                            {{ $st('Model ·') }} {{ editingModel.adapterId }}/{{ editingModel.modelId }}
                          </div>
                          <div class="mt-1 text-xs text-muted-foreground">
                            {{
                              $st(
                                'Customize this model’s name, limits, and capabilities. Changes are saved with the provider.',
                              )
                            }}
                          </div>
                        </div>
                        <Button variant="ghost" size="sm" @click.stop="closeModelEditor()">{{ $st('Close') }}</Button>
                      </div>
                      <div v-if="modelLoading" class="text-sm text-muted-foreground">
                        {{ $st('Loading model configuration…') }}
                      </div>
                      <div v-else-if="!modelValue" class="text-sm text-destructive">{{ modelError }}</div>
                      <template v-else>
                        <div
                          class="min-w-0 rounded-lg border border-border/60 bg-muted/20 p-3"
                          :aria-busy="catalogApplying"
                        >
                          <div class="flex flex-wrap items-center justify-between gap-3">
                            <div class="min-w-0">
                              <div class="text-xs font-medium text-muted-foreground">
                                {{ $st('Catalog template') }}
                              </div>
                              <div v-if="editingCatalogMatch()" class="mt-1 truncate text-sm font-medium">
                                {{ editingCatalogMatch()?.display_name || editingCatalogMatch()?.model_id }}
                                <code class="ml-1 font-mono text-[11px] text-muted-foreground">{{
                                  editingCatalogMatch()?.model_id
                                }}</code>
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
                                  modelCatalogDefaults
                                    ? $st(
                                        'Fields below are pre-filled from this catalog entry. Edit any field to override it, or copy all values into a standalone custom definition.',
                                      )
                                    : $st(
                                        'Choose a catalog model to pre-fill limits and capabilities, or fill in custom values below.',
                                      )
                                }}
                              </p>
                              <p v-if="catalogApplying" class="mt-1 text-xs font-medium text-primary" role="status">
                                {{ $st('Applying catalog template…') }}
                              </p>
                            </div>
                            <div class="flex min-w-0 flex-wrap gap-2">
                              <Button
                                v-if="modelCatalogDefaults && hasCatalogDefinitionOverrides"
                                variant="ghost"
                                size="sm"
                                :disabled="catalogApplying"
                                @click.stop="resetAllCatalogOverrides()"
                                >{{ $st('Reset overrides to catalog') }}</Button
                              >
                              <Button
                                v-if="modelCatalogDefaults"
                                variant="ghost"
                                size="sm"
                                :disabled="catalogApplying"
                                @click.stop="copyCatalogToCustom()"
                                >{{ $st('Copy to custom') }}</Button
                              >
                              <Button
                                v-if="
                                  catalogMatchIsManual(editingModel.adapterId, editingModel.modelId) &&
                                  editingAutomaticMatch()
                                "
                                variant="ghost"
                                size="sm"
                                :disabled="catalogApplying"
                                @click.stop="clearCatalogTemplate()"
                                >{{ $st('Use suggested match') }}</Button
                              >
                              <Button
                                variant="outline"
                                size="sm"
                                :disabled="catalogApplying"
                                @click.stop="catalogPickerOpen = !catalogPickerOpen"
                              >
                                {{ editingCatalogMatch() ? $st('Change catalog model') : $st('Choose catalog model') }}
                              </Button>
                            </div>
                          </div>
                          <div v-if="catalogMatchError" class="mt-2 text-xs text-destructive">
                            {{ catalogMatchError }}
                          </div>
                        </div>
                        <ProviderModelCatalogPicker
                          v-if="catalogPickerOpen"
                          :key="`${editingModel.adapterId}/${editingModel.modelId}`"
                          :initial-query="catalogPickerQuery()"
                          :selected-id="editingCatalogMatch()?.model_id"
                          :suggested-id="editingAutomaticMatch()?.model_id"
                          :disabled="catalogApplying"
                          @select="applyCatalogTemplate($event)"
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
                                    :for="`provider-model-${field.key.replaceAll('.', '-')}`"
                                    class="text-xs text-muted-foreground"
                                    >{{ field.label }}</label
                                  >
                                  <span v-if="field.kind === 'readonly'" class="text-[10px] text-muted-foreground">{{
                                    $st('read-only')
                                  }}</span>
                                  <div v-else-if="modelFieldSource(field.key)" class="flex shrink-0 items-center gap-1">
                                    <span
                                      class="rounded px-1.5 py-px text-[10px] font-medium"
                                      :class="
                                        modelFieldSource(field.key) === 'custom'
                                          ? 'bg-primary/10 text-primary'
                                          : 'bg-muted/60 text-muted-foreground'
                                      "
                                    >
                                      {{ modelFieldSource(field.key) === 'custom' ? $st('Custom') : $st('Catalog') }}
                                    </span>
                                    <button
                                      v-if="modelFieldSource(field.key) === 'custom'"
                                      type="button"
                                      class="inline-flex h-4 w-4 items-center justify-center rounded text-muted-foreground hover:bg-muted hover:text-foreground focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring"
                                      :title="$st('Revert to catalog value')"
                                      :aria-label="$st('Revert to catalog value')"
                                      :disabled="catalogApplying"
                                      @click.stop="resetModelFieldToCatalog(field.key)"
                                    >
                                      <RiResetLeftLine class="h-3 w-3" aria-hidden="true" />
                                    </button>
                                  </div>
                                </div>
                                <div
                                  v-if="field.kind === 'readonly'"
                                  :id="`provider-model-${field.key.replaceAll('.', '-')}`"
                                  class="break-all font-mono text-xs"
                                >
                                  {{ modelFieldValue(field.key) || '—' }}
                                </div>
                                <input
                                  v-else-if="field.kind === 'boolean'"
                                  :id="`provider-model-${field.key.replaceAll('.', '-')}`"
                                  type="checkbox"
                                  class="h-4 w-4 justify-self-start accent-primary"
                                  :checked="modelFieldBooleanValue(field.key)"
                                  :disabled="catalogApplying"
                                  @change="setModelFieldValue(field.key, ($event.target as HTMLInputElement).checked)"
                                />
                                <OptionPicker
                                  v-else-if="field.kind === 'select'"
                                  :id="`provider-model-${field.key.replaceAll('.', '-')}`"
                                  :model-value="modelFieldValue(field.key)"
                                  :options="field.options || []"
                                  :include-empty="field.key === 'lifecycle' || field.key === 'compaction.auto'"
                                  :empty-label="
                                    field.key === 'lifecycle'
                                      ? $st('Default / unset')
                                      : field.key === 'compaction.auto'
                                        ? $st('Inherit global')
                                        : undefined
                                  "
                                  :title="field.label"
                                  :disabled="catalogApplying"
                                  @update:model-value="setModelFieldValue(field.key, $event)"
                                />
                                <textarea
                                  v-else-if="field.kind === 'textarea'"
                                  :id="`provider-model-${field.key.replaceAll('.', '-')}`"
                                  :value="displayModelFieldValue(field.key)"
                                  :placeholder="field.placeholder"
                                  :disabled="catalogApplying"
                                  rows="3"
                                  class="w-full rounded-md border border-input bg-transparent px-3 py-2 text-sm outline-none focus:border-ring"
                                  @input="onModelFieldInput(field, ($event.target as HTMLTextAreaElement).value)"
                                  @blur="onModelFieldBlur(field)"
                                />
                                <Input
                                  v-else
                                  :id="`provider-model-${field.key.replaceAll('.', '-')}`"
                                  :model-value="displayModelFieldValue(field.key)"
                                  :type="field.kind === 'number' ? 'number' : 'text'"
                                  :placeholder="field.placeholder"
                                  :disabled="catalogApplying"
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
                          <p
                            v-if="group.id === 'compaction' && compactionTriggerPreview"
                            class="mt-2.5 text-xs text-muted-foreground"
                          >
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
                                v-model="modelJson"
                                rows="16"
                                spellcheck="false"
                                :disabled="catalogApplying"
                                class="w-full rounded-md border border-input bg-transparent p-3 font-mono text-xs outline-none focus:border-ring"
                                @input="markModelJsonDirty"
                              />
                            </label>
                            <div class="flex flex-wrap items-center gap-2">
                              <Button
                                variant="outline"
                                :disabled="mutationBusy || catalogApplying"
                                @click.stop="applyModelJson"
                                >{{ $st('Apply JSON to provider draft') }}</Button
                              >
                            </div>
                          </div>
                        </details>
                        <div
                          v-if="modelError"
                          class="rounded-lg bg-destructive/5 p-3 text-xs text-destructive"
                          role="alert"
                        >
                          {{ modelError }}
                        </div>
                        <p class="text-xs leading-relaxed text-muted-foreground">
                          {{ $st('Model field changes are staged automatically and saved with the Provider.') }}
                        </p>
                      </template>
                    </div>
                  </template>
                  <div
                    v-if="visibleAdapterModels(adapter).length === 0"
                    class="px-2 py-3 text-xs text-muted-foreground"
                  >
                    {{ modelQuery ? $st('No models match this search.') : $st('No models listed.') }}
                  </div>
                </div>
              </SettingsDisclosureRow>
              <details class="min-w-0 rounded-lg border border-dashed border-border/70">
                <summary class="cursor-pointer px-3 py-3 text-sm font-medium">
                  {{ $st('Add a model manually') }}
                </summary>
                <div
                  class="grid min-w-0 gap-3 border-t border-border/50 p-3 sm:grid-cols-[minmax(0,1fr)_minmax(0,1fr)_auto] sm:items-end"
                >
                  <label class="grid min-w-0 gap-1.5">
                    <span class="text-xs text-muted-foreground">{{ $st('Adapter') }}</span>
                    <OptionPicker
                      :model-value="manualModelAdapterId"
                      :options="manualModelAdapterOptions"
                      :include-empty="false"
                      :placeholder="$st('Select adapter')"
                      :title="$st('Adapter for manual model')"
                      monospace
                      :disabled="mutationBusy || listingModels || manualModelAdapterOptions.length === 0"
                      @update:model-value="manualModelAdapterId = $event"
                    />
                  </label>
                  <label class="grid min-w-0 gap-1.5">
                    <span class="text-xs text-muted-foreground">{{ $st('Add model id') }}</span>
                    <Input
                      v-model="newModelId"
                      class="font-mono"
                      placeholder="model-name"
                      @keydown.enter="addManualModel"
                    />
                  </label>
                  <Button
                    variant="outline"
                    size="sm"
                    :disabled="mutationBusy || listingModels || !newModelId.trim() || !manualModelAdapterId"
                    @click="addManualModel"
                    ><RiAddLine class="mr-1.5 h-4 w-4" /> {{ $st('Add model') }}</Button
                  >
                </div>
              </details>
            </div>
          </SettingsCard>
        </fieldset>
        <div v-else-if="loading" class="py-6 text-center text-sm text-muted-foreground">
          {{ $st('Loading provider draft…') }}
        </div>
      </SettingsDisclosureRow>

      <div
        v-if="providerRows.length === 0 && !loading"
        class="rounded-lg border border-dashed border-border/60 px-4 py-8 text-center text-sm text-muted-foreground"
      >
        {{ $st('No providers configured. Create one to get started.') }}
      </div>
      <div
        v-else-if="filteredProviderRows.length === 0"
        class="rounded-lg border border-dashed border-border/60 px-4 py-8 text-center text-sm text-muted-foreground"
      >
        {{ $st('No providers match this search.') }}
      </div>
    </div>
    <SettingsSaveBar
      v-if="draft && (providerDirty || saving)"
      :dirty="providerDirty"
      :saving="saving"
      :disabled="mutationBusy || loading || listingModels || catalogApplying"
      :save-disabled="!draft.provider_id.trim() || authFlowActive || authFlowBusy"
      :error="error"
      :save-label="$st('Save provider changes')"
      sticky
      @save="saveDraft"
      @discard="discardProviderChanges"
    />
  </section>
</template>
