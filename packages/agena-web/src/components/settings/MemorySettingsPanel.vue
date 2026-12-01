<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'
import { RouterLink } from 'vue-router'
import { useI18n } from 'vue-i18n'
import { RiArrowRightLine, RiCheckboxCircleLine, RiRefreshLine, RiSettings3Line } from '@remixicon/vue'

import SettingsCard from './SettingsCard.vue'
import SettingsSaveBar from './SettingsSaveBar.vue'
import PluginContractEditor from './PluginContractEditor.vue'
import { useSettingsDraftGuard } from './useSettingsDraftGuard'
import Button from '@/components/ui/Button.vue'
import IconButton from '@/components/ui/IconButton.vue'
import { apiJson } from '@/lib/api'
import {
  clonePluginJson,
  type PluginSettingsContract,
  type PluginSettingsState,
  type PluginSettingsUpdateResponse,
} from '@/lib/pluginOperations'
import { localizePluginSettings, type PluginDocumentationTranslation } from '@/lib/pluginDocumentation'
import { useToastsStore } from '@/stores/toasts'
import { settingsText as st } from '@/i18n/settingsText'
import type { JsonValue } from '@/types/json'

const MEMORY_PLUGIN_ID = 'agena.memory'

type MemoryPluginInspect = {
  plugin?: {
    manifest?: {
      settings?: PluginSettingsContract | null
      translations?: Record<string, PluginDocumentationTranslation | undefined>
    } | null
  }
}

const { locale } = useI18n()
const toasts = useToastsStore()

const loading = ref(false)
const saving = ref(false)
const error = ref('')
const saveError = ref('')
const contract = ref<PluginSettingsContract | null>(null)
const translations = ref<Record<string, PluginDocumentationTranslation | undefined> | undefined>()
const settingsState = ref<PluginSettingsState | null>(null)
const settingsDraft = ref<JsonValue>({})
let controller: AbortController | undefined
let disposed = false

const localizedSettings = computed(() =>
  contract.value ? localizePluginSettings(contract.value, translations.value, locale.value) : null,
)
const dirty = computed(
  () =>
    Boolean(settingsState.value) &&
    JSON.stringify(settingsDraft.value) !== JSON.stringify(settingsState.value?.effective),
)
const pluginSettingsDestination = {
  path: '/settings/plugins-tools',
  query: { view: 'plugin-workbench', plugin: MEMORY_PLUGIN_ID, pluginTab: 'settings' },
}

useSettingsDraftGuard({
  dirty: () => dirty.value,
  busy: () => saving.value,
  unload: () => dirty.value,
  dialog: () => ({ description: st('You have unsaved changes.') }),
  sameTarget: (to, from) => to.path === from.path && to.query.view === from.query.view,
})

async function load() {
  if (loading.value || saving.value) return
  controller?.abort()
  const request = new AbortController()
  controller = request
  const preserveDraft = dirty.value
  loading.value = true
  error.value = ''
  try {
    const [inspect, loadedSettings] = await Promise.all([
      apiJson<MemoryPluginInspect>(`/api/v1/plugins/${encodeURIComponent(MEMORY_PLUGIN_ID)}`, {
        signal: request.signal,
      }),
      apiJson<PluginSettingsState>(`/api/v1/plugins/${encodeURIComponent(MEMORY_PLUGIN_ID)}/settings`, {
        signal: request.signal,
      }),
    ])
    if (disposed || request.signal.aborted) return
    contract.value = inspect.plugin?.manifest?.settings ?? null
    translations.value = inspect.plugin?.manifest?.translations
    settingsState.value = loadedSettings
    if (!preserveDraft) {
      settingsDraft.value = clonePluginJson(loadedSettings.effective)
    }
  } catch (reason) {
    if (!disposed && !request.signal.aborted) {
      error.value = reason instanceof Error ? reason.message : String(reason)
    }
  } finally {
    if (!disposed && controller === request) {
      controller = undefined
      loading.value = false
    }
  }
}

async function save() {
  if (!settingsState.value || saving.value) return
  saving.value = true
  saveError.value = ''
  try {
    const updated = await apiJson<PluginSettingsUpdateResponse>(
      `/api/v1/plugins/${encodeURIComponent(MEMORY_PLUGIN_ID)}/settings`,
      {
        method: 'PUT',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ value: settingsDraft.value }),
      },
    )
    if (disposed) return
    settingsState.value = updated.settings
    settingsDraft.value = clonePluginJson(updated.settings.effective)
    toasts.push(
      'success',
      updated.reload_required ? st('Plugin settings saved and Runtime reloaded') : st('Plugin settings saved'),
    )
  } catch (reason) {
    if (!disposed) {
      saveError.value = reason instanceof Error ? reason.message : String(reason)
      toasts.push('error', saveError.value)
    }
  } finally {
    if (!disposed) saving.value = false
  }
}

function resetDefaults() {
  if (settingsState.value) settingsDraft.value = clonePluginJson(settingsState.value.defaults)
}

function discard() {
  if (settingsState.value) settingsDraft.value = clonePluginJson(settingsState.value.effective)
  saveError.value = ''
}

onMounted(() => void load())
onBeforeUnmount(() => {
  disposed = true
  controller?.abort()
})
defineExpose({ refresh: load })
</script>

<template>
  <div class="settings-stack">
    <SettingsCard
      :title="$st('Memory settings')"
      :description="$st('Configure memory retrieval limits and project instruction loading.')"
      :icon="RiSettings3Line"
    >
      <template #actions>
        <div class="flex items-center gap-1.5">
          <RouterLink
            :to="pluginSettingsDestination"
            class="inline-flex items-center gap-1 rounded-md px-2 py-1 text-xs font-medium text-muted-foreground hover:bg-muted hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
          >
            {{ $st('Open memory plugin') }}
            <RiArrowRightLine class="h-3.5 w-3.5 rtl:rotate-180" aria-hidden="true" />
          </RouterLink>
          <IconButton
            variant="outline"
            size="sm"
            :disabled="loading || saving"
            :tooltip="$st('Refresh')"
            :aria-label="$st('Refresh')"
            @click="load"
          >
            <RiRefreshLine class="h-4 w-4" :class="loading ? 'animate-spin' : ''" />
          </IconButton>
        </div>
      </template>

      <p
        v-if="error"
        role="alert"
        class="break-words rounded-lg border border-destructive/30 bg-destructive/10 p-3 text-sm text-destructive"
      >
        {{ error }}
      </p>
      <p v-else-if="loading && !settingsState" class="py-4 text-center text-sm text-muted-foreground">
        {{ $st('Loading…') }}
      </p>
      <p v-else-if="!localizedSettings || !settingsState" class="py-4 text-center text-sm text-muted-foreground">
        {{ $st('No editable settings') }}
      </p>
      <template v-else>
        <PluginContractEditor
          :node="localizedSettings.root"
          :model-value="settingsDraft"
          :disabled="saving"
          @update:model-value="settingsDraft = $event"
        >
          <template #actions>
            <span
              v-if="!dirty && !saving && !saveError"
              role="status"
              class="inline-flex items-center gap-1.5 text-[11px] text-muted-foreground"
            >
              <RiCheckboxCircleLine class="h-3.5 w-3.5 shrink-0 text-emerald-500" aria-hidden="true" />
              {{ $st('All changes are saved.') }}
            </span>
            <Button variant="ghost" size="sm" :disabled="saving" @click="resetDefaults">
              {{ $st('Reset to defaults') }}
            </Button>
          </template>
        </PluginContractEditor>
        <SettingsSaveBar
          v-if="dirty || saving || saveError"
          class="mt-3"
          :dirty="dirty"
          :saving="saving"
          :error="saveError"
          :save-label="$st('Save settings')"
          sticky
          @save="save"
          @discard="discard"
        />
      </template>
    </SettingsCard>
  </div>
</template>
