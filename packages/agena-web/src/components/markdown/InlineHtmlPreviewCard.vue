<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import {
  RiCheckLine,
  RiClipboardLine,
  RiCloseLine,
  RiCodeSSlashLine,
  RiErrorWarningLine,
  RiExternalLinkLine,
  RiFullscreenLine,
  RiGlobalLine,
  RiLoader4Line,
  RiRefreshLine,
} from '@remixicon/vue'
import CodeBlock from '@/components/ui/CodeBlock.vue'
import { useNearViewport } from '@/composables/useNearViewport'
import { copyTextToClipboard } from '@/lib/clipboard'
import { useDirectoryStore } from '@/stores/directory'
import {
  DEFAULT_INLINE_PREVIEW_HEIGHT,
  INLINE_HTML_IFRAME_SANDBOX,
  clampPreviewHeight,
  injectStorageShim,
  openSandboxedHtmlInNewTab,
  renewStaticPreviewAccess,
  requestStaticPreviewAccess,
  requestTargetPreviewAccess,
  resolveStaticPreviewTarget,
  resolveStaticPreviewUrl,
  type HtmlPreviewDirective,
} from './htmlInlinePreview'

const props = withDefaults(
  defineProps<{
    kind: 'html-snippet' | 'workspace-preview'
    code?: string
    lang?: string
    directive?: HtmlPreviewDirective | null
    title?: string
    height?: number
  }>(),
  {
    code: '',
    lang: 'html',
    directive: null,
    title: '',
    height: undefined,
  },
)

const directoryStore = useDirectoryStore()

const rootEl = ref<HTMLElement | null>(null)
const nearViewport = useNearViewport(rootEl)
const hasMountedPreview = ref(false)

const viewMode = ref<'preview' | 'code'>('preview')
const isFullscreen = ref(false)
const iframeKey = ref(0)
const refreshNonce = ref(0)
const copyState = ref<'idle' | 'copied'>('idle')
let copyTimer: number | null = null

// Static workspace preview lease state
const leaseLoading = ref(false)
const leaseError = ref('')
const previewUrl = ref('')
const effectivePreviewSrc = computed(() => {
  const base = previewUrl.value
  if (!base || refreshNonce.value <= 0) return base
  const hashIdx = base.indexOf('#')
  const beforeHash = hashIdx >= 0 ? base.slice(0, hashIdx) : base
  const hash = hashIdx >= 0 ? base.slice(hashIdx) : ''
  const sep = beforeHash.includes('?') ? '&' : '?'
  return `${beforeHash}${sep}__agena_refresh=${refreshNonce.value}${hash}`
})
let activeLeaseToken = ''
let leaseAbort: AbortController | null = null
let leaseRenewTimer: number | null = null
let leaseSeq = 0
const LEASE_RENEW_INTERVAL_MS = 10 * 60 * 1000

const inlineHeightPx = computed(() => {
  const fromDirective = props.directive?.height
  const fromProp = props.height
  return clampPreviewHeight(fromDirective ?? fromProp) ?? DEFAULT_INLINE_PREVIEW_HEIGHT
})

const isTargetUrlPreview = computed(
  () => props.kind === 'workspace-preview' && Boolean(props.directive?.url),
)

const displayTitle = computed(() => {
  if (props.title) return props.title
  if (props.directive?.title) return props.directive.title
  if (props.directive?.url) return props.directive.url
  if (props.directive?.path) return props.directive.path
  return props.lang?.toLowerCase() === 'htm' ? 'HTM Preview' : 'HTML Preview'
})

const headerTooltip = computed(() => {
  if (props.directive?.title && props.directive?.url) {
    return `${props.directive.title} (${props.directive.url})`
  }
  return displayTitle.value
})

const sourceCode = computed(() => props.code || '')
const sourceLang = computed(() => {
  if (props.kind === 'workspace-preview') {
    const trimmed = sourceCode.value.trim()
    return trimmed.startsWith('{') ? 'json' : 'yaml'
  }
  return props.lang || 'html'
})

const shimmedSrcdoc = computed(() =>
  props.kind === 'html-snippet' ? injectStorageShim(sourceCode.value) : '',
)

const resolvedTarget = computed(() => {
  if (props.kind !== 'workspace-preview' || !props.directive) return null
  return resolveStaticPreviewTarget(props.directive, directoryStore.currentDirectory)
})

const canOpenNewTab = computed(() => {
  if (props.kind === 'html-snippet') return sourceCode.value.trim().length > 0
  return previewUrl.value.length > 0
})

function clearLeaseTimers() {
  leaseAbort?.abort()
  leaseAbort = null
  if (leaseRenewTimer !== null) {
    window.clearInterval(leaseRenewTimer)
    leaseRenewTimer = null
  }
}

async function renewOrReacquireLease(token: string) {
  if (!token || activeLeaseToken !== token) return
  const alive = await renewStaticPreviewAccess(token)
  if (!alive && activeLeaseToken === token && hasMountedPreview.value) {
    void acquirePreviewLease()
  }
}

function scheduleLeaseRenewal(token: string) {
  if (leaseRenewTimer !== null) {
    window.clearInterval(leaseRenewTimer)
    leaseRenewTimer = null
  }
  if (!token || typeof window === 'undefined') return
  leaseRenewTimer = window.setInterval(() => {
    void renewOrReacquireLease(token)
  }, LEASE_RENEW_INTERVAL_MS)
}

async function acquirePreviewLease() {
  if (props.kind !== 'workspace-preview') return

  const targetUrl = props.directive?.url
  const staticTarget = targetUrl ? null : resolvedTarget.value
  if (!targetUrl && !staticTarget) {
    clearLeaseTimers()
    activeLeaseToken = ''
    previewUrl.value = ''
    leaseLoading.value = false
    leaseError.value = 'No active workspace directory is available to resolve this HTML preview.'
    return
  }

  // Do not DELETE the previous token: leases are shared by target origin/root
  // across cards and "Open in new tab" windows, and expire automatically via TTL.
  clearLeaseTimers()
  const seq = ++leaseSeq
  const controller = new AbortController()
  leaseAbort = controller
  leaseLoading.value = true
  leaseError.value = ''

  try {
    const workbenchOrigin = typeof window !== 'undefined' ? window.location.origin : ''
    const resp = targetUrl
      ? await requestTargetPreviewAccess(targetUrl, workbenchOrigin, controller.signal)
      : await requestStaticPreviewAccess(
          {
            rootDir: staticTarget!.rootDir,
            entryPath: staticTarget!.entryPath,
            workbenchOrigin,
          },
          controller.signal,
        )
    if (seq !== leaseSeq || controller.signal.aborted) {
      return
    }
    activeLeaseToken = resp.token
    previewUrl.value = resolveStaticPreviewUrl(resp.url)
    leaseLoading.value = false
    iframeKey.value++
    scheduleLeaseRenewal(resp.token)
  } catch (err) {
    if (seq !== leaseSeq || controller.signal.aborted) return
    leaseLoading.value = false
    previewUrl.value = ''
    leaseError.value =
      err instanceof Error
        ? err.message
        : targetUrl
          ? 'Failed to load target URL preview.'
          : 'Failed to load workspace HTML preview.'
  }
}

function refreshPreview() {
  hasMountedPreview.value = true
  if (props.kind === 'workspace-preview') {
    refreshNonce.value++
    void acquirePreviewLease()
  } else {
    iframeKey.value++
  }
}

function openInNewTab() {
  if (props.kind === 'html-snippet') {
    openSandboxedHtmlInNewTab(sourceCode.value, displayTitle.value)
    return
  }
  if (previewUrl.value && typeof window !== 'undefined') {
    window.open(previewUrl.value, '_blank', 'noopener,noreferrer')
  }
}

async function copySource() {
  const ok = await copyTextToClipboard(sourceCode.value)
  if (!ok) return
  copyState.value = 'copied'
  if (copyTimer !== null) window.clearTimeout(copyTimer)
  copyTimer = window.setTimeout(() => {
    copyState.value = 'idle'
    copyTimer = null
  }, 1200)
}

function onKeydown(event: KeyboardEvent) {
  if (event.key === 'Escape' && isFullscreen.value) {
    isFullscreen.value = false
  }
}

watch(
  nearViewport,
  (visible) => {
    if (visible && !hasMountedPreview.value) {
      hasMountedPreview.value = true
      if (props.kind === 'workspace-preview') {
        void acquirePreviewLease()
      }
    }
  },
  { immediate: true },
)

watch(
  () => [
    props.kind,
    props.directive?.url,
    props.directive?.path,
    props.directive?.rootDir,
    directoryStore.currentDirectory,
  ],
  (next, prev) => {
    if (props.kind !== 'workspace-preview' || !hasMountedPreview.value) return
    if (isTargetUrlPreview.value && prev && next[0] === prev[0] && next[1] === prev[1]) {
      return
    }
    refreshNonce.value = 0
    void acquirePreviewLease()
  },
)

function onVisibilityChange() {
  if (
    typeof document !== 'undefined' &&
    document.visibilityState === 'visible' &&
    props.kind === 'workspace-preview' &&
    hasMountedPreview.value &&
    activeLeaseToken
  ) {
    void renewOrReacquireLease(activeLeaseToken)
  }
}

onMounted(() => {
  window.addEventListener('keydown', onKeydown)
  document.addEventListener('visibilitychange', onVisibilityChange)
})

onBeforeUnmount(() => {
  window.removeEventListener('keydown', onKeydown)
  document.removeEventListener('visibilitychange', onVisibilityChange)
  if (copyTimer !== null) window.clearTimeout(copyTimer)
  leaseSeq++
  clearLeaseTimers()
})
</script>

<template>
  <div
    ref="rootEl"
    class="my-2 w-full min-w-0 rounded-md border border-border bg-muted/40 overflow-hidden"
    data-html-inline-preview
    :data-html-preview-kind="kind"
  >
    <div class="part-toolbar px-2 gap-2">
      <div class="flex items-center gap-1.5 min-w-0">
        <RiGlobalLine class="h-3.5 w-3.5 shrink-0 text-muted-foreground" aria-hidden="true" />
        <span class="text-xs font-mono text-muted-foreground truncate" :title="headerTooltip">
          {{ displayTitle }}
        </span>
      </div>

      <div class="part-actionbar flex items-center gap-1 shrink-0">
        <div
          class="inline-flex items-center rounded border border-border/80 bg-background/60 p-0.5"
          role="tablist"
          aria-label="Preview mode"
        >
          <button
            type="button"
            role="tab"
            :aria-selected="viewMode === 'preview'"
            class="px-2 py-0.5 text-xs rounded-sm transition-colors"
            :class="
              viewMode === 'preview'
                ? 'bg-muted text-foreground font-medium'
                : 'text-muted-foreground hover:text-foreground'
            "
            @click="viewMode = 'preview'"
          >
            Preview
          </button>
          <button
            type="button"
            role="tab"
            :aria-selected="viewMode === 'code'"
            class="inline-flex items-center gap-1 px-2 py-0.5 text-xs rounded-sm transition-colors"
            :class="
              viewMode === 'code'
                ? 'bg-muted text-foreground font-medium'
                : 'text-muted-foreground hover:text-foreground'
            "
            @click="viewMode = 'code'"
          >
            <RiCodeSSlashLine class="h-3 w-3" aria-hidden="true" />
            <span>Code</span>
          </button>
        </div>

        <button
          v-if="viewMode === 'preview'"
          type="button"
          class="part-action part-action-icon"
          title="Refresh preview"
          aria-label="Refresh preview"
          @click="refreshPreview"
        >
          <RiRefreshLine class="h-4 w-4" :class="leaseLoading ? 'animate-spin' : ''" />
        </button>

        <button
          v-if="viewMode === 'preview'"
          type="button"
          class="part-action part-action-icon"
          title="Fullscreen preview"
          aria-label="Fullscreen preview"
          @click="isFullscreen = true"
        >
          <RiFullscreenLine class="h-4 w-4" />
        </button>

        <button
          v-if="viewMode === 'preview'"
          type="button"
          class="part-action part-action-icon"
          :disabled="!canOpenNewTab"
          title="Open in new tab (sandboxed)"
          aria-label="Open in new tab"
          @click="openInNewTab"
        >
          <RiExternalLinkLine class="h-4 w-4" />
        </button>

        <button
          type="button"
          class="part-action part-action-icon"
          title="Copy source"
          aria-label="Copy source"
          @click="copySource"
        >
          <RiCheckLine v-if="copyState === 'copied'" class="h-4 w-4 text-primary" />
          <RiClipboardLine v-else class="h-4 w-4" />
        </button>
      </div>
    </div>

    <div v-if="viewMode === 'code'" class="p-1.5">
      <CodeBlock :code="sourceCode" :lang="sourceLang" :label="displayTitle" compact />
    </div>

    <div
      v-else
      class="relative w-full bg-white"
      :style="{ height: `${inlineHeightPx}px` }"
    >
      <div
        v-if="!hasMountedPreview"
        class="flex h-full w-full flex-col items-center justify-center gap-2 bg-muted/20 text-xs text-muted-foreground"
      >
        <span>Preview paused while off-screen</span>
        <button
          type="button"
          class="rounded border border-border bg-background px-2.5 py-1 text-xs text-foreground hover:bg-muted"
          @click="refreshPreview"
        >
          Load preview
        </button>
      </div>

      <template v-else-if="kind === 'html-snippet'">
        <iframe
          :key="iframeKey"
          :title="displayTitle"
          :srcdoc="shimmedSrcdoc"
          :sandbox="INLINE_HTML_IFRAME_SANDBOX"
          referrerpolicy="no-referrer"
          class="block h-full w-full border-0 bg-white"
        />
      </template>

      <template v-else>
        <div
          v-if="leaseLoading"
          class="flex h-full w-full items-center justify-center gap-2 bg-muted/20 text-xs text-muted-foreground"
          role="status"
        >
          <RiLoader4Line class="h-4 w-4 animate-spin" aria-hidden="true" />
          <span>{{ isTargetUrlPreview ? 'Loading webpage preview...' : 'Loading workspace preview...' }}</span>
        </div>

        <div
          v-else-if="leaseError"
          class="flex h-full w-full flex-col items-center justify-center gap-2 bg-muted/20 px-4 text-center text-xs text-muted-foreground"
          role="alert"
        >
          <RiErrorWarningLine class="h-5 w-5 text-destructive" aria-hidden="true" />
          <p class="max-w-md break-words">{{ leaseError }}</p>
          <button
            type="button"
            class="rounded border border-border bg-background px-2.5 py-1 text-xs text-foreground hover:bg-muted"
            @click="refreshPreview"
          >
            Retry
          </button>
        </div>

        <iframe
          v-else-if="previewUrl"
          :key="iframeKey"
          :title="displayTitle"
          :src="effectivePreviewSrc"
          :sandbox="INLINE_HTML_IFRAME_SANDBOX"
          referrerpolicy="no-referrer"
          class="block h-full w-full border-0 bg-white"
        />
      </template>
    </div>

    <Teleport to="body">
      <div
        v-if="isFullscreen"
        class="fixed inset-0 z-50 flex items-center justify-center bg-black/70 p-4 backdrop-blur-xs"
        role="dialog"
        aria-modal="true"
        :aria-label="displayTitle"
        @click.self="isFullscreen = false"
      >
        <div
          class="flex h-[90vh] w-[92vw] max-w-7xl flex-col overflow-hidden rounded-lg border border-border bg-background shadow-2xl"
        >
          <div class="part-toolbar px-3 py-1.5 border-b border-border gap-2">
            <div class="flex items-center gap-2 min-w-0">
              <RiGlobalLine class="h-4 w-4 shrink-0 text-muted-foreground" aria-hidden="true" />
              <span class="text-sm font-mono text-foreground truncate">{{ displayTitle }}</span>
            </div>
            <div class="part-actionbar flex items-center gap-1 shrink-0">
              <button
                type="button"
                class="part-action part-action-icon"
                title="Refresh preview"
                aria-label="Refresh preview"
                @click="refreshPreview"
              >
                <RiRefreshLine class="h-4 w-4" :class="leaseLoading ? 'animate-spin' : ''" />
              </button>
              <button
                type="button"
                class="part-action part-action-icon"
                :disabled="!canOpenNewTab"
                title="Open in new tab (sandboxed)"
                aria-label="Open in new tab"
                @click="openInNewTab"
              >
                <RiExternalLinkLine class="h-4 w-4" />
              </button>
              <button
                type="button"
                class="part-action part-action-icon"
                title="Close fullscreen"
                aria-label="Close fullscreen"
                @click="isFullscreen = false"
              >
                <RiCloseLine class="h-4 w-4" />
              </button>
            </div>
          </div>

          <div class="relative flex-1 min-h-0 bg-white">
            <iframe
              v-if="kind === 'html-snippet'"
              :key="`fs-${iframeKey}`"
              :title="displayTitle"
              :srcdoc="shimmedSrcdoc"
              :sandbox="INLINE_HTML_IFRAME_SANDBOX"
              referrerpolicy="no-referrer"
              class="block h-full w-full border-0 bg-white"
            />
            <iframe
              v-else-if="previewUrl"
              :key="`fs-${iframeKey}`"
              :title="displayTitle"
              :src="effectivePreviewSrc"
              :sandbox="INLINE_HTML_IFRAME_SANDBOX"
              referrerpolicy="no-referrer"
              class="block h-full w-full border-0 bg-white"
            />
          </div>
        </div>
      </div>
    </Teleport>
  </div>
</template>
