<script setup lang="ts">
import { computed, defineAsyncComponent, ref } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { RiArrowLeftLine, RiStore2Line } from '@remixicon/vue'
import SettingsSectionWorkbench from '@/components/settings/workbench/SettingsSectionWorkbench.vue'
import { pluginTabForSettingsView } from '@/components/settings/pluginSettingsNavigation'
import { settingsQueryForDestination } from '@/components/settings/settingsDestination'
import { SETTINGS_DEFAULT_SUBPAGE, buildSettingsSubpages } from '@/components/settings/settingsNavigationCatalog'
import Button from '@/components/ui/Button.vue'

const PluginMarketplacePanel = defineAsyncComponent(() => import('@/components/settings/PluginMarketplacePanel.vue'))
const PluginsPanel = defineAsyncComponent(() => import('@/components/settings/PluginsPanel.vue'))

const pages = computed(() => buildSettingsSubpages('plugins-tools'))
const route = useRoute()
const router = useRouter()
const panel = ref<{ refresh: () => Promise<void> } | null>(null)

function openView(view: 'plugin-workbench' | 'marketplace') {
  const query = settingsQueryForDestination({ section: 'plugins-tools', view }, 'plugins-tools', route.query)
  void router.push({ path: route.path, query })
}

defineExpose({
  refresh: async () => {
    await panel.value?.refresh()
  },
})
defineProps<{ activePage: string }>()
</script>

<template>
  <SettingsSectionWorkbench
    section="plugins-tools"
    :pages="pages"
    :active-page="activePage"
    :default-page="SETTINGS_DEFAULT_SUBPAGE['plugins-tools']"
  >
    <template #header-actions="{ activePage: currentPage }">
      <Button v-if="currentPage === 'plugin-workbench'" variant="outline" size="sm" @click="openView('marketplace')">
        <RiStore2Line class="mr-1.5 h-3.5 w-3.5" aria-hidden="true" />
        {{ $st('Plugin Marketplace') }}
      </Button>
      <Button v-else variant="outline" size="sm" @click="openView('plugin-workbench')">
        <RiArrowLeftLine class="mr-1.5 h-3.5 w-3.5 rtl:rotate-180" aria-hidden="true" />
        {{ $st('Installed plugins') }}
      </Button>
    </template>

    <template #default="{ activePage: currentPage }">
      <PluginsPanel
        v-if="currentPage === 'plugin-workbench'"
        ref="panel"
        :tab="pluginTabForSettingsView(currentPage, route.query.pluginTab)!"
      />
      <PluginMarketplacePanel ref="panel" v-else />
    </template>
  </SettingsSectionWorkbench>
</template>
