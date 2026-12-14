<script setup lang="ts">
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
  RiKey2Line,
  RiPlugLine,
  RiRefreshLine,
  RiSettings3Line,
  RiSparklingLine,
} from '@remixicon/vue'

import PluginContractEditor from './PluginContractEditor.vue'
import ProviderStudioModelEditor from './ProviderStudioModelEditor.vue'
import SettingsCard from './SettingsCard.vue'
import SettingsSaveBar from './SettingsSaveBar.vue'
import SettingsToggle from './SettingsToggle.vue'
import SettingsListDetail from './workbench/SettingsListDetail.vue'
import type { CatalogPickerModel } from '@/components/settings/providerModelCatalogTypes'
import Button from '@/components/ui/Button.vue'
import IconButton from '@/components/ui/IconButton.vue'
import Input from '@/components/ui/Input.vue'
import OptionPicker from '@/components/ui/OptionPicker.vue'
import SearchInput from '@/components/ui/SearchInput.vue'
import SegmentedButton from '@/components/ui/SegmentedButton.vue'
import SegmentedControl from '@/components/ui/SegmentedControl.vue'
import { usePaneVisibility } from '@/composables/usePaneVisibility'
import { settingsText as st } from '@/i18n/settingsText'
import { apiJson, apiResponse } from '@/lib/api'
import { confirmAction } from '@/lib/appConfirm'
import { mutateModelConfiguration, mutateModelConfigurationNoContent } from '@/lib/modelConfigurationApi'
import { useToastsStore } from '@/stores/toasts'
import type { JsonValue } from '@/types/json'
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
import {
  MODEL_CATALOG_DEFINITION_KEYS,
  canonicalizeModelConfig,
  cloneJson,
  rawModelPathValue,
  type LooseRecord,
  type ProviderModel,
} from './providerStudioModelConfig'
import {
  providerAdapterModels,
  type ProviderAdapterModelsRecord,
  type ProviderAdapterModelsResponse,
} from '@/components/settings/providerStudioModelLists'
import {
  DEFAULT_PROTOCOL_PATHS,
  adapterDescriptor,
  previewAdapterRequestUrl,
  providerQuickPresets,
  sortAdapterIds,
  suggestProviderIdFromUrl,
  type ProviderQuickPreset,
} from './providerStudioPresets'
import {
  adapterUserAgentView,
  providerDraftValidation,
  validationAdapterId,
  type ProviderDraftValidation,
} from './providerStudioUserAgent'
import { useProviderAuthFlow } from './useProviderAuthFlow'
import { useSettingsDraftGuard } from './useSettingsDraftGuard'

type AdapterModels = ProviderAdapterModelsRecord<ProviderModel>

type AdapterRow = AdapterModels & {
  descriptor: ReturnType<typeof adapterDescriptor>
  userAgent: ReturnType<typeof adapterUserAgentView>
  validation?: ProviderDraftValidation
}

type AdapterModelsResponse = ProviderAdapterModelsResponse<ProviderModel>

type ProviderRow = {
  key: string
  providerId: string
  summary: ProviderSummary | null
  isNew: boolean
}

const toasts = useToastsStore()
const visible = usePaneVisibility()
const userAgentId = useId()
const apiKeyInputId = useId()
const envVarInputId = useId()
const NEW_PROVIDER_ROW_KEY = '__new__'
const defaultUserAgent = 'agena/<version>'
const protocolPaths: Array<keyof ProviderProtocolPaths> = ['openai', 'anthropic', 'gemini']
const credentialExpiryFormat = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'short' })

const loading = ref(false)
const saving = ref(false)
const error = ref('')
const adapterValidation = ref<ProviderDraftValidation | null>(null)
const providers = ref<ProviderSummary[]>([])
const selectedProviderId = ref('')
const activeRowKey = ref('')
const detailOpen = ref(false)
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

// Streamlined auth editor state
const apiKeySourceMode = ref<ApiKeySourceMode>('vault')
const pendingApiKey = ref('')
const showApiKey = ref(false)
const replacingApiKey = ref(false)
const reauthenticating = ref(false)
const stashedVaultCredential = ref<{ credential_id: string; credential_summary: CredentialSummary | null } | null>(null)
const stashedEnvVar = ref('')
const providerIdManuallyEdited = ref(false)
const lastSuggestedProviderId = ref('')
const activePresetId = ref('')
const advancedOpen = ref(false)

// Inline model editor state
const modelConfigValues = ref<Record<string, LooseRecord>>({})
const modelCatalogDefaultsByKey = ref<Record<string, LooseRecord | null>>({})
const editingModel = ref<{ adapterId: string; modelId: string } | null>(null)
const modelValue = ref<LooseRecord | null>(null)
const modelCatalogDefaults = ref<LooseRecord | null>(null)
const modelJson = ref('')
const modelJsonDirty = ref(false)
const modelLoading = ref(false)
const modelError = ref('')
const configuredAdapterIds = ref<Set<string>>(new Set())
const configuredModelKeys = ref<Set<string>>(new Set())
const pendingDeletedAdapterIds = ref<Set<string>>(new Set())
const pendingDeletedModelKeys = ref<Set<string>>(new Set())
const catalogMatches = ref<Record<string, CatalogPickerModel>>({})
const manualCatalogSelections = ref<Record<string, CatalogPickerModel>>({})
const clearedCatalogSelections = ref<Set<string>>(new Set())
const catalogMatchesLoading = ref(false)
const catalogMatchesLoaded = ref(false)
const catalogMatchError = ref('')
const catalogApplying = ref(false)
const mutationBusy = ref(false)
const editorDirty = ref(false)

let modelJsonSyncTimer: ReturnType<typeof setTimeout> | null = null
let draftRequestGeneration = 0
let modelListingGeneration = 0
let modelEditorGeneration = 0
let catalogMatchGeneration = 0
let catalogApplyGeneration = 0

const presets = computed(() => providerQuickPresets())
const isNewProvider = computed(() => Boolean(draft.value && !String(draft.value.source_provider_id || '').trim()))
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
  return Boolean(root && (root.kind !== 'object' || root.fields?.length))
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
  visible: computed(() => visible.value && Boolean(activeRowKey.value)),
  onCompleted(methodId, step, credential) {
    if (draft.value?.auth.method !== methodId) return
    if (credential) rememberCredential(credential)
    reauthenticating.value = false
    attachCredential(step.credential_id, step.summary)
    toasts.push('success', st('Authentication completed'))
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
const verificationLink = computed(() =>
  authLink(deviceStep.value?.verification_uri_complete || deviceStep.value?.verification_uri),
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
  const expiresAt = credentialSummary.value?.expires_at_ms
  return typeof expiresAt === 'number' && Number.isFinite(expiresAt)
    ? credentialExpiryFormat.format(new Date(expiresAt))
    : ''
})

const savedCredentialOptions = computed(() =>
  credentials.value
    .filter((item) => item.method_id === draft.value?.auth.method && item.state.state === 'active')
    .map((item) => ({
      value: item.credential_id,
      label: credentialLabel(item.summary),
      description: [item.summary.kind_label, item.summary.enterprise_host, item.summary.detail]
        .filter(Boolean)
        .join(' · '),
    })),
)

const endpointBaseUrlLocked = computed(
  () => authMethod.value?.dialect?.lock_base_url === true || draft.value?.dialect?.lock_base_url === true,
)

const endpointBaseUrlDefault = computed(
  () => authMethod.value?.dialect?.default_base_url || draft.value?.dialect?.default_base_url || '',
)

const effectiveBaseUrl = computed(
  () => (endpointBaseUrlLocked.value && endpointBaseUrlDefault.value) || draft.value?.endpoint.base_url || '',
)

const supportedAdapterIds = computed(() => new Set(compatibleAdapterIds(authMethod.value)))

const activeProviderSummary = computed(
  () => providers.value.find((item) => item.provider_id === selectedProviderId.value) ?? null,
)

const providerRows = computed<ProviderRow[]>(() => {
  const rows: ProviderRow[] = providers.value.map((provider) => ({
    key: provider.provider_id,
    providerId: provider.provider_id,
    summary: provider,
    isNew: false,
  }))
  if (isNewProvider.value) {
    rows.unshift({ key: NEW_PROVIDER_ROW_KEY, providerId: '', summary: null, isNew: true })
  }
  return rows
})

const filteredProviderRows = computed(() => {
  const query = providerQuery.value.trim().toLowerCase()
  if (!query) return providerRows.value
  return providerRows.value.filter(
    (row) => row.key === activeRowKey.value || providerSearchText(row).includes(query),
  )
})

const providerDirty = computed(() => {
  if (!draft.value) return false
  if (isNewProvider.value) return true
  return Boolean(
    editorDirty.value ||
      pendingApiKey.value.trim() ||
      Object.values(draft.value.adapters).some((adapter) => adapter.user_agent_edit) ||
      modelJsonDirty.value ||
      pendingDeletedAdapterIds.value.size ||
      pendingDeletedModelKeys.value.size,
  )
})

const adapterRows = computed<AdapterRow[]>(() => {
  const byId = new Map(adapterModels.value.map((adapter) => [adapter.adapter_id, adapter]))
  const adapterDrafts = draft.value?.adapters ?? {}
  const orderedIds = sortAdapterIds([
    ...supportedAdapterIds.value,
    ...configuredAdapterIds.value,
    ...byId.keys(),
    ...Object.keys(adapterDrafts),
  ])
  return orderedIds.map((adapterId) => {
    const existing = byId.get(adapterId)
    const staged = adapterDrafts[adapterId]
    const validation = adapterValidation.value
    return {
      adapter_id: adapterId,
      enabled: selectedAdapterIds.value.has(adapterId),
      resolved_base_url: existing?.resolved_base_url,
      failure: existing?.failure,
      models: existing?.models || [],
      descriptor: adapterDescriptor(adapterId),
      userAgent: adapterUserAgentView(adapterId, staged?.configured_user_agent, staged?.user_agent_edit),
      validation: validation && validationAdapterId(validation) === adapterId ? validation : undefined,
    }
  })
})

const enabledAdapterRows = computed(() => adapterRows.value.filter((adapter) => adapter.enabled))

const httpAdapterRows = computed(() => adapterRows.value.filter((adapter) => adapter.userAgent !== null))

const hasAdvancedValidationError = computed(() =>
  adapterRows.value.some((adapter) => adapter.validation?.field === 'user_agent'),
)

const resolvedEndpointPreviews = computed(() => {
  if (!draft.value) return []
  const base = effectiveBaseUrl.value
  if (!base.trim()) return []
  return enabledAdapterRows.value
    .map((adapter) => ({
      adapterId: adapter.adapter_id,
      label: adapter.descriptor.label,
      url: previewAdapterRequestUrl(base, draft.value!.endpoint.protocol_paths, adapter.adapter_id),
    }))
    .filter((entry): entry is { adapterId: string; label: string; url: string } => Boolean(entry.url))
})

const manualModelAdapterOptions = computed(() =>
  adapterRows.value
    .filter((adapter) => selectedAdapterIds.value.has(adapter.adapter_id) && supportedAdapterIds.value.has(adapter.adapter_id))
    .map((adapter) => ({
      value: adapter.adapter_id,
      label: adapter.descriptor.label,
      description: adapter.adapter_id,
    })),
)

const authReadyForDiscovery = computed(() => {
  if (!authMethod.value || !draft.value) return false
  if (isApiKeyMethod.value) {
    if (apiKeySourceMode.value === 'env') {
      return Boolean(apiKeyEnvVar.value.trim()) && !apiKeyEnvVarInvalid.value
    }
    return Boolean(draft.value.auth.credential_id || pendingApiKey.value.trim())
  }
  if (authMethod.value.requires_credential) return Boolean(draft.value.auth.credential_id)
  return true
})

const hasListingEndpointOrId = computed(() =>
  Boolean(
    draft.value?.provider_id.trim() ||
      effectiveBaseUrl.value.trim() ||
      endpointBaseUrlDefault.value.trim(),
  ),
)

const canListDraftModels = computed(
  () =>
    selectedAdapterIds.value.size > 0 &&
    selectedAdaptersAreSupported() &&
    authReadyForDiscovery.value &&
    hasListingEndpointOrId.value,
)

const modelListingHint = computed(() => {
  if (selectedAdapterIds.value.size === 0) return st('Select at least one API protocol to fetch or add models.')
  if (!selectedAdaptersAreSupported()) return st('Disable unsupported protocols before fetching models.')
  if (!authReadyForDiscovery.value) {
    if (isApiKeyMethod.value) {
      return apiKeySourceMode.value === 'env'
        ? st('Enter an environment variable name to fetch models, or add model IDs manually.')
        : st('Enter an API key to fetch models, or add model IDs manually.')
    }
    return st('Complete authentication to fetch models.')
  }
  if (!hasListingEndpointOrId.value) return st('Enter a Base URL or Provider ID to fetch models.')
  return st('Fetch live models from this provider, add model IDs manually, or save without a model list.')
})

const canSaveDraft = computed(
  () =>
    Boolean(draft.value) &&
    Boolean(draft.value?.provider_id.trim()) &&
    (!isNewProvider.value || selectedAdapterIds.value.size > 0) &&
    !authFlowActive.value &&
    !authFlowBusy.value,
)

const saveDisabledHint = computed(() => {
  if (!draft.value) return ''
  if (!draft.value.provider_id.trim()) return st('Enter a Provider ID to save.')
  if (isNewProvider.value && selectedAdapterIds.value.size === 0) return st('Select at least one API protocol to save.')
  return ''
})

function markEditorDirty() {
  editorDirty.value = true
}

function modelKey(adapterId: string, modelId: string): string {
  return `${adapterId}\u001f${modelId}`
}

function visibleAdapterModels(adapter: AdapterModels) {
  const query = modelQuery.value.trim().toLowerCase()
  return adapter.models.filter(
    (model) =>
      !query ||
      `${model.id} ${model.display_name || ''}`.toLowerCase().includes(query) ||
      (editingModel.value?.adapterId === adapter.adapter_id && editingModel.value?.modelId === model.id),
  )
}

function adapterFailure(adapter: AdapterModels): string {
  return String(adapter.failure?.user?.fallback || adapter.failure?.rendered || adapter.failure?.message || '').trim()
}

function adapterModelCountSummary(adapter: AdapterRow): string {
  const selectedCount = adapter.models.filter((model) =>
    selectedModelKeys.value.has(modelKey(adapter.adapter_id, model.id)),
  ).length
  if (adapter.models.length === 0) return st('0 models')
  if (selectedCount === adapter.models.length) {
    return st('{count} models', { count: adapter.models.length })
  }
  return st('{selected} of {total} models', { selected: selectedCount, total: adapter.models.length })
}

function authMethodDisplayName(methodId?: string): string {
  if (!methodId) return ''
  const found = authMethods.value.find((item) => item.id === methodId)
  return found ? localizeAuthMethod(found, st).label : methodId
}

function providerRowLabel(row: ProviderRow): string {
  if (row.isNew) return String(draft.value?.provider_id || '').trim() || st('New provider')
  return row.summary?.provider_id || row.providerId
}

function providerRowSummary(row: ProviderRow): string {
  if (row.isNew) return st('Not saved yet')
  const adapters = row.summary?.adapters || []
  const enabled = adapters.filter((adapter) => adapter.enabled)
  const modelTotal = adapters.reduce((total, adapter) => total + (adapter.configured_model_count || 0), 0)
  const methodLabel = authMethodDisplayName(row.summary?.auth_method)
  const modelsText = st('{models} models · {enabled} enabled adapters', {
    models: modelTotal,
    enabled: enabled.length,
  })
  return methodLabel ? `${methodLabel} · ${modelsText}` : modelsText
}

function providerSearchText(row: ProviderRow): string {
  if (row.isNew) return `${draft.value?.provider_id || ''} ${st('New provider')}`.toLowerCase()
  const parts = [row.providerId, row.summary?.auth_method || '', authMethodDisplayName(row.summary?.auth_method)]
  for (const adapter of row.summary?.adapters || []) {
    parts.push(adapter.adapter_id, adapterDescriptor(adapter.adapter_id).label)
  }
  if (row.providerId === selectedProviderId.value) {
    for (const adapter of adapterModels.value) {
      parts.push(adapter.adapter_id)
      for (const model of adapter.models) parts.push(model.id, model.display_name || '')
    }
  }
  return parts.join(' ').toLowerCase()
}

function resetStartForm() {
  const schema = selectedLoginFlow.value?.input_schema
  startFormValues.value = schema ? settingsFormDefaults(schema) : {}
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

function selectedAdaptersAreSupported(): boolean {
  return [...selectedAdapterIds.value].every((adapterId) => supportedAdapterIds.value.has(adapterId))
}

function syncManualModelAdapter() {
  const options = manualModelAdapterOptions.value
  if (!options.some((option) => option.value === manualModelAdapterId.value)) {
    manualModelAdapterId.value = options[0]?.value || ''
  }
}

function clearModelJsonSyncTimer() {
  if (modelJsonSyncTimer) {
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

function invalidateModelListing() {
  ++modelListingGeneration
  listingModels.value = false
}

function providerDraftIdentity(value: ProviderConfigDraft | null): string {
  if (!value) return ''
  return `${String(value.source_provider_id || '').trim()}\u001f${String(value.provider_id || '').trim()}`
}

function providerDraftForRequest(value: ProviderConfigDraft, includeUserAgentEdits = false): ProviderConfigDraft {
  const method = authMethods.value.find((candidate) => candidate.id === value.auth.method)
  const schema = method ? publicAuthConfigSchema(method.config_schema) : undefined
  const supported = method ? new Set(compatibleAdapterIds(method)) : null
  const copy = cloneJson(value)
  const adapters: ProviderConfigDraft['adapters'] = {}
  for (const [adapterId, adapter] of Object.entries(copy.adapters || {})) {
    if (supported && !supported.has(adapterId)) continue
    const nextAdapter: ProviderConfigDraft['adapters'][string] = { settings: adapter.settings ?? {} }
    if (includeUserAgentEdits && adapter.user_agent_edit) {
      nextAdapter.user_agent_edit =
        adapter.user_agent_edit.mode === 'custom'
          ? { mode: 'custom', user_agent: adapter.user_agent_edit.user_agent.trim() }
          : { mode: 'default' }
    }
    adapters[adapterId] = nextAdapter
  }
  const rawConfig = publicAuthConfig(copy.auth.config, schema)
  const config = isApiKeyAuthMethod(method, schema) ? normalizedApiKeyConfig(rawConfig) : rawConfig
  copy.auth = {
    ...copy.auth,
    config,
  }
  copy.adapters = adapters
  return copy
}

function showDraftValidation(reason: unknown): boolean {
  const validation = providerDraftValidation(reason)
  if (!validation) return false
  adapterValidation.value = validation
  const adapterId = validationAdapterId(validation)
  if (
    validation.field === 'user_agent' &&
    adapterId &&
    httpAdapterRows.value.some((row) => row.adapter_id === adapterId)
  ) {
    advancedOpen.value = true
    error.value = ''
  } else {
    error.value = validation.message
  }
  return true
}

function providerEditorStateFingerprint(
  currentDraft: ProviderConfigDraft | null = draft.value,
  currentAdapterModels: AdapterModels[] = adapterModels.value,
  currentSelectedAdapters: Set<string> = selectedAdapterIds.value,
  currentSelectedModels: Set<string> = selectedModelKeys.value,
  currentModelConfigs: Record<string, LooseRecord> = modelConfigValues.value,
  pendingKey: string = pendingApiKey.value,
): string {
  return JSON.stringify({
    draft: currentDraft,
    adapterModels: currentAdapterModels,
    selectedAdapters: [...currentSelectedAdapters].sort(),
    selectedModels: [...currentSelectedModels].sort(),
    modelConfigs: currentModelConfigs,
    deletedAdapters: [...pendingDeletedAdapterIds.value].sort(),
    deletedModels: [...pendingDeletedModelKeys.value].sort(),
    pending_api_key: pendingKey,
  })
}

function updateDraft(patch: Partial<ProviderConfigDraft>) {
  if (!draft.value) return
  draft.value = { ...draft.value, ...patch }
  adapterValidation.value = null
  error.value = ''
  markEditorDirty()
  invalidateModelListing()
}

function setProviderId(value: string | number) {
  const next = String(value)
  providerIdManuallyEdited.value = Boolean(next.trim())
  void authFlow.reset()
  updateDraft({ provider_id: next })
}

function setBaseUrl(value: string | number) {
  if (!draft.value) return
  const raw = String(value)
  const trimmed = raw.trim()
  const patch: Partial<ProviderConfigDraft> = {
    endpoint: { ...draft.value.endpoint, base_url: trimmed || null },
  }
  if (isNewProvider.value && !providerIdManuallyEdited.value) {
    const currentId = draft.value.provider_id.trim()
    if (!currentId || currentId === lastSuggestedProviderId.value) {
      const suggested = suggestProviderIdFromUrl(trimmed)
      if (suggested) {
        patch.provider_id = suggested
        lastSuggestedProviderId.value = suggested
      }
    }
  }
  updateDraft(patch)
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

function setApiKeySourceMode(mode: ApiKeySourceMode) {
  if (!draft.value || !isApiKeyMethod.value || apiKeySourceMode.value === mode) return
  void authFlow.reset()
  credentialActionError.value = ''
  error.value = ''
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
  if (adapterValidation.value && validationAdapterId(adapterValidation.value) === adapterId) {
    adapterValidation.value = null
  }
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
  if (!draft.value) return
  const nextConfig = id && isApiKeyMethod.value ? withoutApiKeyEnvVar(draft.value.auth.config) : { ...draft.value.auth.config }
  updateDraft({ auth: { ...draft.value.auth, credential_id: id, credential_summary: summary, config: nextConfig } })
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

function chooseCredential(id: string) {
  return runCredentialAction(async (generation) => {
    const credential = await apiJson<ProviderAuthCredentialResource>(providerCredentialPath(id))
    if (generation !== draftRequestGeneration) return
    if (credential.method_id !== draft.value?.auth.method) {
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
  if (!id) return
  return runCredentialAction(async (generation) => {
    const credential = await apiJson<ProviderAuthCredentialResource>(`${providerCredentialPath(id)}/refresh`, {
      method: 'POST',
    })
    if (generation !== draftRequestGeneration) return
    rememberCredential(credential)
    if (draft.value?.auth.credential_id === id) {
      draft.value = { ...draft.value, auth: { ...draft.value.auth, credential_summary: credential.summary } }
    }
    toasts.push('success', st('Credential refreshed'))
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

function applyPreset(preset: ProviderQuickPreset) {
  if (!draft.value || !isNewProvider.value || mutationBusy.value) return
  activePresetId.value = preset.id
  void authFlow.reset()
  credentialActionError.value = ''
  selectedFlowId.value = ''
  resetAuthEditorState('vault', '')
  providerIdManuallyEdited.value = Boolean(preset.providerId)
  lastSuggestedProviderId.value = ''

  const targetMethod =
    authMethods.value.find((candidate) => candidate.id === preset.authMethod) ||
    authMethods.value.find((candidate) => candidate.id === 'core.api_key') ||
    authMethod.value
  const methodId = targetMethod?.id || preset.authMethod
  const schema = targetMethod ? publicAuthConfigSchema(targetMethod.config_schema) : undefined
  const supported = new Set(compatibleAdapterIds(targetMethod))
  const chosenAdapters = preset.adapters.filter((id) => supported.has(id))
  const fallbackAdapters = chosenAdapters.length ? chosenAdapters : [...supported].slice(0, 1)

  draft.value = {
    ...draft.value,
    provider_id: preset.providerId,
    enabled: true,
    endpoint: {
      base_url: preset.baseUrl || null,
      protocol_paths: { ...DEFAULT_PROTOCOL_PATHS, ...(preset.protocolPaths || {}) },
    },
    auth: {
      method: methodId,
      config: schema ? publicAuthConfig(settingsFormDefaults(schema), schema) : {},
      credential_id: null,
      credential_summary: null,
    },
    adapters: {},
  }
  adapterModels.value = []
  selectedAdapterIds.value = new Set(fallbackAdapters)
  selectedModelKeys.value = new Set()
  syncManualModelAdapter()
  error.value = ''
  adapterValidation.value = null
  markEditorDirty()
  invalidateModelListing()
}

async function loadProviders() {
  providers.value = await apiJson<ProviderSummary[]>('/api/v1/providers')
}

async function loadAuthMethods() {
  authMethodsError.value = ''
  try {
    const response = await apiJson<{ methods: AuthMethodDescriptor[] }>(`${providerAuthPath}/methods`)
    authMethods.value = Array.isArray(response?.methods) ? response.methods : []
  } catch (reason) {
    authMethodsError.value = reason instanceof Error ? reason.message : String(reason)
  }
}

async function loadCredentials() {
  credentialsError.value = ''
  try {
    const response = await apiJson<{ credentials: ProviderAuthCredentialResource[] }>(`${providerAuthPath}/credentials`)
    credentials.value = Array.isArray(response?.credentials) ? response.credentials : []
  } catch (reason) {
    credentialsError.value = reason instanceof Error ? reason.message : String(reason)
  }
}

function catalogMatch(adapterId: string, modelId: string): CatalogPickerModel | null {
  const key = modelKey(adapterId, modelId)
  if (clearedCatalogSelections.value.has(key)) return catalogMatches.value[key] ?? null
  return manualCatalogSelections.value[key] ?? catalogMatches.value[key] ?? null
}

function catalogMatchIsManual(adapterId: string, modelId: string): boolean {
  const key = modelKey(adapterId, modelId)
  return !clearedCatalogSelections.value.has(key) && Boolean(manualCatalogSelections.value[key])
}

function editingCatalogMatch(): CatalogPickerModel | null {
  const editing = editingModel.value
  return editing ? catalogMatch(editing.adapterId, editing.modelId) : null
}

function editingAutomaticMatch(): CatalogPickerModel | null {
  const editing = editingModel.value
  return editing ? (catalogMatches.value[modelKey(editing.adapterId, editing.modelId)] ?? null) : null
}

function catalogPickerQuery(): string {
  const editing = editingModel.value
  if (!editing) return ''
  return editingCatalogMatch()?.model_id || editing.modelId
}

function savedCatalogMatches(): Record<string, CatalogPickerModel> {
  const out: Record<string, CatalogPickerModel> = {}
  for (const adapter of adapterModels.value) {
    for (const model of adapter.models) {
      const pinnedId = typeof model.pinned_catalog_model_id === 'string' ? model.pinned_catalog_model_id.trim() : ''
      if (!pinnedId) continue
      const key = modelKey(adapter.adapter_id, model.id)
      const existing = manualCatalogSelections.value[key]
      out[key] =
        existing && existing.model_id === pinnedId
          ? existing
          : {
              model_id: pinnedId,
              display_name: model.display_name || undefined,
            }
    }
  }
  return out
}

async function refreshCatalogMatches() {
  const generation = ++catalogMatchGeneration
  const items = adapterModels.value.flatMap((adapter) =>
    adapter.models.map((model) => ({
      key: modelKey(adapter.adapter_id, model.id),
      model_id: model.id,
      pinned_catalog_model_id:
        typeof model.pinned_catalog_model_id === 'string' && model.pinned_catalog_model_id.trim()
          ? model.pinned_catalog_model_id.trim()
          : undefined,
    })),
  )
  const keys = new Set(items.map((item) => item.key))
  manualCatalogSelections.value = {
    ...savedCatalogMatches(),
    ...Object.fromEntries(Object.entries(manualCatalogSelections.value).filter(([key]) => keys.has(key))),
  }
  clearedCatalogSelections.value = new Set([...clearedCatalogSelections.value].filter((key) => keys.has(key)))
  if (!items.length) {
    catalogMatches.value = {}
    catalogMatchesLoading.value = false
    catalogMatchesLoaded.value = true
    return
  }
  catalogMatchesLoading.value = true
  try {
    const response = await apiJson<{
      items: Array<{ key: string; match?: CatalogPickerModel | null; pinned?: CatalogPickerModel | null }>
    }>('/api/v1/model-catalog/match', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ items }),
    })
    if (generation !== catalogMatchGeneration) return
    const next: Record<string, CatalogPickerModel> = {}
    const nextPinned: Record<string, CatalogPickerModel> = {}
    for (const item of response?.items || []) {
      if (item.match) next[item.key] = item.match
      if (item.pinned) nextPinned[item.key] = item.pinned
    }
    catalogMatches.value = next
    manualCatalogSelections.value = {
      ...manualCatalogSelections.value,
      ...Object.fromEntries(
        Object.entries(nextPinned).filter(
          ([key, pinned]) =>
            !clearedCatalogSelections.value.has(key) &&
            (!manualCatalogSelections.value[key] || manualCatalogSelections.value[key].model_id === pinned.model_id),
        ),
      ),
    }
    catalogMatchesLoaded.value = true
  } catch {
    if (generation !== catalogMatchGeneration) return
    catalogMatchesLoaded.value = false
  } finally {
    if (generation === catalogMatchGeneration) catalogMatchesLoading.value = false
  }
}

async function loadDraft(providerId?: string, initialPreset?: ProviderQuickPreset) {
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
  advancedOpen.value = false
  providerIdManuallyEdited.value = Boolean(providerId)
  lastSuggestedProviderId.value = ''
  activePresetId.value = ''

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
    selectedProviderId.value = providerId || ''
    activeRowKey.value = providerId || NEW_PROVIDER_ROW_KEY
    detailOpen.value = true
    resetAuthEditorState(apiKeySourceForDraft(nextDraft.auth), apiKeyEnvVarValue(nextDraft.auth.config))

    if (!providerId) {
      const preset = initialPreset || presets.value[0]
      if (preset && authMethods.value.some((candidate) => candidate.id === preset.authMethod)) {
        applyPreset(preset)
      } else {
        const supported = compatibleAdapterIds(authMethod.value)
        selectedAdapterIds.value = new Set(supported.slice(0, 1))
        syncManualModelAdapter()
      }
      pendingDeletedAdapterIds.value = new Set()
      pendingDeletedModelKeys.value = new Set()
      editorDirty.value = false
      return
    }

    const summary = providers.value.find((item) => item.provider_id === providerId)
    let configuredAdapters: AdapterModels[] = []
    let configuredModelsError = ''
    try {
      const configuredResponse = await apiJson<AdapterModelsResponse>(
        `/api/v1/providers/${encodeURIComponent(providerId)}/configured-models`,
      )
      configuredAdapters = providerAdapterModels(configuredResponse)
    } catch (reason) {
      configuredModelsError = reason instanceof Error ? reason.message : String(reason)
    }
    if (requestGeneration !== draftRequestGeneration) return
    const enabled = new Set(
      configuredAdapters.length
        ? configuredAdapters.filter((item) => item.enabled).map((item) => item.adapter_id)
        : (summary?.adapters || []).filter((item) => item.enabled).map((item) => item.adapter_id),
    )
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
    pendingDeletedAdapterIds.value = new Set()
    pendingDeletedModelKeys.value = new Set()
    editorDirty.value = false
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
    error.value = modelListingHint.value
    return
  }
  const requestGeneration = ++modelListingGeneration
  listingModels.value = true
  mutationBusy.value = true
  error.value = ''
  credentialActionError.value = ''
  adapterValidation.value = null
  try {
    if (!draft.value.provider_id.trim()) {
      const derived = suggestProviderIdFromUrl(effectiveBaseUrl.value) || 'custom-provider'
      draft.value = { ...draft.value, provider_id: derived }
      lastSuggestedProviderId.value = derived
    }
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
    for (const adapter of refreshed) {
      const previous = byAdapter.get(adapter.adapter_id)
      // If live discovery failed, preserve any manually added or previously loaded models.
      if (adapter.failure && previous && previous.models.length > 0 && adapter.models.length === 0) {
        byAdapter.set(adapter.adapter_id, { ...adapter, models: previous.models })
      } else {
        byAdapter.set(adapter.adapter_id, adapter)
      }
    }
    adapterModels.value = [...byAdapter.values()]
    void refreshCatalogMatches()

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
  invalidateModelListing()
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
  const hadSelectedAdapters = selectedAdapterIds.value.size > 0
  const surviving = [...selectedAdapterIds.value].filter((adapterId) => supported.has(adapterId))
  selectedAdapterIds.value = new Set(
    surviving.length ? surviving : hadSelectedAdapters ? [...supported].slice(0, 1) : [],
  )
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
  void authFlow.reset()
}

async function saveDraft() {
  if (
    !draft.value ||
    saving.value ||
    mutationBusy.value ||
    listingModels.value ||
    catalogApplying.value ||
    authFlowActive.value ||
    authFlowBusy.value
  ) {
    return
  }
  if (!draft.value.provider_id.trim()) {
    error.value = st('Enter a Provider ID to save.')
    return
  }
  if (isNewProvider.value && selectedAdapterIds.value.size === 0) {
    error.value = st('Select at least one API protocol to save.')
    return
  }
  if (editingModel.value && modelJsonDirty.value) {
    applyModelJson()
    if (modelJsonDirty.value) {
      error.value = modelError.value || st('Model config must be a JSON object.')
      return
    }
  }
  const submittedDraftGeneration = draftRequestGeneration
  const adapterModelsSnapshot = cloneJson(adapterModels.value)
  const selectedAdapterIdsSnapshot = [...selectedAdapterIds.value]
  const selectedModelKeysSnapshot = [...selectedModelKeys.value]
  const modelConfigValuesSnapshot = cloneJson(modelConfigValues.value)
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
    const draftSnapshot = cloneJson(draft.value)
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
    if (response.kind !== 'provider_draft_saved') {
      throw new Error(st('The server returned an unexpected provider save result.'))
    }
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
  const providerId = String(draft.value.source_provider_id || draft.value.provider_id || '').trim()
  if (!providerId) return
  if (!(await confirmAction(st('Delete provider {providerId}?', { providerId })))) return
  const draftSnapshot = cloneJson(draft.value)
  const submittedDraftGeneration = draftRequestGeneration
  const submittedDraftIdentity = providerDraftIdentity(draftSnapshot)
  const submittedEditorState = providerEditorStateFingerprint(
    draftSnapshot,
    cloneJson(adapterModels.value),
    new Set(selectedAdapterIds.value),
    new Set(selectedModelKeys.value),
    cloneJson(modelConfigValues.value),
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
        activeRowKey.value = ''
        selectedProviderId.value = ''
        detailOpen.value = false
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
    error.value = st('Model {adapterId}/{modelId} is already in the draft.', { adapterId, modelId })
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
  if (adapter) {
    adapter.models = [...adapter.models.filter((item) => item.id !== modelId), model]
    adapter.failure = null
  } else {
    adapterModels.value = [...adapterModels.value, { adapter_id: adapterId, enabled: true, models: [model] }]
  }
  selectedAdapterIds.value = new Set([...selectedAdapterIds.value, adapterId])
  const key = modelKey(adapterId, modelId)
  selectedModelKeys.value = new Set([...selectedModelKeys.value, key])
  const deleted = new Set(pendingDeletedModelKeys.value)
  deleted.delete(key)
  pendingDeletedModelKeys.value = deleted
  markEditorDirty()
  newModelId.value = ''
  error.value = ''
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
  modelValue.value = null
  modelCatalogDefaults.value = null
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
      [key]: loadedDefaults ? cloneJson(loadedDefaults) : null,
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
  modelLoading.value = false
  modelValue.value = null
  modelCatalogDefaults.value = null
  setModelJsonText('')
  modelError.value = ''
  return true
}

function selectModelRoute(adapterId: string, modelId: string) {
  const key = modelKey(adapterId, modelId)
  if (selectedModelKeys.value.has(key)) return
  const next = new Set(selectedModelKeys.value)
  next.add(key)
  selectedModelKeys.value = next
}

function stageCurrentModelValue(value: LooseRecord, updateSummary = true) {
  const editing = editingModel.value
  if (!editing) return
  const key = modelKey(editing.adapterId, editing.modelId)
  modelConfigValues.value = { ...modelConfigValues.value, [key]: cloneJson(value) }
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

function onModelEditorValueUpdate(next: LooseRecord, updateSummary: boolean) {
  modelValue.value = next
  modelJsonDirty.value = false
  scheduleModelJsonSync()
  const editing = editingModel.value
  if (editing) selectModelRoute(editing.adapterId, editing.modelId)
  stageCurrentModelValue(next, updateSummary)
}

function onModelEditorJsonInput(value: string) {
  modelJson.value = value
  modelJsonDirty.value = true
  clearModelJsonSyncTimer()
}

function syncModelValueFromJson(): LooseRecord {
  const parsed = JSON.parse(modelJson.value) as JsonValue
  if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
    throw new Error(st('Model config must be a JSON object.'))
  }
  const next = canonicalizeModelConfig(parsed)
  modelValue.value = next
  return next
}

function applyModelJson() {
  try {
    const next = syncModelValueFromJson()
    setModelJsonText(JSON.stringify(next, null, 2))
    stageCurrentModelValue(next, true)
    modelError.value = ''
  } catch (reason) {
    modelError.value = reason instanceof Error ? reason.message : String(reason)
  }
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
  catalogMatchError.value = ''
  modelError.value = ''
  try {
    const response = await apiJson<ProviderStudioModelDraftResponse>('/api/v1/provider-studio/draft/model/catalog', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        provider_id: draft.value?.provider_id || '',
        model_id: editing.modelId,
        catalog_model_id: catalog.model_id,
        model_value: current,
      }),
    })
    if (editorGeneration !== modelEditorGeneration || applyGeneration !== catalogApplyGeneration) return
    const next = canonicalizeModelConfig(response?.value ?? {})
    const nextDefaults =
      response?.catalog_defaults &&
      typeof response.catalog_defaults === 'object' &&
      !Array.isArray(response.catalog_defaults)
        ? canonicalizeModelConfig(response.catalog_defaults)
        : null
    const key = modelKey(editing.adapterId, editing.modelId)
    modelValue.value = next
    modelCatalogDefaults.value = nextDefaults
    modelCatalogDefaultsByKey.value = {
      ...modelCatalogDefaultsByKey.value,
      [key]: nextDefaults ? cloneJson(nextDefaults) : null,
    }
    setModelJsonText(JSON.stringify(next, null, 2))
    selectModelRoute(editing.adapterId, editing.modelId)
    stageCurrentModelValue(next, true)
    const nextCleared = new Set(clearedCatalogSelections.value)
    nextCleared.delete(key)
    clearedCatalogSelections.value = nextCleared
    manualCatalogSelections.value = { ...manualCatalogSelections.value, [key]: catalog }
  } catch (reason) {
    if (editorGeneration !== modelEditorGeneration || applyGeneration !== catalogApplyGeneration) return
    catalogMatchError.value = reason instanceof Error ? reason.message : String(reason)
  } finally {
    if (applyGeneration === catalogApplyGeneration) catalogApplying.value = false
  }
}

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
  catalogMatchError.value = ''
  modelError.value = ''
  try {
    const response = await apiJson<ProviderStudioModelDraftResponse>('/api/v1/provider-studio/draft/model/catalog', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        provider_id: draft.value?.provider_id || '',
        model_id: editing.modelId,
        model_value: current,
        clear: true,
      }),
    })
    if (editorGeneration !== modelEditorGeneration || applyGeneration !== catalogApplyGeneration) return
    const next = canonicalizeModelConfig(response?.value ?? {})
    const nextDefaults =
      response?.catalog_defaults &&
      typeof response.catalog_defaults === 'object' &&
      !Array.isArray(response.catalog_defaults)
        ? canonicalizeModelConfig(response.catalog_defaults)
        : null
    const key = modelKey(editing.adapterId, editing.modelId)
    modelValue.value = next
    modelCatalogDefaults.value = nextDefaults
    modelCatalogDefaultsByKey.value = {
      ...modelCatalogDefaultsByKey.value,
      [key]: nextDefaults ? cloneJson(nextDefaults) : null,
    }
    setModelJsonText(JSON.stringify(next, null, 2))
    selectModelRoute(editing.adapterId, editing.modelId)
    stageCurrentModelValue(next, true)
    const nextManual = { ...manualCatalogSelections.value }
    delete nextManual[key]
    manualCatalogSelections.value = nextManual
    const nextCleared = new Set(clearedCatalogSelections.value)
    nextCleared.add(key)
    clearedCatalogSelections.value = nextCleared
  } catch (reason) {
    if (editorGeneration !== modelEditorGeneration || applyGeneration !== catalogApplyGeneration) return
    catalogMatchError.value = reason instanceof Error ? reason.message : String(reason)
  } finally {
    if (applyGeneration === catalogApplyGeneration) catalogApplying.value = false
  }
}

function copyCatalogToCustom() {
  const editing = editingModel.value
  if (!editing || !modelValue.value || !modelCatalogDefaults.value) return
  const next = cloneJson(modelValue.value)
  for (const key of MODEL_CATALOG_DEFINITION_KEYS) {
    if (rawModelPathValue(next, key) === undefined) {
      const catalogVal = rawModelPathValue(modelCatalogDefaults.value, key)
      if (catalogVal !== undefined) next[key] = cloneJson(catalogVal)
    }
  }
  delete next.catalog_model_id
  const routeKey = modelKey(editing.adapterId, editing.modelId)
  modelValue.value = next
  modelCatalogDefaults.value = null
  modelCatalogDefaultsByKey.value = { ...modelCatalogDefaultsByKey.value, [routeKey]: null }
  setModelJsonText(JSON.stringify(next, null, 2))
  selectModelRoute(editing.adapterId, editing.modelId)
  stageCurrentModelValue(next, true)
  const nextManual = { ...manualCatalogSelections.value }
  delete nextManual[routeKey]
  manualCatalogSelections.value = nextManual
  modelError.value = ''
}

function resetAllCatalogOverrides() {
  const editing = editingModel.value
  if (!editing || !modelValue.value || !modelCatalogDefaults.value) return
  const next = cloneJson(modelValue.value)
  for (const key of MODEL_CATALOG_DEFINITION_KEYS) delete next[key]
  modelValue.value = next
  setModelJsonText(JSON.stringify(next, null, 2))
  selectModelRoute(editing.adapterId, editing.modelId)
  stageCurrentModelValue(next, true)
  modelError.value = ''
}

async function deleteModel(adapterId: string, modelId: string) {
  if (!draft.value || mutationBusy.value || listingModels.value || saving.value) return
  const key = modelKey(adapterId, modelId)
  if (!(await confirmAction(st('Delete model {adapterId}/{modelId}?', { adapterId, modelId })))) return
  adapterModels.value = adapterModels.value.map((adapter) =>
    adapter.adapter_id === adapterId
      ? { ...adapter, models: adapter.models.filter((model) => model.id !== modelId) }
      : adapter,
  )
  const nextSelected = new Set(selectedModelKeys.value)
  nextSelected.delete(key)
  selectedModelKeys.value = nextSelected
  const nextConfigValues = { ...modelConfigValues.value }
  delete nextConfigValues[key]
  modelConfigValues.value = nextConfigValues
  const nextDefaultsByKey = { ...modelCatalogDefaultsByKey.value }
  delete nextDefaultsByKey[key]
  modelCatalogDefaultsByKey.value = nextDefaultsByKey
  if (configuredModelKeys.value.has(key)) {
    const deleted = new Set(pendingDeletedModelKeys.value)
    deleted.add(key)
    pendingDeletedModelKeys.value = deleted
  }
  if (editingModel.value?.adapterId === adapterId && editingModel.value?.modelId === modelId) {
    closeModelEditor(true)
  }
  markEditorDirty()
}

async function deleteAdapter(adapterId: string) {
  if (!draft.value || mutationBusy.value || listingModels.value || saving.value) return
  if (!(await confirmAction(st('Delete adapter {adapterId}?', { adapterId })))) return
  adapterModels.value = adapterModels.value.filter((adapter) => adapter.adapter_id !== adapterId)
  const nextSelectedAdapters = new Set(selectedAdapterIds.value)
  nextSelectedAdapters.delete(adapterId)
  selectedAdapterIds.value = nextSelectedAdapters
  selectedModelKeys.value = new Set([...selectedModelKeys.value].filter((key) => !key.startsWith(`${adapterId}\u001f`)))
  modelConfigValues.value = Object.fromEntries(
    Object.entries(modelConfigValues.value).filter(([key]) => !key.startsWith(`${adapterId}\u001f`)),
  )
  modelCatalogDefaultsByKey.value = Object.fromEntries(
    Object.entries(modelCatalogDefaultsByKey.value).filter(([key]) => !key.startsWith(`${adapterId}\u001f`)),
  )
  if (configuredAdapterIds.value.has(adapterId)) {
    const deleted = new Set(pendingDeletedAdapterIds.value)
    deleted.add(adapterId)
    pendingDeletedAdapterIds.value = deleted
  }
  if (editingModel.value?.adapterId === adapterId) closeModelEditor(true)
  syncManualModelAdapter()
  markEditorDirty()
}

async function selectProviderRow(row: ProviderRow) {
  if (loading.value || mutationBusy.value) return
  if (activeRowKey.value === row.key) {
    detailOpen.value = true
    return
  }
  if (providerDirty.value && !(await confirmAction(st('Discard unsaved provider changes?')))) return
  if (row.isNew) {
    activeRowKey.value = NEW_PROVIDER_ROW_KEY
    detailOpen.value = true
    return
  }
  await loadDraft(row.providerId)
}

async function discardProviderChanges() {
  if (mutationBusy.value || loading.value) return
  if (isNewProvider.value) {
    const nextProviderId = providers.value[0]?.provider_id
    if (nextProviderId) {
      await loadDraft(nextProviderId)
    } else {
      void authFlow.reset()
      resetAuthEditorState()
      draft.value = null
      adapterValidation.value = null
      activeRowKey.value = ''
      selectedProviderId.value = ''
      detailOpen.value = false
      editorDirty.value = false
    }
    return
  }
  await loadDraft(selectedProviderId.value)
}

async function refreshActiveProvider() {
  if (loading.value || mutationBusy.value) return
  if (providerDirty.value && !(await confirmAction(st('Discard unsaved provider changes and refresh?')))) return
  loading.value = true
  error.value = ''
  try {
    await Promise.all([loadProviders(), loadAuthMethods(), loadCredentials()])
    if (selectedProviderId.value && providers.value.some((p) => p.provider_id === selectedProviderId.value)) {
      await loadDraft(selectedProviderId.value)
    } else if (providers.value[0]?.provider_id) {
      await loadDraft(providers.value[0].provider_id)
    } else if (!isNewProvider.value) {
      draft.value = null
      activeRowKey.value = ''
      detailOpen.value = false
    }
  } catch (reason) {
    error.value = reason instanceof Error ? reason.message : String(reason)
  } finally {
    loading.value = false
  }
}

async function createProvider(preset?: ProviderQuickPreset) {
  if (mutationBusy.value || loading.value) return
  if (providerDirty.value && !(await confirmAction(st('Discard unsaved provider changes and create a new provider?'))))
    return
  await loadDraft(undefined, preset)
}

watch(
  () => selectedLoginFlow.value?.id,
  () => resetStartForm(),
)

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
  <section class="settings-viewport">
    <SettingsListDetail
      v-model:detail-open="detailOpen"
      :list-label="$st('Providers')"
      :detail-label="$st('Provider configuration')"
      :back-label="$st('Back to providers')"
      :has-detail="Boolean(draft || loading)"
      :list-busy="loading"
      :detail-loading="loading && !draft"
    >
      <template #list-header>
        <div class="flex items-center gap-1.5">
          <SearchInput
            v-model="providerQuery"
            class="min-w-0 flex-1"
            :placeholder="$st('Search providers by ID, adapter, or configured model')"
            :input-aria-label="$st('Search providers')"
          />
          <IconButton
            variant="ghost"
            size="sm"
            :disabled="loading || mutationBusy"
            :tooltip="$st('Refresh providers')"
            :aria-label="$st('Refresh providers')"
            @click="refreshActiveProvider"
          >
            <RiRefreshLine class="h-4 w-4" :class="loading ? 'animate-spin' : ''" />
          </IconButton>
        </div>
        <div class="flex items-center justify-between gap-2">
          <span class="text-xs text-muted-foreground">
            {{
              $st('{visible} of {total} providers', {
                visible: filteredProviderRows.length,
                total: providerRows.length,
              })
            }}
          </span>
          <Button size="sm" :disabled="loading || mutationBusy" @click="createProvider()">
            <RiAddLine class="mr-1.5 h-4 w-4" />
            {{ $st('New provider') }}
          </Button>
        </div>
      </template>

      <template #list>
        <div v-if="providerRows.length === 0 && !loading" class="space-y-3 p-5 text-center">
          <RiCloudLine class="mx-auto h-7 w-7 text-muted-foreground/60" />
          <p class="text-sm font-medium">{{ $st('No providers configured') }}</p>
          <p class="text-xs leading-relaxed text-muted-foreground">
            {{ $st('Add a custom API endpoint or connect a model provider to get started.') }}
          </p>
          <Button size="sm" @click="createProvider()">
            <RiAddLine class="mr-1.5 h-4 w-4" />
            {{ $st('New provider') }}
          </Button>
        </div>
        <div v-else-if="filteredProviderRows.length === 0" class="p-5 text-center text-xs text-muted-foreground">
          {{ $st('No providers match this search.') }}
        </div>
        <button
          v-for="row in filteredProviderRows"
          :key="row.key"
          type="button"
          :data-keyboard-item="row.key"
          :data-keyboard-label="providerRowLabel(row)"
          :data-keyboard-selected="String(activeRowKey === row.key)"
          :aria-pressed="activeRowKey === row.key"
          :disabled="loading || mutationBusy"
          class="w-full min-w-0 space-y-1 rounded-md border px-2.5 py-2 text-start transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring disabled:opacity-60"
          :class="
            activeRowKey === row.key
              ? 'border-primary/30 bg-primary/10'
              : 'border-transparent hover:bg-muted/40'
          "
          @click="selectProviderRow(row)"
        >
          <span class="flex items-center justify-between gap-2">
            <span class="min-w-0 truncate text-sm font-medium">{{ providerRowLabel(row) }}</span>
            <span class="flex shrink-0 items-center gap-1">
              <span
                v-if="row.summary?.availability?.state === 'unavailable'"
                :title="row.summary.availability.reason"
                class="inline-flex items-center gap-0.5 rounded-full bg-amber-500/10 px-1.5 py-0.5 text-[10px] text-amber-700 dark:text-amber-300"
              >
                <RiErrorWarningLine class="h-3 w-3" aria-hidden="true" />
                {{ $st('Unavailable') }}
              </span>
              <span
                v-if="activeRowKey === row.key && providerDirty"
                class="rounded-full bg-amber-500/10 px-1.5 py-0.5 text-[10px] text-amber-700 dark:text-amber-300"
              >
                {{ $st('Unsaved') }}
              </span>
              <span v-else-if="row.isNew" class="rounded-full bg-primary/10 px-1.5 py-0.5 text-[10px] text-primary">
                {{ $st('New') }}
              </span>
            </span>
          </span>
          <span class="block truncate text-xs text-muted-foreground">{{ providerRowSummary(row) }}</span>
        </button>
      </template>

      <template #detail>
        <div
          v-if="loading && !draft"
          class="rounded-xl border border-border/60 p-6 text-center text-sm text-muted-foreground"
          role="status"
        >
          {{ $st('Loading provider draft…') }}
        </div>

        <div
          v-else-if="!draft"
          class="grid gap-4 rounded-xl border border-dashed border-border/70 bg-card/20 p-6 text-center"
        >
          <div class="space-y-1.5">
            <RiCloudLine class="mx-auto h-8 w-8 text-muted-foreground/60" />
            <h2 class="text-base font-semibold">{{ $st('Configure a model provider') }}</h2>
            <p class="mx-auto max-w-md text-xs leading-relaxed text-muted-foreground">
              {{
                $st(
                  'Connect an OpenAI-compatible API, Anthropic, Google Gemini, Ollama, or OAuth provider. Choose a preset or start with a custom endpoint.',
                )
              }}
            </p>
          </div>
          <div class="flex flex-wrap justify-center gap-2">
            <Button
              v-for="preset in presets"
              :key="preset.id"
              :variant="preset.id === 'custom-openai' ? 'default' : 'outline'"
              size="sm"
              @click="createProvider(preset)"
            >
              {{ preset.label }}
            </Button>
          </div>
        </div>

        <div v-else class="settings-stack pb-2">
          <!-- Header bar -->
          <div class="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-border/70 bg-card/40 px-3.5 py-2.5">
            <div class="min-w-0 space-y-0.5">
              <div class="flex flex-wrap items-center gap-2">
                <h2
                  data-settings-detail-heading
                  tabindex="-1"
                  class="truncate text-base font-semibold outline-none"
                >
                  {{ isNewProvider ? draft.provider_id.trim() || $st('New provider') : draft.provider_id }}
                </h2>
                <span
                  v-if="isNewProvider"
                  class="rounded-full bg-primary/10 px-2 py-0.5 text-[10px] font-medium text-primary"
                >
                  {{ $st('New') }}
                </span>
                <span
                  v-if="providerDirty"
                  class="rounded-full bg-amber-500/10 px-2 py-0.5 text-[10px] font-medium text-amber-700 dark:text-amber-300"
                >
                  {{ $st('Unsaved') }}
                </span>
              </div>
              <p v-if="!isNewProvider && activeProviderSummary" class="text-xs text-muted-foreground">
                {{ authMethodDisplayName(draft.auth.method) }}
              </p>
            </div>

            <div class="flex items-center gap-2">
              <div class="flex items-center gap-2 text-xs text-muted-foreground">
                <span>{{ draft.enabled ? $st('Enabled') : $st('Disabled') }}</span>
                <SettingsToggle
                  :model-value="draft.enabled"
                  :label="$st('Enabled')"
                  :disabled="mutationBusy"
                  @update:model-value="updateDraft({ enabled: $event })"
                />
              </div>
              <IconButton
                v-if="!isNewProvider"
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
                v-if="!isNewProvider"
                variant="ghost"
                size="sm"
                :tooltip="$st('Delete provider')"
                :aria-label="$st('Delete provider')"
                :disabled="mutationBusy"
                @click="deleteProvider"
              >
                <RiDeleteBinLine class="h-4 w-4 text-destructive" />
              </IconButton>
            </div>
          </div>

          <div
            v-if="error"
            class="rounded-md border border-destructive/30 bg-destructive/10 px-3 py-2 text-xs text-destructive"
            role="alert"
          >
            {{ error }}
          </div>

          <p
            v-if="activeProviderSummary?.availability?.state === 'unavailable'"
            class="rounded-md border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-xs text-amber-800 dark:text-amber-200"
            role="status"
          >
            {{ activeProviderSummary.availability.reason }}
          </p>

          <!-- Quick-start presets for new providers -->
          <div
            v-if="isNewProvider"
            class="flex flex-wrap items-center gap-1.5 rounded-lg border border-border/60 bg-muted/20 px-3 py-2"
          >
            <span class="mr-1 inline-flex items-center gap-1 text-xs font-medium text-muted-foreground">
              <RiSparklingLine class="h-3.5 w-3.5" aria-hidden="true" />
              {{ $st('Quick presets') }}
            </span>
            <button
              v-for="preset in presets"
              :key="preset.id"
              type="button"
              :disabled="mutationBusy"
              class="rounded-full border px-2.5 py-1 text-xs font-medium transition-colors"
              :class="
                activePresetId === preset.id
                  ? 'border-primary/40 bg-primary/15 text-primary'
                  : 'border-border/70 bg-background/70 text-muted-foreground hover:border-border hover:text-foreground'
              "
              @click="applyPreset(preset)"
            >
              {{ preset.label }}
            </button>
          </div>

          <fieldset :disabled="mutationBusy" class="settings-stack min-w-0">
            <!-- Section 1: Connection & API protocol -->
            <SettingsCard
              :title="$st('Connection and protocol')"
              :description="$st('Set the provider name, API endpoint, and compatible wire protocol.')"
              :icon="RiCloudLine"
            >
              <div class="grid min-w-0 gap-4">
                <div class="grid min-w-0 gap-3 sm:grid-cols-2">
                  <label class="grid min-w-0 gap-1.5">
                    <span class="text-xs font-medium text-foreground">{{ $st('Provider ID') }}</span>
                    <Input
                      :model-value="draft.provider_id"
                      class="font-mono"
                      placeholder="my-provider"
                      autocomplete="off"
                      :spellcheck="false"
                      @update:model-value="setProviderId"
                    />
                    <span class="text-[11px] text-muted-foreground">
                      {{ $st('Identifier used in model references (for example, deepseek/deepseek-chat).') }}
                    </span>
                  </label>
                  <label class="grid min-w-0 gap-1.5">
                    <span class="text-xs font-medium text-foreground">{{ $st('Base URL') }}</span>
                    <Input
                      :model-value="effectiveBaseUrl"
                      :placeholder="endpointBaseUrlDefault || 'https://api.openai.com/v1'"
                      :disabled="endpointBaseUrlLocked"
                      type="url"
                      class="font-mono"
                      dir="ltr"
                      autocomplete="off"
                      :spellcheck="false"
                      @update:model-value="setBaseUrl"
                    />
                    <span class="text-[11px] text-muted-foreground">
                      {{
                        endpointBaseUrlLocked
                          ? $st('Endpoint is fixed by this authentication method.')
                          : $st('Accepts either the root origin or a URL ending in /v1.')
                      }}
                    </span>
                  </label>
                </div>

                <div
                  v-if="resolvedEndpointPreviews.length"
                  class="flex flex-wrap items-center gap-1.5 rounded-md border border-border/60 bg-muted/20 px-2.5 py-1.5 text-[11px] text-muted-foreground"
                >
                  <span class="font-medium">{{ $st('Resolved endpoint') }}:</span>
                  <code
                    v-for="preview in resolvedEndpointPreviews"
                    :key="preview.adapterId"
                    class="break-all rounded bg-background/80 px-1.5 py-0.5 font-mono text-foreground"
                  >
                    {{ preview.url }}
                  </code>
                </div>

                <!-- API Protocol / Adapter cards -->
                <div class="grid min-w-0 gap-2">
                  <div class="flex flex-wrap items-center justify-between gap-2">
                    <span class="text-xs font-medium text-foreground">{{ $st('API protocol') }}</span>
                    <span class="text-[11px] text-muted-foreground">
                      {{ $st('Select one or more protocols supported by this endpoint.') }}
                    </span>
                  </div>
                  <div class="grid min-w-0 gap-2 sm:grid-cols-2">
                    <button
                      v-for="adapter in adapterRows"
                      :key="adapter.adapter_id"
                      type="button"
                      :data-adapter-toggle="adapter.adapter_id"
                      :aria-pressed="adapter.enabled"
                      :disabled="
                        mutationBusy ||
                        listingModels ||
                        (!supportedAdapterIds.has(adapter.adapter_id) && !adapter.enabled)
                      "
                      class="flex min-w-0 items-start gap-2.5 rounded-lg border px-3 py-2.5 text-start transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:cursor-not-allowed disabled:opacity-50"
                      :class="
                        adapter.enabled
                          ? 'border-primary/40 bg-primary/10'
                          : 'border-border/70 bg-background/40 hover:bg-muted/30'
                      "
                      @click="toggleAdapter(adapter.adapter_id)"
                    >
                      <span
                        class="mt-0.5 flex h-4 w-4 shrink-0 items-center justify-center rounded border transition-colors"
                        :class="
                          adapter.enabled
                            ? 'border-primary bg-primary text-primary-foreground'
                            : 'border-muted-foreground/40 bg-background'
                        "
                      >
                        <RiCheckLine v-if="adapter.enabled" class="h-3 w-3" />
                      </span>
                      <span class="min-w-0 flex-1 space-y-0.5">
                        <span class="flex flex-wrap items-center gap-1.5">
                          <span class="text-xs font-medium text-foreground">{{ adapter.descriptor.label }}</span>
                          <code
                            class="rounded bg-muted/70 px-1 py-0.5 font-mono text-[10px] text-muted-foreground"
                          >
                            {{ adapter.descriptor.badge }}
                          </code>
                          <span
                            v-if="!supportedAdapterIds.has(adapter.adapter_id)"
                            class="rounded-full bg-amber-500/15 px-1.5 py-0.5 text-[10px] text-amber-700 dark:text-amber-300"
                          >
                            {{ $st('unsupported') }}
                          </span>
                        </span>
                        <span
                          v-if="adapter.descriptor.description"
                          class="block text-[11px] leading-snug text-muted-foreground"
                        >
                          {{ adapter.descriptor.description }}
                        </span>
                      </span>
                    </button>
                  </div>
                </div>
              </div>
            </SettingsCard>

            <!-- Section 2: Authentication -->
            <SettingsCard :title="$st('Authentication')" :icon="RiKey2Line">
              <div class="grid min-w-0 gap-4">
                <div class="grid min-w-0 gap-1.5">
                  <span class="text-xs font-medium text-foreground">{{ $st('Authentication method') }}</span>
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

                <!-- Streamlined API Key UI (core.api_key & builtin.cline) -->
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
                      <SegmentedButton
                        size="sm"
                        :active="apiKeySourceMode === 'env'"
                        @click="setApiKeySourceMode('env')"
                      >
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
                        <label :for="apiKeyInputId" class="text-xs text-muted-foreground">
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
                          :id="apiKeyInputId"
                          :model-value="pendingApiKey"
                          :type="showApiKey ? 'text' : 'password'"
                          autocomplete="new-password"
                          dir="ltr"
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
                    <label :for="envVarInputId" class="text-xs text-muted-foreground">
                      {{ $st('Environment variable') }}
                    </label>
                    <Input
                      :id="envVarInputId"
                      :model-value="apiKeyEnvVar"
                      class="font-mono"
                      dir="ltr"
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

                <!-- OAuth / Cloud / Plugin-contributed / No-auth methods -->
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
                        <span class="text-xs text-muted-foreground">{{
                          $st('Callback URL or authorization code')
                        }}</span>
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

            <!-- Section 3: Models -->
            <SettingsCard
              :title="$st('Models')"
              :description="modelListingHint"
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
                <!-- Always-visible manual model entry -->
                <div
                  class="grid min-w-0 gap-2 rounded-lg border border-dashed border-border/70 bg-muted/15 p-2.5 sm:items-end"
                  :class="
                    manualModelAdapterOptions.length > 1
                      ? 'sm:grid-cols-[minmax(0,0.9fr)_minmax(0,1.2fr)_auto]'
                      : 'sm:grid-cols-[minmax(0,1fr)_auto]'
                  "
                >
                  <label v-if="manualModelAdapterOptions.length > 1" class="grid min-w-0 gap-1">
                    <span class="text-[11px] text-muted-foreground">{{ $st('Adapter') }}</span>
                    <OptionPicker
                      :model-value="manualModelAdapterId"
                      :options="manualModelAdapterOptions"
                      :include-empty="false"
                      :placeholder="$st('Select adapter')"
                      :title="$st('Adapter for manual model')"
                      :disabled="mutationBusy || listingModels"
                      @update:model-value="manualModelAdapterId = $event"
                    />
                  </label>
                  <label class="grid min-w-0 gap-1">
                    <span class="text-[11px] text-muted-foreground">{{ $st('Add a model manually') }}</span>
                    <Input
                      v-model="newModelId"
                      class="font-mono"
                      placeholder="model-name"
                      dir="ltr"
                      autocomplete="off"
                      :spellcheck="false"
                      :disabled="mutationBusy || listingModels || manualModelAdapterOptions.length === 0"
                      @keydown.enter.prevent="addManualModel"
                    />
                  </label>
                  <Button
                    variant="outline"
                    size="sm"
                    :disabled="mutationBusy || listingModels || !newModelId.trim() || !manualModelAdapterId"
                    @click="addManualModel"
                  >
                    <RiAddLine class="mr-1.5 h-4 w-4" />
                    {{ $st('Add model') }}
                  </Button>
                </div>

                <SearchInput
                  v-if="enabledAdapterRows.some((adapter) => adapter.models.length)"
                  v-model="modelQuery"
                  :placeholder="$st('Search models by name or ID')"
                  :input-aria-label="$st('Search provider models')"
                />

                <!-- Per-enabled-adapter model groups -->
                <div
                  v-for="adapter in enabledAdapterRows"
                  :key="adapter.adapter_id"
                  :data-adapter-models="adapter.adapter_id"
                  class="grid min-w-0 gap-2 rounded-lg border border-border/70 bg-background/40 p-3"
                >
                  <div class="flex flex-wrap items-center justify-between gap-2">
                    <div class="flex min-w-0 flex-wrap items-center gap-2">
                      <span class="text-xs font-semibold text-foreground">{{ adapter.descriptor.label }}</span>
                      <code class="rounded bg-muted/70 px-1.5 py-0.5 font-mono text-[10px] text-muted-foreground">
                        {{ adapter.adapter_id }}
                      </code>
                      <span class="text-[11px] text-muted-foreground">{{ adapterModelCountSummary(adapter) }}</span>
                    </div>
                    <div v-if="visibleAdapterModels(adapter).length > 0" class="flex items-center gap-1">
                      <Button
                        variant="ghost"
                        size="sm"
                        :disabled="mutationBusy || listingModels"
                        @click="setAdapterModelSelection(adapter, true)"
                      >
                        {{ $st('Select all') }}
                      </Button>
                      <Button
                        variant="ghost"
                        size="sm"
                        :disabled="mutationBusy || listingModels"
                        @click="setAdapterModelSelection(adapter, false)"
                      >
                        {{ $st('Clear') }}
                      </Button>
                    </div>
                  </div>

                  <div
                    v-if="adapterFailure(adapter)"
                    class="rounded-md border border-amber-500/30 bg-amber-500/10 px-2.5 py-2 text-xs text-amber-800 dark:text-amber-200"
                    role="status"
                  >
                    <p class="font-medium">{{ adapterFailure(adapter) }}</p>
                    <p class="mt-0.5 text-[11px] opacity-90">
                      {{ $st('You can still add model IDs manually above or save this provider without a model list.') }}
                    </p>
                  </div>

                  <div v-if="visibleAdapterModels(adapter).length > 0" class="grid min-w-0 divide-y divide-border/50">
                    <template v-for="model in visibleAdapterModels(adapter)" :key="model.id">
                      <div class="flex min-w-0 items-center gap-2 py-2">
                        <input
                          type="checkbox"
                          :checked="selectedModelKeys.has(modelKey(adapter.adapter_id, model.id))"
                          :disabled="mutationBusy || listingModels"
                          @change="toggleModel(adapter.adapter_id, model.id)"
                        />
                        <button
                          type="button"
                          class="min-w-0 flex-1 text-left"
                          :disabled="mutationBusy || listingModels"
                          @click.stop="openModelEditor(adapter.adapter_id, model)"
                        >
                          <span class="block truncate text-sm">{{ model.display_name || model.id }}</span>
                          <code
                            v-if="model.display_name"
                            class="block truncate font-mono text-[10px] text-muted-foreground"
                          >
                            {{ model.id }}
                          </code>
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

                      <ProviderStudioModelEditor
                        v-if="editingModel?.adapterId === adapter.adapter_id && editingModel?.modelId === model.id"
                        :adapter-id="editingModel.adapterId"
                        :model-id="editingModel.modelId"
                        :loading="modelLoading"
                        :applying="catalogApplying"
                        :busy="mutationBusy"
                        :model-value="modelValue"
                        :catalog-defaults="modelCatalogDefaults"
                        :catalog-match="editingCatalogMatch()"
                        :automatic-match="editingAutomaticMatch()"
                        :catalog-match-is-manual="catalogMatchIsManual(editingModel.adapterId, editingModel.modelId)"
                        :catalog-matches-loading="catalogMatchesLoading"
                        :catalog-matches-loaded="catalogMatchesLoaded"
                        :catalog-match-error="catalogMatchError"
                        :model-error="modelError"
                        :model-json="modelJson"
                        :model-json-dirty="modelJsonDirty"
                        :catalog-picker-query="catalogPickerQuery()"
                        @close="closeModelEditor()"
                        @update:model-value="onModelEditorValueUpdate"
                        @update:model-json="onModelEditorJsonInput"
                        @update:model-error="modelError = $event"
                        @apply-json="applyModelJson"
                        @apply-catalog="applyCatalogTemplate"
                        @clear-catalog="clearCatalogTemplate"
                        @copy-catalog="copyCatalogToCustom"
                        @reset-all-catalog="resetAllCatalogOverrides"
                      />
                    </template>
                  </div>

                  <p v-else-if="!adapterFailure(adapter)" class="text-xs text-muted-foreground">
                    {{
                      modelQuery.trim()
                        ? $st('No models match this search.')
                        : $st('No models loaded yet. Fetch live models, add one manually, or save the provider as-is.')
                    }}
                  </p>
                </div>

                <p v-if="enabledAdapterRows.length === 0" class="text-xs text-muted-foreground">
                  {{ $st('Select at least one API protocol above to configure models.') }}
                </p>
              </div>
            </SettingsCard>

            <!-- Section 4: Advanced settings (collapsed by default) -->
            <details
              class="rounded-xl border border-border/70 bg-card/30"
              :open="advancedOpen || hasAdvancedValidationError || undefined"
              @toggle="advancedOpen = ($event.target as HTMLDetailsElement).open"
            >
              <summary class="flex cursor-pointer items-center gap-2 px-4 py-3 text-sm font-medium">
                <RiSettings3Line class="h-4 w-4 text-muted-foreground" aria-hidden="true" />
                <span>{{ $st('Advanced settings') }}</span>
                <span class="text-xs font-normal text-muted-foreground">
                  {{ $st('Timeouts, protocol paths, and User-Agent overrides') }}
                </span>
              </summary>

              <div class="grid min-w-0 gap-5 border-t border-border/60 p-4">
                <!-- Network timeouts -->
                <div class="grid min-w-0 gap-2">
                  <h3 class="text-xs font-semibold uppercase tracking-wide text-muted-foreground">
                    {{ $st('Network timeouts') }}
                  </h3>
                  <div class="grid min-w-0 gap-3 sm:grid-cols-2">
                    <label class="grid min-w-0 gap-1.5">
                      <span class="text-xs text-muted-foreground">{{ $st('Request timeout (seconds)') }}</span>
                      <Input
                        :model-value="draft.network.request_timeout_secs"
                        type="number"
                        min="1"
                        @update:model-value="setNetworkTimeout('request_timeout_secs', $event)"
                      />
                    </label>
                    <label class="grid min-w-0 gap-1.5">
                      <span class="text-xs text-muted-foreground">{{ $st('Connect timeout (seconds)') }}</span>
                      <Input
                        :model-value="draft.network.connect_timeout_secs"
                        type="number"
                        min="1"
                        @update:model-value="setNetworkTimeout('connect_timeout_secs', $event)"
                      />
                    </label>
                  </div>
                </div>

                <!-- Protocol paths -->
                <div class="grid min-w-0 gap-2">
                  <div class="space-y-0.5">
                    <h3 class="text-xs font-semibold uppercase tracking-wide text-muted-foreground">
                      {{ $st('Protocol paths') }}
                    </h3>
                    <p class="text-xs text-muted-foreground">
                      {{ $st('Optional path prefixes appended to Base URL when not already present.') }}
                    </p>
                  </div>
                  <div class="grid min-w-0 gap-3 sm:grid-cols-3">
                    <label v-for="protocol in protocolPaths" :key="protocol" class="grid min-w-0 gap-1.5">
                      <span class="font-mono text-xs text-muted-foreground">{{ protocol }}</span>
                      <Input
                        :model-value="draft.endpoint.protocol_paths[protocol]"
                        class="font-mono"
                        dir="ltr"
                        @update:model-value="setProtocolPath(protocol, $event)"
                      />
                    </label>
                  </div>
                </div>

                <!-- Per-adapter User-Agent overrides -->
                <div v-if="httpAdapterRows.length" class="grid min-w-0 gap-2.5">
                  <h3 class="text-xs font-semibold uppercase tracking-wide text-muted-foreground">
                    {{ $st('User-Agent') }}
                  </h3>
                  <div
                    v-for="adapter in httpAdapterRows"
                    :key="adapter.adapter_id"
                    :data-user-agent-adapter="adapter.adapter_id"
                    class="grid min-w-0 gap-1.5 rounded-lg border border-border/60 bg-background/40 p-2.5"
                    :class="adapter.validation?.field === 'user_agent' ? 'border-destructive/50' : ''"
                  >
                    <div class="flex items-center justify-between gap-2">
                      <label :for="`${userAgentId}-${adapter.adapter_id}`" class="text-xs font-medium text-foreground">
                        {{ adapter.descriptor.label }}
                        <code class="ml-1 font-mono text-[10px] font-normal text-muted-foreground">
                          {{ adapter.adapter_id }}
                        </code>
                      </label>
                      <IconButton
                        v-if="configuredAdapterIds.has(adapter.adapter_id)"
                        variant="ghost"
                        size="sm"
                        :tooltip="$st('Delete adapter')"
                        :aria-label="$st('Delete adapter')"
                        :disabled="mutationBusy"
                        @click="deleteAdapter(adapter.adapter_id)"
                      >
                        <RiDeleteBinLine class="h-3.5 w-3.5 text-destructive" />
                      </IconButton>
                    </div>
                    <div class="flex items-center gap-2">
                      <Input
                        :id="`${userAgentId}-${adapter.adapter_id}`"
                        :data-user-agent-input="adapter.adapter_id"
                        :model-value="adapter.userAgent!.value"
                        :disabled="
                          !supportedAdapterIds.has(adapter.adapter_id) ||
                          pendingDeletedAdapterIds.has(adapter.adapter_id)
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
                        v-if="adapter.userAgent!.value.trim()"
                        class="shrink-0"
                        variant="ghost"
                        size="sm"
                        :disabled="
                          !supportedAdapterIds.has(adapter.adapter_id) ||
                          pendingDeletedAdapterIds.has(adapter.adapter_id)
                        "
                        :aria-label="$st('Reset User-Agent')"
                        @click="stageAdapterUserAgent(adapter.adapter_id, '')"
                      >
                        {{ $st('Reset') }}
                      </Button>
                    </div>
                    <p :id="`${userAgentId}-${adapter.adapter_id}-help`" class="text-[11px] text-muted-foreground">
                      {{
                        adapter.userAgent!.hasExtraUserAgentHeader
                          ? $st('Leave blank to use the {header} header from {setting}.', {
                              header: 'User-Agent',
                              setting: 'extra_headers',
                            })
                          : $st('Leave blank to use the default User-Agent ({userAgent}).', {
                              userAgent: defaultUserAgent,
                            })
                      }}
                    </p>
                    <p
                      v-if="adapter.validation?.field === 'user_agent'"
                      :id="`${userAgentId}-${adapter.adapter_id}-error`"
                      class="text-xs text-destructive"
                      role="alert"
                    >
                      {{ adapter.validation.message }}
                    </p>
                  </div>
                </div>
              </div>
            </details>
          </fieldset>

          <SettingsSaveBar
            v-if="draft && (providerDirty || saving)"
            :dirty="providerDirty"
            :saving="saving"
            :disabled="mutationBusy || loading || listingModels || catalogApplying"
            :save-disabled="!canSaveDraft"
            :error="error || saveDisabledHint"
            :save-label="$st('Save provider changes')"
            sticky
            @save="saveDraft"
            @discard="discardProviderChanges"
          />
        </div>
      </template>
    </SettingsListDetail>
  </section>
</template>
