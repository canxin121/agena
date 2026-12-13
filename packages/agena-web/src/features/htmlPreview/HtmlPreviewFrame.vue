<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { RiCloseLine, RiErrorWarningLine, RiExternalLinkLine, RiLoader4Line, RiRefreshLine } from '@remixicon/vue'

import Button from '@/components/ui/Button.vue'
import { HTML_PREVIEW_ERROR_MESSAGE_TYPE } from './sandboxHtml'

const props = withDefaults(
  defineProps<{
    src?: string
    srcdoc?: string
    title?: string
    loading?: boolean
    error?: string | null
    refreshKey?: number
    showToolbar?: boolean
  }>(),
  {
    src: '',
    srcdoc: undefined,
    title: 'HTML Preview',
    loading: false,
    error: null,
    refreshKey: 0,
    showToolbar: false,
  },
)

const emit = defineEmits<{
  (e: 'refresh'): void
  (e: 'openInNewTab'): void
  (e: 'runtimeError', message: string): void
}>()

const iframeRef = ref<HTMLIFrameElement | null>(null)
const runtimeError = ref<string | null>(null)

const hasSrcdoc = computed(() => typeof props.srcdoc === 'string')
const hasSrc = computed(() => !hasSrcdoc.value && Boolean((props.src || '').trim()))
const iframeKey = computed(() => `${hasSrcdoc.value ? 'srcdoc' : 'src'}:${props.refreshKey ?? 0}`)

function dismissRuntimeError() {
  runtimeError.value = null
}

function handleWindowMessage(event: MessageEvent) {
  const frameWindow = iframeRef.value?.contentWindow
  if (!frameWindow || event.source !== frameWindow) return
  const data = event.data
  if (!data || typeof data !== 'object') return
  const record = data as Record<string, unknown>
  if (record.type !== HTML_PREVIEW_ERROR_MESSAGE_TYPE) return

  const message = typeof record.message === 'string' && record.message.trim() ? record.message.trim() : 'Runtime error'
  const line = typeof record.line === 'number' && Number.isFinite(record.line) ? record.line : null
  const formatted = line ? `${message} (line ${line})` : message
  runtimeError.value = formatted
  emit('runtimeError', formatted)
}

watch(
  () => [props.src, props.srcdoc, props.refreshKey] as const,
  () => {
    runtimeError.value = null
  },
)

onMounted(() => {
  if (typeof window !== 'undefined') {
    window.addEventListener('message', handleWindowMessage)
  }
})

onBeforeUnmount(() => {
  if (typeof window !== 'undefined') {
    window.removeEventListener('message', handleWindowMessage)
  }
})
</script>

<template>
  <div class="relative flex h-full min-h-0 w-full flex-col overflow-hidden bg-background">
    <div
      v-if="showToolbar"
      class="flex shrink-0 items-center justify-between gap-2 border-b border-border/40 bg-muted/20 px-2.5 py-1.5"
    >
      <div class="truncate text-xs font-medium text-muted-foreground">
        {{ title }}
      </div>
      <div class="flex items-center gap-1">
        <Button size="xs" variant="ghost" type="button" @click="emit('refresh')">
          <RiRefreshLine class="h-3.5 w-3.5" />
          <span class="ml-1">Refresh</span>
        </Button>
        <Button size="xs" variant="ghost" type="button" @click="emit('openInNewTab')">
          <RiExternalLinkLine class="h-3.5 w-3.5" />
          <span class="ml-1">New tab</span>
        </Button>
      </div>
    </div>

    <div
      v-if="runtimeError"
      class="flex shrink-0 items-center justify-between gap-2 border-b border-amber-500/40 bg-amber-500/10 px-3 py-1.5 text-xs text-amber-700 dark:text-amber-300"
      role="status"
    >
      <div class="flex min-w-0 items-center gap-1.5">
        <RiErrorWarningLine class="h-3.5 w-3.5 shrink-0" />
        <span class="truncate font-mono">{{ runtimeError }}</span>
      </div>
      <button
        type="button"
        class="inline-flex h-5 w-5 shrink-0 items-center justify-center rounded hover:bg-amber-500/20"
        aria-label="Dismiss error"
        @click="dismissRuntimeError"
      >
        <RiCloseLine class="h-3.5 w-3.5" />
      </button>
    </div>

    <div class="relative min-h-0 flex-1 bg-white">
      <div
        v-if="error"
        class="flex h-full flex-col items-center justify-center gap-3 bg-background p-6 text-center text-sm"
      >
        <div class="flex items-center gap-2 font-medium text-destructive">
          <RiErrorWarningLine class="h-4 w-4 shrink-0" />
          <span>Preview unavailable</span>
        </div>
        <p class="max-w-md break-words text-xs text-muted-foreground">{{ error }}</p>
        <Button size="sm" variant="outline" type="button" @click="emit('refresh')">
          <RiRefreshLine class="mr-1.5 h-3.5 w-3.5" />
          <span>Retry</span>
        </Button>
      </div>

      <div
        v-else-if="loading && !hasSrcdoc && !hasSrc"
        class="flex h-full items-center justify-center gap-2 bg-background text-xs text-muted-foreground"
      >
        <RiLoader4Line class="h-4 w-4 animate-spin" />
        <span>Loading preview…</span>
      </div>

      <iframe
        v-else-if="hasSrcdoc"
        :key="iframeKey"
        ref="iframeRef"
        sandbox="allow-scripts allow-forms allow-downloads allow-popups allow-modals"
        :srcdoc="srcdoc"
        :title="title"
        class="h-full w-full border-0 bg-white"
      />

      <iframe
        v-else-if="hasSrc"
        :key="iframeKey"
        ref="iframeRef"
        sandbox="allow-scripts allow-forms allow-downloads allow-popups allow-modals"
        :src="src"
        :title="title"
        class="h-full w-full border-0 bg-white"
      />

      <div
        v-else
        class="flex h-full items-center justify-center bg-background text-xs text-muted-foreground"
      >
        No HTML preview available.
      </div>

      <div
        v-if="loading && (hasSrcdoc || hasSrc)"
        class="pointer-events-none absolute right-2 top-2 inline-flex items-center gap-1 rounded-md border border-border/60 bg-background/90 px-2 py-1 text-[11px] text-muted-foreground shadow-sm"
      >
        <RiLoader4Line class="h-3 w-3 animate-spin" />
        <span>Refreshing…</span>
      </div>
    </div>
  </div>
</template>
