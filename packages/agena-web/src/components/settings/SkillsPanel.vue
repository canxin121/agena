<script setup lang="ts">
import { computed, defineAsyncComponent, ref } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { RiArrowLeftLine } from '@remixicon/vue'
import SettingsSectionWorkbench from './workbench/SettingsSectionWorkbench.vue'
import { buildSettingsSubpages, SETTINGS_DEFAULT_SUBPAGE } from './settingsNavigationCatalog'
import Button from '@/components/ui/Button.vue'
import type { SkillInstallSource, SkillScope } from '@/lib/skillsApi'

const SkillLibraryPanel = defineAsyncComponent(() => import('./skills/SkillLibraryPanel.vue'))
const SkillInstallPanel = defineAsyncComponent(() => import('./skills/SkillInstallPanel.vue'))
defineProps<{ activePage: string }>()
const route = useRoute()
const router = useRouter()
const pages = computed(() => buildSettingsSubpages('skills'))
const panel = ref<{ refresh: () => Promise<void> } | null>(null)
const installSeed = ref<{ source: SkillInstallSource; scope: SkillScope } | null>(null)

function openInstall(seed?: { source: SkillInstallSource; scope: SkillScope }) {
  installSeed.value = seed || null
  void router.push({ path: route.path, query: { view: 'install' }, hash: route.hash })
}
function openLibrary() {
  void router.push({ path: route.path, query: { view: 'library' } })
}
function installed(id: string) {
  void router.push({ path: route.path, query: { view: 'library', skill: id }, hash: route.hash })
}
defineExpose({
  refresh: async () => {
    await panel.value?.refresh()
  },
})
</script>

<template>
  <SettingsSectionWorkbench
    section="skills"
    :pages="pages"
    :active-page="activePage"
    :default-page="SETTINGS_DEFAULT_SUBPAGE.skills"
    :hide-header="activePage === 'library'"
  >
    <template #header-actions="{ activePage: currentPage }">
      <Button v-if="currentPage === 'install'" variant="outline" size="sm" @click="openLibrary">
        <RiArrowLeftLine class="mr-1.5 h-3.5 w-3.5 rtl:rotate-180" aria-hidden="true" />
        {{ $st('Skill library') }}
      </Button>
    </template>

    <template #default="{ activePage: currentPage }">
      <SkillLibraryPanel
        v-if="currentPage === 'library'"
        ref="panel"
        @install="openInstall()"
        @install-from-source="openInstall"
      />
      <SkillInstallPanel v-else ref="panel" :initial-source="installSeed" @installed="installed" />
    </template>
  </SettingsSectionWorkbench>
</template>
