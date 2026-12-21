<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { useI18n } from 'vue-i18n'
import { RiArrowLeftSLine, RiPlayListAddLine, RiQuestionLine, RiSettings3Line } from '@remixicon/vue'
import { cn } from '@/lib/utils'
import { useWorkspaceNavigation } from '@/app/navigation/useWorkspaceNavigation'
import { useUiStore } from '@/stores/ui'
import { useHealthStore } from '@/stores/health'
import { useMobileHeaderHost } from '@/layout/mobileHeaderHost'
import { localStorageKeys } from '@/lib/persistence/storageKeys'
import { normalizeRememberedSettingsRoute } from '@/components/settings/sidebar/settingsSidebarNavigation'

import IconButton from '@/components/ui/IconButton.vue'

const ui = useUiStore()
const health = useHealthStore()
const mobileHeader = useMobileHeaderHost()
const route = useRoute()
const router = useRouter()
const workspaceNavigation = useWorkspaceNavigation()
const { t } = useI18n()

// -- Layout & Resizing --
const headerRef = ref<HTMLElement | null>(null)
const titleSlotEl = ref<HTMLElement | null>(null)
const actionsSlotEl = ref<HTMLElement | null>(null)

watch(
  titleSlotEl,
  (el) => {
    if (mobileHeader) mobileHeader.titleEl.value = el
  },
  { immediate: true },
)
watch(
  actionsSlotEl,
  (el) => {
    if (mobileHeader) mobileHeader.actionsEl.value = el
  },
  { immediate: true },
)
const updateHeaderHeight = () => {
  if (!headerRef.value) return
  const h = Math.round(headerRef.value.getBoundingClientRect().height)
  document.documentElement.style.setProperty('--oc-header-height', `${Math.max(0, h)}px`)
}
let ro: ResizeObserver | null = null

onMounted(() => {
  updateHeaderHeight()
  if (typeof ResizeObserver !== 'undefined' && headerRef.value) {
    ro = new ResizeObserver(updateHeaderHeight)
    ro.observe(headerRef.value)
  }
  window.addEventListener('resize', updateHeaderHeight)
  window.addEventListener('orientationchange', updateHeaderHeight)
})

onBeforeUnmount(() => {
  if (mobileHeader) {
    if (mobileHeader.titleEl.value === titleSlotEl.value) mobileHeader.titleEl.value = null
    if (mobileHeader.actionsEl.value === actionsSlotEl.value) mobileHeader.actionsEl.value = null
  }
  ro?.disconnect()
  ro = null
  window.removeEventListener('resize', updateHeaderHeight)
  window.removeEventListener('orientationchange', updateHeaderHeight)
})

const mobileTitle = computed(() => {
  const panelMap: Record<string, string> = {
    settings: String(t('nav.settings')),
    bot: String(t('bot.title')),
    acp: String(t('nav.acp')),
    assistant: String(t('assistant.title')),
    integrations: String(t('integrations.title')),
    sessions: String(t('nav.chat')),
    files: String(t('nav.files')),
    preview: String(t('nav.preview')),
    browser: String(t('nav.browser')),
    terminal: String(t('nav.terminal')),
    git: String(t('nav.git')),
  }
  const panel = String(route.meta?.mobilePanel || '')
    .trim()
    .toLowerCase()
  if (panelMap[panel]) return panelMap[panel]

  const tabMap: Record<string, string> = {
    chat: String(t('nav.chat')),
    diff: String(t('nav.diff')),
    files: String(t('nav.files')),
    preview: String(t('nav.preview')),
    browser: String(t('nav.browser')),
    terminal: String(t('nav.terminal')),
    git: String(t('nav.git')),
  }
  return tabMap[String(ui.activeMainTab || '')] || String(t('app.title'))
})

const mobilePanelToggleLabel = computed(() => {
  if (ui.isSessionSwitcherOpen) return String(t('nav.back'))
  const panel = String(route.meta?.mobilePanel || '')
    .trim()
    .toLowerCase()
  if (panel === 'files') return String(t('header.openFilesPanel'))
  if (panel === 'preview') return String(t('header.openPreviewPanel'))
  if (panel === 'browser') return String(t('header.openBrowserPanel'))
  if (panel === 'terminal') return String(t('header.openTerminalPanel'))
  if (panel === 'git') return String(t('header.openSourceControlPanel'))
  if (panel === 'settings') return String(t('header.openSettingsPanel'))
  return String(t('header.openSessions'))
})

const hasCustomHeader = computed(
  () => !ui.isSessionSwitcherOpen && Boolean(mobileHeader && mobileHeader.customTitleCount.value > 0),
)
const isSettingsRoute = computed(() =>
  String(route.path || '')
    .trim()
    .toLowerCase()
    .startsWith('/settings'),
)

// -- Actions --
function handleOpenSessionSwitcher() {
  if (ui.isCompactLayout) {
    // Blur active element to close mobile keyboard
    const active = document.activeElement as HTMLElement | null
    if (active && (['INPUT', 'TEXTAREA', 'SELECT'].includes(active.tagName) || active.isContentEditable)) {
      active.blur()
    }
    ui.setSessionSwitcherOpen(!ui.isSessionSwitcherOpen)
    return
  }
  ui.toggleSidebar()
}

const SETTINGS_LAST_ROUTE_KEY = localStorageKeys.settings.lastRoute

function getRememberedSettingsRoute(): string {
  try {
    return normalizeRememberedSettingsRoute(localStorage.getItem(SETTINGS_LAST_ROUTE_KEY))
  } catch {
    // ignore
  }
  return '/settings/models-providers'
}

async function openSettings() {
  if (ui.isCompactLayout) {
    await router.push(getRememberedSettingsRoute()).catch(() => {})
    await nextTick()
    if (isSettingsRoute.value) ui.setSessionSwitcherOpen(true)
    return
  }
  ui.setSessionSwitcherOpen(false)
  ui.setSidebarOpen(true, { preserveWidth: true })
  await workspaceNavigation.openMainTab('settings', { path: getRememberedSettingsRoute() })
}

function openHelpDialog() {
  ui.toggleHelpDialog()
}
</script>

<template>
  <header
    ref="headerRef"
    data-keyboard-region
    tabindex="-1"
    :class="
      ui.isCompactLayout
        ? 'header-safe-area border-b border-border/50 relative z-20 bg-background/90 backdrop-blur supports-[backdrop-filter]:bg-background/75'
        : 'hidden'
    "
  >
    <div class="app-region-no-drag flex h-11 items-center gap-1.5 px-2">
      <!-- Sidebar Toggle / Mobile Back -->
      <IconButton
        size="sm"
        class="h-8 w-8 shrink-0"
        :tooltip="ui.isCompactLayout ? mobilePanelToggleLabel : String(t('header.toggleSidebar'))"
        :is-touch-pointer="ui.isTouchPointer"
        :aria-label="ui.isCompactLayout ? mobilePanelToggleLabel : String(t('header.toggleSidebar'))"
        @click="handleOpenSessionSwitcher"
      >
        <component :is="ui.isSessionSwitcherOpen ? RiArrowLeftSLine : RiPlayListAddLine" class="h-5 w-5" />
      </IconButton>

      <div class="min-w-0 flex-1">
        <div ref="titleSlotEl" v-show="hasCustomHeader" class="min-w-0" />
        <div v-if="!hasCustomHeader" class="flex min-w-0 items-center gap-1.5">
          <div class="truncate text-sm font-semibold">{{ mobileTitle }}</div>
          <span
            class="inline-flex h-2 w-2 shrink-0 rounded-full"
            :class="cn(health.serverConnected ? 'bg-emerald-500' : 'bg-rose-500 animate-pulse')"
            :title="health.serverConnected ? String(t('header.status.online')) : String(t('header.status.offline'))"
            :aria-label="String(t('header.connectionStatus'))"
          />
        </div>
      </div>

      <!-- Right Actions -->
      <div class="flex shrink-0 items-center gap-0.5">
        <!-- Surface offline status immediately when a page header occupies the title slot -->
        <span
          v-if="hasCustomHeader && !health.serverConnected"
          class="inline-flex h-6 w-6 shrink-0 items-center justify-center"
          :title="String(t('header.status.offline'))"
          :aria-label="String(t('header.connectionStatus'))"
        >
          <span class="inline-flex h-2 w-2 animate-pulse rounded-full bg-rose-500" />
        </span>

        <div ref="actionsSlotEl" v-show="hasCustomHeader" class="flex shrink-0 items-center gap-0.5" />

        <IconButton
          v-if="!hasCustomHeader"
          size="sm"
          class="h-8 w-8 shrink-0"
          :tooltip="String(t('header.help'))"
          :is-touch-pointer="ui.isTouchPointer"
          :aria-label="String(t('header.help'))"
          :title="String(t('header.help'))"
          @click="openHelpDialog"
        >
          <RiQuestionLine class="h-4 w-4" />
        </IconButton>

        <IconButton
          v-if="!isSettingsRoute"
          size="sm"
          class="h-8 w-8 shrink-0"
          :tooltip="String(t('nav.settings'))"
          :is-touch-pointer="ui.isTouchPointer"
          :aria-label="String(t('nav.settings'))"
          @click="openSettings"
        >
          <RiSettings3Line class="h-4 w-4" />
        </IconButton>
      </div>
    </div>
  </header>
</template>
