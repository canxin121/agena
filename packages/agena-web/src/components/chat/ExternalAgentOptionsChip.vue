<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useRoute, useRouter } from 'vue-router'
import {
  RiAddLine,
  RiArrowDownSLine,
  RiArrowRightSLine,
  RiArrowRightUpLine,
  RiCheckLine,
  RiCloseLine,
  RiFileCopyLine,
  RiFolder6Line,
  RiLoader4Line,
  RiRefreshLine,
  RiRouteLine,
  RiShieldKeyholeLine,
  RiShieldUserLine,
  RiStackLine,
} from '@remixicon/vue'

import SessionChip from './SessionChip.vue'
import AcpInstallGuideCard from '@/components/acp/AcpInstallGuideCard.vue'
import SettingsToggle from '@/components/settings/SettingsToggle.vue'
import { sessionPermissionsSettingsDestination } from '@/components/settings/settingsDestination'
import { useWorkspaceNavigation } from '@/app/navigation/useWorkspaceNavigation'
import Button from '@/components/ui/Button.vue'
import IconButton from '@/components/ui/IconButton.vue'
import OptionPicker from '@/components/ui/OptionPicker.vue'
import type { PickerOption } from '@/components/ui/pickerOption.types'
import {
  getExternalAgentProviders,
  listExternalAgents,
  useExternalAgentCatalog,
  type ExternalAgentProviders,
} from '@/features/sessions/api/nativeAgentSessions'
import { inferAcpAgentIdFromError, isMissingAcpCommandError } from '@/lib/acpInstallGuide'
import { sessionApiPath } from '@/lib/acpSession'
import { apiJson } from '@/lib/api'
import { copyTextToClipboard } from '@/lib/clipboard'
import {
  MAX_ACP_ADDITIONAL_DIRECTORIES,
  mergeLiveAcpOptions,
  normalizeAdditionalDirectories,
} from '@/pages/chat/acpSessionControls'
import { useChatStore } from '@/stores/chat'
import { useToastsStore } from '@/stores/toasts'
import { useUiStore } from '@/stores/ui'
import type { ExternalAgent, ExternalAgentAuthStatus, ExternalAgentOptions } from '@/types/chat'

const props = defineProps<{
  sessionId: string
  label: string
  agent?: ExternalAgent
  liveOptions?: ExternalAgentOptions
  supportsDirectories?: boolean
  additionalDirectories?: readonly string[]
  directoriesSaving?: boolean
  updateDirectories?: (directories: string[]) => Promise<string[]>
  guardOptionChange?: (change: {
    kind: string
    label: string
    fromLabel: string
    toLabel: string
    apply: () => Promise<void>
  }) => Promise<void>
}>()
const emit = defineEmits<{ (event: 'refreshStatus'): void }>()
const { t } = useI18n()
const route = useRoute()
const router = useRouter()
const navigation = useWorkspaceNavigation()
const chat = useChatStore()
const ui = useUiStore()
const toasts = useToastsStore()

function openSessionPermissions() {
  open.value = false
  const workspaceId = chat.getSessionById(props.sessionId)?.workspace_id
  const destination = sessionPermissionsSettingsDestination(props.sessionId, route.query, workspaceId)
  if (ui.isCompactLayout) {
    void router.push(destination)
  } else {
    void navigation.openMainTab('settings', destination)
  }
}
const catalog = useExternalAgentCatalog()
const open = ref(false)
const loading = ref(false)
const error = ref('')
const options = ref<ExternalAgentOptions>()
type AgentAuth = Partial<ExternalAgentAuthStatus> & {
  command?: string
  base_args?: string[]
  methods: { id: string; name: string; description?: string; type: 'agent' | 'terminal' }[]
  logout_supported: boolean
}
type AuthAction = { action: 'inspect' | 'logout' } | { action: 'login'; method_id: string }
const authOpen = ref(false)
const authBusy = ref(false)
const authError = ref('')
const auth = ref<AgentAuth>()
const liveAuth = ref<ExternalAgentAuthStatus | null>(null)
const providersOpen = ref(false)
const providersBusy = ref(false)
const providersError = ref('')
const providers = ref<ExternalAgentProviders | null>(null)
const directoriesOpen = ref(false)
const directoryDraft = ref('')
const directoriesError = ref('')
const copiedCommand = ref('')
let copyTimer: number | undefined

const directoriesList = computed(() => props.additionalDirectories ?? [])
const canAddMoreDirectories = computed(() => directoriesList.value.length < MAX_ACP_ADDITIONAL_DIRECTORIES)

async function addAdditionalDirectory() {
  const path = directoryDraft.value.trim()
  if (!path || !props.updateDirectories || props.directoriesSaving) return
  directoriesError.value = ''
  const next = normalizeAdditionalDirectories([...directoriesList.value, path])
  if (next.length === directoriesList.value.length && directoriesList.value.includes(path)) {
    directoryDraft.value = ''
    return
  }
  try {
    await props.updateDirectories(next)
    directoryDraft.value = ''
    toasts.push('success', String(t('chat.nativeAgent.directoriesSavedToast')))
  } catch (reason) {
    directoriesError.value = reason instanceof Error ? reason.message : String(reason)
  }
}

async function removeAdditionalDirectory(directory: string) {
  if (!props.updateDirectories || props.directoriesSaving) return
  directoriesError.value = ''
  const next = directoriesList.value.filter((item) => item !== directory)
  try {
    await props.updateDirectories(next)
    toasts.push('success', String(t('chat.nativeAgent.directoriesSavedToast')))
  } catch (reason) {
    directoriesError.value = reason instanceof Error ? reason.message : String(reason)
  }
}

const resolvedAgentId = computed(
  () => props.agent || inferAcpAgentIdFromError(error.value || authError.value) || 'custom',
)
const resolvedAgentEntry = computed(() => catalog.value.find((entry) => entry.id === resolvedAgentId.value))
const showOptionsInstallGuide = computed(() => Boolean(error.value) && isMissingAcpCommandError(error.value))
const showAuthInstallGuide = computed(() => Boolean(authError.value) && isMissingAcpCommandError(authError.value))

const displayedAuth = computed(() => liveAuth.value ?? auth.value)
const authPath = computed(() => `${sessionApiPath(props.sessionId)}/agent-auth`)
const authStateKey = computed(
  () =>
    ({
      authenticated: 'agentSignedIn',
      unauthenticated: 'agentSignInRequired',
      not_required: 'agentSignInNotRequired',
      unknown: 'agentStatusUnavailable',
    })[displayedAuth.value?.state ?? 'unknown'],
)
const authDotClass = computed(() => {
  const state = displayedAuth.value?.state
  if (state === 'authenticated') return 'bg-emerald-500'
  if (state === 'unauthenticated') return 'bg-amber-500'
  return 'bg-muted-foreground/40'
})
const agentLoginMethods = computed(() => (auth.value?.methods ?? []).filter((method) => method.type === 'agent'))
const terminalLoginMethods = computed(() => (auth.value?.methods ?? []).filter((method) => method.type === 'terminal'))
const terminalInspectCommand = computed(() => `agena sessions agent-auth ${props.sessionId} --terminal`)
const routedProviderCount = computed(
  () => providers.value?.providers.filter((provider) => provider.current !== null).length ?? 0,
)

const title = computed(() => `${props.label} · ${t('chat.composer.picker.optionsTitle')}`)
const rows = computed(() => {
  if (!options.value) return []
  const { selection, options: available } = options.value
  const advertised = available.map((option) => ({ ...option, selected: selection[option.kind] ?? '' }))
  const missing = Object.entries(selection).flatMap(([kind, selected]) => {
    if (!selected || advertised.some((option) => option.kind === kind)) return []
    return [
      {
        id: kind,
        kind,
        type: 'select' as const,
        selected,
        name: kind.startsWith('config:') ? kind.slice(7) : kind,
        description: undefined,
        current_value: '',
        choices: [],
      },
    ]
  })
  return [...advertised, ...missing]
})
watch(
  () => props.liveOptions,
  (live) => {
    if (live) options.value = mergeLiveAcpOptions(options.value, live)
  },
  { immediate: true },
)

const chipLabel = computed(() => {
  const model = rows.value.find((row) => row.kind === 'model')
  const value = model?.current_value || model?.selected
  if (!model || !value) return props.label
  const name = model.choices.find((choice) => choice.value === value)?.name || value
  return `${props.label} · ${name}`
})

function isBooleanOption(row: (typeof rows.value)[number]): boolean {
  if (row.type === 'boolean') return true
  if (row.choices.length === 2) {
    const values = new Set(row.choices.map((c) => c.value.toLowerCase()))
    return values.has('true') && values.has('false')
  }
  return false
}

function booleanEffectiveValue(row: (typeof rows.value)[number]): boolean {
  const raw = (row.selected || row.current_value || '').toLowerCase()
  return raw === 'true'
}

function pickerOptionsForRow(row: (typeof rows.value)[number]): PickerOption[] {
  const items: PickerOption[] = row.choices.map((choice) => ({
    value: choice.value,
    label: choice.name,
    description: choice.description,
    group: choice.group,
    keywords: `${choice.value} ${choice.name} ${choice.description || ''} ${choice.group || ''}`,
  }))
  if (row.selected && !items.some((item) => item.value === row.selected)) {
    items.unshift({ value: row.selected, label: row.selected, disabled: true })
  }
  return items
}

function emptyLabelForRow(row: (typeof rows.value)[number]): string {
  const currentName =
    row.current_value && row.current_value !== row.selected
      ? row.choices.find((choice) => choice.value === row.current_value)?.name || row.current_value
      : ''
  return currentName
    ? `${t('chat.composer.picker.agentSettings')} · ${currentName}`
    : String(t('chat.composer.picker.agentSettings'))
}

async function load(change?: { kind: string; value: string | null }, opts?: { refresh?: boolean }) {
  if (loading.value) return
  loading.value = true
  error.value = ''
  try {
    const body = change ? { change } : opts?.refresh ? { refresh: true } : {}
    const next = await apiJson<ExternalAgentOptions>(`${sessionApiPath(props.sessionId)}/agent-options`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(body),
    })
    options.value = mergeLiveAcpOptions(options.value, next)
  } catch (reason) {
    error.value = reason instanceof Error ? reason.message : String(reason)
  } finally {
    loading.value = false
  }
}

function setOpen(next: boolean) {
  open.value = next
  if (next) void load()
}

function applyGuardedOption(kind: string, nextValue: string | null) {
  const row = rows.value.find((item) => item.kind === kind) ?? null
  const fromValue = row ? row.selected || row.current_value || '' : ''
  if (nextValue !== null && nextValue === fromValue) return
  if (nextValue === null && !row?.selected) return
  const fromLabel =
    row?.choices.find((choice) => choice.value === fromValue)?.name || fromValue || String(t('common.default'))
  const toLabel =
    nextValue === null
      ? String(t('chat.composer.picker.agentSettings'))
      : row?.choices.find((choice) => choice.value === nextValue)?.name || nextValue
  const apply = () => load({ kind, value: nextValue })
  if (props.guardOptionChange) {
    void props.guardOptionChange({
      kind,
      label: row?.name || kind,
      fromLabel,
      toLabel,
      apply,
    })
    return
  }
  void apply()
}

function selectValue(kind: string, value: string) {
  applyGuardedOption(kind, value || null)
}

function toggleBooleanOption(kind: string, enabled: boolean) {
  applyGuardedOption(kind, enabled ? 'true' : 'false')
}

async function runAuth(action: AuthAction = { action: 'inspect' }) {
  if (authBusy.value) return
  authBusy.value = true
  authError.value = ''
  try {
    auth.value = await apiJson<AgentAuth>(authPath.value, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(action),
    })
  } catch (reason) {
    authError.value = reason instanceof Error ? reason.message : String(reason)
  } finally {
    authBusy.value = false
  }
}

function toggleAuth() {
  authOpen.value = !authOpen.value
  if (authOpen.value) void runAuth()
}

async function loadProviders() {
  if (providersBusy.value) return
  providersBusy.value = true
  providersError.value = ''
  try {
    providers.value = await getExternalAgentProviders(props.sessionId)
  } catch (reason) {
    providersError.value = reason instanceof Error ? reason.message : String(reason)
  } finally {
    providersBusy.value = false
  }
}

function toggleProviders() {
  providersOpen.value = !providersOpen.value
  if (providersOpen.value) void loadProviders()
}

async function copyCommand(command: string) {
  const ok = await copyTextToClipboard(command)
  if (!ok) return
  copiedCommand.value = command
  toasts.push('success', String(t('common.copied')))
  window.clearTimeout(copyTimer)
  copyTimer = window.setTimeout(() => {
    if (copiedCommand.value === command) copiedCommand.value = ''
  }, 1800)
}

watch([open, authOpen], ([panel, account], _previous, onCleanup) => {
  if (!panel || !account) {
    liveAuth.value = null
    return
  }
  const controller = new AbortController()
  let refreshing = false
  async function refresh() {
    if (refreshing || controller.signal.aborted) return
    refreshing = true
    try {
      const status = await apiJson<ExternalAgentAuthStatus | null>(authPath.value, { signal: controller.signal })
      if (!controller.signal.aborted) liveAuth.value = status
    } catch {
      if (!controller.signal.aborted) liveAuth.value = null
    } finally {
      refreshing = false
    }
  }
  void refresh()
  const timer = window.setInterval(refresh, 1500)
  onCleanup(() => {
    controller.abort()
    window.clearInterval(timer)
  })
})
</script>

<template>
  <SessionChip
    :title="title"
    :label="chipLabel"
    :hint="chipLabel"
    :open="open"
    :busy="loading"
    panel-class="w-[min(92vw,24rem)]"
    @update:open="setOpen"
  >
    <template #trigger>
      <RiStackLine class="h-3 w-3 shrink-0" />
      <span class="max-w-52 truncate font-mono text-[11px] font-medium">{{ chipLabel }}</span>
      <span
        v-if="liveAuth?.state === 'unauthenticated'"
        class="h-1.5 w-1.5 shrink-0 rounded-full bg-amber-500"
        :title="t('chat.composer.picker.agentSignInRequired')"
      />
      <RiLoader4Line v-if="loading" class="h-3 w-3 shrink-0 animate-spin" />
    </template>
    <template #actions>
      <IconButton
        :aria-label="t('common.refresh')"
        :tooltip="t('common.refresh')"
        size="sm"
        :disabled="loading"
        @click="
          () => {
            void load(undefined, { refresh: true })
            emit('refreshStatus')
          }
        "
      >
        <RiRefreshLine class="h-3.5 w-3.5" :class="loading ? 'animate-spin' : ''" />
      </IconButton>
    </template>

    <div class="grid gap-3 py-1 text-xs" :aria-busy="loading">
      <AcpInstallGuideCard
        v-if="showOptionsInstallGuide"
        compact
        :agent-id="resolvedAgentId"
        :agent-name="resolvedAgentEntry?.name || label"
        :command="resolvedAgentEntry?.command"
        :raw-error="error"
        :show-retry="true"
        :retrying="loading"
        @configure="open = false"
        @retry="
          () => {
            void listExternalAgents().catch(() => {})
            void load()
          }
        "
      />
      <p
        v-else-if="error"
        role="alert"
        class="whitespace-pre-wrap break-words rounded-md border border-destructive/30 bg-destructive/10 px-2.5 py-2 text-destructive"
      >
        {{ error }}
      </p>

      <div v-if="!options && loading" role="status" class="space-y-2 py-1">
        <div v-for="n in 2" :key="n" class="h-9 animate-pulse rounded-md bg-muted/40" />
      </div>

      <p v-if="options && !rows.length && !loading" class="text-muted-foreground">
        {{ t('chat.composer.picker.emptyOptions') }}
      </p>

      <div v-if="rows.length" class="grid gap-2.5">
        <template v-for="row in rows" :key="row.kind">
          <div
            v-if="isBooleanOption(row)"
            class="flex items-start justify-between gap-3 rounded-md border border-border/60 bg-muted/20 px-2.5 py-2"
          >
            <div class="min-w-0 flex-1">
              <div class="flex flex-wrap items-center gap-1.5">
                <span class="font-medium text-foreground">{{ row.name }}</span>
                <button
                  v-if="row.selected"
                  type="button"
                  class="text-[11px] text-primary hover:underline"
                  :disabled="loading"
                  @click="selectValue(row.kind, '')"
                >
                  {{ t('chat.composer.picker.agentSettings') }}
                </button>
              </div>
              <p v-if="row.description" class="mt-0.5 text-[11px] text-muted-foreground">{{ row.description }}</p>
            </div>
            <SettingsToggle
              :model-value="booleanEffectiveValue(row)"
              :label="row.name"
              :disabled="loading"
              @update:model-value="toggleBooleanOption(row.kind, $event)"
            />
          </div>

          <div v-else class="grid min-w-0 gap-1">
            <div class="flex items-baseline justify-between gap-2">
              <span class="font-medium text-foreground">{{ row.name }}</span>
              <span
                v-if="!row.selected && row.current_value"
                class="truncate font-mono text-[10px] text-muted-foreground"
              >
                {{ row.choices.find((choice) => choice.value === row.current_value)?.name || row.current_value }}
              </span>
            </div>
            <p v-if="row.description" class="text-[11px] text-muted-foreground">{{ row.description }}</p>
            <OptionPicker
              :model-value="row.selected"
              :options="pickerOptionsForRow(row)"
              :title="row.name"
              :empty-label="emptyLabelForRow(row)"
              :search-placeholder="t('chat.composer.picker.searchOptions')"
              :disabled="loading"
              size="sm"
              trigger-class="w-full"
              @update:model-value="selectValue(row.kind, $event)"
            />
          </div>
        </template>
        <p class="text-[11px] text-muted-foreground">{{ t('chat.composer.picker.agentOptionNextTurn') }}</p>
      </div>

      <!-- Additional workspace directories disclosure (standard ACP additionalDirectories) -->
      <section v-if="supportsDirectories && updateDirectories" class="border-t border-border/70 pt-2.5">
        <div class="flex items-center justify-between gap-2">
          <button
            type="button"
            class="flex min-w-0 flex-1 items-center gap-1.5 rounded px-1 py-1 text-left font-medium text-foreground hover:bg-muted/50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            :aria-expanded="directoriesOpen"
            @click="directoriesOpen = !directoriesOpen"
          >
            <component
              :is="directoriesOpen ? RiArrowDownSLine : RiArrowRightSLine"
              class="h-4 w-4 shrink-0 text-muted-foreground"
            />
            <RiFolder6Line class="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
            <span class="truncate">{{ t('chat.nativeAgent.directories') }}</span>
            <span
              v-if="directoriesList.length > 0"
              class="rounded-full bg-muted/70 px-1.5 py-0.2 text-[10px] font-medium tabular-nums text-muted-foreground"
            >
              {{ directoriesList.length }}
            </span>
          </button>
        </div>

        <div v-if="directoriesOpen" class="mt-2 grid gap-2 pl-1" :aria-busy="directoriesSaving">
          <p
            v-if="directoriesError"
            role="alert"
            class="whitespace-pre-wrap break-words rounded-md border border-destructive/30 bg-destructive/10 px-2.5 py-2 text-destructive"
          >
            {{ directoriesError }}
          </p>

          <ul v-if="directoriesList.length" class="grid gap-1">
            <li
              v-for="dir in directoriesList"
              :key="dir"
              class="flex items-center gap-1.5 rounded-md border border-border/70 bg-muted/20 px-2 py-1"
            >
              <span class="min-w-0 flex-1 break-all font-mono text-[11px] text-foreground">{{ dir }}</span>
              <IconButton
                size="sm"
                variant="ghost"
                class="h-5 w-5 shrink-0 text-muted-foreground hover:text-destructive"
                :disabled="directoriesSaving"
                :tooltip="t('chat.nativeAgent.removeDirectoryAction')"
                :aria-label="t('chat.nativeAgent.removeDirectoryAction')"
                @click="removeAdditionalDirectory(dir)"
              >
                <RiCloseLine class="h-3.5 w-3.5" />
              </IconButton>
            </li>
          </ul>
          <p v-else class="text-[11px] text-muted-foreground">
            {{ t('chat.nativeAgent.noAdditionalDirectories') }}
          </p>

          <form v-if="canAddMoreDirectories" class="flex items-center gap-1.5" @submit.prevent="addAdditionalDirectory">
            <input
              v-model="directoryDraft"
              type="text"
              class="h-7 min-w-0 flex-1 rounded-md border border-border/70 bg-background px-2 font-mono text-[11px] text-foreground outline-none focus-visible:border-ring focus-visible:ring-1 focus-visible:ring-ring disabled:opacity-60"
              :placeholder="t('chat.nativeAgent.addDirectoryPlaceholder')"
              :aria-label="t('chat.nativeAgent.directories')"
              :disabled="directoriesSaving"
              autocomplete="off"
              spellcheck="false"
            />
            <Button
              type="submit"
              size="sm"
              variant="outline"
              class="h-7 shrink-0 px-2 text-[11px]"
              :disabled="directoriesSaving || !directoryDraft.trim()"
            >
              <RiLoader4Line v-if="directoriesSaving" class="mr-1 h-3 w-3 animate-spin" />
              <RiAddLine v-else class="mr-0.5 h-3 w-3" />
              {{ t('chat.nativeAgent.addDirectoryAction') }}
            </Button>
          </form>

          <p class="text-[11px] text-muted-foreground">{{ t('chat.nativeAgent.directoriesHint') }}</p>
        </div>
      </section>

      <!-- Agena session permissions link -->
      <section class="border-t border-border/70 pt-2.5">
        <button
          type="button"
          class="flex w-full items-center justify-between gap-2 rounded px-1 py-1 text-left font-medium text-foreground hover:bg-muted/50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
          data-testid="acp-open-session-permissions"
          @click="openSessionPermissions"
        >
          <span class="flex min-w-0 items-center gap-1.5">
            <RiShieldKeyholeLine class="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
            <span class="truncate">{{ t('chat.composer.picker.sessionPermissions') }}</span>
          </span>
          <RiArrowRightUpLine class="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
        </button>
      </section>

      <!-- Account disclosure -->
      <section class="border-t border-border/70 pt-2.5">
        <div class="flex items-center justify-between gap-2">
          <button
            type="button"
            class="flex min-w-0 flex-1 items-center gap-1.5 rounded px-1 py-1 text-left font-medium text-foreground hover:bg-muted/50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            :aria-expanded="authOpen"
            @click="toggleAuth"
          >
            <component
              :is="authOpen ? RiArrowDownSLine : RiArrowRightSLine"
              class="h-4 w-4 shrink-0 text-muted-foreground"
            />
            <RiShieldUserLine class="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
            <span class="truncate">{{ t('chat.composer.picker.agentAccount') }}</span>
            <span
              v-if="displayedAuth"
              class="h-2 w-2 shrink-0 rounded-full"
              :class="authDotClass"
              :title="t(`chat.composer.picker.${authStateKey}`)"
            />
          </button>
          <IconButton
            v-if="authOpen"
            size="sm"
            variant="ghost"
            class="h-6 w-6 shrink-0"
            :disabled="authBusy"
            :tooltip="t('common.refresh')"
            :aria-label="t('common.refresh')"
            @click="runAuth()"
          >
            <RiRefreshLine class="h-3.5 w-3.5" :class="authBusy ? 'animate-spin' : ''" />
          </IconButton>
        </div>

        <div v-if="authOpen" class="mt-2 grid gap-2 pl-1" :aria-busy="authBusy">
          <AcpInstallGuideCard
            v-if="showAuthInstallGuide"
            compact
            :agent-id="resolvedAgentId"
            :agent-name="resolvedAgentEntry?.name || label"
            :command="resolvedAgentEntry?.command"
            :raw-error="authError"
            :show-retry="true"
            :retrying="authBusy"
            @configure="open = false"
            @retry="
              () => {
                void listExternalAgents().catch(() => {})
                void runAuth()
              }
            "
          />
          <p
            v-else-if="authError"
            role="alert"
            class="whitespace-pre-wrap break-words rounded-md border border-destructive/30 bg-destructive/10 px-2.5 py-2 text-destructive"
          >
            {{ authError }}
          </p>
          <p v-else-if="authBusy && !displayedAuth" role="status" class="text-muted-foreground">
            {{ t('chat.composer.status.loading') }}
          </p>

          <div v-if="displayedAuth" class="space-y-1 rounded-md border border-border/60 bg-muted/20 px-2.5 py-2">
            <p role="status" class="flex items-center gap-1.5 font-medium text-foreground">
              <span class="h-2 w-2 shrink-0 rounded-full" :class="authDotClass" aria-hidden="true" />
              <span v-if="liveAuth" class="text-muted-foreground"
                >{{ t('chat.composer.picker.agentConnectionStatus') }} ·</span
              >
              <span>{{ t(`chat.composer.picker.${authStateKey}`) }}</span>
            </p>
            <div
              v-for="(account, index) in displayedAuth.accounts"
              :key="index"
              class="break-words text-[11px] text-muted-foreground"
            >
              <p class="flex flex-wrap items-center gap-1.5 text-foreground">
                <span>{{
                  [account.label, account.name, account.email, account.organization].filter(Boolean).join(' · ')
                }}</span>
                <span
                  v-if="account.active"
                  class="rounded-full border border-emerald-500/30 bg-emerald-500/15 px-1.5 py-0.2 text-[10px] font-medium text-emerald-700 dark:text-emerald-300"
                >
                  {{ t('chat.composer.picker.agentAccountActive') }}
                </span>
              </p>
              <p v-if="account.description">{{ account.description }}</p>
            </div>
          </div>

          <template v-if="auth">
            <div v-if="agentLoginMethods.length || auth.logout_supported" class="flex flex-wrap gap-1.5">
              <Button
                v-for="method in agentLoginMethods"
                :key="method.id"
                size="sm"
                variant="outline"
                :disabled="authBusy"
                :title="method.description"
                @click="runAuth({ action: 'login', method_id: method.id })"
              >
                {{ method.name }}
              </Button>
              <Button
                v-if="auth.logout_supported"
                size="sm"
                variant="ghost"
                class="text-destructive hover:bg-destructive/10 hover:text-destructive"
                :disabled="authBusy"
                @click="runAuth({ action: 'logout' })"
              >
                {{ t('chat.composer.picker.agentSignOut') }}
              </Button>
            </div>

            <div class="space-y-1.5 rounded-md border border-border/60 bg-muted/20 px-2.5 py-2">
              <p class="text-[11px] text-muted-foreground">{{ t('chat.composer.picker.agentTerminalSignIn') }}</p>
              <div v-if="terminalLoginMethods.length" class="space-y-1.5">
                <div v-for="method in terminalLoginMethods" :key="method.id" class="space-y-1">
                  <p class="text-[11px] font-medium text-foreground">
                    {{ method.name }}
                    <span v-if="method.description" class="font-normal text-muted-foreground">
                      · {{ method.description }}</span
                    >
                  </p>
                  <div class="flex items-center gap-1 rounded border border-border/70 bg-background px-2 py-1">
                    <code class="min-w-0 flex-1 select-all break-all font-mono text-[11px]">
                      agena sessions agent-auth {{ sessionId }} --terminal --login {{ method.id }}
                    </code>
                    <IconButton
                      size="sm"
                      variant="ghost"
                      class="h-6 w-6 shrink-0"
                      :tooltip="t('common.copy')"
                      :aria-label="t('common.copy')"
                      @click="copyCommand(`agena sessions agent-auth ${sessionId} --terminal --login ${method.id}`)"
                    >
                      <RiCheckLine
                        v-if="
                          copiedCommand === `agena sessions agent-auth ${sessionId} --terminal --login ${method.id}`
                        "
                        class="h-3.5 w-3.5 text-emerald-500"
                      />
                      <RiFileCopyLine v-else class="h-3.5 w-3.5" />
                    </IconButton>
                  </div>
                </div>
              </div>
              <div v-else class="flex items-center gap-1 rounded border border-border/70 bg-background px-2 py-1">
                <code class="min-w-0 flex-1 select-all break-all font-mono text-[11px]">{{
                  terminalInspectCommand
                }}</code>
                <IconButton
                  size="sm"
                  variant="ghost"
                  class="h-6 w-6 shrink-0"
                  :tooltip="t('common.copy')"
                  :aria-label="t('common.copy')"
                  @click="copyCommand(terminalInspectCommand)"
                >
                  <RiCheckLine v-if="copiedCommand === terminalInspectCommand" class="h-3.5 w-3.5 text-emerald-500" />
                  <RiFileCopyLine v-else class="h-3.5 w-3.5" />
                </IconButton>
              </div>
            </div>
          </template>
        </div>
      </section>

      <!-- Provider routing disclosure -->
      <section class="border-t border-border/70 pt-2.5">
        <div class="flex items-center justify-between gap-2">
          <button
            type="button"
            class="flex min-w-0 flex-1 items-center gap-1.5 rounded px-1 py-1 text-left font-medium text-foreground hover:bg-muted/50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            :aria-expanded="providersOpen"
            @click="toggleProviders"
          >
            <component
              :is="providersOpen ? RiArrowDownSLine : RiArrowRightSLine"
              class="h-4 w-4 shrink-0 text-muted-foreground"
            />
            <RiRouteLine class="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
            <span class="truncate">{{ t('chat.composer.picker.agentProviders') }}</span>
            <span
              v-if="providers?.supported && routedProviderCount > 0"
              class="rounded-full bg-muted/70 px-1.5 py-0.2 text-[10px] font-medium tabular-nums text-muted-foreground"
            >
              {{ routedProviderCount }}
            </span>
          </button>
          <IconButton
            v-if="providersOpen"
            size="sm"
            variant="ghost"
            class="h-6 w-6 shrink-0"
            :disabled="providersBusy"
            :tooltip="t('common.refresh')"
            :aria-label="t('common.refresh')"
            @click="loadProviders"
          >
            <RiRefreshLine class="h-3.5 w-3.5" :class="providersBusy ? 'animate-spin' : ''" />
          </IconButton>
        </div>

        <div v-if="providersOpen" class="mt-2 grid gap-2 pl-1" :aria-busy="providersBusy">
          <p
            v-if="providersError"
            role="alert"
            class="whitespace-pre-wrap break-words rounded-md border border-destructive/30 bg-destructive/10 px-2.5 py-2 text-destructive"
          >
            {{ providersError }}
          </p>
          <p v-else-if="providersBusy" role="status" class="text-muted-foreground">
            {{ t('chat.composer.status.loading') }}
          </p>
          <template v-else-if="providers">
            <p v-if="!providers.supported" class="text-muted-foreground">
              {{ t('chat.composer.picker.agentProvidersUnsupported') }}
            </p>
            <p v-else-if="!providers.providers.length" class="text-muted-foreground">
              {{ t('chat.composer.picker.agentProvidersEmpty') }}
            </p>
            <ul v-else class="grid gap-1.5">
              <li
                v-for="provider in providers.providers"
                :key="provider.provider_id"
                class="space-y-1 rounded-md border border-border/70 bg-muted/20 p-2"
              >
                <div class="flex flex-wrap items-center gap-1.5">
                  <span class="break-words font-medium text-foreground">{{ provider.provider_id }}</span>
                  <span
                    v-if="provider.required"
                    class="rounded-full border border-border/70 bg-background px-1.5 py-0.2 text-[10px] text-muted-foreground"
                  >
                    {{ t('chat.composer.picker.agentProviderRequired') }}
                  </span>
                </div>
                <div v-if="provider.supported.length" class="flex flex-wrap gap-1">
                  <span
                    v-for="apiType in provider.supported"
                    :key="apiType"
                    class="rounded bg-muted/70 px-1.5 py-0.5 font-mono text-[10px] text-muted-foreground"
                  >
                    {{ apiType }}
                  </span>
                </div>
                <p class="break-all font-mono text-[11px] text-muted-foreground">
                  {{
                    provider.current
                      ? `${provider.current.api_type} · ${provider.current.base_url}`
                      : t('chat.composer.picker.agentProviderUnconfigured')
                  }}
                </p>
              </li>
            </ul>
          </template>
        </div>
      </section>
    </div>
  </SessionChip>
</template>
