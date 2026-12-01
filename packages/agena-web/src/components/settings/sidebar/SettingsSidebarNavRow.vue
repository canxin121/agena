<script setup lang="ts">
import { computed } from 'vue'
import {
  RiArrowRightSLine,
  RiBarChartBoxLine,
  RiBookOpenLine,
  RiBrainLine,
  RiChat3Line,
  RiChatSettingsLine,
  RiCodeSSlashLine,
  RiCpuLine,
  RiDatabase2Line,
  RiFileList2Line,
  RiFileTextLine,
  RiFlowChart,
  RiGroupLine,
  RiHardDrive2Line,
  RiLinksLine,
  RiPaletteLine,
  RiPlugLine,
  RiPulseLine,
  RiRobot2Line,
  RiServerLine,
  RiShieldCheckLine,
  RiShieldKeyholeLine,
  RiTerminalBoxLine,
} from '@remixicon/vue'

import SidebarListItem from '@/components/ui/SidebarListItem.vue'
import type { SettingsSidebarIconKey } from './settingsSidebarNavigation'

const props = withDefaults(
  defineProps<{
    label: string
    active?: boolean
    branchActive?: boolean
    icon?: SettingsSidebarIconKey
    depth?: number
    hasChildren?: boolean
    expanded?: boolean
  }>(),
  {
    active: false,
    branchActive: false,
    icon: undefined,
    depth: 0,
    hasChildren: false,
    expanded: false,
  },
)

const emit = defineEmits<{
  (e: 'click', event: MouseEvent): void
}>()

const rowIcon = computed(() => {
  switch (props.icon) {
    case 'models-providers':
      return RiCpuLine
    case 'model-catalog':
      return RiDatabase2Line
    case 'agents':
      return RiRobot2Line
    case 'acp-agents':
      return RiTerminalBoxLine
    case 'prompts':
      return RiFileTextLine
    case 'prompt-library':
      return RiFileList2Line
    case 'session-behavior':
      return RiChatSettingsLine
    case 'permissions':
      return RiShieldCheckLine
    case 'permission-templates':
      return RiShieldKeyholeLine
    case 'channel-bindings':
      return RiGroupLine
    case 'plugins-tools':
      return RiPlugLine
    case 'skills':
      return RiBookOpenLine
    case 'mcp-connections':
      return RiLinksLine
    case 'mcp-server':
      return RiServerLine
    case 'runtime-session':
      return RiFlowChart
    case 'interface':
      return RiPaletteLine
    case 'conversation':
      return RiChat3Line
    case 'usage':
      return RiBarChartBoxLine
    case 'memories':
      return RiBrainLine
    case 'storage':
      return RiHardDrive2Line
    case 'diagnostics':
      return RiPulseLine
    case 'advanced':
      return RiCodeSSlashLine
    default:
      return null
  }
})

const indent = computed(() => (props.depth > 0 ? 28 + (props.depth - 1) * 16 : undefined))
</script>

<template>
  <SidebarListItem
    :active="active"
    :indent="indent"
    density="compact"
    class="gap-1.5"
    :class="branchActive && !active ? 'text-foreground' : ''"
    :aria-expanded="hasChildren ? expanded : undefined"
    :aria-current="active ? 'page' : undefined"
    @click="emit('click', $event)"
  >
    <template #icon>
      <div class="flex items-center gap-1.5">
        <RiArrowRightSLine
          v-if="hasChildren"
          class="h-3.5 w-3.5 transition-transform duration-150"
          :class="expanded ? 'rotate-90 text-foreground/80' : 'text-muted-foreground/70'"
        />
        <span
          v-else-if="depth > 0"
          class="mx-1 inline-flex h-1.5 w-1.5 rounded-full"
          :class="active ? 'bg-primary' : 'bg-muted-foreground/45'"
        />

        <component
          :is="rowIcon"
          v-if="rowIcon"
          class="h-4 w-4 shrink-0"
          :class="active || branchActive ? 'text-primary' : 'text-muted-foreground/80'"
        />
      </div>
    </template>

    <div class="flex min-w-0 flex-col justify-center gap-0.5 py-px">
      <div
        class="typography-ui-label min-w-0 truncate leading-[1.35]"
        :class="active || branchActive ? 'font-medium text-foreground' : 'text-foreground/90'"
      >
        {{ label }}
      </div>
    </div>
  </SidebarListItem>
</template>
