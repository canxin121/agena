<script setup lang="ts">
import { RiPlugLine, RiRobot2Line } from '@remixicon/vue'
import { computed, nextTick, type Component } from 'vue'
import { RouterLink, useRoute, useRouter } from 'vue-router'
import { useI18n } from 'vue-i18n'
import {
  RiChat4Line,
  RiFolder6Line,
  RiTerminalBoxLine,
  RiGitMergeLine,
  RiGlobalLine,
  RiWindowLine,
} from '@remixicon/vue'
import { cn } from '@/lib/utils'
import { MAIN_TABS, mainTabFromPath, type NavigationMainTabId } from '@/app/navigation/mainTabs'
import { useUiStore } from '@/stores/ui'

const route = useRoute()
const router = useRouter()
const ui = useUiStore()
const { t } = useI18n()

type BottomNavItem = {
  id: NavigationMainTabId
  to: string
  label: string
  icon: Component
}

const TAB_ICONS: Record<NavigationMainTabId, Component> = {
  chat: RiChat4Line,
  acp: RiPlugLine,
  bot: RiRobot2Line,
  files: RiFolder6Line,
  preview: RiGlobalLine,
  browser: RiWindowLine,
  terminal: RiTerminalBoxLine,
  git: RiGitMergeLine,
}

const items = computed<BottomNavItem[]>(() =>
  MAIN_TABS.map((tab) => ({
    id: tab.id,
    to: tab.path,
    label: String(t(tab.labelKey)),
    icon: TAB_ICONS[tab.id],
  })),
)

const activeMainTab = computed(() => mainTabFromPath(route.path))

function isActive(tab: NavigationMainTabId) {
  return activeMainTab.value === tab
}

async function activateNavItem(event: MouseEvent, item: BottomNavItem) {
  if (event.metaKey || event.altKey || event.ctrlKey || event.shiftKey || event.button !== 0) return
  event.preventDefault()

  if (isActive(item.id)) {
    ui.setSessionSwitcherOpen(true)
    return
  }

  await router.push(item.to).catch(() => {})
  // Wait for MainLayout's route.fullPath watcher to settle before expanding
  // the mobile sidebar so it is not immediately closed by the route transition.
  await nextTick()
  if (mainTabFromPath(route.path) === item.id) {
    ui.setSessionSwitcherOpen(true)
  }
}
</script>

<template>
  <nav
    data-keyboard-region
    tabindex="-1"
    class="oc-bottom-nav fixed bottom-0 left-0 right-0 z-50 bg-background/80 backdrop-blur-xl border-t border-border pr-[var(--oc-safe-area-right,0px)] pb-[var(--oc-safe-area-bottom,0px)] pl-[var(--oc-safe-area-left,0px)]"
    :aria-label="String(t('aria.primaryNavigation'))"
  >
    <div class="grid grid-flow-col auto-cols-fr h-[56px]">
      <RouterLink
        v-for="item in items"
        :key="item.to"
        :to="item.to"
        custom
        v-slot="{ href }"
      >
        <a
          :href="href"
          :class="
            cn(
              'flex flex-col items-center justify-center gap-1 active:scale-95 transition-transform',
              isActive(item.id) ? 'text-primary' : 'text-muted-foreground hover:text-foreground',
            )
          "
          :aria-current="isActive(item.id) ? 'page' : undefined"
          @click="void activateNavItem($event, item)"
        >
          <component :is="item.icon" class="w-5 h-5" />
          <span class="max-w-full truncate px-0.5 text-[10px] font-medium">{{ item.label }}</span>
        </a>
      </RouterLink>
    </div>
  </nav>
</template>
