<script setup lang="ts">
import { computed, onScopeDispose } from 'vue'
import { useI18n } from 'vue-i18n'
import { useRouter } from 'vue-router'
import { RiMoonLine, RiPaletteLine, RiRestartLine, RiSunLine } from '@remixicon/vue'

import Dialog from '@/components/ui/Dialog.vue'
import KeyboardShortcutEditor from '@/components/KeyboardShortcutEditor.vue'
import { keyboardOverrides } from '@/app/runtime/keyboardPreferences'
import { displayShortcutBindings, formatShortcut, type ShortcutActionId } from '@/app/runtime/keyboardShortcutActions'
import { buildShortcutActionLabels } from '@/app/runtime/keyboardShortcutLabels'
import { shortcutsSettingsDestination } from '@/components/settings/settingsDestination'
import { reloadAgenaRuntime } from '@/lib/reload'
import { useSettingsStore } from '@/stores/settings'
import { useUiStore } from '@/stores/ui'
import { resolveTranscriptVimEnabled } from '@/pages/chat/transcriptVimPreference'

const ui = useUiStore()
const settings = useSettingsStore()
const router = useRouter()

const { t } = useI18n()

const shortcutLabels = computed(() => buildShortcutActionLabels(t))
const showKeyboardShortcuts = computed(() => ui.hasHardwareKeyboard)
const fmt = (binding: string) => formatShortcut(binding, ui.osPlatform)
const keysFor = (action: ShortcutActionId) =>
  displayShortcutBindings(action, keyboardOverrides.value, ui.osPlatform)
    .map((binding) => formatShortcut(binding, ui.osPlatform))
    .join(' / ') || String(t('keyboard.shortcutDisabled'))

// Vim shortcuts only work while the transcript Vim mode is on.
const transcriptVimEnabled = computed(() =>
  resolveTranscriptVimEnabled(settings.data?.chatTranscriptVim, ui.isMobileDevice),
)

type ShortcutItem = { keys: string; description: string; vimOnly?: boolean }
type ShortcutSection = { category: string; items: ShortcutItem[]; vimOnly?: boolean }

const sections = computed((): ShortcutSection[] => {
  const vim = transcriptVimEnabled.value
  const groups: ShortcutSection[] = [
    {
      category: String(t('help.dialog.sections.navigationCommands')),
      items: [
        { keys: keysFor('help'), description: String(t('help.dialog.shortcuts.showKeyboardShortcuts')) },
        { keys: keysFor('sidebar'), description: String(t('help.dialog.shortcuts.toggleSessionSidebar')) },
        { keys: 'F6 / Shift+F6', description: String(t('help.dialog.shortcuts.keyboardRegions')) },
        { keys: 'Tab / Shift+Tab', description: String(t('help.dialog.shortcuts.focusControls')) },
        { keys: '↑ / ↓ · Home / End · Enter', description: String(t('help.dialog.shortcuts.optionNavigation')) },
        { keys: 'PageUp / PageDown · Home / End', description: String(t('help.dialog.shortcuts.scrollRegion')) },
        { keys: '← / → · Home / End · Delete', description: String(t('help.dialog.shortcuts.workspaceTabs')) },
        { keys: 'Shift+F10', description: String(t('help.dialog.shortcuts.tabContextMenu')) },
        { keys: '↑ / ↓ · ← / → · F2 · Shift+F10', description: String(t('help.dialog.shortcuts.treeKeyboard')) },
        { keys: `${fmt('Alt+Shift+ArrowUp')} / ↓ · Home / End`, description: String(t('help.dialog.shortcuts.transcriptMessages')) },
        { keys: 'Shift + ↑ / ↓ / ← / →', description: String(t('help.dialog.shortcuts.previewPan')) },
        { keys: 'F6', description: String(t('help.dialog.shortcuts.previewExit')) },
        { keys: '↑ / ↓ / ← / → · Shift · Home / End', description: String(t('help.dialog.shortcuts.resizePanes')) },
      ],
    },
    {
      category: String(t('help.dialog.sections.composer')),
      items: [
        { keys: 'Enter / Ctrl+Enter', description: String(t('help.dialog.shortcuts.sendMessage')) },
        { keys: 'Alt+Enter', description: String(t('help.dialog.shortcuts.steerMessage')) },
        { keys: 'Shift+Enter', description: String(t('help.dialog.shortcuts.insertNewline')) },
        { keys: 'Ctrl+.', description: String(t('help.dialog.shortcuts.stopRun')) },
        {
          keys: vim ? `${keysFor('composer')} / i` : keysFor('composer'),
          description: String(t('help.dialog.shortcuts.focusChatInput')),
        },
      ],
    },
    {
      category: String(t('help.dialog.sections.transcriptVim')),
      vimOnly: true,
      items: [
        { keys: 'i / Esc', description: String(t('help.dialog.shortcuts.vimModes')) },
        { keys: '[count] h/l · j/k', description: String(t('help.dialog.shortcuts.vimMotions')) },
        { keys: 'Ctrl+K / Ctrl+J', description: String(t('help.dialog.shortcuts.vimMessages')) },
        { keys: 'gg / [count]G / G', description: String(t('help.dialog.shortcuts.vimBounds')) },
        { keys: 'H / M / L · zt / zz / zb', description: String(t('help.dialog.shortcuts.vimViewport')) },
        { keys: 'Ctrl+U/D · Ctrl+B/F · Ctrl+E/Y', description: String(t('help.dialog.shortcuts.vimScroll')) },
        { keys: '/ / ? · n / N', description: String(t('help.dialog.shortcuts.vimSearch')) },
        { keys: 'Enter', description: String(t('help.dialog.shortcuts.vimStructure')) },
      ],
    },
    {
      category: String(t('help.dialog.sections.transcriptSelection')),
      vimOnly: true,
      items: [
        { keys: 'v / V / Ctrl+V', description: String(t('help.dialog.shortcuts.vimVisual')) },
        { keys: 'y / yy / Y', description: String(t('help.dialog.shortcuts.vimYank')) },
        { keys: 'iw / aw · im / am · iM / aM · ip / ap', description: String(t('help.dialog.shortcuts.vimTextObjects')) },
        { keys: 'w/b/e · W/B/E · ge/gE', description: String(t('help.dialog.shortcuts.vimWords')) },
        { keys: 'o / gv', description: String(t('help.dialog.shortcuts.vimReselect')) },
        { keys: 'f/F/t/T · ;/,', description: String(t('help.dialog.shortcuts.vimFind')) },
        { keys: 'Ctrl+O / Ctrl+I', description: String(t('help.dialog.shortcuts.vimJumps')) },
      ],
    },
    {
      category: String(t('help.dialog.sections.sessionManagement')),
      items: [
        { keys: keysFor('new-session'), description: String(t('help.dialog.shortcuts.createNewSession')) },
        { keys: 'Ctrl+P', description: String(t('help.dialog.shortcuts.openPlan')), vimOnly: true },
        { keys: 'Ctrl+C', description: String(t('help.dialog.shortcuts.abortActiveRunDouble')), vimOnly: true },
      ],
    },
    {
      category: String(t('help.dialog.sections.interface')),
      items: [
        { keys: keysFor('theme'), description: String(t('help.dialog.shortcuts.cycleTheme')) },
        { keys: keysFor('tab-chat'), description: String(t('help.dialog.shortcuts.openChat')) },
        { keys: keysFor('tab-files'), description: String(t('help.dialog.shortcuts.openFiles')) },
        { keys: keysFor('tab-preview'), description: String(t('help.dialog.shortcuts.openPreview')) },
        { keys: keysFor('tab-terminal'), description: String(t('help.dialog.shortcuts.openTerminal')) },
        { keys: keysFor('tab-git'), description: String(t('help.dialog.shortcuts.openGitPanel')) },
        { keys: keysFor('settings'), description: String(t('help.dialog.shortcuts.openSettings')) },
      ],
    },
  ]

  // Vim rows describe keys that do nothing while the mode is off, so the
  // dialog never advertises shortcuts the transcript would ignore.
  return groups
    .map((group) => ({ ...group, items: group.items.filter((item) => vim || !item.vimOnly) }))
    .filter((group) => vim || !group.vimOnly)
    .filter((group) => group.items.length > 0)
})

const reloadController = new AbortController()
onScopeDispose(() => reloadController.abort())

async function reloadConfiguration() {
  await reloadAgenaRuntime(reloadController.signal).catch(() => {})
  if (reloadController.signal.aborted) return
  window.location.reload()
}

async function setTheme(mode: 'light' | 'dark' | 'system') {
  if (mode === 'system') {
    await settings.save({ useSystemTheme: true }).catch(() => {})
  } else {
    await settings.save({ useSystemTheme: false, themeVariant: mode }).catch(() => {})
  }
}

function openShortcutsSettings() {
  ui.isHelpDialogOpen = false
  void router.push(shortcutsSettingsDestination())
}

const quickActions = [
  { labelKey: 'help.dialog.quickActions.reloadConfig', icon: RiRestartLine, run: reloadConfiguration },
  { labelKey: 'help.dialog.quickActions.themeLight', icon: RiSunLine, run: () => setTheme('light') },
  { labelKey: 'help.dialog.quickActions.themeDark', icon: RiMoonLine, run: () => setTheme('dark') },
  { labelKey: 'help.dialog.quickActions.themeSystem', icon: RiPaletteLine, run: () => setTheme('system') },
]
</script>

<template>
  <Dialog
    :open="ui.isHelpDialogOpen"
    :title="t('help.dialog.title')"
    :description="t('help.dialog.description')"
    max-width="max-w-5xl"
    @update:open="(v) => (ui.isHelpDialogOpen = v)"
  >
    <div class="min-w-0 space-y-3">
      <section>
        <div class="mb-1.5 flex items-center gap-2">
          <span class="text-[11px] font-semibold uppercase tracking-wider text-muted-foreground">
            {{ t('help.dialog.quickActions.title') }}
          </span>
          <span class="h-px flex-1 bg-border/50" aria-hidden="true" />
        </div>
        <div class="grid gap-1.5 sm:grid-cols-2 lg:grid-cols-4">
          <button
            v-for="action in quickActions"
            :key="action.labelKey"
            type="button"
            class="flex h-8 items-center gap-2 rounded-md border border-border/50 bg-muted/20 px-2.5 text-left text-xs text-foreground/90 transition-colors hover:bg-secondary/50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            @click="action.run"
          >
            <component :is="action.icon" class="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
            <span class="truncate">{{ t(action.labelKey) }}</span>
          </button>
        </div>
      </section>

      <template v-if="showKeyboardShortcuts">
        <div class="space-y-1">
          <KeyboardShortcutEditor :labels="shortcutLabels" />
          <div class="flex justify-end">
            <button
              type="button"
              class="rounded px-1.5 py-0.5 text-xs text-muted-foreground hover:bg-secondary/50 hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
              @click="openShortcutsSettings"
            >
              {{ t('help.dialog.shortcuts.openSettings') }}
            </button>
          </div>
        </div>

        <div class="gap-x-6 md:columns-2">
          <section
            v-for="section in sections"
            :key="section.category"
            class="mb-3 break-inside-avoid"
          >
            <div class="mb-1 flex items-center gap-2">
              <span class="text-[11px] font-semibold uppercase tracking-wider text-muted-foreground">
                {{ section.category }}
              </span>
              <span class="h-px flex-1 bg-border/50" aria-hidden="true" />
            </div>
            <div class="overflow-hidden rounded-md border border-border/50 divide-y divide-border/40">
              <div
                v-for="item in section.items"
                :key="item.keys + item.description"
                class="flex items-center justify-between gap-2 px-2 py-[3px] hover:bg-secondary/30"
              >
                <span class="typography-meta min-w-0 flex-1 leading-4 text-foreground/90">
                  {{ item.description }}
                </span>
                <kbd
                  class="inline-flex max-w-[55%] shrink-0 items-center justify-center break-words rounded border border-border/50 bg-muted/60 px-1.5 py-px text-right font-mono text-[11px] leading-4 text-muted-foreground"
                >
                  {{ item.keys }}
                </kbd>
              </div>
            </div>
          </section>
        </div>
      </template>
    </div>
  </Dialog>
</template>
