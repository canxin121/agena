<script setup lang="ts">
import { computed, reactive, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import {
  RiAddLine,
  RiArrowDownSLine,
  RiArrowRightSLine,
  RiCloseLine,
  RiEditLine,
  RiGlobalLine,
  RiHand,
  RiPushpinFill,
  RiPushpinLine,
  RiRefreshLine,
} from '@remixicon/vue'

import ConfirmPopover from '@/components/ui/ConfirmPopover.vue'
import IconButton from '@/components/ui/IconButton.vue'
import InlineNameEditor from '@/components/ui/InlineNameEditor.vue'
import SearchInput from '@/components/ui/SearchInput.vue'
import SidebarIconButton from '@/components/ui/SidebarIconButton.vue'
import SidebarListItem from '@/components/ui/SidebarListItem.vue'
import { useUiStore } from '@/stores/ui'
import type { BrowserContextSummary, BrowserContextTab, BrowserOverview } from './api'
import { useBrowserCopy } from './copy'

const props = defineProps<{
  overview?: BrowserOverview
  selectedContextId: string
  selectedPageId: string
  controlledContextId?: string
  loading: boolean
  busy: boolean
  error: string
}>()

const emit = defineEmits<{
  'select-context': [contextId: string]
  'select-page': [pageId: string]
  refresh: []
  'create-context': [payload: { name: string; keepAlive: boolean }]
  'rename-context': [payload: { contextId: string; name: string }]
  'close-context': [contextId: string]
  'open-tab': [payload: { contextId: string; url?: string }]
  'close-tab': [pageId: string]
  'toggle-tab-keep-alive': [payload: { pageId: string; keepAlive: boolean }]
  'toggle-context-keep-alive': [payload: { contextId: string; keepAlive: boolean }]
}>()

const ui = useUiStore()
const { t: i18nT } = useI18n()
const t = useBrowserCopy()

const searchQuery = ref('')
const creatingContext = ref(false)
const newContextName = ref('')
const newContextKeepAlive = ref(false)
const renamingContextId = ref('')
const renameValue = ref('')
const collapsedContexts = reactive<Record<string, boolean>>({})

const contexts = computed<BrowserContextSummary[]>(() => props.overview?.contexts ?? [])
const queryNorm = computed(() => searchQuery.value.trim().toLowerCase())

function submitNewContext() {
  const trimmed = newContextName.value.trim()
  if (!trimmed || props.busy) return
  emit('create-context', { name: trimmed, keepAlive: newContextKeepAlive.value })
  newContextName.value = ''
  newContextKeepAlive.value = false
  creatingContext.value = false
}

function startRename(ctx: BrowserContextSummary) {
  renamingContextId.value = ctx.context_id
  renameValue.value = ctx.name?.trim() || ''
}

function cancelRename() {
  renamingContextId.value = ''
  renameValue.value = ''
}

function submitRename(contextId: string) {
  const trimmed = renameValue.value.trim()
  if (!trimmed || props.busy) return
  emit('rename-context', { contextId, name: trimmed })
  cancelRename()
}

function contextDisplayName(ctx: BrowserContextSummary): string {
  return ctx.name?.trim() || t('defaultContext')
}

function scopeLabel(ctx: BrowserContextSummary): string {
  if (ctx.scope === 'session') {
    return ctx.owner_session_id ? `${t('scopeSession')} #${ctx.owner_session_id}` : t('scopeSession')
  }
  if (ctx.scope === 'workspace') return t('scopeWorkspace')
  if (ctx.scope === 'bot') return t('scopeBot')
  if (ctx.scope === 'global') return t('scopeGlobal')
  return ctx.scope
}

function contextMetaSubtitle(ctx: BrowserContextSummary): string {
  const parts = [scopeLabel(ctx)]
  if (ctx.persistent) {
    parts.push(ctx.running ? t('persistent') : t('savedIdle'))
  }
  parts.push(`${ctx.tabs.length} ${t('tabCount')}`)
  return parts.join(' · ')
}

function tabDisplayTitle(tab: BrowserContextTab): string {
  const cleaned = tab.title.replace(/^Browser · /, '').trim()
  return cleaned || tab.url || t('newTabTitle')
}

function tabSubtitle(ctx: BrowserContextSummary, tab: BrowserContextTab): string {
  if (tab.help) return tab.help.reason
  if (ctx.human_control) {
    return props.controlledContextId === ctx.context_id ? t('controlledHere') : t('manualControl')
  }
  if (!tab.url || tab.url === 'about:blank') return ''
  try {
    return new URL(tab.url).host || tab.url
  } catch {
    return tab.url
  }
}

function isContextOpen(contextId: string): boolean {
  return !collapsedContexts[contextId]
}

function toggleContext(contextId: string) {
  collapsedContexts[contextId] = !collapsedContexts[contextId]
}

function canCloseContext(ctx: BrowserContextSummary): boolean {
  if (props.busy) return false
  if (ctx.human_control && props.controlledContextId !== ctx.context_id) return false
  return true
}

function canOperateContext(ctx: BrowserContextSummary): boolean {
  if (props.busy) return false
  if (ctx.human_control && props.controlledContextId !== ctx.context_id) return false
  return true
}

const filteredContexts = computed(() => {
  const q = queryNorm.value
  const out: Array<{ context: BrowserContextSummary; tabs: BrowserContextTab[] }> = []
  for (const context of contexts.value) {
    if (!q) {
      out.push({ context, tabs: context.tabs })
      continue
    }
    const ctxText = `${contextDisplayName(context)} ${scopeLabel(context)} ${context.context_id}`.toLowerCase()
    if (ctxText.includes(q)) {
      out.push({ context, tabs: context.tabs })
      continue
    }
    const matchedTabs = context.tabs.filter((tab) => {
      const text = `${tabDisplayTitle(tab)} ${tab.url} ${tab.page_id}`.toLowerCase()
      return text.includes(q)
    })
    if (matchedTabs.length > 0) {
      out.push({ context, tabs: matchedTabs })
    }
  }
  return out
})

function handleSelectTab(pageId: string) {
  emit('select-page', pageId)
  if (ui.isCompactLayout) ui.setSessionSwitcherOpen(false)
}

function handleSelectContext(contextId: string) {
  emit('select-context', contextId)
  if (ui.isCompactLayout) ui.setSessionSwitcherOpen(false)
}
</script>

<template>
  <section
    class="flex h-full min-h-0 flex-col bg-sidebar text-sidebar-foreground overflow-hidden"
    :class="ui.isCompactLayout ? '' : 'border-r border-border'"
  >
    <!-- Header matching ChatSidebarHeader / BotSidebarHeader -->
    <div class="h-9 pt-1 select-none pl-3.5 pr-2 flex-shrink-0">
      <div class="flex h-full items-center justify-between gap-2">
        <div class="min-w-0 flex items-center gap-2">
          <p class="typography-ui-label font-medium text-muted-foreground truncate">
            {{ t('allBrowsers') }}
          </p>
          <span
            class="inline-flex h-1.5 w-1.5 flex-shrink-0 rounded-full"
            :class="overview?.browser_running ? 'bg-emerald-500' : 'bg-muted-foreground/40'"
            :title="overview?.browser_running ? t('running') : t('idle')"
          />
        </div>

        <div class="flex items-center gap-1">
          <IconButton
            data-testid="browser-sidebar-create-context"
            :tooltip="t('newContext')"
            :title="t('newContext')"
            :aria-label="t('newContext')"
            :is-touch-pointer="ui.isTouchPointer"
            :disabled="busy"
            @click="creatingContext = !creatingContext"
          >
            <RiAddLine class="h-4 w-4" aria-hidden="true" />
          </IconButton>

          <IconButton
            data-testid="browser-sidebar-refresh"
            :tooltip="t('refresh')"
            :title="t('refresh')"
            :aria-label="t('refresh')"
            :is-touch-pointer="ui.isTouchPointer"
            :disabled="loading"
            @click="emit('refresh')"
          >
            <RiRefreshLine class="h-4 w-4" :class="loading ? 'animate-spin' : ''" aria-hidden="true" />
          </IconButton>
        </div>
      </div>
    </div>

    <!-- Search matching ChatSidebarHeader / BotSidebarHeader -->
    <div class="px-3 py-2 flex-shrink-0">
      <SearchInput
        v-model="searchQuery"
        :placeholder="t('searchPlaceholder')"
        class="text-xs"
        input-class="h-8 text-xs"
        :input-aria-label="t('searchAria')"
        :input-title="t('searchAria')"
        :search-aria-label="String(i18nT('common.search'))"
        :search-title="String(i18nT('common.search'))"
        :clear-aria-label="String(i18nT('common.clear'))"
        :clear-title="String(i18nT('common.clear'))"
        :is-touch-pointer="ui.isTouchPointer"
      />
    </div>

    <!-- Inline create persistent context form -->
    <form
      v-if="creatingContext"
      class="mx-3 mb-2 flex-shrink-0 space-y-2 rounded-md border border-border/70 bg-background/60 p-2.5"
      @submit.prevent="submitNewContext"
    >
      <input
        v-model="newContextName"
        type="text"
        maxlength="128"
        autofocus
        :placeholder="t('newContextPlaceholder')"
        class="h-7 w-full rounded border border-border bg-background px-2 text-xs text-foreground placeholder:text-muted-foreground/70 focus:border-primary focus:outline-none"
        @keydown.esc="creatingContext = false"
      />
      <div class="flex items-center justify-between gap-2">
        <label class="flex cursor-pointer items-center gap-1.5 text-[11px] text-muted-foreground select-none">
          <input
            v-model="newContextKeepAlive"
            type="checkbox"
            class="h-3.5 w-3.5 rounded border-border accent-primary"
          />
          <span>{{ t('keepAliveOption') }}</span>
        </label>
        <div class="flex items-center gap-1">
          <button
            type="button"
            class="rounded px-2 py-0.5 text-[11px] text-muted-foreground transition-colors hover:bg-muted hover:text-foreground"
            @click="creatingContext = false"
          >
            {{ t('cancel') }}
          </button>
          <button
            type="submit"
            :disabled="busy || !newContextName.trim()"
            class="rounded bg-primary px-2.5 py-0.5 text-[11px] font-medium text-primary-foreground transition-opacity disabled:opacity-40"
          >
            {{ t('create') }}
          </button>
        </div>
      </div>
    </form>

    <!-- Flat scrollable tree matching ChatSidebar DirectoriesList + SessionRow -->
    <div class="min-h-0 flex-1 overflow-y-auto px-2 pb-3">
      <p
        v-if="error"
        role="alert"
        class="mx-1 mb-2 rounded-md border border-destructive/30 bg-destructive/5 px-2.5 py-2 text-xs text-destructive"
      >
        {{ error }}
      </p>

      <div v-if="filteredContexts.length > 0" class="space-y-0.5">
        <div v-for="{ context, tabs } in filteredContexts" :key="context.context_id" class="space-y-0.5">
          <!-- Context row matching DirectoryRow.vue -->
          <SidebarListItem
            :active="selectedContextId === context.context_id && !selectedPageId"
            :as="renamingContextId === context.context_id ? 'div' : 'button'"
            :actions-always-visible="ui.isCompactLayout || renamingContextId === context.context_id"
            class="relative gap-1.5"
            @click="renamingContextId !== context.context_id && handleSelectContext(context.context_id)"
          >
            <template #icon>
              <button
                type="button"
                class="h-3.5 w-3.5 flex-shrink-0 inline-flex items-center justify-center rounded text-muted-foreground hover:text-foreground hover:dark:bg-accent/40 hover:bg-primary/6 cursor-pointer active:scale-95 transition"
                :aria-expanded="isContextOpen(context.context_id)"
                @click.stop="toggleContext(context.context_id)"
              >
                <RiArrowDownSLine v-if="isContextOpen(context.context_id)" class="h-3 w-3" aria-hidden="true" />
                <RiArrowRightSLine v-else class="h-3 w-3" aria-hidden="true" />
              </button>
            </template>

            <InlineNameEditor
              v-if="renamingContextId === context.context_id"
              v-model="renameValue"
              :label="t('renameContext')"
              :placeholder="t('newContextPlaceholder')"
              :busy="busy"
              compact
              @submit="submitRename(context.context_id)"
              @cancel="cancelRename"
            />

            <div v-else class="flex min-w-0 flex-1 flex-col justify-center gap-0.5 py-px">
              <div class="typography-ui-label min-w-0 pb-px text-left leading-[1.4]">
                <div class="flex min-w-0 items-center gap-1.5">
                  <RiPushpinFill
                    v-if="context.keep_alive"
                    class="h-3 w-3 flex-shrink-0 text-primary"
                    :title="t('keepAlive')"
                    aria-hidden="true"
                  />
                  <span class="min-w-0 flex-1 truncate">{{ contextDisplayName(context) }}</span>
                  <span
                    class="inline-flex h-1.5 w-1.5 flex-shrink-0 rounded-full"
                    :class="context.running ? 'bg-emerald-500' : 'bg-muted-foreground/35'"
                    :title="context.running ? t('running') : t('savedIdle')"
                  />
                </div>
              </div>
              <div class="typography-micro min-w-0 truncate pb-px font-mono text-left leading-tight text-muted-foreground/60">
                {{ contextMetaSubtitle(context) }}
              </div>
            </div>

            <template v-if="renamingContextId !== context.context_id" #actions>
              <SidebarIconButton
                size="sm"
                :tooltip="t('newTab')"
                :aria-label="t('newTab')"
                :is-touch-pointer="ui.isTouchPointer"
                :disabled="!canOperateContext(context)"
                @click.stop="emit('open-tab', { contextId: context.context_id })"
              >
                <RiAddLine class="h-3.5 w-3.5" aria-hidden="true" />
              </SidebarIconButton>

              <SidebarIconButton
                size="sm"
                :active="context.keep_alive"
                :tooltip="context.keep_alive ? t('unpinContext') : t('pinContext')"
                :aria-label="context.keep_alive ? t('unpinContext') : t('pinContext')"
                :is-touch-pointer="ui.isTouchPointer"
                :disabled="!canOperateContext(context)"
                @click.stop="
                  emit('toggle-context-keep-alive', {
                    contextId: context.context_id,
                    keepAlive: !context.keep_alive,
                  })
                "
              >
                <component :is="context.keep_alive ? RiPushpinFill : RiPushpinLine" class="h-3.5 w-3.5" aria-hidden="true" />
              </SidebarIconButton>

              <SidebarIconButton
                v-if="!context.default"
                size="sm"
                :tooltip="t('renameContext')"
                :aria-label="t('renameContext')"
                :is-touch-pointer="ui.isTouchPointer"
                :disabled="busy"
                @click.stop="startRename(context)"
              >
                <RiEditLine class="h-3.5 w-3.5" aria-hidden="true" />
              </SidebarIconButton>

              <ConfirmPopover
                :title="context.persistent ? t('deletePersistentContextConfirmTitle') : t('closeContextConfirmTitle')"
                :description="context.persistent ? t('deletePersistentContextConfirmDesc') : t('closeContextConfirmDesc')"
                :confirm-text="context.persistent ? t('deleteContext') : t('closeContext')"
                :cancel-text="t('cancel')"
                variant="destructive"
                @confirm="emit('close-context', context.context_id)"
              >
                <SidebarIconButton
                  size="sm"
                  destructive
                  :tooltip="context.persistent ? t('deleteContext') : t('closeContext')"
                  :aria-label="context.persistent ? t('deleteContext') : t('closeContext')"
                  :is-touch-pointer="ui.isTouchPointer"
                  :disabled="!canCloseContext(context)"
                  @click.stop
                >
                  <RiCloseLine class="h-3.5 w-3.5" aria-hidden="true" />
                </SidebarIconButton>
              </ConfirmPopover>
            </template>
          </SidebarListItem>

          <!-- Child tab rows matching SessionRow.vue -->
          <div v-if="isContextOpen(context.context_id)" class="space-y-0.5">
            <div
              v-if="tabs.length === 0"
              class="flex items-center justify-between gap-2 py-1 pl-7 pr-2 text-[11px] text-muted-foreground/70"
            >
              <span class="min-w-0 truncate">
                {{ context.persistent && !context.running ? t('savedContextHint') : t('emptyContext') }}
              </span>
              <button
                type="button"
                :disabled="!canOperateContext(context)"
                class="shrink-0 rounded px-1.5 py-0.5 text-[11px] font-medium text-muted-foreground transition-colors hover:bg-muted hover:text-foreground disabled:opacity-40"
                @click="emit('open-tab', { contextId: context.context_id })"
              >
                + {{ t('newTab') }}
              </button>
            </div>

            <SidebarListItem
              v-for="tab in tabs"
              :key="tab.page_id"
              :active="selectedPageId === tab.page_id"
              :indent="18"
              density="compact"
              :actions-always-visible="ui.isCompactLayout"
              :data-browser-sidebar-tab="tab.page_id"
              class="relative gap-2"
              @click="handleSelectTab(tab.page_id)"
            >
              <template #icon>
                <component
                  :is="tab.help || context.human_control ? RiHand : RiGlobalLine"
                  class="h-3.5 w-3.5 flex-shrink-0"
                  :class="
                    tab.help || controlledContextId === context.context_id
                      ? 'text-primary'
                      : 'text-muted-foreground/80'
                  "
                  aria-hidden="true"
                />
              </template>

              <div class="flex min-w-0 flex-1 flex-col justify-center text-left">
                <div class="flex min-w-0 items-center gap-1.5">
                  <RiPushpinFill
                    v-if="tab.keep_alive || context.keep_alive"
                    class="h-3 w-3 flex-shrink-0 text-primary"
                    :title="t('tabKeptAlive')"
                    aria-hidden="true"
                  />
                  <span class="min-w-0 flex-1 truncate typography-ui-label" :title="tabDisplayTitle(tab)">
                    {{ tabDisplayTitle(tab) }}
                  </span>
                </div>
                <span
                  v-if="tabSubtitle(context, tab)"
                  class="typography-micro truncate font-mono"
                  :class="tab.help ? 'text-primary' : 'text-muted-foreground/65'"
                  :title="tabSubtitle(context, tab)"
                >
                  {{ tabSubtitle(context, tab) }}
                </span>
              </div>

              <template #actions>
                <SidebarIconButton
                  size="sm"
                  :active="Boolean(tab.keep_alive)"
                  :tooltip="tab.keep_alive ? t('unpinTab') : t('pinTab')"
                  :aria-label="tab.keep_alive ? t('unpinTab') : t('pinTab')"
                  :is-touch-pointer="ui.isTouchPointer"
                  :disabled="!canOperateContext(context)"
                  @click.stop="
                    emit('toggle-tab-keep-alive', {
                      pageId: tab.page_id,
                      keepAlive: !tab.keep_alive,
                    })
                  "
                >
                  <component :is="tab.keep_alive ? RiPushpinFill : RiPushpinLine" class="h-3.5 w-3.5" aria-hidden="true" />
                </SidebarIconButton>

                <SidebarIconButton
                  size="sm"
                  :tooltip="t('closeTab')"
                  :aria-label="t('closeTab')"
                  :is-touch-pointer="ui.isTouchPointer"
                  :disabled="!canOperateContext(context)"
                  @click.stop="emit('close-tab', tab.page_id)"
                >
                  <RiCloseLine class="h-3.5 w-3.5" aria-hidden="true" />
                </SidebarIconButton>
              </template>
            </SidebarListItem>
          </div>
        </div>
      </div>

      <div v-else class="px-3 py-6 text-center text-xs text-muted-foreground">
        {{ queryNorm ? t('noMatchingTabs') : t('noContexts') }}
      </div>
    </div>
  </section>
</template>
