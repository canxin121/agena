<script setup lang="ts">
import { computed, defineAsyncComponent, ref } from 'vue'
import SettingsSectionWorkbench from '@/components/settings/workbench/SettingsSectionWorkbench.vue'
import { SETTINGS_DEFAULT_SUBPAGE, buildSettingsSubpages } from '@/components/settings/settingsNavigationCatalog'

const AdvancedSettingsPanel = defineAsyncComponent(() => import('@/components/settings/AdvancedSettingsPanel.vue'))
const DiagnosticsPanel = defineAsyncComponent(() => import('@/components/settings/DiagnosticsPanel.vue'))
const McpServerControlPanel = defineAsyncComponent(() => import('@/components/settings/McpServerControlPanel.vue'))
const MemoriesPanel = defineAsyncComponent(() => import('@/components/settings/MemoriesPanel.vue'))
const MemorySettingsPanel = defineAsyncComponent(() => import('@/components/settings/MemorySettingsPanel.vue'))
const UsagePanel = defineAsyncComponent(() => import('@/components/settings/UsagePanel.vue'))

const panel = ref<{ refresh: () => Promise<unknown> } | null>(null)
const secondaryPanel = ref<{ refresh: () => Promise<unknown> } | null>(null)
defineExpose({
  refresh: async () => {
    await Promise.allSettled([panel.value?.refresh(), secondaryPanel.value?.refresh()])
  },
})
const pages = computed(() => buildSettingsSubpages('diagnostics'))
// The advanced editor writes the explicit layer selected in its workbench.
defineProps<{ activePage: string; scope: string }>()
</script>

<template>
  <SettingsSectionWorkbench
    section="diagnostics"
    :pages="pages"
    :active-page="activePage"
    :active-scope="scope"
    :default-page="SETTINGS_DEFAULT_SUBPAGE.diagnostics"
    v-slot="{ activePage }"
  >
    <DiagnosticsPanel v-if="activePage === 'runtime'" ref="panel" />
    <div v-else-if="activePage === 'mcp-server'" id="settings-mcp-server" class="settings-stack scroll-mt-14">
      <McpServerControlPanel ref="panel" />
    </div>
    <AdvancedSettingsPanel ref="panel" v-else-if="activePage === 'advanced-settings'" :scope="scope" />
    <div v-else-if="activePage === 'memories'" class="settings-stack">
      <section id="settings-memory-settings" class="scroll-mt-14">
        <MemorySettingsPanel ref="secondaryPanel" />
      </section>
      <MemoriesPanel ref="panel" />
    </div>
    <UsagePanel ref="panel" v-else />
  </SettingsSectionWorkbench>
</template>
