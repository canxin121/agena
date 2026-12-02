<script setup lang="ts">
import { useSettingsDraftGuard } from './useSettingsDraftGuard'
import { computed, onBeforeUnmount, onMounted, ref, useId, watch } from 'vue'
import {
  RiAddLine,
  RiCloudLine,
  RiDeleteBinLine,
  RiEditLine,
  RiPlugLine,
  RiRefreshLine,
  RiResetLeftLine,
  RiKey2Line,
  RiSettings3Line,
} from '@remixicon/vue'

import SettingsCard from './SettingsCard.vue'
import SettingsDisclosureRow from '@/components/settings/SettingsDisclosureRow.vue'
import SettingsSaveBar from '@/components/settings/SettingsSaveBar.vue'
import ProviderModelCatalogPicker from '@/components/settings/ProviderModelCatalogPicker.vue'
import type { CatalogPickerModel } from '@/components/settings/providerModelCatalogTypes'
import Button from '@/components/ui/Button.vue'
import IconButton from '@/components/ui/IconButton.vue'
import Input from '@/components/ui/Input.vue'
import OptionPicker from '@/components/ui/OptionPicker.vue'
import SearchInput from '@/components/ui/SearchInput.vue'
import { apiJson } from '@/lib/api'
import { mutateModelConfiguration } from '@/lib/modelConfigurationApi'
import { effectiveProviderToolMode } from '@/lib/providerToolMode'
import { confirmAction } from '@/lib/appConfirm'
import { useToastsStore } from '@/stores/toasts'
import type { JsonValue } from '@/types/json'
import { settingsText as st } from '@/i18n/settingsText'
import { sortedThinkingModeNames } from '@/lib/thinkingModeOrdering'
import { usePaneVisibility } from '@/composables/usePaneVisibility'
import {
  normalizeProviderAdapterModels,
  type ProviderAdapterModelsRecord,
} from '@/components/settings/providerStudioModelLists'
import {
  adapterClientIdentityView,
  configuredAdapterIdentityEdit,
  providerAdapterValidation,
  type ProviderAdapterValidation,
  type ProviderConfiguredAdapterIdentity,
  type ProviderDraftAdapterIdentityEdit,
} from './providerStudioClientIdentity'

type LooseRecord = Record<string, any>

type ProviderSummary = {
  provider_id: string
  adapters?: Array<{ adapter_id: string; enabled: boolean; configured_model_count: number }>
}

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
  identity: ReturnType<typeof adapterClientIdentityView>
  validation?: ProviderAdapterValidation
}

type AdapterModelsResponse = {
  provider_id?: string
  adapters?: AdapterModels[]
}

type ProviderConfigDraft = LooseRecord & {
  source_provider_id?: string | null
  provider_id: string
  auth_kind: JsonValue
  auth: LooseRecord
  credential_drafts: LooseRecord
  request_timeout_secs: number
  connect_timeout_secs: number
  configured_adapter_identities?: Record<string, ProviderConfiguredAdapterIdentity>
  adapter_identities?: Record<string, ProviderDraftAdapterIdentityEdit>
}

type DraftField = {
  path: string
  label: string
  secret?: boolean
  type?: 'text' | 'number' | 'select'
  options?: Array<{ value: string; label: string; description?: string }>
  placeholder?: string
  readOnly?: boolean
  value?: string
  includeEmpty?: boolean
  emptyLabel?: string
  allowCustom?: boolean
}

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
const adapterValidation = ref<ProviderAdapterValidation | null>(null)
const adapterValidationId = useId()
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
const authMessage = ref('')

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
const authPolling = ref(false)
const authRequestInFlight = ref(false)
const expandedProviderKey = ref('')
const expandedAdapterIds = ref<Set<string>>(new Set())
const savedEditorState = ref('')
const editorDirty = ref(false)
const pendingDeletedAdapterIds = ref<Set<string>>(new Set())
const pendingDeletedModelKeys = ref<Set<string>>(new Set())
const NEW_PROVIDER_ROW_KEY = '__new_provider__'
let authPollTimer: ReturnType<typeof setTimeout> | null = null
let modelJsonSyncTimer: ReturnType<typeof setTimeout> | null = null
let draftRequestGeneration = 0
let modelListingGeneration = 0
let authRequestGeneration = 0
let authController: AbortController | undefined
let authPollFailures = 0
let authPollAllowedAt = 0
let modelEditorGeneration = 0
let catalogMatchGeneration = 0
let catalogApplyGeneration = 0

const authModeOptions = computed(() => [
  {
    value: 'unset',
    label: st('Unset'),
    description: st('Choose an authentication mode before configuring credentials.'),
  },
  { value: 'none', label: st('None'), description: st('Provider does not require credentials.') },
  { value: 'api', label: 'API', description: st('API key or compatible API authentication.') },
  { value: 'credential', label: st('Credential'), description: st('Interactive or persisted OAuth credentials.') },
])

const apiSubtypeOptions = computed(() => [
  { value: 'custom', label: st('Custom API'), description: st('OpenAI-compatible, Anthropic, or Gemini endpoints.') },
  { value: 'cline_api', label: st('Cline API'), description: st('Cline-managed model service.') },
  { value: 'gitlab_api', label: st('GitLab API'), description: st('GitLab model API using an API key.') },
  { value: 'bedrock_sigv4', label: st('Bedrock SigV4'), description: st('AWS Bedrock signed requests.') },
])

const credentialSubtypeOptions = computed(() => [
  { value: 'openai_chatgpt', label: st('OpenAI ChatGPT'), description: st('ChatGPT/Codex OAuth credentials.') },
  { value: 'github_copilot', label: st('GitHub Copilot'), description: st('GitHub Copilot device authentication.') },
  { value: 'gitlab', label: st('GitLab'), description: st('GitLab OAuth credentials.') },
  { value: 'google_adc', label: st('Google ADC'), description: st('Google Application Default Credentials.') },
  { value: 'sap_ai_core', label: st('SAP AI Core'), description: st('SAP AI Core service key.') },
])

const loginKindOptions = computed(() => [
  { value: 'Browser', label: st('Browser'), description: st('Open a browser-based authorization flow.') },
  { value: 'Device', label: st('Device'), description: st('Use a device-code flow in the terminal or browser.') },
])

const secretSourceOptions = computed(() => [
  { value: 'Inline', label: st('Inline'), description: st('Store the secret value in this provider draft.') },
  {
    value: 'Env',
    label: st('Environment'),
    description: st('Read the secret from the configured environment source.'),
  },
])

const apiKeyEnvironmentOptions = [
  'OPENAI_API_KEY',
  'ANTHROPIC_API_KEY',
  'GEMINI_API_KEY',
  'GITLAB_TOKEN',
  'GOOGLE_VERTEX_ACCESS_TOKEN',
  'SHARED_GATEWAY_API_KEY',
  'OPENCODE_API_KEY',
].map((value) => ({ value, label: value, description: st('Environment variable used by the provider runtime.') }))

const awsRegionOptions = [
  'us-east-1',
  'us-east-2',
  'us-west-1',
  'us-west-2',
  'ca-central-1',
  'sa-east-1',
  'eu-west-1',
  'eu-west-2',
  'eu-west-3',
  'eu-central-1',
  'eu-central-2',
  'eu-north-1',
  'eu-south-1',
  'eu-south-2',
  'ap-south-1',
  'ap-south-2',
  'ap-east-1',
  'ap-southeast-1',
  'ap-southeast-2',
  'ap-southeast-3',
  'ap-southeast-4',
  'ap-northeast-1',
  'ap-northeast-2',
  'ap-northeast-3',
  'me-south-1',
  'me-central-1',
  'af-south-1',
].map((value) => ({ value, label: value }))

const gitlabInstanceOptions = [{ value: 'https://gitlab.com', label: 'https://gitlab.com', description: 'GitLab.com' }]

const redirectUriOptions = computed(() => [
  {
    value: 'http://localhost:1455/auth/callback',
    label: 'http://localhost:1455/auth/callback',
    description: st('Local OAuth callback used by the TUI and web runtime.'),
  },
])

const defaultRedirectUri = 'http://localhost:1455/auth/callback'

const awsProfiles = ref<string[]>(['default'])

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

function authMessageText(value: JsonValue): string {
  const labels: Record<string, string> = {
    OpenaiBrowserStarted: 'OpenAI browser authorization started.',
    OpenaiDeviceStarted: 'OpenAI device authorization started.',
    CopilotDeviceStarted: 'GitHub Copilot device authorization started.',
    GitlabBrowserStarted: 'GitLab browser authorization started.',
    OpenaiPending: 'OpenAI authorization is still pending.',
    OpenaiCredentialCaptured: 'OpenAI credentials captured.',
    CopilotPending: 'GitHub Copilot authorization is still pending.',
    CopilotCredentialCaptured: 'GitHub Copilot credentials captured.',
    GitlabCredentialCaptured: 'GitLab credentials captured.',
  }
  if (typeof value === 'string') return labels[value] || value
  const object = record(value)
  const [variant] = Object.keys(object)
  if (!variant) return ''
  const suffix = record(object[variant]).user_code
  return suffix
    ? st('{variant} Code: {suffix}', { variant: labels[variant] || variant, suffix: suffix })
    : labels[variant] || variant
}

function authKindMode(value: JsonValue): 'none' | 'api' | 'credential' | 'unset' {
  if (value === 'None') return 'none'
  if (typeof value === 'string' && ['Api', 'ApiPending', 'ClineApi', 'Gitlab', 'BedrockSigv4'].includes(value))
    return 'api'
  if (
    value &&
    typeof value === 'object' &&
    !Array.isArray(value) &&
    Object.prototype.hasOwnProperty.call(value, 'Credential')
  )
    return 'credential'
  return 'unset'
}

function authKindSubtype(value: JsonValue): string {
  if (typeof value === 'string') {
    if (value === 'Api') return 'custom'
    if (value === 'ClineApi') return 'cline_api'
    if (value === 'Gitlab') return 'gitlab_api'
    if (value === 'BedrockSigv4') return 'bedrock_sigv4'
    return ''
  }
  if (value && typeof value === 'object' && !Array.isArray(value)) {
    const issuer = (value as LooseRecord).Credential
    return typeof issuer === 'string' ? issuer : ''
  }
  return ''
}

const authMode = computed(() => authKindMode(draft.value?.auth_kind))
const authSubtype = computed(() => authKindSubtype(draft.value?.auth_kind))
const authSubtypeOptions = computed(() =>
  authMode.value === 'credential' ? credentialSubtypeOptions.value : apiSubtypeOptions.value,
)

const adapterRuleMap: Record<string, string[]> = {
  none: ['ollama'],
  api: ['openai_responses', 'openai_chat_completions', 'anthropic', 'gemini', 'gemini_interactions'],
  cline_api: ['openai_chat_completions'],
  gitlab_api: ['openai_responses', 'openai_chat_completions', 'anthropic'],
  bedrock_sigv4: ['amazon_bedrock'],
  openai_chatgpt: ['openai_responses'],
  github_copilot: ['openai_responses', 'openai_chat_completions', 'anthropic'],
  gitlab: ['openai_responses', 'openai_chat_completions', 'anthropic'],
  google_adc: ['openai_chat_completions'],
  sap_ai_core: ['openai_chat_completions'],
}

function adapterIdsForAuthKind(value: JsonValue): Set<string> {
  const mode = authKindMode(value)
  const subtype = authKindSubtype(value)
  // ApiPending and Credential(null) are deliberately non-operational draft
  // states. TUI does not allow a route to be selected until the subtype is
  // chosen, so the Web surface must not offer listing or saving through them.
  if (value === 'ApiPending' || mode === 'unset' || (mode === 'credential' && !subtype)) {
    return new Set()
  }
  return new Set(adapterRuleMap[subtype] || adapterRuleMap[mode] || [])
}

const adapterCandidates = computed(() => {
  const known = (
    draft.value?.provider_id
      ? providers.value.find(
          (item) =>
            item.provider_id === draft.value?.source_provider_id || item.provider_id === draft.value?.provider_id,
        )?.adapters || []
      : []
  ).map((item) => item.adapter_id)
  const pendingApiSubtype = draft.value?.auth_kind === 'ApiPending'
  const ruleAdapters = pendingApiSubtype
    ? []
    : adapterRuleMap[authSubtype.value] || adapterRuleMap[authMode.value] || []
  return [...new Set([...ruleAdapters, ...(pendingApiSubtype ? [] : known)])].filter(Boolean)
})
const supportedAdapterIds = computed(() => adapterIdsForAuthKind(draft.value?.auth_kind))

const awsProfileOptions = computed(() => {
  const current = fieldValue('auth.profile')
  return [...new Set(['default', ...awsProfiles.value, current].filter(Boolean))].map((value) => ({
    value,
    label: value,
    description: value === 'default' ? st('Use the AWS SDK default profile.') : st('AWS shared credentials profile.'),
  }))
})

const manualModelAdapterOptions = computed(() =>
  [...selectedAdapterIds.value]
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
    Object.keys(draft.value.adapter_identities ?? {}).length ||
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
  const configuredIdentities = draft.value?.configured_adapter_identities
  const identityEdits = draft.value?.adapter_identities
  const ids = new Set([
    ...adapterCandidates.value,
    ...byId.keys(),
    ...Object.keys(configuredIdentities ?? {}),
    ...Object.keys(identityEdits ?? {}),
  ])
  return [...ids].map((adapterId) => {
    const existing = byId.get(adapterId)
    return {
      adapter_id: adapterId,
      enabled: selectedAdapterIds.value.has(adapterId),
      resolved_base_url: existing?.resolved_base_url,
      failure: existing?.failure,
      models: existing?.models || [],
      identity: adapterClientIdentityView(
        adapterId,
        authSubtype.value,
        configuredIdentities?.[adapterId],
        identityEdits?.[adapterId],
      ),
      validation: adapterValidation.value?.adapter_id === adapterId ? adapterValidation.value : undefined,
    }
  })
})

function stageAdapterIdentity(adapterId: string, edit?: ProviderDraftAdapterIdentityEdit) {
  if (!draft.value) return
  const next = { ...draft.value }
  const edits = { ...next.adapter_identities }
  const configured = configuredAdapterIdentityEdit(next.configured_adapter_identities?.[adapterId])
  if (edit && JSON.stringify(edit) !== JSON.stringify(configured)) edits[adapterId] = edit
  else delete edits[adapterId]
  if (Object.keys(edits).length) next.adapter_identities = edits
  else delete next.adapter_identities
  draft.value = next
  if (adapterValidation.value?.adapter_id === adapterId) adapterValidation.value = null
}

function chooseAdapterIdentity(adapter: AdapterRow, value: string) {
  const option = adapter.identity?.options.find((item) => item.value === value && !item.disabled)
  if (!option) return
  const adapterId = adapter.adapter_id
  if (option.value === 'default') stageAdapterIdentity(adapterId, { mode: 'default' })
  else if (option.value === 'custom') {
    stageAdapterIdentity(adapterId, {
      mode: 'custom',
      user_agent: draft.value?.configured_adapter_identities?.[adapterId]?.user_agent ?? '',
    })
  } else stageAdapterIdentity(adapterId, { mode: 'preset', profile: option.value })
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

function providerDraftForRequest(value: ProviderConfigDraft, includeIdentityEdits = false): ProviderConfigDraft {
  const { configured_adapter_identities, adapter_identities, ...requestDraft } = value
  if (includeIdentityEdits && adapter_identities && Object.keys(adapter_identities).length) {
    requestDraft.adapter_identities = Object.fromEntries(
      Object.entries(adapter_identities).map(([id, edit]) => [
        id,
        edit.mode === 'custom' ? { ...edit, user_agent: edit.user_agent.trim() } : edit,
      ]),
    )
  }
  return requestDraft
}

function providerEditorStateFingerprint(
  draftValue: ProviderConfigDraft | null = draft.value,
  adapterList: AdapterModels[] = adapterModels.value,
  adapterSelection: Set<string> = selectedAdapterIds.value,
  modelSelection: Set<string> = selectedModelKeys.value,
  modelConfigs: Record<string, LooseRecord> = modelConfigValues.value,
): string {
  return JSON.stringify({
    draft: draftValue,
    adapter_list: adapterList,
    selected_adapter_ids: [...adapterSelection].sort(),
    selected_model_keys: [...modelSelection].sort(),
    model_config_values: modelConfigs,
  })
}

function resetAuthUiState() {
  ++authRequestGeneration
  authController?.abort()
  authController = undefined
  authPollFailures = 0
  authPollAllowedAt = 0
  clearAuthPollTimer()
  authPolling.value = false
  authRequestInFlight.value = false
  authMessage.value = ''
}

function invalidateModelListing() {
  ++modelListingGeneration
  listingModels.value = false
}

function selectedAdaptersAreSupported(): boolean {
  return [...selectedAdapterIds.value].every((adapterId) => supportedAdapterIds.value.has(adapterId))
}

function syncManualModelAdapter() {
  if (manualModelAdapterId.value && selectedAdapterIds.value.has(manualModelAdapterId.value)) return
  manualModelAdapterId.value = [...selectedAdapterIds.value].sort((left, right) => left.localeCompare(right))[0] || ''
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

function normalizeDraftShape(value: ProviderConfigDraft): ProviderConfigDraft {
  const next = clone(value)
  next.auth = record(next.auth)
  next.credential_drafts = record(next.credential_drafts)

  const openai = (next.credential_drafts.openai_chatgpt = record(next.credential_drafts.openai_chatgpt))
  next.credential_drafts.github_copilot = record(next.credential_drafts.github_copilot)
  const gitlab = (next.credential_drafts.gitlab = record(next.credential_drafts.gitlab))

  const openaiRedirect = String(openai.redirect_uri || '').trim()
  if (!openaiRedirect) openai.redirect_uri = defaultRedirectUri
  if (!String(gitlab.redirect_uri || '').trim()) gitlab.redirect_uri = defaultRedirectUri

  const mode = authKindMode(next.auth_kind)
  const subtype = authKindSubtype(next.auth_kind)
  next.auth.credential_issuer = mode === 'credential' ? subtype : ''

  const clearAuthFields = (...keys: string[]) => {
    for (const key of keys) next.auth[key] = ''
  }

  if (mode === 'unset' || mode === 'none') {
    next.auth.secret_source_kind = 'Unset'
    next.auth.secret_source_value = ''
    clearAuthFields(
      'base_url',
      'region',
      'profile',
      'access_key_id',
      'secret_access_key',
      'session_token',
      'service_key_env',
    )
  } else if (mode === 'api' && subtype === 'bedrock_sigv4') {
    next.auth.secret_source_kind = 'Unset'
    next.auth.secret_source_value = ''
    clearAuthFields('service_key_env')
  } else if (mode === 'api') {
    clearAuthFields('region', 'profile', 'access_key_id', 'secret_access_key', 'session_token', 'service_key_env')
    if (subtype === 'cline_api') clearAuthFields('base_url')
    if (subtype === 'gitlab_api' && !String(next.auth.instance_url || '').trim())
      next.auth.instance_url = 'https://gitlab.com'
  } else if (mode === 'credential') {
    next.auth.secret_source_kind = 'Unset'
    next.auth.secret_source_value = ''
    clearAuthFields('region', 'profile', 'access_key_id', 'secret_access_key', 'session_token')
    if (!['google_adc', 'sap_ai_core'].includes(subtype)) clearAuthFields('base_url')
    if (subtype === 'gitlab' && !String(next.auth.instance_url || '').trim())
      next.auth.instance_url = 'https://gitlab.com'
    if (subtype === 'sap_ai_core') {
      if (!String(next.auth.service_key_env || '').trim()) next.auth.service_key_env = 'AICORE_SERVICE_KEY'
    } else {
      clearAuthFields('service_key_env')
    }
  }

  delete next.default_adapter
  delete next.default_model
  return next
}

function fieldValueFrom(source: unknown, path: string): string {
  const parts = path.split('.')
  let current: any = source
  for (const part of parts) current = current?.[part]
  if (current === undefined || current === null) return ''
  if (path === 'auth.secret_source_kind' && current === 'Unset') return ''
  return String(current)
}

function fieldValue(path: string): string {
  return fieldValueFrom(draft.value, path)
}

function cloneDraftPath(value: ProviderConfigDraft, parts: string[]): ProviderConfigDraft {
  const next = { ...value } as ProviderConfigDraft
  let source: any = value
  let target: LooseRecord = next
  for (const part of parts.slice(0, -1)) {
    const sourceChild = source?.[part]
    const targetChild =
      sourceChild && typeof sourceChild === 'object' && !Array.isArray(sourceChild) ? { ...sourceChild } : {}
    target[part] = targetChild
    source = sourceChild
    target = targetChild
  }
  return next
}

function setFieldValue(path: string, value: string | number) {
  if (!draft.value) return
  const previousValue = fieldValue(path)
  const parts = path.split('.')
  const next = cloneDraftPath(draft.value, parts)
  let target: LooseRecord = next
  for (const part of parts.slice(0, -1)) {
    if (!target[part] || typeof target[part] !== 'object') target[part] = {}
    target = target[part] as LooseRecord
  }
  if (path === 'auth.secret_source_kind') {
    const normalized = String(value).trim().toLowerCase()
    target[parts[parts.length - 1]] = normalized === 'inline' ? 'Inline' : normalized === 'env' ? 'Env' : 'Unset'
  } else {
    target[parts[parts.length - 1]] = typeof value === 'number' ? value : String(value)
  }
  if (authRequestInFlight.value || authPolling.value) resetAuthUiState()
  if (path === 'credential_drafts.openai_chatgpt.login_kind' && previousValue !== String(value)) {
    const openai = record(next.credential_drafts.openai_chatgpt)
    openai.callback_url = ''
    openai.browser = null
    openai.device = null
    next.credential_drafts.openai_chatgpt = openai
    resetAuthUiState()
  }
  // The draft is normalized when it is loaded and when its auth mode/subtype
  // changes. Re-normalizing and deep-comparing the complete provider draft on
  // every character makes ordinary text editing scale with the size of the
  // credentials object. Only a login-method change needs the full cleanup.
  const normalized = path === 'credential_drafts.openai_chatgpt.login_kind' ? normalizeDraftShape(next) : next
  const changed = previousValue !== fieldValueFrom(normalized, path)
  if (!changed) return
  draft.value = normalized
  markEditorDirty()
  invalidateModelListing()
}

function authDetailFields(): DraftField[] {
  const mode = authMode.value
  const subtype = authSubtype.value
  const secretSourceKind = fieldValue('auth.secret_source_kind').trim().toLowerCase()
  const apiSecretField: DraftField =
    secretSourceKind === 'env'
      ? {
          path: 'auth.secret_source_value',
          label: st('API key environment variable'),
          type: 'select',
          options: apiKeyEnvironmentOptions,
          includeEmpty: true,
          emptyLabel: st('No environment variable'),
          allowCustom: true,
        }
      : { path: 'auth.secret_source_value', label: st('API key value'), secret: true }
  if (mode === 'api') {
    if (subtype === 'custom')
      return [
        { path: 'auth.base_url', label: st('Base URL'), placeholder: 'https://api.example.com/v1' },
        {
          path: 'auth.secret_source_kind',
          label: st('API key source'),
          type: 'select',
          options: secretSourceOptions.value,
          includeEmpty: true,
          emptyLabel: st('No API key source'),
        },
        apiSecretField,
      ]
    if (subtype === 'cline_api')
      return [
        {
          path: 'auth.secret_source_kind',
          label: st('API key source'),
          type: 'select',
          options: secretSourceOptions.value,
          includeEmpty: true,
          emptyLabel: st('No API key source'),
        },
        apiSecretField,
      ]
    if (subtype === 'gitlab_api')
      return [
        {
          path: 'auth.instance_url',
          label: st('Instance URL'),
          type: 'select',
          options: gitlabInstanceOptions,
          includeEmpty: true,
          emptyLabel: st('No GitLab instance'),
          allowCustom: true,
        },
        {
          path: 'auth.secret_source_kind',
          label: st('API key source'),
          type: 'select',
          options: secretSourceOptions.value,
          includeEmpty: true,
          emptyLabel: st('No API key source'),
        },
        apiSecretField,
      ]
    if (subtype === 'bedrock_sigv4')
      return [
        { path: 'auth.base_url', label: st('Base URL') },
        {
          path: 'auth.region',
          label: st('Region'),
          type: 'select',
          options: awsRegionOptions,
          includeEmpty: true,
          emptyLabel: st('No AWS region'),
          allowCustom: true,
        },
        {
          path: 'auth.profile',
          label: st('AWS profile'),
          type: 'select',
          options: awsProfileOptions.value,
          includeEmpty: true,
          emptyLabel: st('No AWS profile'),
          allowCustom: true,
        },
        { path: 'auth.access_key_id', label: st('Access key ID'), secret: true },
        { path: 'auth.secret_access_key', label: st('Secret access key'), secret: true },
        { path: 'auth.session_token', label: st('Session token'), secret: true },
      ]
  }
  if (mode !== 'credential') return []
  const base =
    subtype === 'openai_chatgpt'
      ? 'credential_drafts.openai_chatgpt'
      : subtype === 'github_copilot'
        ? 'credential_drafts.github_copilot'
        : 'credential_drafts.gitlab'
  if (subtype === 'openai_chatgpt') {
    const fields: DraftField[] = [
      { path: `${base}.login_kind`, label: st('Auth login method'), type: 'select', options: loginKindOptions.value },
    ]
    const loginKind = fieldValue(`${base}.login_kind`).trim().toLowerCase()
    if (loginKind === 'browser') {
      fields.push(
        {
          path: `${base}.redirect_uri`,
          label: st('Redirect URI'),
          type: 'select',
          options: redirectUriOptions.value,
          includeEmpty: true,
          emptyLabel: st('No redirect URI'),
          allowCustom: true,
        },
        { path: `${base}.callback_url`, label: st('Callback URL') },
      )
    }
    fields.push(
      { path: `${base}.tokens.refresh_token`, label: st('Refresh token'), secret: true },
      { path: `${base}.tokens.access_token`, label: st('Access token'), secret: true },
      { path: `${base}.tokens.expires_at_ms`, label: st('Expires at (ms)') },
      { path: `${base}.account_id`, label: st('Account ID') },
    )
    return fields
  }
  if (subtype === 'github_copilot')
    return [
      { path: '__auth_login_method', value: 'Device', label: st('Auth login method'), readOnly: true },
      { path: `${base}.enterprise_domain`, label: st('Enterprise domain') },
      { path: `${base}.tokens.refresh_token`, label: st('Refresh token'), secret: true },
      { path: `${base}.tokens.access_token`, label: st('Access token'), secret: true },
      { path: `${base}.tokens.expires_at_ms`, label: st('Expires at (ms)') },
    ]
  if (subtype === 'gitlab')
    return [
      { path: '__auth_login_method', value: 'Browser', label: st('Auth login method'), readOnly: true },
      {
        path: 'auth.instance_url',
        label: st('Instance URL'),
        type: 'select',
        options: gitlabInstanceOptions,
        includeEmpty: true,
        emptyLabel: st('No GitLab instance'),
        allowCustom: true,
      },
      {
        path: `${base}.redirect_uri`,
        label: st('Redirect URI'),
        type: 'select',
        options: redirectUriOptions.value,
        includeEmpty: true,
        emptyLabel: st('No redirect URI'),
        allowCustom: true,
      },
      { path: `${base}.callback_url`, label: st('Callback URL') },
      { path: `${base}.tokens.refresh_token`, label: st('Refresh token'), secret: true },
      { path: `${base}.tokens.access_token`, label: st('Access token'), secret: true },
      { path: `${base}.tokens.expires_at_ms`, label: st('Expires at (ms)') },
    ]
  if (subtype === 'google_adc') return [{ path: 'auth.base_url', label: st('Base URL') }]
  if (subtype === 'sap_ai_core')
    return [
      { path: 'auth.base_url', label: st('Base URL') },
      {
        path: 'auth.service_key_env',
        label: st('Service key env'),
        type: 'select',
        options: [{ value: 'AICORE_SERVICE_KEY', label: 'AICORE_SERVICE_KEY' }],
        includeEmpty: true,
        emptyLabel: st('No service key env'),
        allowCustom: true,
      },
    ]
  return []
}

const visibleAuthFields = computed(() => authDetailFields())
const interactiveAuthAvailable = computed(() =>
  ['openai_chatgpt', 'github_copilot', 'gitlab'].includes(authSubtype.value),
)

const pendingDeviceAuth = computed(() => {
  const credentials = record(draft.value?.credential_drafts)
  const openai = record(credentials.openai_chatgpt)
  const openaiLoginKind = String(openai.login_kind || '')
    .trim()
    .toLowerCase()
  const candidates =
    authSubtype.value === 'openai_chatgpt'
      ? [openaiLoginKind === 'browser' ? null : openai.device]
      : authSubtype.value === 'github_copilot'
        ? [record(credentials.github_copilot).device]
        : []
  return candidates.find((value) => String(value?.device_code || '').trim()) || null
})

const pendingBrowserAuth = computed(() => {
  const credentials = record(draft.value?.credential_drafts)
  const openai = record(credentials.openai_chatgpt)
  const openaiLoginKind = String(openai.login_kind || '')
    .trim()
    .toLowerCase()
  const candidates =
    authSubtype.value === 'openai_chatgpt'
      ? [openaiLoginKind === 'browser' ? openai.browser : null]
      : authSubtype.value === 'gitlab'
        ? [record(credentials.gitlab).browser]
        : []
  return candidates.find((value) => String(value?.state || '').trim()) || null
})

const canListDraftModels = computed(() => {
  if (!draft.value || selectedAdapterIds.value.size === 0) return false
  if (supportedAdapterIds.value.size === 0) return false
  return selectedAdaptersAreSupported()
})

const canListSavedModels = computed(() => {
  if (!draft.value?.source_provider_id || selectedAdapterIds.value.size === 0) return false
  return supportedAdapterIds.value.size > 0 && selectedAdaptersAreSupported()
})

const modelListingKind = computed(() => {
  if (canListDraftModels.value) return 'live'
  if (canListSavedModels.value) return 'saved'
  return 'unavailable'
})

const modelListingDescription = computed(() => {
  if (modelListingKind.value === 'live')
    return st('Fetch current models from the provider using the draft credentials.')
  if (modelListingKind.value === 'saved')
    return st('List models using the saved provider configuration; this may contact the provider.')
  return st('Choose an authentication mode and adapter before listing models.')
})

async function loadProviders() {
  const response = await apiJson<ProviderSummary[]>('/api/v1/providers')
  providers.value = Array.isArray(response) ? response : []
}

async function loadAwsProfiles() {
  try {
    const response = await apiJson<{ profiles?: unknown }>('/api/v1/providers/aws-profiles')
    const profiles = Array.isArray(response?.profiles)
      ? response.profiles.map((value) => String(value).trim()).filter(Boolean)
      : []
    awsProfiles.value = [...new Set(['default', ...profiles])]
  } catch {
    // The profile catalog is an optional convenience. Keep the TUI's default
    // profile available when the server cannot inspect its AWS credentials.
    awsProfiles.value = ['default']
  }
}

async function loadDraft(providerId?: string) {
  const requestGeneration = ++draftRequestGeneration
  loading.value = true
  error.value = ''
  adapterValidation.value = null
  clearModelStudioState()
  modelQuery.value = ''
  resetAuthUiState()
  try {
    const query = providerId ? `?provider_id=${encodeURIComponent(providerId)}` : ''
    const nextDraft = normalizeDraftShape(await apiJson<ProviderConfigDraft>(`/api/v1/provider-studio/draft${query}`))
    if (requestGeneration !== draftRequestGeneration) return
    draft.value = nextDraft
    selectedProviderId.value = providerId || ''
    const summary = providers.value.find((item) => item.provider_id === providerId)
    let configuredAdapters: AdapterModels[] = []
    let configuredModelsError = ''
    if (providerId) {
      try {
        const configuredResponse = await apiJson<unknown>(
          `/api/v1/providers/${encodeURIComponent(providerId)}/configured-models`,
        )
        configuredAdapters = normalizeProviderAdapterModels<ProviderModel>(configuredResponse)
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
    const supported = adapterIdsForAuthKind(nextDraft.auth_kind)
    // Match the TUI restore semantics: only adapters that are actually
    // enabled in the saved provider are selected. An empty configured set is
    // meaningful; silently selecting every candidate would make a later
    // Save provider create routes the user never chose.
    selectedAdapterIds.value = new Set([...enabled].filter((adapterId) => supported.has(adapterId)))
    adapterModels.value = configuredAdapters
    void refreshCatalogMatches()
    configuredAdapterIds.value = new Set(configuredAdapters.map((adapter) => adapter.adapter_id))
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
    savedEditorState.value = providerEditorStateFingerprint()
    editorDirty.value = false
    expandedProviderKey.value = providerId || NEW_PROVIDER_ROW_KEY
    if (configuredModelsError) error.value = configuredModelsError
  } catch (reason) {
    if (requestGeneration !== draftRequestGeneration) return
    error.value = reason instanceof Error ? reason.message : String(reason)
    draft.value = null
    savedEditorState.value = ''
    editorDirty.value = false
  } finally {
    if (requestGeneration === draftRequestGeneration) loading.value = false
  }
}

async function listDraftModels() {
  if (listingModels.value || mutationBusy.value) return
  if (!draft.value || selectedAdapterIds.value.size === 0) {
    error.value = st('Select at least one adapter before listing models.')
    return
  }
  if (modelListingKind.value === 'unavailable') {
    error.value = modelListingDescription.value
    return
  }
  if (!selectedAdaptersAreSupported()) {
    error.value = st('One or more selected adapters are not supported by the current authentication subtype.')
    return
  }
  const requestGeneration = ++modelListingGeneration
  listingModels.value = true
  mutationBusy.value = true
  error.value = ''
  try {
    const adapterIds = [...selectedAdapterIds.value]
    const draftSnapshot = providerDraftForRequest(draft.value, true)
    const response =
      modelListingKind.value === 'live'
        ? await apiJson<AdapterModelsResponse>('/api/v1/provider-studio/draft/models', {
            method: 'POST',
            headers: { 'content-type': 'application/json' },
            body: JSON.stringify({ draft: draftSnapshot, adapter_ids: adapterIds }),
          })
        : await apiJson<AdapterModelsResponse>(
            `/api/v1/providers/${encodeURIComponent(draftSnapshot.source_provider_id || '')}/models`,
            {
              method: 'POST',
              headers: { 'content-type': 'application/json' },
              body: JSON.stringify({ adapter_ids: adapterIds }),
            },
          )
    if (requestGeneration !== modelListingGeneration) return
    const refreshed = normalizeProviderAdapterModels<ProviderModel>(response)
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
    error.value = reason instanceof Error ? reason.message : String(reason)
  } finally {
    if (requestGeneration === modelListingGeneration) listingModels.value = false
    mutationBusy.value = false
  }
}

function toggleAdapter(adapterId: string) {
  if (mutationBusy.value || listingModels.value || saving.value || !supportedAdapterIds.value.has(adapterId)) return
  const next = new Set(selectedAdapterIds.value)
  if (next.has(adapterId)) next.delete(adapterId)
  else {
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

function updateDraftAuth(next: ProviderConfigDraft) {
  const supported = adapterIdsForAuthKind(next.auth_kind)
  if (supported.size && next.adapter_identities) {
    const edits = Object.entries(next.adapter_identities).filter(([id]) => supported.has(id))
    if (edits.length) next.adapter_identities = Object.fromEntries(edits)
    else delete next.adapter_identities
  }
  draft.value = normalizeDraftShape(next)
  adapterValidation.value = null
  resetAuthUiState()
  clearModelStudioState()
  selectedAdapterIds.value = new Set([...selectedAdapterIds.value].filter((id) => supported.has(id)))
  markEditorDirty()
  syncManualModelAdapter()
}

function setAuthMode(value: string) {
  if (!draft.value) return
  const next = clone(draft.value)
  if (value === 'unset') next.auth_kind = 'Unset'
  else if (value === 'none') next.auth_kind = 'None'
  else if (value === 'api') next.auth_kind = 'ApiPending'
  else if (value === 'credential') next.auth_kind = { Credential: null }
  updateDraftAuth(next)
}

function setAuthSubtype(value: string) {
  if (!draft.value) return
  const next = clone(draft.value)
  if (authMode.value === 'credential') next.auth_kind = { Credential: value }
  else if (value === 'custom') next.auth_kind = 'Api'
  else if (value === 'cline_api') next.auth_kind = 'ClineApi'
  else if (value === 'gitlab_api') next.auth_kind = 'Gitlab'
  else if (value === 'bedrock_sigv4') next.auth_kind = 'BedrockSigv4'
  updateDraftAuth(next)
}

async function saveDraft() {
  if (!draft.value || saving.value || mutationBusy.value || listingModels.value || catalogApplying.value) return
  if (modelJsonDirty.value) {
    applyModelJson()
    if (modelJsonDirty.value) {
      error.value = modelError.value
      return
    }
  }
  const draftSnapshot = clone(draft.value)
  const submittedDraftJson = JSON.stringify(draftSnapshot)
  const submittedDraftGeneration = draftRequestGeneration
  const adapterModelListsSnapshot = clone(adapterModels.value)
  const selectedAdapterIdsSnapshot = [...selectedAdapterIds.value]
  const selectedModelKeysSnapshot = [...selectedModelKeys.value]
  const modelConfigValuesSnapshot = clone(modelConfigValues.value)
  const deletedAdapterIdsSnapshot = [...pendingDeletedAdapterIds.value]
  const deletedModelKeysSnapshot = [...pendingDeletedModelKeys.value]
  const submittedEditorState = providerEditorStateFingerprint(
    draftSnapshot,
    adapterModelListsSnapshot,
    new Set(selectedAdapterIdsSnapshot),
    new Set(selectedModelKeysSnapshot),
    modelConfigValuesSnapshot,
  )
  saving.value = true
  mutationBusy.value = true
  error.value = ''
  adapterValidation.value = null
  try {
    const response = await mutateModelConfiguration<JsonValue>('/api/v1/provider-studio/save', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        draft: providerDraftForRequest(draftSnapshot, true),
        adapter_model_lists: adapterModelListsSnapshot,
        selected_adapter_ids: selectedAdapterIdsSnapshot,
        selected_model_keys: selectedModelKeysSnapshot,
        model_config_values: modelConfigValuesSnapshot,
      }),
    })
    const responseRecord = record(response)
    const savedResult = record(responseRecord.ProviderDraftSaved ?? responseRecord.provider_draft_saved)
    const savedId = String(savedResult.provider_id || draftSnapshot.provider_id || '').trim()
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
    await loadProviders()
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
    await loadDraft(savedId || selectedProviderId.value || undefined)
  } catch (reason) {
    const validation = providerAdapterValidation(reason)
    if (validation && adapterRows.value.some((adapter) => adapter.adapter_id === validation.adapter_id)) {
      adapterValidation.value = validation
      expandedProviderKey.value = selectedProviderId.value || NEW_PROVIDER_ROW_KEY
      expandedAdapterIds.value = new Set([...expandedAdapterIds.value, validation.adapter_id])
      return
    }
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
    await mutateModelConfiguration('/api/v1/provider-studio/delete-provider', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ provider_id: providerId }),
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
        draft.value = null
        adapterValidation.value = null
        expandedProviderKey.value = ''
        savedEditorState.value = ''
        editorDirty.value = false
      }
    }
  } catch (reason) {
    error.value = reason instanceof Error ? reason.message : String(reason)
  } finally {
    mutationBusy.value = false
  }
}

function clearAuthPollTimer() {
  if (authPollTimer !== null) {
    clearTimeout(authPollTimer)
    authPollTimer = null
  }
}

function scheduleDeviceAuthPoll() {
  clearAuthPollTimer()
  if (!pendingDeviceAuth.value || authPolling.value || !visible.value) return
  const intervalSeconds = Math.max(1, Number(pendingDeviceAuth.value.interval_seconds) || 2)
  authPollTimer = setTimeout(
    () => {
      authPollTimer = null
      void startAuth('continue', true)
    },
    Math.max(intervalSeconds * 1000, authPollAllowedAt - Date.now()),
  )
}

async function startAuth(action: 'start' | 'continue', silent = false) {
  if (silent && !visible.value) return
  if (!draft.value || authRequestInFlight.value) return
  const requestGeneration = ++authRequestGeneration
  const draftSnapshot = providerDraftForRequest(draft.value)
  const controller = new AbortController()
  authController = controller
  authRequestInFlight.value = true
  if (silent) authPolling.value = true
  if (action === 'start') {
    clearAuthPollTimer()
    authMessage.value = ''
    authPollFailures = 0
    authPollAllowedAt = 0
  }
  try {
    const response = await apiJson<{
      draft?: ProviderConfigDraft
      message?: JsonValue
      clipboard_text?: string | null
    }>(`/api/v1/provider-studio/auth/${action}`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ draft: draftSnapshot }),
      signal: AbortSignal.any([controller.signal, AbortSignal.timeout(60_000)]),
    })
    if (requestGeneration !== authRequestGeneration) return
    authPollFailures = 0
    authPollAllowedAt = 0
    if (response?.draft && draft.value) {
      draft.value = normalizeDraftShape({
        ...response.draft,
        configured_adapter_identities:
          response.draft.configured_adapter_identities ?? draft.value.configured_adapter_identities,
        adapter_identities: draft.value.adapter_identities,
      })
      markEditorDirty()
    }
    authMessage.value = response?.message ? authMessageText(response.message) : ''
    if (response?.clipboard_text && navigator.clipboard) {
      try {
        await navigator.clipboard.writeText(response.clipboard_text)
      } catch {
        // Clipboard permission is optional; a successful auth action must not
        // be reported as failed just because the browser refused the copy.
      }
    }
    scheduleDeviceAuthPoll()
  } catch (reason) {
    if (requestGeneration !== authRequestGeneration) return
    if (controller.signal.aborted) return
    authPollFailures = Math.min(authPollFailures + 1, 6)
    authPollAllowedAt = Date.now() + Math.min(60_000, 5000 * 2 ** (authPollFailures - 1))
    const message = reason instanceof Error ? reason.message : String(reason)
    if (!silent) error.value = message
    else authMessage.value = message
    if (pendingDeviceAuth.value) scheduleDeviceAuthPoll()
  } finally {
    if (requestGeneration === authRequestGeneration) {
      authRequestInFlight.value = false
      authController = undefined
      if (silent) authPolling.value = false
      if (pendingDeviceAuth.value) scheduleDeviceAuthPoll()
    }
  }
}

function addManualModel() {
  if (mutationBusy.value || listingModels.value || saving.value) return
  const adapterId = String(manualModelAdapterId.value || '').trim()
  const modelId = newModelId.value.trim()
  if (!draft.value || !adapterId || !modelId || !selectedAdapterIds.value.has(adapterId)) {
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
    const response = await apiJson<{
      value?: JsonValue
      catalog_defaults?: JsonValue | null
      catalog_model_id?: string | null
    }>('/api/v1/provider-studio/draft/model', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ draft: draft.value, adapter_id: adapterId, model_id: model.id, provider_model: model }),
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
    const response = await apiJson<{ value?: JsonValue; catalog_defaults?: JsonValue | null }>(
      '/api/v1/provider-studio/draft/model/catalog-template',
      {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({
          catalog_model_id: catalog.model_id,
          model_value: current,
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
    const response = await apiJson<{ value?: JsonValue; catalog_defaults?: JsonValue | null }>(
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
  stageAdapterIdentity(adapterId)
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
    resetAuthUiState()
    draft.value = null
    adapterValidation.value = null
    expandedProviderKey.value = ''
    savedEditorState.value = ''
    editorDirty.value = false
  }
}

async function refreshActiveProvider() {
  if (mutationBusy.value || loading.value) return
  try {
    await loadProviders()
    // Refresh the inventory while keeping the complete provider draft intact.
    if (providerDirty.value) return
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
      return !raw ||
        [
          'default-models',
          'provider-studio',
          'model-settings',
          'defaults',
          'approval-model',
          'client-versions',
        ].includes(raw)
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
      await mutateModelConfiguration('/api/v1/provider-studio/delete-provider', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ provider_id: row.providerId }),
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
  if (draft.value) {
    const next = clone(draft.value)
    next.provider_id = ''
    next.source_provider_id = null
    draft.value = normalizeDraftShape(next)
    selectedProviderId.value = ''
    expandedProviderKey.value = NEW_PROVIDER_ROW_KEY
    expandedAdapterIds.value = new Set()
    savedEditorState.value = ''
    editorDirty.value = true
  }
}

onMounted(async () => {
  try {
    await Promise.all([loadProviders(), loadAwsProfiles()])
    const firstProviderId = providers.value[0]?.provider_id
    if (firstProviderId) await loadDraft(firstProviderId)
  } catch (reason) {
    error.value = reason instanceof Error ? reason.message : String(reason)
  }
})

onBeforeUnmount(() => {
  resetAuthUiState()
  clearModelJsonSyncTimer()
  ++draftRequestGeneration
  ++modelListingGeneration
  ++modelEditorGeneration
})
function onAuthVisibility() {
  if (!visible.value) {
    clearAuthPollTimer()
    if (authPolling.value) authController?.abort()
  } else scheduleDeviceAuthPoll()
}
watch(visible, onAuthVisibility, { flush: 'sync' })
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
                  @update:model-value="setFieldValue('provider_id', $event)"
                />
              </label>
              <label class="grid min-w-0 gap-1.5">
                <span class="text-xs text-muted-foreground">{{ $st('Request timeout (seconds)') }}</span>
                <Input
                  :model-value="draft.request_timeout_secs"
                  type="number"
                  @update:model-value="setFieldValue('request_timeout_secs', Number($event))"
                />
              </label>
              <label class="grid min-w-0 gap-1.5">
                <span class="text-xs text-muted-foreground">{{ $st('Connect timeout (seconds)') }}</span>
                <Input
                  :model-value="draft.connect_timeout_secs"
                  type="number"
                  @update:model-value="setFieldValue('connect_timeout_secs', Number($event))"
                />
              </label>
            </div>
          </SettingsCard>

          <SettingsCard
            :title="$st('Authentication')"
            :description="$st('Choose how this provider authenticates. Secret values stay masked in the form.')"
            :icon="RiKey2Line"
          >
            <template #actions>
              <div v-if="interactiveAuthAvailable" class="flex flex-wrap gap-2">
                <Button
                  variant="outline"
                  size="sm"
                  :disabled="mutationBusy || authRequestInFlight || authPolling"
                  @click="startAuth('start')"
                  >{{ authRequestInFlight ? $st('Working…') : $st('Start auth') }}</Button
                >
                <Button
                  variant="outline"
                  size="sm"
                  :disabled="mutationBusy || authRequestInFlight || authPolling"
                  @click="startAuth('continue')"
                  >{{ authPolling ? $st('Waiting…') : $st('Continue auth') }}</Button
                >
              </div>
            </template>
            <div class="settings-columns">
              <label class="grid min-w-0 gap-1.5">
                <span class="text-xs text-muted-foreground">{{ $st('Auth mode') }}</span>
                <OptionPicker
                  :model-value="authMode"
                  :options="authModeOptions"
                  :include-empty="false"
                  :title="$st('Auth mode')"
                  @update:model-value="setAuthMode"
                />
              </label>
              <label v-if="authMode !== 'none' && authMode !== 'unset'" class="grid min-w-0 gap-1.5">
                <span class="text-xs text-muted-foreground">{{ $st('Auth subtype') }}</span>
                <OptionPicker
                  :model-value="authSubtype"
                  :options="authSubtypeOptions"
                  :include-empty="false"
                  :title="$st('Auth subtype')"
                  @update:model-value="setAuthSubtype"
                />
              </label>
            </div>
            <div
              v-if="authMode !== 'none' && authMode !== 'unset'"
              class="mt-4 grid min-w-0 gap-3 border-t border-border/60 pt-4"
            >
              <div v-if="authMessage" class="rounded-md border border-border/60 bg-muted/20 px-3 py-2 text-xs">
                {{ authMessage }}
              </div>
              <div
                v-if="pendingDeviceAuth"
                class="grid gap-1 rounded-md border border-primary/30 bg-primary/5 px-3 py-2 text-xs"
              >
                <div class="font-medium">{{ $st('Device authorization is pending') }}</div>
                <a
                  v-if="pendingDeviceAuth.verification_url"
                  class="break-all text-primary underline underline-offset-2"
                  :href="pendingDeviceAuth.verification_url"
                  target="_blank"
                  rel="noreferrer"
                >
                  {{ $st('Open verification page') }}
                </a>
                <div
                  v-if="pendingDeviceAuth.verification_url"
                  class="break-all font-mono text-[11px] text-muted-foreground"
                >
                  {{ pendingDeviceAuth.verification_url }}
                </div>
                <div v-if="pendingDeviceAuth.user_code" class="font-mono text-sm">
                  {{ $st('Code:') }} {{ pendingDeviceAuth.user_code }}
                </div>
                <div class="text-muted-foreground">
                  {{
                    $st(
                      'The Web client polls this device flow using the provider interval. You can also press Continue auth.',
                    )
                  }}
                </div>
              </div>
              <div
                v-if="pendingBrowserAuth"
                class="grid gap-1 rounded-md border border-primary/30 bg-primary/5 px-3 py-2 text-xs text-muted-foreground"
              >
                <div class="font-medium text-foreground">{{ $st('Browser authorization is pending') }}</div>
                <a
                  v-if="pendingBrowserAuth.display_url || pendingBrowserAuth.authorize_url"
                  class="break-all text-primary underline underline-offset-2"
                  :href="pendingBrowserAuth.display_url || pendingBrowserAuth.authorize_url"
                  target="_blank"
                  rel="noreferrer"
                >
                  {{ $st('Open authorization page') }}
                </a>
                <div
                  v-if="pendingBrowserAuth.display_url || pendingBrowserAuth.authorize_url"
                  class="break-all font-mono text-[11px]"
                >
                  {{ pendingBrowserAuth.display_url || pendingBrowserAuth.authorize_url }}
                </div>
                <div>
                  {{
                    $st(
                      'Finish the browser flow, paste the callback URL into the field above, then press Continue auth.',
                    )
                  }}
                </div>
              </div>
              <div class="settings-control-grid">
                <label v-for="field in visibleAuthFields" :key="field.path" class="grid min-w-0 gap-1.5">
                  <span class="text-xs text-muted-foreground">{{ field.label }}</span>
                  <div
                    v-if="field.readOnly"
                    class="flex min-h-9 min-w-0 break-all items-center rounded-md border border-input bg-muted/20 px-3 font-mono text-sm text-muted-foreground"
                  >
                    {{ field.value || '—' }}
                  </div>
                  <OptionPicker
                    v-else-if="field.type === 'select'"
                    :model-value="fieldValue(field.path)"
                    :options="field.options || []"
                    :title="field.label"
                    :include-empty="field.includeEmpty ?? false"
                    :empty-label="field.emptyLabel"
                    :allow-custom="field.allowCustom ?? false"
                    :monospace="field.path.includes('source_kind')"
                    @update:model-value="setFieldValue(field.path, $event)"
                  />
                  <Input
                    v-else
                    :model-value="fieldValue(field.path)"
                    :type="field.secret ? 'password' : field.type || 'text'"
                    :placeholder="field.placeholder"
                    :class="
                      field.secret || field.path.includes('url') || field.path.includes('token') ? 'font-mono' : ''
                    "
                    @update:model-value="setFieldValue(field.path, $event)"
                  />
                </label>
              </div>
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
                :disabled="mutationBusy || listingModels || modelListingKind === 'unavailable'"
                @click="listDraftModels"
              >
                <RiRefreshLine class="mr-1.5 h-4 w-4" :class="listingModels ? 'animate-spin' : ''" />
                {{ modelListingKind === 'saved' ? $st('Refresh saved models') : $st('List provider models') }}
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
                    v-if="adapter.identity"
                    class="min-w-0 truncate rounded-full bg-muted px-1.5 py-0.5 text-[10px] text-muted-foreground"
                    :title="adapter.identity.userAgent || adapter.identity.effectiveLabel"
                    >{{ adapter.identity.effectiveLabel }}</span
                  >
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
                      :disabled="mutationBusy || listingModels || !supportedAdapterIds.has(adapter.adapter_id)"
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
                <div v-if="adapter.identity" class="mb-2 grid gap-2 rounded-md bg-muted/20 p-2">
                  <div class="settings-control-grid">
                    <label class="grid min-w-0 gap-1.5">
                      <span class="text-xs text-muted-foreground">{{ $st('Client identity') }}</span>
                      <select
                        :value="adapter.identity.value"
                        :disabled="
                          !supportedAdapterIds.has(adapter.adapter_id) ||
                          pendingDeletedAdapterIds.has(adapter.adapter_id)
                        "
                        :aria-invalid="adapter.validation?.field === 'client_identity' || undefined"
                        :aria-describedby="
                          adapter.validation?.field === 'client_identity'
                            ? `${adapterValidationId}-${adapter.adapter_id}`
                            : undefined
                        "
                        class="h-9 w-full min-w-0 rounded-md border border-input bg-background px-2 text-sm focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring"
                        @change="chooseAdapterIdentity(adapter, ($event.target as HTMLSelectElement).value)"
                      >
                        <option
                          v-for="option in adapter.identity.options"
                          :key="option.value"
                          :value="option.value"
                          :disabled="option.disabled"
                        >
                          {{ option.label }}
                        </option>
                      </select>
                    </label>
                    <label v-if="adapter.identity.value === 'custom'" class="grid min-w-0 gap-1.5">
                      <span class="text-xs text-muted-foreground">{{ $st('Custom User-Agent') }}</span>
                      <Input
                        :model-value="adapter.identity.userAgent"
                        :disabled="
                          !supportedAdapterIds.has(adapter.adapter_id) ||
                          pendingDeletedAdapterIds.has(adapter.adapter_id)
                        "
                        :aria-invalid="adapter.validation?.field === 'user_agent' || undefined"
                        :aria-describedby="
                          adapter.validation?.field === 'user_agent'
                            ? `${adapterValidationId}-${adapter.adapter_id}`
                            : undefined
                        "
                        class="font-mono"
                        dir="ltr"
                        autocomplete="off"
                        :spellcheck="false"
                        @update:model-value="
                          stageAdapterIdentity(adapter.adapter_id, { mode: 'custom', user_agent: String($event) })
                        "
                      />
                    </label>
                  </div>
                  <p v-if="adapter.identity.hasExtraUserAgentHeader" class="text-xs text-muted-foreground">
                    {{
                      $st('{setting} also defines a {header} header.', {
                        setting: 'extra_headers',
                        header: 'User-Agent',
                      })
                    }}
                  </p>
                </div>
                <p
                  v-if="adapter.validation"
                  :id="`${adapterValidationId}-${adapter.adapter_id}`"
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
      :save-disabled="!draft.provider_id.trim()"
      :error="error"
      :save-label="$st('Save provider changes')"
      sticky
      @save="saveDraft"
      @discard="discardProviderChanges"
    />
  </section>
</template>
