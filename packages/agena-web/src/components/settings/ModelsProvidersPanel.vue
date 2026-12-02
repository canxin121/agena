<script setup lang="ts">
import { computed, defineAsyncComponent, ref } from 'vue'
import { useRoute } from 'vue-router'

import SettingsSectionWorkbench from '@/components/settings/workbench/SettingsSectionWorkbench.vue'
import { SETTINGS_DEFAULT_SUBPAGE, buildSettingsSubpages } from '@/components/settings/settingsNavigationCatalog'
import { normalizeSettingsScopeId } from '@/components/settings/settingsScopeCatalog'
import { resolveSettingsSubpage } from '@/components/settings/workbench/settingsSectionNavigation'
import { resolveSettingsSessionId } from './settingsSessionScope'
import { useSettingsDraftGuard } from './useSettingsDraftGuard'
import { lastSessionId } from '@/lib/lastSession'
import { useChatStoreUnscoped } from '@/stores/chat'
import { settingsText as st } from '@/i18n/settingsText'

const ModelCatalogPanel = defineAsyncComponent(() => import('@/components/settings/ModelCatalogPanel.vue'))
const ModelSettingsPanel = defineAsyncComponent(() => import('@/components/settings/ModelSettingsPanel.vue'))
const ProviderStudioPanel = defineAsyncComponent(() => import('@/components/settings/ProviderStudioPanel.vue'))

const route = useRoute()
const chat = useChatStoreUnscoped()
const props = defineProps<{ activePage: string; scope?: string; sessionId?: string }>()
const pages = computed(() => buildSettingsSubpages('models-providers'))

const editor = ref<{ refresh: () => Promise<void> } | null>(null)
const modelSettingsPanel = ref<{ refresh: () => Promise<void>; dirty?: boolean; saving?: boolean } | null>(null)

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

async function refresh() {
  await Promise.all([editor.value?.refresh(), modelSettingsPanel.value?.refresh()])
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
    </div>
  </SettingsSectionWorkbench>
</template>
