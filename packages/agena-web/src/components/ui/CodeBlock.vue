<script setup lang="ts">
import { computed, nextTick, ref } from 'vue'
import { RiArrowDownSLine, RiArrowUpSLine, RiCheckLine, RiClipboardLine } from '@remixicon/vue'
import { useI18n } from 'vue-i18n'
import { copyTextToClipboard } from '@/lib/clipboard'
import { highlightCodeToHtml } from '@/lib/highlight'
import {
  CODE_COLLAPSE_CHAR_LIMIT,
  CODE_COLLAPSE_LINE_LIMIT,
  CODE_PREVIEW_MAX_CHARS,
  CODE_PREVIEW_MAX_LINES,
  codeBlockPreview,
  codeLineCount,
  normalizeNewlines,
} from '@/lib/textPreview'
import { useToastsStore } from '@/stores/toasts'

const props = defineProps<{
  code: string
  lang?: string
  label?: string
  // Activity output should be denser than chat markdown.
  compact?: boolean
}>()

const normalizedCode = computed(() => normalizeNewlines(props.code))
const lines = computed(() => codeLineCount(normalizedCode.value))
const isLarge = computed(
  () => lines.value > CODE_COLLAPSE_LINE_LIMIT || normalizedCode.value.length > CODE_COLLAPSE_CHAR_LIMIT,
)

const userExpanded = ref<boolean>()
const toggleEl = ref<HTMLButtonElement | null>(null)
const expanded = computed({
  get: () => userExpanded.value ?? !isLarge.value,
  set: (value: boolean) => {
    userExpanded.value = value
  },
})

function expandCode() {
  expanded.value = true
  nextTick(() => toggleEl.value?.focus({ preventScroll: true }))
}

const toasts = useToastsStore()
const { t } = useI18n()
const copyState = ref<'idle' | 'copied' | 'error'>('idle')
let copyTimer: number | null = null

const highlighted = computed(() => {
  const code = expanded.value
    ? normalizedCode.value
    : codeBlockPreview(normalizedCode.value, CODE_PREVIEW_MAX_LINES, CODE_PREVIEW_MAX_CHARS)
  return highlightCodeToHtml(code, props.lang)
})

async function copyCode() {
  const ok = await copyTextToClipboard(props.code)
  copyState.value = ok ? 'copied' : 'error'
  if (!ok) toasts.push('error', t('common.copyFailed'))
  if (copyTimer) window.clearTimeout(copyTimer)
  copyTimer = window.setTimeout(() => {
    copyState.value = 'idle'
    copyTimer = null
  }, 1200)
}
</script>

<template>
  <div
    class="relative group w-full min-w-0 rounded-md border border-border bg-muted/40 overflow-hidden"
    :class="props.compact ? 'my-1' : 'my-2'"
    data-code-block
  >
    <div class="part-toolbar px-2">
      <span class="text-xs font-mono text-muted-foreground">{{ label || lang || 'text' }}</span>
      <div class="part-actionbar">
        <button
          ref="toggleEl"
          tabindex="0"
          v-if="isLarge"
          type="button"
          class="part-action part-action-icon"
          :title="expanded ? t('codeBlock.collapse') : t('codeBlock.expandLines', { lines })"
          :aria-label="expanded ? t('codeBlock.collapseAria') : t('codeBlock.expandAria')"
          :aria-expanded="expanded"
          @click="expanded = !expanded"
        >
          <RiArrowUpSLine v-if="expanded" class="h-4 w-4" />
          <RiArrowDownSLine v-else class="h-4 w-4" />
        </button>
        <button
          tabindex="0"
          type="button"
          @click="copyCode"
          class="part-action part-action-icon"
          :title="t('codeBlock.copy')"
          :aria-label="t('codeBlock.copyAria')"
        >
          <RiCheckLine v-if="copyState === 'copied'" class="h-4 w-4 text-primary" />
          <RiClipboardLine v-else class="h-4 w-4" />
        </button>
      </div>
    </div>
    <div class="relative min-w-0">
      <pre
        tabindex="0"
        data-transcript-keyboard-owner="true"
        :aria-label="label"
        class="overflow-x-auto font-mono"
        :class="[
          props.compact ? 'px-2 py-1.5 text-xs leading-snug' : 'px-3 py-2 text-sm leading-snug',
          !expanded && isLarge ? 'max-h-56 overflow-hidden' : '',
        ]"
      ><code v-html="highlighted" /></pre>

      <div
        v-if="!expanded && isLarge"
        class="pointer-events-none absolute inset-x-0 bottom-0 h-14 bg-gradient-to-t from-muted/80 to-transparent"
      />
      <div v-if="!expanded && isLarge" class="absolute inset-x-0 bottom-0 flex justify-center pb-2">
        <button
          tabindex="0"
          type="button"
          class="part-action part-action-icon pointer-events-auto"
          @click="expandCode"
          :title="t('codeBlock.expand')"
          :aria-label="t('codeBlock.expand')"
        >
          <RiArrowDownSLine class="h-4 w-4" />
        </button>
      </div>
    </div>
  </div>
</template>
