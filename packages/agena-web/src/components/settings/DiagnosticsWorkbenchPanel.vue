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
    <div v-if="activePage === 'runtime'" class="settings-stack">
      <DiagnosticsPanel ref="panel" />
      <section id="settings-mcp-server" class="scroll-mt-14 space-y-2">
        <div class="flex items-baseline justify-between gap-2 px-0.5">
          <h2 class="text-sm font-semibold tracking-tight">{{ $st('External MCP service') }}</h2>
          <span class="text-xs text-muted-foreground">{{ $st('Global layer') }}</span>
        </div>
        <McpServerControlPanel ref="secondaryPanel" />
      </section>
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
