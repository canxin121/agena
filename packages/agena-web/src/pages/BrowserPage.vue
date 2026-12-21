<script setup lang="ts">
import { computed, onBeforeUnmount, ref, shallowRef, watch, watchEffect } from 'vue'
import { useRoute } from 'vue-router'
import { useI18n } from 'vue-i18n'
import { useDocumentVisibility } from '@vueuse/core'
import {
  RiAddLine,
  RiArrowLeftLine,
  RiArrowRightLine,
  RiCloseLine,
  RiGlobalLine,
  RiHand,
  RiPushpinFill,
  RiPushpinLine,
  RiRefreshLine,
  RiWindowLine,
} from '@remixicon/vue'

import { useWorkspacePaneContext } from '@/app/workspace/workspacePaneContext'
import Button from '@/components/ui/Button.vue'
import WorkspacePageSidebar from '@/layout/WorkspacePageSidebar.vue'
import { apiUrl } from '@/lib/api'
import { sessionStorageKeys } from '@/lib/persistence/storageKeys'
import { readServerAuthTokenVersion, subscribeServerAuthTokenVersion } from '@/lib/serverAuthToken'
import { useUiStore } from '@/stores/ui'
import BrowserPageSidebar from '@/features/browser/BrowserPageSidebar.vue'
import BrowserViewport from '@/features/browser/BrowserViewport.vue'
import { findNewlyOpenedPopup } from '@/features/browser/popupSwitch'
import { BrowserStreamClient } from '@/features/browser/stream'
import {
  globalBrowserCommand,
  readAllBrowsers,
  type BrowserContextSummary,
  type BrowserContextTab,
  type BrowserFrame,
  type BrowserInput,
  type BrowserOverview,
} from '@/features/browser/api'
import { useBrowserCopy } from '@/features/browser/copy'

const ui = useUiStore()
const route = useRoute()
const { t: i18nT } = useI18n()
const t = useBrowserCopy()
const pane = useWorkspacePaneContext()
const documentVisibility = useDocumentVisibility()
const viewing = computed(() => documentVisibility.value !== 'hidden' && (pane?.isVisible.value ?? true))

const overview = shallowRef<BrowserOverview>()
const frame = shallowRef<BrowserFrame | null>(null)
const selectedContextId = ref('')
const selectedPageId = ref('')
const addressInput = ref('')
const addressFocused = ref(false)
const launchUrlInput = ref('')
const loadingOverview = ref(false)
const busy = ref(false)
const error = ref('')
const previewError = ref('')
const controlId = ref('')
const controlledContextId = ref('')
const authVersion = ref(readServerAuthTokenVersion())

let inputQueue: BrowserInput[] = []
let sending: Promise<void> | undefined
let inputTimer: ReturnType<typeof setTimeout> | undefined
let generation = 0
let controlRevision = 0
let overviewRevision = 0
let inputFailures = 0
const knownTabIds = new Set<string>()

const GLOBAL_CONTROL_KEY = () => `${apiUrl('/')}#global`
const GLOBAL_CONTROL_CONTEXT_KEY = () => `${apiUrl('/')}#global-context`

function loadSavedValue(key: string): string {
  try {
    const saved: unknown = JSON.parse(sessionStorage.getItem(sessionStorageKeys.browser.control) || '[]')
    if (Array.isArray(saved)) {
      const entry = saved.find((pair) => Array.isArray(pair) && pair[0] === key)
      if (entry && typeof entry[1] === 'string') return entry[1]
    }
  } catch {
    // ignore storage failures
  }
  return ''
}

function saveGlobalControl(nextId: string, nextContextId: string) {
  try {
    const saved: unknown = JSON.parse(sessionStorage.getItem(sessionStorageKeys.browser.control) || '[]')
    const map = new Map<string, string>()
    if (Array.isArray(saved)) {
      for (const pair of saved) {
        if (Array.isArray(pair) && typeof pair[0] === 'string' && typeof pair[1] === 'string') {
          map.set(pair[0], pair[1])
        }
      }
    }
    if (nextId) map.set(GLOBAL_CONTROL_KEY(), nextId)
    else map.delete(GLOBAL_CONTROL_KEY())
    if (nextId && nextContextId) map.set(GLOBAL_CONTROL_CONTEXT_KEY(), nextContextId)
    else map.delete(GLOBAL_CONTROL_CONTEXT_KEY())
    sessionStorage.setItem(sessionStorageKeys.browser.control, JSON.stringify([...map]))
  } catch {
    // ignore storage failures
  }
}

controlId.value = loadSavedValue(GLOBAL_CONTROL_KEY())
controlledContextId.value = controlId.value ? loadSavedValue(GLOBAL_CONTROL_CONTEXT_KEY()) : ''

const allTabs = computed<Array<{ context: BrowserContextSummary; tab: BrowserContextTab }>>(() => {
  const out: Array<{ context: BrowserContextSummary; tab: BrowserContextTab }> = []
  for (const context of overview.value?.contexts ?? []) {
    for (const tab of context.tabs) {
      out.push({ context, tab })
    }
  }
  return out
})

const selectedEntry = computed(() => allTabs.value.find((entry) => entry.tab.page_id === selectedPageId.value) ?? null)
const selectedContext = computed<BrowserContextSummary | null>(() => {
  if (selectedEntry.value) return selectedEntry.value.context
  const contexts = overview.value?.contexts ?? []
  if (selectedContextId.value) {
    const found = contexts.find((ctx) => ctx.context_id === selectedContextId.value)
    if (found) return found
  }
  return contexts[0] ?? null
})
const selectedTab = computed(() => selectedEntry.value?.tab ?? null)
const activeContextTabs = computed<BrowserContextTab[]>(() => selectedContext.value?.tabs ?? [])

watch(
  () => [selectedTab.value?.url ?? '', frame.value?.origin ?? '', selectedPageId.value] as const,
  ([tabUrl, frameOrigin]) => {
    if (addressFocused.value) return
    const nextUrl = tabUrl || frameOrigin || ''
    addressInput.value = nextUrl === 'about:blank' ? '' : nextUrl
  },
  { immediate: true },
)
const hasControlForSelectedContext = computed(
  () =>
    Boolean(controlId.value && selectedContext.value) &&
    (!controlledContextId.value || controlledContextId.value === selectedContext.value?.context_id),
)
const controllingDifferentContext = computed(
  () =>
    Boolean(controlId.value && controlledContextId.value && selectedContext.value) &&
    controlledContextId.value !== selectedContext.value?.context_id,
)
const isBlankTab = computed(() => {
  if (!selectedPageId.value || !selectedTab.value) return false
  const url = (selectedTab.value.url || '').trim()
  return url === 'about:blank' && !frame.value?.origin
})
const canInput = computed(
  () => Boolean(hasControlForSelectedContext.value && selectedPageId.value && frame.value) && !busy.value,
)

function resetInputs() {
  inputQueue = []
  if (inputTimer !== undefined) clearTimeout(inputTimer)
  inputTimer = undefined
}

function formatError(cause: unknown): string {
  return cause instanceof Error ? cause.message : t('failed')
}

function poll(interval: number, task: (signal: AbortSignal) => Promise<void>) {
  const controller = new AbortController()
  let timer: ReturnType<typeof setTimeout> | undefined
  const next = async () => {
    if (controller.signal.aborted) return
    try {
      await task(controller.signal)
    } finally {
      if (!controller.signal.aborted) timer = setTimeout(next, interval)
    }
  }
  void next()
  return () => {
    controller.abort()
    if (timer !== undefined) clearTimeout(timer)
  }
}

async function fetchOverview(signal?: AbortSignal) {
  const revision = controlRevision
  const ovRevision = overviewRevision
  loadingOverview.value = true
  try {
    const result = await readAllBrowsers(signal)
    if (signal?.aborted || revision !== controlRevision || ovRevision !== overviewRevision) return
    const nextTabs = result.contexts.flatMap((ctx) => ctx.tabs)
    const popupPageId = findNewlyOpenedPopup(nextTabs, selectedPageId.value, knownTabIds)
    knownTabIds.clear()
    for (const tab of nextTabs) knownTabIds.add(tab.page_id)
    overview.value = result
    if (!nextTabs.some((tab) => tab.page_id === selectedPageId.value)) {
      selectedPageId.value = nextTabs[0]?.page_id || ''
    } else if (popupPageId) {
      void selectPage(popupPageId)
    }
    if (!result.human_control && !busy.value && controlId.value) {
      saveGlobalControl('', '')
      controlId.value = ''
      controlledContextId.value = ''
      resetInputs()
    } else if (result.human_control && controlId.value && !controlledContextId.value) {
      const controlled = result.contexts.filter((ctx) => ctx.human_control)
      if (controlled.length === 1) {
        controlledContextId.value = controlled[0].context_id
        saveGlobalControl(controlId.value, controlledContextId.value)
      }
    }
    if (nextTabs.length === 0) previewError.value = ''
  } catch (cause) {
    if (!signal?.aborted) previewError.value = formatError(cause)
  } finally {
    loadingOverview.value = false
  }
}

watchEffect((cleanup) => {
  cleanup(
    subscribeServerAuthTokenVersion((version) => {
      ++generation
      ++overviewRevision
      knownTabIds.clear()
      saveGlobalControl('', '')
      controlId.value = ''
      controlledContextId.value = ''
      frame.value = null
      overview.value = undefined
      error.value = ''
      previewError.value = ''
      busy.value = false
      resetInputs()
      authVersion.value = version
    }),
  )
})

type StreamPreset = 'auto' | 'eco' | 'balanced' | 'hd'
const STREAM_PRESET_KEY = 'agena.browser.streamPreset'

function readStoredPreset(): StreamPreset {
  try {
    const raw = window.localStorage.getItem(STREAM_PRESET_KEY)
    if (raw === 'auto' || raw === 'eco' || raw === 'balanced' || raw === 'hd') return raw
  } catch {
    // ignore storage errors
  }
  return 'auto'
}

const streamPreset = ref<StreamPreset>(readStoredPreset())
const streamConnected = ref(false)
const viewportSize = ref<{ width: number; height: number }>({ width: 1440, height: 900 })
let streamClient: BrowserStreamClient | null = null

function setStreamPreset(next: StreamPreset) {
  streamPreset.value = next
  try {
    window.localStorage.setItem(STREAM_PRESET_KEY, next)
  } catch {
    // ignore storage errors
  }
  subscribeActivePage()
}

function resolveStreamProfile(ownControl: boolean) {
  const preset = streamPreset.value
  const vw = viewportSize.value.width
  const vh = viewportSize.value.height
  if (preset === 'eco') {
    return {
      maxWidth: Math.min(vw, 960),
      maxHeight: Math.min(vh, 540),
      quality: 46,
      everyNthFrame: 2,
    }
  }
  if (preset === 'balanced') {
    return {
      maxWidth: Math.min(vw, 1280),
      maxHeight: Math.min(vh, 720),
      quality: ownControl ? 64 : 56,
      everyNthFrame: ownControl ? 1 : 2,
    }
  }
  if (preset === 'hd') {
    return {
      maxWidth: Math.min(vw, 1920),
      maxHeight: Math.min(vh, 1080),
      quality: 84,
      everyNthFrame: 1,
    }
  }
  return {
    maxWidth: vw,
    maxHeight: vh,
    quality: ownControl ? 76 : 62,
    everyNthFrame: ownControl ? 1 : 2,
  }
}

function ensureStreamClient(): BrowserStreamClient {
  if (!streamClient) {
    streamClient = new BrowserStreamClient('/api/v1/browser/stream', {
      onFrame: (nextFrame) => {
        frame.value = nextFrame
        previewError.value = ''
      },
      onTabOpened: (event) => {
        if (event.openerPageId !== selectedPageId.value || knownTabIds.has(event.pageId)) return
        knownTabIds.add(event.pageId)
        ++overviewRevision
        if (event.contextId) selectedContextId.value = event.contextId
        void selectPage(event.pageId).then(() => {
          void fetchOverview()
        })
      },
      onError: (msg) => {
        previewError.value = msg
      },
      onStatusChange: (connected) => {
        streamConnected.value = connected
      },
    })
  }
  return streamClient
}

function closeStreamClient() {
  streamClient?.close()
  streamClient = null
  streamConnected.value = false
}

function subscribeActivePage() {
  const page = selectedPageId.value
  if (!viewing.value || !page || controllingDifferentContext.value) return
  if (selectedContext.value?.human_control && !hasControlForSelectedContext.value) return
  const client = ensureStreamClient()
  const ownControl = hasControlForSelectedContext.value
  const profile = resolveStreamProfile(ownControl)
  client.subscribe({
    pageId: page,
    controlId: ownControl ? controlId.value : undefined,
    maxWidth: profile.maxWidth,
    maxHeight: profile.maxHeight,
    quality: profile.quality,
    everyNthFrame: profile.everyNthFrame,
  })
}

function handleViewportResize(size: { width: number; height: number }) {
  const w = Math.max(360, Math.min(1920, Math.round(size.width)))
  const h = Math.max(240, Math.min(1200, Math.round(size.height)))
  viewportSize.value = { width: w, height: h }
  if (streamClient?.isOpen && selectedPageId.value && !controllingDifferentContext.value) {
    streamClient.resize(selectedPageId.value, w, h)
  }
}

onBeforeUnmount(() => {
  closeStreamClient()
})

watch(
  [viewing, authVersion, hasControlForSelectedContext],
  ([open, , controlling], _, cleanup) => {
    if (!open) {
      closeStreamClient()
      return
    }
    cleanup(poll(controlling ? 1200 : 3500, (signal) => fetchOverview(signal)))
  },
  { immediate: true },
)

watch(authVersion, () => {
  closeStreamClient()
})

watch(
  [
    viewing,
    selectedPageId,
    controlId,
    hasControlForSelectedContext,
    controllingDifferentContext,
    () => selectedContext.value?.human_control,
    authVersion,
  ],
  ([open, page, _control, ownControl, otherContextControlled, ctxHuman]) => {
    frame.value = null
    previewError.value = ''
    if (!open || !page || otherContextControlled || (ctxHuman && !ownControl)) return
    subscribeActivePage()
  },
  { immediate: true },
)

watch(
  () => [selectedTab.value?.title, selectedContext.value?.name, route.query],
  () => {
    const base = String(i18nT('nav.browser'))
    const detail = selectedTab.value?.title?.replace(/^Browser · /, '').trim() || selectedContext.value?.name || ''
    ui.setWorkspaceWindowTitleFromRoute(route.query, detail ? `${base} · ${detail}` : base)
  },
  { immediate: true },
)

function sendInputBatch() {
  if (inputTimer !== undefined) clearTimeout(inputTimer)
  inputTimer = undefined
  if (sending || !inputQueue.length) return sending
  const control = controlId.value
  const page = selectedPageId.value
  const current = generation
  if (!control || !page) {
    resetInputs()
    return
  }
  const events: BrowserInput[] = []
  while (events.length < 16 && inputQueue.length) {
    if (inputQueue[0].kind === 'text' && events.length) break
    const event = inputQueue.shift()!
    events.push(event)
    if (event.kind === 'text') break
  }
  if (streamClient?.isOpen && streamClient.sendInput(page, control, events)) {
    if (inputQueue.length) inputTimer = setTimeout(sendInputBatch, 16)
    return Promise.resolve()
  }
  sending = globalBrowserCommand({ kind: 'input', page_id: page, control_id: control, events })
    .then(() => {})
    .catch((cause) => {
      if (current === generation) {
        ++inputFailures
        error.value = formatError(cause)
        resetInputs()
      }
    })
    .finally(() => {
      sending = undefined
      if (inputQueue.length) void sendInputBatch()
    })
  return sending
}

function queueInput(event: BrowserInput) {
  if (!controlId.value || !selectedPageId.value || busy.value) return
  const previous = inputQueue.at(-1)
  if (
    event.kind === 'pointer' &&
    event.action === 'move' &&
    previous?.kind === 'pointer' &&
    previous.action === 'move'
  ) {
    inputQueue[inputQueue.length - 1] = event
  } else if (inputQueue.length < 128) {
    inputQueue.push(event)
  } else {
    error.value = t('failed')
    return
  }
  if (inputTimer === undefined && !sending) inputTimer = setTimeout(sendInputBatch, 16)
}

async function flushInputs() {
  while (sending || inputQueue.length) await sendInputBatch()
}

async function selectPage(pageId: string) {
  const current = generation
  await flushInputs()
  if (current === generation) {
    error.value = ''
    selectedPageId.value = pageId
  }
}

async function takeControl() {
  if (!selectedPageId.value || busy.value) return
  const targetContextId = selectedContext.value?.context_id || ''
  const version = authVersion.value
  const current = generation
  busy.value = true
  ++controlRevision
  error.value = ''
  try {
    const result = await globalBrowserCommand({ kind: 'take_control', page_id: selectedPageId.value })
    if (result.kind !== 'control' || version !== authVersion.value) return
    ++controlRevision
    saveGlobalControl(result.control_id, targetContextId)
    if (current === generation) {
      controlId.value = result.control_id
      controlledContextId.value = targetContextId
      await fetchOverview()
    }
  } catch (cause) {
    if (current === generation) error.value = formatError(cause)
  } finally {
    if (current === generation) busy.value = false
  }
}

async function endControl(discard: boolean) {
  const control = controlId.value
  if (!control || busy.value) return
  const version = authVersion.value
  const current = generation
  busy.value = true
  ++controlRevision
  error.value = ''
  try {
    const failures = inputFailures
    await flushInputs()
    if (version !== authVersion.value || current !== generation || (!discard && inputFailures !== failures)) return
    const controlledTab =
      allTabs.value.find(
        (entry) =>
          entry.tab.page_id === selectedPageId.value &&
          (!controlledContextId.value || entry.context.context_id === controlledContextId.value),
      ) ??
      allTabs.value.find((entry) => entry.context.context_id === controlledContextId.value)
    await globalBrowserCommand(
      discard
        ? { kind: 'close', control_id: control }
        : {
            kind: 'return_control',
            control_id: control,
            page_id: controlledTab?.tab.page_id || selectedPageId.value,
          },
    )
    if (version !== authVersion.value) return
    ++controlRevision
    saveGlobalControl('', '')
    if (current !== generation) return
    controlId.value = ''
    controlledContextId.value = ''
    frame.value = null
    await fetchOverview()
  } catch (cause) {
    if (current === generation) error.value = formatError(cause)
  } finally {
    if (current === generation) busy.value = false
  }
}

async function closeContext(contextId: string) {
  if (busy.value) return
  if (controlId.value && controlledContextId.value === contextId) {
    await endControl(true)
    return
  }
  busy.value = true
  error.value = ''
  try {
    await globalBrowserCommand({ kind: 'close_context', context_id: contextId })
    await fetchOverview()
  } catch (cause) {
    error.value = formatError(cause)
  } finally {
    busy.value = false
  }
}

function selectContext(contextId: string) {
  selectedContextId.value = contextId
  const ctx = overview.value?.contexts.find((item) => item.context_id === contextId)
  if (ctx && ctx.tabs.length > 0) {
    void selectPage(ctx.tabs[0]!.page_id)
  } else {
    selectedPageId.value = ''
    frame.value = null
    previewError.value = ''
  }
}

async function createContext(payload: { name: string; keepAlive: boolean }) {
  busy.value = true
  error.value = ''
  try {
    await globalBrowserCommand({
      kind: 'create_context',
      name: payload.name,
      persistent: true,
      keep_alive: payload.keepAlive,
    })
    await fetchOverview()
    const created = overview.value?.contexts.find((ctx) => ctx.name === payload.name)
    if (created) selectContext(created.context_id)
  } catch (err) {
    error.value = formatError(err)
  } finally {
    busy.value = false
  }
}

async function renameContext(payload: { contextId: string; name: string }) {
  busy.value = true
  error.value = ''
  try {
    await globalBrowserCommand({ kind: 'rename_context', context_id: payload.contextId, name: payload.name })
    await fetchOverview()
  } catch (err) {
    error.value = formatError(err)
  } finally {
    busy.value = false
  }
}

async function openTab(payload: { contextId: string; url?: string }) {
  busy.value = true
  error.value = ''
  previewError.value = ''
  try {
    const res = await globalBrowserCommand({
      kind: 'open_tab',
      context_id: payload.contextId,
      url: payload.url?.trim() || undefined,
    })
    selectedContextId.value = payload.contextId
    await fetchOverview()
    if (res.kind === 'tab_opened') {
      launchUrlInput.value = ''
      await selectPage(res.page_id)
    }
  } catch (err) {
    error.value = formatError(err)
  } finally {
    busy.value = false
  }
}

async function closeTab(pageId: string) {
  busy.value = true
  error.value = ''
  try {
    await globalBrowserCommand({ kind: 'close_tab', page_id: pageId })
    if (selectedPageId.value === pageId) {
      selectedPageId.value = ''
      frame.value = null
    }
    await fetchOverview()
  } catch (err) {
    error.value = formatError(err)
  } finally {
    busy.value = false
  }
}

async function submitAddress() {
  const raw = addressInput.value.trim()
  if (!raw || busy.value) return
  if (!selectedPageId.value) {
    if (selectedContext.value) {
      await openTab({ contextId: selectedContext.value.context_id, url: raw })
    }
    return
  }
  busy.value = true
  error.value = ''
  previewError.value = ''
  try {
    await globalBrowserCommand({
      kind: 'navigate',
      page_id: selectedPageId.value,
      url: raw,
      control_id: hasControlForSelectedContext.value ? controlId.value : undefined,
    })
    addressFocused.value = false
    await fetchOverview()
    subscribeActivePage()
  } catch (err) {
    error.value = formatError(err)
  } finally {
    busy.value = false
  }
}

async function navigateHistory(kind: 'back' | 'forward' | 'reload') {
  if (!selectedPageId.value || busy.value) return
  busy.value = true
  error.value = ''
  previewError.value = ''
  try {
    await globalBrowserCommand({
      kind,
      page_id: selectedPageId.value,
      control_id: hasControlForSelectedContext.value ? controlId.value : undefined,
    })
    await fetchOverview()
    subscribeActivePage()
  } catch (err) {
    error.value = formatError(err)
  } finally {
    busy.value = false
  }
}

async function toggleTabKeepAlive(payload: { pageId: string; keepAlive: boolean }) {
  if (busy.value) return
  busy.value = true
  error.value = ''
  try {
    await globalBrowserCommand({
      kind: 'set_tab_keep_alive',
      page_id: payload.pageId,
      keep_alive: payload.keepAlive,
    })
    await fetchOverview()
  } catch (err) {
    error.value = err instanceof Error ? err.message : t('failed')
  } finally {
    busy.value = false
  }
}

async function toggleContextKeepAlive(payload: { contextId: string; keepAlive: boolean }) {
  if (busy.value) return
  busy.value = true
  error.value = ''
  try {
    await globalBrowserCommand({
      kind: 'set_context_keep_alive',
      context_id: payload.contextId,
      keep_alive: payload.keepAlive,
    })
    await fetchOverview()
  } catch (err) {
    error.value = err instanceof Error ? err.message : t('failed')
  } finally {
    busy.value = false
  }
}

function jumpToControlledTab() {
  const match = allTabs.value.find((entry) => entry.context.context_id === controlledContextId.value)
  if (match) void selectPage(match.tab.page_id)
}
</script>

<template>
  <div class="flex h-full min-h-0 overflow-hidden bg-background text-foreground">
    <WorkspacePageSidebar panel="browser">
      <BrowserPageSidebar
        :overview="overview"
        :selected-context-id="selectedContext?.context_id ?? selectedContextId"
        :selected-page-id="selectedPageId"
        :controlled-context-id="controlledContextId"
        :loading="loadingOverview"
        :busy="busy"
        :error="error"
        @select-context="selectContext($event)"
        @select-page="void selectPage($event)"
        @refresh="void fetchOverview()"
        @create-context="void createContext($event)"
        @rename-context="void renameContext($event)"
        @close-context="void closeContext($event)"
        @open-tab="void openTab($event)"
        @close-tab="void closeTab($event)"
        @toggle-tab-keep-alive="void toggleTabKeepAlive($event)"
        @toggle-context-keep-alive="void toggleContextKeepAlive($event)"
      />
    </WorkspacePageSidebar>

    <div
      class="flex min-w-0 flex-1 flex-col overflow-hidden"
      v-show="!ui.isCompactLayout || !ui.isSessionSwitcherOpen"
    >
      <header class="flex shrink-0 flex-col border-b border-border bg-background/95">
        <div
          v-if="selectedContext"
          class="flex items-center gap-1 overflow-x-auto border-b border-border/60 bg-muted/30 px-3 py-1.5"
        >
          <span
            class="mr-1 shrink-0 rounded bg-muted px-1.5 py-0.5 text-[11px] font-medium text-muted-foreground"
          >
            {{ selectedContext.name || t('defaultContext') }}
          </span>

          <div class="flex min-w-0 flex-1 items-center gap-1 overflow-x-auto">
            <button
              v-for="tab in activeContextTabs"
              :key="tab.page_id"
              type="button"
              class="group flex max-w-[200px] shrink-0 items-center gap-1.5 rounded-md border px-2.5 py-1 text-xs transition-colors"
              :class="
                selectedPageId === tab.page_id
                  ? 'border-border bg-background font-medium text-foreground shadow-2xs'
                  : 'border-transparent bg-transparent text-muted-foreground hover:bg-background/60 hover:text-foreground'
              "
              @click="void selectPage(tab.page_id)"
            >
              <RiPushpinFill
                v-if="tab.keep_alive"
                class="size-3 shrink-0 text-primary"
                :title="t('tabKeptAlive')"
                aria-hidden="true"
              />
              <RiGlobalLine v-else class="size-3.5 shrink-0 opacity-70" aria-hidden="true" />
              <span class="truncate">{{ tab.title.replace(/^Browser · /, '') || t('newTabTitle') }}</span>
              <span
                role="button"
                tabindex="0"
                class="ml-0.5 rounded p-0.5 text-muted-foreground/70 hover:bg-muted hover:text-foreground"
                :title="t('closeTab')"
                @click.stop="void closeTab(tab.page_id)"
              >
                <RiCloseLine class="size-3" aria-hidden="true" />
              </span>
            </button>

            <button
              type="button"
              :disabled="busy || (selectedContext.human_control && !hasControlForSelectedContext)"
              :title="t('newTab')"
              class="flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-background hover:text-foreground disabled:opacity-40"
              @click="void openTab({ contextId: selectedContext.context_id })"
            >
              <RiAddLine class="size-4" aria-hidden="true" />
            </button>
          </div>

          <div class="ml-2 flex shrink-0 items-center gap-1.5">
            <Button
              v-if="selectedTab"
              size="sm"
              :variant="selectedTab.keep_alive ? 'secondary' : 'outline'"
              :disabled="busy || (selectedContext.human_control && !hasControlForSelectedContext)"
              :title="selectedTab.keep_alive ? t('unpinTab') : t('pinTab')"
              @click="void toggleTabKeepAlive({ pageId: selectedTab.page_id, keepAlive: !selectedTab.keep_alive })"
            >
              <component :is="selectedTab.keep_alive ? RiPushpinFill : RiPushpinLine" class="size-3.5" aria-hidden="true" />
              {{ selectedTab.keep_alive ? t('tabKeptAlive') : t('autoCloseEnabled') }}
            </Button>
            <template v-if="controlId">
              <Button size="sm" variant="outline" :disabled="busy" @click="void endControl(true)">
                {{ t('discard') }}
              </Button>
              <Button size="sm" :disabled="busy" data-testid="browser-page-return-control" @click="void endControl(false)">
                {{ t('giveBack') }}
              </Button>
            </template>
            <Button
              v-else-if="selectedPageId && !selectedContext?.human_control"
              size="sm"
              :disabled="busy"
              data-testid="browser-page-take-control"
              @click="void takeControl()"
            >
              <RiHand aria-hidden="true" />{{ t('take') }}
            </Button>
          </div>
        </div>

        <div v-if="selectedContext" class="flex items-center gap-1.5 px-3 py-1.5">
          <div class="flex items-center gap-0.5">
            <button
              type="button"
              :title="t('back')"
              :aria-label="t('back')"
              :disabled="!selectedPageId || busy || (selectedContext.human_control && !hasControlForSelectedContext)"
              class="flex h-7 w-7 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-muted hover:text-foreground disabled:opacity-35"
              @click="void navigateHistory('back')"
            >
              <RiArrowLeftLine class="size-4" aria-hidden="true" />
            </button>
            <button
              type="button"
              :title="t('forward')"
              :aria-label="t('forward')"
              :disabled="!selectedPageId || busy || (selectedContext.human_control && !hasControlForSelectedContext)"
              class="flex h-7 w-7 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-muted hover:text-foreground disabled:opacity-35"
              @click="void navigateHistory('forward')"
            >
              <RiArrowRightLine class="size-4" aria-hidden="true" />
            </button>
            <button
              type="button"
              :title="t('reload')"
              :aria-label="t('reload')"
              :disabled="!selectedPageId || busy || (selectedContext.human_control && !hasControlForSelectedContext)"
              class="flex h-7 w-7 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-muted hover:text-foreground disabled:opacity-35"
              @click="void navigateHistory('reload')"
            >
              <RiRefreshLine class="size-4" aria-hidden="true" />
            </button>
          </div>

          <form
            class="flex min-w-0 flex-1 items-center gap-1.5 rounded-full border border-border/80 bg-muted/40 px-3 py-1 focus-within:border-primary/60 focus-within:bg-background"
            @submit.prevent="void submitAddress()"
          >
            <RiGlobalLine class="size-3.5 shrink-0 text-muted-foreground" aria-hidden="true" />
            <input
              v-model="addressInput"
              type="text"
              :placeholder="t('addressPlaceholder')"
              :disabled="busy || (selectedContext.human_control && !hasControlForSelectedContext)"
              class="min-w-0 flex-1 bg-transparent font-mono text-xs text-foreground placeholder:text-muted-foreground/60 focus:outline-none"
              @focus="addressFocused = true"
              @blur="addressFocused = false"
            />
            <button
              type="submit"
              :disabled="busy || !addressInput.trim() || (selectedContext.human_control && !hasControlForSelectedContext)"
              class="shrink-0 rounded-full bg-primary/10 px-2 py-0.5 text-[11px] font-medium text-primary transition-colors hover:bg-primary/20 disabled:opacity-35"
            >
              {{ t('go') }}
            </button>
          </form>

          <select
            v-if="selectedPageId"
            :value="streamPreset"
            :aria-label="t('streamQuality')"
            :title="t('streamQuality')"
            class="h-7 shrink-0 rounded-md border border-border/70 bg-background px-2 text-[11px] text-muted-foreground transition-colors hover:text-foreground focus:border-primary focus:outline-none"
            @change="setStreamPreset(($event.target as HTMLSelectElement).value as StreamPreset)"
          >
            <option value="auto">{{ t('presetAuto') }}</option>
            <option value="eco">{{ t('presetEco') }}</option>
            <option value="balanced">{{ t('presetBalanced') }}</option>
            <option value="hd">{{ t('presetHd') }}</option>
          </select>

          <span
            v-if="selectedPageId"
            aria-live="polite"
            class="hidden shrink-0 text-xs text-muted-foreground md:inline"
          >
            {{
              hasControlForSelectedContext
                ? t('youControl')
                : selectedContext?.human_control
                  ? t('otherView')
                  : t('previewOnly')
            }}
          </span>
        </div>
      </header>

      <div class="flex min-h-0 flex-1 flex-col gap-2 overflow-hidden p-3">
        <div
          v-if="selectedTab?.help"
          role="status"
          class="rounded-md border border-primary/30 bg-primary/5 p-2.5"
        >
          <p class="text-sm font-semibold">{{ t('requested') }}</p>
          <p class="mt-1 break-words text-sm">{{ selectedTab.help.reason }}</p>
        </div>

        <p
          v-if="error || previewError"
          role="alert"
          class="rounded-md border border-destructive/40 px-2.5 py-2 text-sm text-destructive"
        >
          {{ error || previewError }}
        </p>

        <div
          v-if="controllingDifferentContext"
          class="flex flex-1 flex-col items-center justify-center gap-3 px-4 text-center text-muted-foreground"
        >
          <RiHand class="h-10 w-10 text-primary/60" aria-hidden="true" />
          <p class="max-w-md text-sm text-foreground">
            {{ t('returnOtherControlHint') }}
          </p>
          <Button size="sm" variant="outline" @click="jumpToControlledTab">
            {{ t('jumpToControlled') }}
          </Button>
        </div>

        <div
          v-else-if="selectedPageId && isBlankTab && !hasControlForSelectedContext"
          class="flex flex-1 flex-col items-center justify-center gap-4 px-4 text-center"
        >
          <div class="flex flex-col items-center gap-1.5">
            <RiGlobalLine class="h-10 w-10 text-muted-foreground/50" aria-hidden="true" />
            <p class="text-sm font-semibold text-foreground">
              {{ t('newTab') }}
            </p>
            <p class="max-w-md text-xs text-muted-foreground">
              {{ t('addressPlaceholder') }}
            </p>
          </div>

          <form
            class="flex w-full max-w-lg items-center gap-2 rounded-xl border border-border bg-background p-1.5 shadow-2xs"
            @submit.prevent="void submitAddress()"
          >
            <input
              v-model="addressInput"
              type="text"
              :placeholder="t('addressPlaceholder')"
              :disabled="busy || (selectedContext?.human_control && !hasControlForSelectedContext)"
              class="min-w-0 flex-1 bg-transparent px-2.5 py-1.5 font-mono text-xs text-foreground placeholder:text-muted-foreground/60 focus:outline-none"
              @focus="addressFocused = true"
              @blur="addressFocused = false"
            />
            <Button
              size="sm"
              type="submit"
              :disabled="busy || !addressInput.trim() || (selectedContext?.human_control && !hasControlForSelectedContext)"
            >
              {{ t('go') }}
            </Button>
          </form>
        </div>

        <div
          v-else-if="selectedPageId && (!selectedContext?.human_control || hasControlForSelectedContext)"
          class="flex min-h-0 flex-1 w-full"
        >
          <BrowserViewport
            :key="selectedPageId"
            :frame="frame"
            :interactive="canInput"
            fill
            @input="queueInput"
            @viewport-resize="handleViewportResize"
          />
        </div>

        <div
          v-else-if="selectedContext && !selectedPageId"
          class="flex flex-1 flex-col items-center justify-center gap-4 px-4 text-center"
        >
          <div class="flex flex-col items-center gap-1.5">
            <RiWindowLine class="h-10 w-10 text-muted-foreground/50" aria-hidden="true" />
            <p class="text-sm font-semibold text-foreground">
              {{ selectedContext.name || t('defaultContext') }}
            </p>
            <p class="max-w-md text-xs text-muted-foreground">
              {{ selectedContext.persistent && !selectedContext.running ? t('savedContextHint') : t('emptyContext') }}
            </p>
          </div>

          <form
            class="flex w-full max-w-lg items-center gap-2 rounded-xl border border-border bg-background p-1.5 shadow-2xs"
            @submit.prevent="void openTab({ contextId: selectedContext.context_id, url: launchUrlInput })"
          >
            <input
              v-model="launchUrlInput"
              type="text"
              :placeholder="t('addressPlaceholder')"
              :disabled="busy"
              class="min-w-0 flex-1 bg-transparent px-2.5 py-1.5 font-mono text-xs text-foreground placeholder:text-muted-foreground/60 focus:outline-none"
            />
            <Button size="sm" type="submit" :disabled="busy || !launchUrlInput.trim()">
              {{ t('openUrl') }}
            </Button>
          </form>

          <Button
            size="sm"
            variant="outline"
            :disabled="busy"
            @click="void openTab({ contextId: selectedContext.context_id })"
          >
            <RiAddLine class="size-4" aria-hidden="true" />{{ t('openBlankTab') }}
          </Button>
        </div>

        <div
          v-else
          class="flex flex-1 flex-col items-center justify-center gap-2 px-4 text-center text-muted-foreground"
        >
          <RiWindowLine class="h-10 w-10 opacity-40" aria-hidden="true" />
          <p class="text-sm font-medium text-foreground">
            {{
              selectedPageId && selectedContext?.human_control
                ? t('otherView')
                : overview?.contexts.length
                  ? t('selectTabHint')
                  : t('noContexts')
            }}
          </p>
          <p v-if="!overview?.contexts.length" class="max-w-md text-xs">
            {{ t('noContextsHint') }}
          </p>
        </div>
      </div>
    </div>
  </div>
</template>
