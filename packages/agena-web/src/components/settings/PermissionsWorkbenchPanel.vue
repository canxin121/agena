<script setup lang="ts">
import { computed, defineAsyncComponent, ref } from 'vue'
import SettingsSectionWorkbench from '@/components/settings/workbench/SettingsSectionWorkbench.vue'
import { SETTINGS_DEFAULT_SUBPAGE, buildSettingsSubpages } from '@/components/settings/settingsNavigationCatalog'
import { PERMISSION_ACCESS_VIEW } from '@/components/settings/permissions/permissionNavigation'

const PermissionProfilesPanel = defineAsyncComponent(() => import('@/components/settings/PermissionProfilesPanel.vue'))
const PermissionStudioPanel = defineAsyncComponent(() => import('@/components/settings/PermissionStudioPanel.vue'))

defineProps<{ activePage: string; scope: string; sessionId?: string }>()
const pages = computed(() => buildSettingsSubpages('permissions'))
const panel = ref<{ refresh: () => Promise<void> } | null>(null)
defineExpose({ refresh: () => panel.value?.refresh() })
</script>

<template>
  <PermissionStudioPanel
    v-if="activePage === PERMISSION_ACCESS_VIEW"
    ref="panel"
    :scope="scope"
    :session-id="sessionId"
  />
  <SettingsSectionWorkbench
    v-else
    section="permissions"
    :pages="pages"
    :active-page="activePage"
    :active-scope="scope"
    :default-page="SETTINGS_DEFAULT_SUBPAGE.permissions"
    v-slot="{ activePage: resolvedPage }"
  >
    <PermissionProfilesPanel :key="resolvedPage" ref="panel" :assignments="resolvedPage === 'assignments'" />
  </SettingsSectionWorkbench>
</template>
