<script setup lang="ts">
import { computed, defineAsyncComponent, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useRoute } from 'vue-router'
import { RiArrowDownSLine, RiCpuLine, RiRefreshLine } from '@remixicon/vue'

import SettingsCard from './SettingsCard.vue'
import ServerSettingField from '@/components/settings/ServerSettingField.vue'
import SettingsSectionWorkbench from '@/components/settings/workbench/SettingsSectionWorkbench.vue'
import { SETTINGS_DEFAULT_SUBPAGE, buildSettingsSubpages } from '@/components/settings/settingsNavigationCatalog'
import { normalizeSettingsScopeId } from '@/components/settings/settingsScopeCatalog'
import { resolveSettingsSubpage } from '@/components/settings/workbench/settingsSectionNavigation'
import { resolveSettingsSessionId } from './settingsSessionScope'
import { useSettingsDraftGuard } from './useSettingsDraftGuard'
import Button from '@/components/ui/Button.vue'
import { apiJson } from '@/lib/api'
import { lastSessionId } from '@/lib/lastSession'
import { useChatStoreUnscoped } from '@/stores/chat'
import { settingsText as st } from '@/i18n/settingsText'

const ModelCatalogPanel = defineAsyncComponent(() => import('@/components/settings/ModelCatalogPanel.vue'))
const ModelSettingsPanel = defineAsyncComponent(() => import('@/components/settings/ModelSettingsPanel.vue'))
const ProviderStudioPanel = defineAsyncComponent(() => import('@/components/settings/ProviderStudioPanel.vue'))

const { t } = useI18n()
const route = useRoute()
const chat = useChatStoreUnscoped()
const props = defineProps<{ activePage: string; scope?: string; sessionId?: string }>()
const pages = computed(() => buildSettingsSubpages('models-providers'))

const editor = ref<{ refresh: () => Promise<void> } | null>(null)
const modelSettingsPanel = ref<{ refresh: () => Promise<void>; dirty?: boolean; saving?: boolean } | null>(null)
const autoUpdateField = ref<InstanceType<typeof ServerSettingField> | null>(null)
const versionFields = ref<InstanceType<typeof ServerSettingField>[]>([])
const refreshBusy = ref(false)
const refreshError = ref('')
const clientVersionsOpen = ref(route.hash === '#settings-client-versions')

watch(
  () => route.hash,
  (hash) => {
    if (hash === '#settings-client-versions') clientVersionsOpen.value = true
  },
)

const versionOptions = computed(() => [
  {
    path: 'runtime.providers.client_versions.codex',
    label: t('settings.tui.fields.codexVersion'),
    description: t('settings.tui.fields.codexVersionDescription'),
  },
  {
    path: 'runtime.providers.client_versions.claude',
    label: t('settings.tui.fields.claudeVersion'),
    description: t('settings.tui.fields.claudeVersionDescription'),
  },
  {
    path: 'runtime.providers.client_versions.gemini',
    label: t('settings.tui.fields.geminiVersion'),
    description: t('settings.tui.fields.geminiVersionDescription'),
  },
])

useSettingsDraftGuard({
  dirty: () => Boolean(modelSettingsPanel.value?.dirty),
  busy: () => Boolean(modelSettingsPanel.value?.saving),
  dialog: () => ({
    title: st('Discard unsaved model changes?'),
  }),
  sameTarget: (to) => {
    const defaultPage = SETTINGS_DEFAULT_SUBPAGE['models-providers']
    const currentView = resolveSettingsSubpage(route.query.view, '', pages.value, defaultPage)
    const nextView = resolveSettingsSubpage(to.query.view, '', pages.value, defaultPage)
    const currentScope = normalizeSettingsScopeId(props.scope || 'global')
    const nextScope = normalizeSettingsScopeId(to.query.scope || currentScope)
    return (
      to.path === route.path &&
      nextView === currentView &&
      nextScope === currentScope &&
      (currentScope !== 'session' ||
        resolveSettingsSessionId(to.query.targetSessionId, lastSessionId.value || chat.selectedSessionId) ===
          props.sessionId)
    )
  },
})

function refreshCompatibilityFields() {
  return Promise.all([autoUpdateField.value?.refresh(), ...versionFields.value.map((field) => field?.refresh())])
}

async function refresh() {
  await Promise.all([editor.value?.refresh(), modelSettingsPanel.value?.refresh(), refreshCompatibilityFields()])
}

async function refreshClientVersions() {
  if (refreshBusy.value) return
  refreshBusy.value = true
  refreshError.value = ''
  try {
    await apiJson('/api/v1/providers/client-versions/refresh', { method: 'POST' })
    await refreshCompatibilityFields()
  } catch (reason) {
    refreshError.value = reason instanceof Error ? reason.message : String(reason)
  } finally {
    refreshBusy.value = false
  }
}

defineExpose({ refresh })
</script>

<template>
  <SettingsSectionWorkbench
    section="models-providers"
    :pages="pages"
    :active-page="activePage"
    :active-scope="scope"
    :default-page="SETTINGS_DEFAULT_SUBPAGE['models-providers']"
    hide-scope-controls
    hide-header
    v-slot="{ activePage: currentPage }"
  >
    <ModelCatalogPanel v-if="currentPage === 'model-catalog'" ref="editor" />
    <div v-else class="settings-stack">
      <ModelSettingsPanel
        ref="modelSettingsPanel"
        :scope="scope || 'global'"
        :session-id="scope === 'session' ? sessionId : undefined"
        show-scope-controls
      />

      <section id="settings-providers">
        <ProviderStudioPanel ref="editor" />
      </section>

      <SettingsCard
        id="settings-client-versions"
        :title="$st('Client identity')"
        :description="
          $st('Agena ({userAgent}) is the default identity for requests.', { userAgent: 'agena/<version>' })
        "
        :icon="RiCpuLine"
      >
        <div class="flex flex-wrap items-center gap-x-3 gap-y-2">
          <div class="min-w-0 flex-1 basis-48">
            <h3 class="text-sm font-medium">{{ t('settings.tui.clientVersionsTitle') }}</h3>
            <p class="mt-0.5 text-xs text-muted-foreground">{{ t('settings.tui.clientVersionsDescription') }}</p>
          </div>
          <div class="flex items-center gap-1.5">
            <Button
              v-if="clientVersionsOpen"
              variant="outline"
              size="sm"
              :disabled="refreshBusy"
              @click="refreshClientVersions"
            >
              <RiRefreshLine class="mr-2 h-4 w-4 shrink-0" :class="refreshBusy ? 'animate-spin' : ''" />
              {{ refreshBusy ? t('settings.tui.refreshing') : t('settings.tui.refreshFromNpm') }}
            </Button>
            <Button
              variant="ghost"
              size="sm"
              :aria-expanded="clientVersionsOpen"
              @click="clientVersionsOpen = !clientVersionsOpen"
            >
              <span>{{ clientVersionsOpen ? $st('Hide') : $st('Show') }}</span>
              <RiArrowDownSLine
                class="ml-1 h-4 w-4 transition-transform"
                :class="clientVersionsOpen ? 'rotate-180' : ''"
                aria-hidden="true"
              />
            </Button>
          </div>
        </div>

        <div v-if="clientVersionsOpen" class="mt-3 space-y-3">
          <p
            v-if="refreshError"
            role="alert"
            class="break-words rounded-lg border border-destructive/30 bg-destructive/10 p-3 text-xs text-destructive"
          >
            {{ refreshError }}
          </p>
          <ServerSettingField
            ref="autoUpdateField"
            path="runtime.providers.client_versions.auto_update"
            :label="st('Automatically update third-party CLI versions')"
            :description="st('Refresh Codex CLI, Claude Code, and Gemini CLI versions from npm on startup and daily.')"
            kind="boolean"
            :default-value="false"
            compact
          />
          <div class="grid gap-3 md:grid-cols-3">
            <ServerSettingField
              v-for="version in versionOptions"
              :key="version.path"
              ref="versionFields"
              v-bind="version"
              placeholder="0.144.4"
              monospace
              compact
            />
          </div>
        </div>
      </SettingsCard>
    </div>
  </SettingsSectionWorkbench>
</template>
