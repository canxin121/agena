<script setup lang="ts">
import { computed, nextTick, ref, useSlots, watch } from 'vue'
import { RiFolderLine } from '@remixicon/vue'
import { useRoute, useRouter } from 'vue-router'
import type { SettingsTab } from '../sidebar/settingsSidebarNavigation'
import { buildSettingsScopes } from '../settingsScopeCatalog'
import { resolveSettingsSubpage, type SettingsSubpageDefinition } from './settingsSectionNavigation'
import SettingsProjectPicker from '../SettingsProjectPicker.vue'
import SettingsSessionPicker from '../SettingsSessionPicker.vue'
import OptionPicker from '@/components/ui/OptionPicker.vue'
import { useSettingsSessionTarget } from '../settingsSessionScope'
import { useDirectorySessionStore } from '@/stores/directorySessionStore'
import { useDirectoryStore } from '@/stores/directory'
import { settingsText as st } from '@/i18n/settingsText'

const props = defineProps<{
  section: SettingsTab
  pages: SettingsSubpageDefinition[]
  defaultPage: string
  activePage: string
  activeScope?: string
  workspaceConfigPath?: string
  hideScopeControls?: boolean
  hideHeader?: boolean
}>()

const route = useRoute()
const router = useRouter()
const slots = useSlots()
const root = ref<HTMLElement | null>(null)

// SettingsPage owns the selected page and remembered destinations; the scope
// selector keeps its choice shareable by updating the route query.
const activePage = computed(() => resolveSettingsSubpage(props.activePage, '', props.pages, props.defaultPage))
const activeDefinition = computed(() => props.pages.find((page) => page.id === activePage.value))
const scopes = computed(() =>
  props.hideScopeControls
    ? []
    : buildSettingsScopes(props.section, activePage.value).map(({ id, label, description }) => ({
        value: id,
        label,
        description,
      })),
)
const fillsViewport = computed(() => activeDefinition.value?.fillsViewport === true)
const showToolbar = computed(
  () =>
    Boolean(activeDefinition.value) &&
    !props.hideHeader &&
    (scopes.value.length > 1 || Boolean(slots['header-actions'])),
)
const sessionTarget = useSettingsSessionTarget()
const directory = useDirectoryStore()
const directories = useDirectorySessionStore()

// Selecting a project makes that directory the active workspace, because the
// workspace configuration layer is always the composed runtime's project.
function selectProject(id: string) {
  const entry = directories.directoriesById[String(id || '').trim()]
  if (!entry?.path) return
  directory.setDirectory(entry.path)
}

const workbenchHeading = computed(() => activeDefinition.value?.label || '')

function selectScope(scope: string) {
  if (!scopes.value.some((candidate) => candidate.value === scope) || props.activeScope === scope) return
  void router.replace({ path: route.path, query: { ...route.query, scope }, hash: route.hash })
}

watch(
  [activePage, () => route.hash],
  async ([, hash]) => {
    if (!hash.startsWith('#settings-')) return
    await nextTick()
    const target = root.value?.querySelector<HTMLElement>('#' + CSS.escape(hash.slice(1)))
    target?.scrollIntoView({ block: 'start' })
  },
  { immediate: true, flush: 'post' },
)
</script>

<template>
  <section
    ref="root"
    class="settings-workbench"
    :class="{ 'fills-viewport': fillsViewport, 'has-toolbar': showToolbar }"
    data-settings-workbench
  >
    <h1 v-if="activeDefinition" class="sr-only">{{ workbenchHeading }}</h1>
    <header v-if="showToolbar" class="settings-workbench-toolbar" data-settings-toolbar>
      <div v-if="scopes.length > 1" class="settings-workbench-context">
        <OptionPicker
          :model-value="activeScope"
          :options="scopes"
          :title="$st('Configuration scope')"
          :include-empty="false"
          size="sm"
          data-settings-scope
          @update:model-value="selectScope"
        />
        <SettingsSessionPicker
          v-if="activeScope === 'session'"
          :model-value="sessionTarget.sessionId.value"
          @select="sessionTarget.selectSession"
        />
        <span
          v-else-if="activeScope === 'workspace' && workspaceConfigPath !== undefined"
          class="settings-workbench-location flex items-center gap-1.5 text-xs text-muted-foreground"
          :title="workspaceConfigPath || undefined"
        >
          <RiFolderLine class="h-4 w-4 shrink-0" aria-hidden="true" />
          <span class="truncate" :class="workspaceConfigPath ? 'font-mono' : undefined">
            {{ workspaceConfigPath || $st('Server workspace') }}
          </span>
        </span>
        <SettingsProjectPicker
          v-else-if="activeScope === 'workspace'"
          class="min-w-0"
          :title="directory.currentDirectory"
          @select="selectProject"
        />
      </div>
      <div v-if="$slots['header-actions']" class="settings-workbench-actions">
        <slot name="header-actions" :active-page="activePage" />
      </div>
    </header>
    <div class="settings-workbench-body">
      <slot :active-page="activePage" :active-definition="activeDefinition" />
    </div>
  </section>
</template>

<style scoped>
@reference '../../../style.css';

.settings-workbench {
  container: settings-workbench / inline-size;
  width: 100%;
  min-width: 0;
  max-width: 92rem;
  margin-inline: auto;
}
.settings-workbench-toolbar {
  @apply sticky top-0 z-20 border-b border-border/80 bg-background;
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.375rem 0.75rem;
  padding-block: 0.125rem 0.5rem;
}
.settings-workbench-context {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 0.5rem;
  min-width: 0;
  flex: 1 1 auto;
}
.settings-workbench-context > * {
  max-width: 100%;
  min-width: 0;
}
.settings-workbench-context .settings-workbench-location {
  max-width: min(26rem, 100%);
}
.settings-workbench-actions {
  display: flex;
  align-items: center;
  gap: 0.375rem;
  margin-inline-start: auto;
}
.settings-workbench-body {
  min-width: 0;
  min-height: 0;
}
.settings-workbench.has-toolbar .settings-workbench-body {
  padding-block-start: 0.75rem;
}
.settings-workbench-body :deep([id^='settings-']) {
  scroll-margin-top: 1rem;
}
.settings-workbench.has-toolbar .settings-workbench-body :deep([id^='settings-']) {
  scroll-margin-top: 4.5rem;
}
@container settings-pane (min-width: 44rem) {
  .settings-workbench.fills-viewport {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    max-width: none;
  }
  .fills-viewport .settings-workbench-body {
    flex: 1;
  }
}
</style>
