<script setup lang="ts">
import { RiInformationLine } from '@remixicon/vue'
import type { TruncatedNoticeProps } from '@/lib/completeness'
import Button from './Button.vue'

withDefaults(defineProps<TruncatedNoticeProps>(), { variant: 'banner' })
</script>

<template>
  <div
    role="status"
    class="flex min-w-0 shrink-0 items-start gap-1.5 border border-amber-600/25 bg-amber-500/10 text-xs text-foreground"
    :class="variant === 'pill' ? 'w-fit rounded-full px-2 py-0.5' : 'rounded-md px-2.5 py-1.5'"
  >
    <RiInformationLine class="size-4 shrink-0 text-amber-700 dark:text-amber-400" aria-hidden="true" />
    <span class="min-w-0 break-words">{{ message }}</span>
    <Button
      v-if="action"
      type="button"
      variant="outline"
      size="sm"
      class="ms-auto shrink-0"
      :disabled="action.disabled"
      @click="action.onClick()"
    >
      {{ action.label }}
    </Button>
  </div>
</template>
