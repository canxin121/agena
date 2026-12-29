<script setup lang="ts">
import { RiArrowGoBackLine, RiCornerDownRightLine, RiDeleteBinLine, RiListOrdered2 } from '@remixicon/vue'
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import Button from '@/components/ui/Button.vue'
import IconButton from '@/components/ui/IconButton.vue'
import SessionChip from './SessionChip.vue'
import type { QueuedMessagePreview } from '@/pages/chat/queuedMessages'

const props = defineProps<{
  sessionId?: string | null
  messages: QueuedMessagePreview[]
  paused?: boolean
  busy?: boolean
  stopChoiceOpen?: boolean
  canSteerFirst?: boolean
}>()
const emit = defineEmits<{
  steer: [executionId: string]
  recall: [executionId: string]
  remove: [executionId: string]
  clear: []
  pause: []
  resume: []
  keepStopped: []
}>()
const { t } = useI18n()
const open = ref(false)

const title = computed(() => t('chat.page.queue.title', { count: props.messages.length }))
const label = computed(() =>
  t(props.paused ? 'chat.page.queue.chipLabelPaused' : 'chat.page.queue.chipLabel', {
    count: props.messages.length,
  }),
)
const hint = computed(() => [label.value, props.messages[0]?.preview].filter(Boolean).join(' · '))

watch(
  () => props.sessionId,
  () => {
    open.value = false
  },
)

watch(
  () => props.messages.length,
  (count) => {
    if (count === 0) open.value = false
  },
)

watch(
  () => props.stopChoiceOpen,
  (shouldOpen) => {
    if (shouldOpen) open.value = true
  },
  { immediate: true },
)

function handleOpenChange(value: boolean) {
  open.value = value
  if (!value && props.stopChoiceOpen) emit('keepStopped')
}

function handleSteer(executionId: string) {
  if (!executionId) return
  open.value = false
  emit('steer', executionId)
}

function handleRecall(executionId: string) {
  if (!executionId) return
  open.value = false
  emit('recall', executionId)
}

function handleKeepStopped() {
  open.value = false
  emit('keepStopped')
}
</script>

<template>
  <SessionChip
    v-if="messages.length"
    data-queued-messages
    :title="title"
    :label="label"
    :hint="hint"
    :open="open"
    :busy="busy"
    :class="paused ? 'text-amber-600 dark:text-amber-400 hover:text-amber-700 dark:hover:text-amber-300' : ''"
    panel-class="w-[min(92vw,30rem)]"
    @update:open="handleOpenChange"
  >
    <template #icon>
      <RiListOrdered2 class="h-3 w-3 shrink-0" :class="paused ? 'text-amber-500' : ''" aria-hidden="true" />
    </template>
    <template #actions>
      <Button
        type="button"
        size="sm"
        variant="ghost"
        class="h-6 px-2 text-xs"
        :disabled="busy"
        @click="paused ? emit('resume') : emit('pause')"
      >
        {{ t(paused ? 'chat.page.queue.resume' : 'chat.page.queue.pause') }}
      </Button>
      <Button
        type="button"
        size="sm"
        variant="ghost"
        class="h-6 px-2 text-xs hover:text-destructive"
        :disabled="busy"
        @click="emit('clear')"
      >
        {{ t('chat.page.queue.clear') }}
      </Button>
    </template>
    <div class="min-w-0 space-y-1.5" :aria-busy="busy">
      <div
        v-if="stopChoiceOpen"
        role="status"
        class="rounded-md border border-amber-500/35 bg-amber-500/10 px-2.5 py-2 text-xs"
      >
        <p class="text-foreground/90">{{ t('chat.page.queue.stoppedHint', { count: messages.length }) }}</p>
        <div class="mt-2 flex flex-wrap items-center justify-end gap-1.5">
          <Button type="button" size="sm" variant="outline" class="h-6 px-2 text-xs" :disabled="busy" @click="handleKeepStopped">
            {{ t('chat.page.queue.keepStopped') }}
          </Button>
          <Button
            type="button"
            size="sm"
            class="h-6 px-2 text-xs"
            :disabled="busy || !messages.length"
            @click="emit('resume')"
          >
            {{ t('chat.page.queue.sendNext') }}
          </Button>
        </div>
      </div>
      <p v-else-if="paused" role="status" class="text-xs text-amber-600 dark:text-amber-400">
        {{ t('chat.page.queue.pausedStatus') }}
      </p>
      <ol class="divide-y divide-border/30" :aria-label="t('chat.page.queue.order')">
        <li
          v-for="(message, index) in messages"
          :key="message.messageId"
          class="flex items-start gap-2 py-1.5 text-xs first:pt-0.5 last:pb-0.5"
        >
          <span
            class="mt-1 w-4 shrink-0 text-center font-mono text-[11px] tabular-nums text-muted-foreground"
            aria-hidden="true"
            >{{ index + 1 }}</span
          >
          <p
            class="min-w-0 flex-1 self-center line-clamp-2 break-words whitespace-pre-wrap text-foreground/85"
            :title="message.preview"
          >
            {{ message.preview || t('chat.page.queue.loading') }}
          </p>
          <div class="flex shrink-0 items-center gap-0.5">
            <IconButton
              v-if="index === 0 && canSteerFirst"
              data-steer-queued-first
              class="h-6 w-6 text-primary hover:text-primary"
              :tooltip="t('chat.page.queue.steerNow')"
              :aria-label="t('chat.page.queue.steerNow')"
              :disabled="busy || !message.executionId || !sessionId"
              @click="handleSteer(message.executionId)"
            >
              <RiCornerDownRightLine class="h-3.5 w-3.5" aria-hidden="true" />
            </IconButton>
            <IconButton
              class="h-6 w-6"
              :tooltip="t('chat.page.queue.recall')"
              :aria-label="t('chat.page.queue.recall')"
              :disabled="busy || !message.executionId || !sessionId"
              @click="handleRecall(message.executionId)"
            >
              <RiArrowGoBackLine class="h-3.5 w-3.5" aria-hidden="true" />
            </IconButton>
            <IconButton
              class="h-6 w-6 hover:text-destructive"
              :tooltip="t('chat.page.queue.remove')"
              :aria-label="t('chat.page.queue.remove')"
              :disabled="busy || !message.executionId"
              @click="emit('remove', message.executionId)"
            >
              <RiDeleteBinLine class="h-3.5 w-3.5" aria-hidden="true" />
            </IconButton>
          </div>
        </li>
      </ol>
    </div>
  </SessionChip>
</template>
