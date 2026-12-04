<script setup lang="ts">
import { RiRobot2Line } from '@remixicon/vue'
import { computed, onBeforeUnmount, onMounted, ref, watch, type Component, type ComponentPublicInstance } from 'vue'
import { useRoute } from 'vue-router'
import { useI18n } from 'vue-i18n'
import {
  RiArrowLeftSLine,
  RiArrowRightSLine,
  RiChat4Line,
  RiFolder6Line,
  RiGitMergeLine,
  RiGlobalLine,
  RiPlugLine,
  RiSettings3Line,
  RiTerminalBoxLine,
  RiWindowLine,
} from '@remixicon/vue'

import ChatSidebar from '@/layout/ChatSidebar.vue'
import AcpSidebar from '@/layout/AcpSidebar.vue'
import BotSidebar from '@/layout/BotSidebar.vue'
import { PRIMARY_MAIN_TABS, mainTabFromPath, type MainTabId, type PrimaryMainTabId } from '@/app/navigation/mainTabs'
import { useWorkspaceSidebarHost, WORKSPACE_SIDEBAR_PANEL_HOST_ID } from '@/layout/workspaceSidebarHost'
import { cn } from '@/lib/utils'
import { useUiStore } from '@/stores/ui'
import { useDirectoryStore } from '@/stores/directory'
import { useChatStore } from '@/stores/chat'
import { useSettingsStore } from '@/stores/settings'
import { useGitWatchSse } from '@/composables/git/useGitWatchSse'
import { localStorageKeys } from '@/lib/persistence/storageKeys'
import { normalizeRememberedSettingsRoute } from '@/components/settings/sidebar/settingsSidebarNavigation'
import { useWorkspaceNavigation } from '@/app/navigation/useWorkspaceNavigation'

const props = withDefaults(
  defineProps<{
    expanded?: boolean
    resizing?: boolean
  }>(),
  {
    expanded: true,
    resizing: false,
  },
)

type NavItem = {
  id: MainTabId
  label: string
  to: string
  icon: Component
  badge?: number
}

const ui = useUiStore()
const directoryStore = useDirectoryStore()
const chat = useChatStore()
const settings = useSettingsStore()
const route = useRoute()
const workspaceNavigation = useWorkspaceNavigation()
const { t } = useI18n()
const sidebarHost = useWorkspaceSidebarHost()

function registerSidebarHost(element: Element | ComponentPublicInstance | null) {
  if (sidebarHost) sidebarHost.value = element instanceof HTMLElement ? element : null
}

const SETTINGS_LAST_ROUTE_KEY = localStorageKeys.settings.lastRoute

const activeTab = computed<MainTabId>(() => {
  const focusedMainTab = ui.activeWorkspaceWindow?.mainTab
  if (focusedMainTab) return focusedMainTab
  const fallbackMainTab = ui.activeMainTab
  if (fallbackMainTab) return fallbackMainTab
  return mainTabFromPath(String(route.path || ''))
})

const NAV_ICONS: Record<PrimaryMainTabId, Component> = {
  bot: RiRobot2Line,
  chat: RiChat4Line,
  acp: RiPlugLine,
  files: RiFolder6Line,
  preview: RiGlobalLine,
  browser: RiWindowLine,
  terminal: RiTerminalBoxLine,
  git: RiGitMergeLine,
  settings: RiSettings3Line,
}

const diffFileCount = ref(0)
const { startWatch: startDiffWatch, stopWatch: stopDiffWatch } = useGitWatchSse<{ totalFiles: number }>({
  buildUrl: (directory) => `/api/v1/workbench/git/watch?directory=${encodeURIComponent(directory)}`,
  onPayload: (payload) => {
    diffFileCount.value = Math.max(0, Number(payload.totalFiles) || 0)
  },
})

function getRememberedSettingsRoute(): string {
  try {
    return normalizeRememberedSettingsRoute(localStorage.getItem(SETTINGS_LAST_ROUTE_KEY))
  } catch {
    // ignore storage failures
  }
  return '/settings/models-providers'
}

function routeForTab(tabId: MainTabId): string {
  return tabId === 'settings'
    ? getRememberedSettingsRoute()
    : (PRIMARY_MAIN_TABS.find((item) => item.id === tabId)?.path ?? '/chat')
}

function refreshDiffFileCount() {
  const dir = directoryStore.currentDirectory
  if (activeTab.value === 'bot' || !dir || document.visibilityState === 'hidden') {
    stopDiffWatch()
    diffFileCount.value = 0
    return
  }
  startDiffWatch(dir)
}

onMounted(() => {
  refreshDiffFileCount()
  document.addEventListener('visibilitychange', refreshDiffFileCount)
})

watch(
  () => [directoryStore.currentDirectory, activeTab.value],
  () => void refreshDiffFileCount(),
)

onBeforeUnmount(() => {
  stopDiffWatch()
  document.removeEventListener('visibilitychange', refreshDiffFileCount)
})

const navItems = computed<NavItem[]>(() =>
  PRIMARY_MAIN_TABS.map((tab) => ({
    id: tab.id,
    label: String(t(tab.labelKey)),
    to: routeForTab(tab.id),
    icon: NAV_ICONS[tab.id],
    badge: tab.id === 'git' && diffFileCount.value > 0 ? diffFileCount.value : undefined,
  })),
)

const primaryRailItems = computed(() => navItems.value.filter((item) => item.id !== 'settings'))
const settingsNavItem = computed(() => navItems.value.find((item) => item.id === 'settings') || null)
const hasFilesProjectRoot = computed(() => {
  if (String(directoryStore.currentDirectory || '').trim()) return true
  if (String(directoryStore.homeDirectory || '').trim()) return true
  const projects = Array.isArray(settings.data?.projects) ? settings.data.projects : []
  return projects.some((entry) => Boolean(String(entry?.path || '').trim()))
})

function isTabActive(tabId: MainTabId): boolean {
  return activeTab.value === tabId
}

function toggleSidebarExpansion() {
  ui.toggleSidebar()
}

async function locateCurrentSessionInSidebar() {
  const sid = String(chat.selectedSessionId || '').trim()
  if (!sid) return
  ui.openAndLocateSessionInSidebar(sid)
  if (activeTab.value !== 'chat') {
    await workspaceNavigation.openWorkspaceLocation('chat', {
      query: { sessionId: sid },
      matchKeys: ['sessionId'],
    })
  }
}

async function openSettings() {
  ui.setSidebarOpen(true, { preserveWidth: true })
  await workspaceNavigation.openMainTab('settings', { path: getRememberedSettingsRoute() })
}

function formatBadge(value?: number): string {
  if (!value || value <= 0) return ''
  if (value > 99) return '99+'
  return String(value)
}

function railItemAriaLabel(item: NavItem): string {
  if (item.id === 'chat' && isTabActive('chat') && String(chat.selectedSessionId || '').trim()) {
    return String(t('header.locateCurrentSession'))
  }
  return item.label
}

async function activateRailItem(tabId: MainTabId) {
  if (tabId === 'chat' && activeTab.value !== 'bot' && String(chat.selectedSessionId || '').trim()) {
    await locateCurrentSessionInSidebar()
    return
  }

  // A Files pane without any project root has nothing to render into the
  // desktop sidebar host. Keep the stable project/session sidebar visible
  // instead of creating a context-less window that strands the shell.
  if (tabId === 'files' && !hasFilesProjectRoot.value) {
    ui.setSidebarOpen(true, { preserveWidth: true })
    return
  }

  if (tabId === 'settings') {
    await openSettings()
    return
  }

  if (tabId === 'acp') {
    ui.setSidebarOpen(true, { preserveWidth: true })
    await workspaceNavigation.openMainTab('acp')
    return
  }
  await workspaceNavigation.openMainTab(tabId, { path: routeForTab(tabId) })
}
</script>

<template>
  <div class="flex h-full min-h-0 overflow-hidden bg-sidebar text-sidebar-foreground">
    <div class="flex h-full w-[76px] shrink-0 flex-col border-e border-sidebar-border/70 bg-sidebar/95 px-2 py-3">
      <div v-if="activeTab !== 'plugins'" class="mb-3 flex justify-center">
        <button
          type="button"
          class="flex h-11 w-11 items-center justify-center rounded-2xl border border-sidebar-border/70 bg-background/60 text-foreground transition-colors hover:bg-background focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
          :title="props.expanded ? String(t('desktopSidebar.collapse')) : String(t('desktopSidebar.expand'))"
          :aria-label="props.expanded ? String(t('desktopSidebar.collapse')) : String(t('desktopSidebar.expand'))"
          @click="toggleSidebarExpansion"
        >
          <component :is="props.expanded ? RiArrowLeftSLine : RiArrowRightSLine" class="h-5 w-5" />
        </button>
      </div>

      <nav
        data-keyboard-region
        tabindex="-1"
        class="flex flex-1 flex-col gap-1.5"
        :aria-label="String(t('aria.primaryNavigation'))"
      >
        <button
          v-for="item in primaryRailItems"
          :key="item.id"
          :data-main-nav-tab="item.id"
          type="button"
          :title="railItemAriaLabel(item)"
          :aria-label="railItemAriaLabel(item)"
          :aria-current="isTabActive(item.id) ? 'page' : undefined"
          :class="
            cn(
              'group relative mx-auto flex h-11 w-11 items-center justify-center rounded-2xl border transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring',
              isTabActive(item.id)
                ? 'border-primary/35 bg-primary/12 text-primary shadow-[inset_0_1px_0_rgba(255,255,255,0.35)]'
                : 'border-transparent text-muted-foreground hover:border-sidebar-border/70 hover:bg-background/70 hover:text-foreground',
            )
          "
          @click="void activateRailItem(item.id)"
        >
          <component :is="item.icon" class="h-5 w-5" />
          <span
            v-if="item.badge && item.badge > 0"
            class="absolute -right-1 -top-1 inline-flex min-w-[18px] items-center justify-center rounded-full bg-primary px-1 text-[10px] font-semibold leading-4 text-primary-foreground"
          >
            {{ formatBadge(item.badge) }}
          </span>
        </button>
      </nav>

      <div v-if="settingsNavItem" class="mt-auto flex flex-col gap-1.5 border-t border-sidebar-border/70 pt-3">
        <button
          v-if="settingsNavItem"
          type="button"
          data-main-nav-tab="settings"
          :title="settingsNavItem.label"
          :aria-label="settingsNavItem.label"
          :aria-current="isTabActive('settings') ? 'page' : undefined"
          :class="
            cn(
              'group relative mx-auto flex h-11 w-11 items-center justify-center rounded-2xl border transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring',
              isTabActive('settings')
                ? 'border-primary/35 bg-primary/12 text-primary shadow-[inset_0_1px_0_rgba(255,255,255,0.35)]'
                : 'border-transparent text-muted-foreground hover:border-sidebar-border/70 hover:bg-background/70 hover:text-foreground',
            )
          "
          @click="void activateRailItem('settings')"
        >
          <component :is="settingsNavItem.icon" class="h-5 w-5" />
        </button>
      </div>
    </div>

    <div
      class="min-w-0 flex-1 bg-sidebar"
      :class="
        props.expanded && !props.resizing
          ? 'flex flex-col overflow-hidden'
          : 'pointer-events-none h-0 overflow-hidden opacity-0'
      "
      :aria-hidden="!props.expanded || props.resizing"
      :inert="!props.expanded || props.resizing ? true : undefined"
      data-keyboard-region
      data-keyboard-sidebar
      tabindex="-1"
    >
      <div v-if="activeTab === 'chat'" class="min-h-0 flex-1 overflow-hidden">
        <ChatSidebar class="h-full" />
      </div>
      <BotSidebar v-else-if="activeTab === 'bot'" class="min-h-0 flex-1" />
      <AcpSidebar v-else-if="activeTab === 'acp'" class="min-h-0 flex-1" />

      <!-- Keep teleport target stable to avoid non-chat sidebar blanking on route switches. -->
      <div
        :id="WORKSPACE_SIDEBAR_PANEL_HOST_ID"
        :ref="registerSidebarHost"
        class="h-full min-h-0 flex-1 overflow-hidden"
        :class="['chat', 'bot', 'acp'].includes(activeTab) ? 'hidden' : ''"
      />
    </div>
  </div>
</template>
