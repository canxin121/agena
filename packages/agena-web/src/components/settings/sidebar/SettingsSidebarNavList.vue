<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { vKeyboardCollection } from '@/lib/keyboardCollection'

import SettingsSidebarNavRow from './SettingsSidebarNavRow.vue'
import type { SettingsSidebarRenderGroup, SettingsSidebarTabRow } from './settingsSidebarNavigation'

const props = withDefaults(
  defineProps<{
    groups?: SettingsSidebarRenderGroup[]
  }>(),
  {
    groups: () => [],
  },
)

const emit = defineEmits<{
  (e: 'activate-row', row: SettingsSidebarTabRow): void
}>()

const { t } = useI18n()

const visibleGroups = computed(() => props.groups.filter((group) => group.items.length > 0))
const hasRows = computed(() => visibleGroups.value.length > 0)
const hasTreeRows = computed(() => visibleGroups.value.some((group) => group.items.some((item) => item.hasChildren)))

function groupHeading(group: SettingsSidebarRenderGroup): string {
  if (group.label) return group.label
  return group.labelKey ? String(t(group.labelKey)) : ''
}
</script>

<template>
  <div
    v-keyboard-collection="hasTreeRows ? { tree: true } : undefined"
    :aria-label="String(t('nav.settings'))"
    class="min-h-0 overflow-x-hidden"
  >
    <div v-if="!hasRows" class="px-4 py-8 text-center text-muted-foreground">
      <div class="typography-ui-label font-semibold">{{ t('common.noOptionsFound') }}</div>
    </div>

    <div v-else class="space-y-2.5 pb-2 pl-2 pr-1.5">
      <div v-for="(group, groupIndex) in visibleGroups" :key="group.id" :data-settings-group="group.id">
        <div v-if="groupIndex > 0" class="mx-1.5 mb-2 border-t border-sidebar-border/50" />

        <div
          v-if="groupHeading(group)"
          class="px-2.5 pb-1 pt-0.5 text-[11px] font-semibold tracking-wide text-muted-foreground/75"
        >
          {{ groupHeading(group) }}
        </div>

        <div class="space-y-0.5">
          <SettingsSidebarNavRow
            v-for="row in group.items"
            :key="row.key"
            :data-keyboard-item="row.key"
            :data-keyboard-level="hasTreeRows ? row.depth + 1 : undefined"
            :data-keyboard-expanded="row.hasChildren ? String(row.expanded) : undefined"
            :data-keyboard-selected="String(row.active)"
            :data-keyboard-label="row.label"
            :label="row.label"
            :active="row.active"
            :branch-active="row.branchActive"
            :icon="row.icon"
            :depth="row.depth"
            :has-children="row.hasChildren"
            :expanded="row.expanded"
            @click="emit('activate-row', row)"
          />
        </div>
      </div>
    </div>
  </div>
</template>
