<script setup lang="ts">
/**
 * A small chooser for an action that has exactly two outcomes.
 *
 * The app confirm dialog answers yes or no; this one asks which of two things
 * to do, so a destructive action that has two non-equivalent modes does not
 * have to hide one of them behind a second confirmation.
 */
import FormDialog from '@/components/ui/FormDialog.vue'
import Button from '@/components/ui/Button.vue'
import type { ChoiceDialogOption } from '@/components/ui/choiceDialog.types'
import { handleOptionKeydown } from '@/lib/keyboardNavigation'

const props = withDefaults(
  defineProps<{
    open: boolean
    title: string
    description?: string
    summary?: string
    options: ChoiceDialogOption[]
    cancelText?: string
    rememberLabel?: string
    rememberChecked?: boolean
  }>(),
  { description: '', summary: '', cancelText: '', rememberLabel: '', rememberChecked: false },
)

const emit = defineEmits<{
  (e: 'select', id: string): void
  (e: 'update:open', value: boolean): void
  (e: 'update:rememberChecked', value: boolean): void
}>()

function choose(option: ChoiceDialogOption) {
  if (option.disabled) return
  emit('select', option.id)
  emit('update:open', false)
}
</script>

<template>
  <FormDialog
    :open="props.open"
    :title="props.title"
    :description="props.description"
    max-width="max-w-md"
    initial-focus="[data-keyboard-option]:not([disabled])"
    @update:open="(value) => emit('update:open', value)"
  >
    <p
      v-if="props.summary"
      class="mb-3 rounded-md border border-border/60 bg-muted/35 px-3 py-2 font-mono text-[11px] leading-relaxed text-muted-foreground"
    >
      {{ props.summary }}
    </p>
    <div class="grid gap-2" @keydown="handleOptionKeydown($event, $event.currentTarget as HTMLElement)">
      <button
        v-for="option in props.options"
        :key="option.id"
        type="button"
        data-keyboard-option
        :disabled="option.disabled"
        class="flex w-full flex-col gap-1 rounded-lg border px-3 py-2.5 text-left transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:cursor-not-allowed disabled:opacity-50"
        :class="
          option.recommended
            ? 'border-primary/50 bg-primary/5 hover:border-primary hover:bg-primary/10'
            : 'border-border/60 hover:border-primary/50 hover:bg-primary/5'
        "
        @click="choose(option)"
      >
        <span class="flex flex-wrap items-center gap-1.5 text-sm font-medium">
          <span>{{ option.label }}</span>
          <span
            v-if="option.badge"
            class="rounded-full border border-primary/30 bg-primary/10 px-1.5 py-0.5 text-[10px] font-medium leading-none text-primary"
          >
            {{ option.badge }}
          </span>
        </span>
        <span v-if="option.description" class="text-xs text-muted-foreground">{{ option.description }}</span>
      </button>
    </div>
    <div class="mt-3 flex flex-wrap items-center justify-between gap-2">
      <label
        v-if="props.rememberLabel"
        class="inline-flex cursor-pointer select-none items-center gap-2 text-xs text-muted-foreground hover:text-foreground"
      >
        <input
          type="checkbox"
          class="h-3.5 w-3.5 rounded border-border accent-primary"
          :checked="props.rememberChecked"
          @change="emit('update:rememberChecked', ($event.target as HTMLInputElement).checked)"
        />
        <span>{{ props.rememberLabel }}</span>
      </label>
      <span v-else />
      <Button variant="ghost" size="sm" @click="emit('update:open', false)">
        {{ props.cancelText }}
      </Button>
    </div>
  </FormDialog>
</template>
