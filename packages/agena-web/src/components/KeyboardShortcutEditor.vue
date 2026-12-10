<script setup lang="ts">
import { ref, useId } from 'vue'
import { useI18n } from 'vue-i18n'
import { isImeComposing } from '@/lib/imeKeyboard'
import { keyboardOverrides, saveKeyboardOverrides } from '@/app/runtime/keyboardPreferences'
import { useUiStore } from '@/stores/ui'
import {
  SHORTCUT_ACTIONS,
  displayShortcutBindings,
  formatShortcut,
  shortcutBindings,
  shortcutFromEvent,
  shortcutMayConflictWithBrowser,
  validateShortcut,
  type ShortcutActionId,
  type ShortcutOverrides,
} from '@/app/runtime/keyboardShortcutActions'

const { t } = useI18n()
const ui = useUiStore()
type ActionLabelMap = Record<ShortcutActionId, string>
const props = withDefaults(defineProps<{ labels: ActionLabelMap; defaultExpanded?: boolean; embedded?: boolean }>(), {
  defaultExpanded: false,
  embedded: false,
})
const recording = ref<ShortcutActionId | null>(null)
const status = ref('')
const expanded = ref(props.defaultExpanded)
const panelId = useId()

function toggleEditor() {
  expanded.value = !expanded.value
  recording.value = null
}
function startRecording(action: ShortcutActionId) {
  recording.value = action
  status.value = String(t('keyboard.shortcutRecording'))
}

function save(next: ShortcutOverrides) {
  const saved = saveKeyboardOverrides(next)
  status.value = String(t(saved ? 'keyboard.shortcutSaved' : 'keyboard.shortcutStorageError'))
  return saved
}
function reset(action?: ShortcutActionId) {
  const next = { ...keyboardOverrides.value }
  if (action) delete next[action]
  const candidate = action ? next : {}
  // A reset must not silently introduce a conflict with another customization.
  if (action) {
    const issue = shortcutBindings(action, candidate)
      .map((binding) => validateShortcut(binding, action, candidate))
      .find(Boolean)
    if (issue) {
      status.value = String(t('keyboard.shortcutResetConflict'))
      return
    }
  }
  save(candidate)
}
function record(event: KeyboardEvent, action: ShortcutActionId) {
  if (recording.value !== action || isImeComposing(event) || event.repeat) return
  event.preventDefault()
  event.stopImmediatePropagation()
  if (event.key === 'Escape') {
    recording.value = null
    status.value = ''
    return
  }
  const binding = shortcutFromEvent(event)
  if (!binding) return
  const issue = validateShortcut(binding, action, keyboardOverrides.value)
  if (issue) {
    status.value =
      issue.type === 'duplicate'
        ? String(t('keyboard.shortcutDuplicate', { action: props.labels[issue.action!] }))
        : String(t(issue.type === 'modifier' ? 'keyboard.shortcutNeedsModifier' : 'keyboard.shortcutReserved'))
    return
  }
  if (!save({ ...keyboardOverrides.value, [action]: [binding] })) return
  recording.value = null
  if (shortcutMayConflictWithBrowser(binding)) status.value = String(t('keyboard.shortcutBrowserConflict'))
}
</script>

<template>
  <section :class="embedded ? 'min-w-0' : 'rounded-md border border-border/60 p-2'">
    <button
      v-if="!embedded"
      type="button"
      :aria-expanded="expanded"
      :aria-controls="panelId"
      class="rounded px-1 py-1 text-sm font-medium focus-visible:ring-2 focus-visible:ring-ring"
      @click="toggleEditor"
    >
      {{ t('keyboard.customizeShortcuts') }}
    </button>
    <div v-if="embedded || expanded" :id="panelId">
      <p class="pb-2 text-xs text-muted-foreground" :class="{ 'pt-2': !embedded }">{{ t('keyboard.shortcutScope') }}</p>
      <div class="divide-y divide-border/50">
        <div
          v-for="action in SHORTCUT_ACTIONS"
          :key="action"
          role="group"
          :aria-label="labels[action]"
          class="flex flex-wrap items-center gap-2 py-2 text-xs first:pt-0"
          :data-shortcut-action="action"
        >
          <span class="min-w-32 flex-1 font-medium text-foreground/90">{{ labels[action] }}</span>
          <span class="break-words rounded bg-muted/60 px-1.5 py-0.5 font-mono text-[11px]">{{
            displayShortcutBindings(action, keyboardOverrides, ui.osPlatform)
              .map((binding) => formatShortcut(binding, ui.osPlatform))
              .join(' / ') ||
            t('keyboard.shortcutDisabled')
          }}</span>
          <button
            type="button"
            class="rounded border border-border px-2 py-1 hover:bg-muted/50 focus-visible:ring-2 focus-visible:ring-ring"
            :aria-pressed="recording === action"
            @click="startRecording(action)"
            @blur="recording === action && (recording = null)"
            @keydown.capture="record($event, action)"
          >
            {{ t(recording === action ? 'keyboard.shortcutRecording' : 'keyboard.changeShortcut') }}
          </button>
          <button
            type="button"
            class="rounded px-2 py-1 text-muted-foreground hover:bg-secondary hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring"
            @click="save({ ...keyboardOverrides, [action]: [] })"
          >
            {{ t('keyboard.disableShortcut') }}
          </button>
          <button
            type="button"
            class="rounded px-2 py-1 text-muted-foreground hover:bg-secondary hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring"
            @click="reset(action)"
          >
            {{ t('keyboard.resetShortcut') }}
          </button>
        </div>
      </div>
      <p role="status" aria-live="polite" class="min-h-5 py-1.5 text-xs text-muted-foreground">{{ status }}</p>
      <button
        type="button"
        class="rounded border border-border px-2.5 py-1 text-xs hover:bg-muted/50 focus-visible:ring-2 focus-visible:ring-ring"
        @click="reset()"
      >
        {{ t('keyboard.resetAllShortcuts') }}
      </button>
    </div>
  </section>
</template>
