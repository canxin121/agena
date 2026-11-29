<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { RiAddLine, RiCloseLine, RiLoader4Line } from '@remixicon/vue'

import Button from '@/components/ui/Button.vue'
import Dialog from '@/components/ui/Dialog.vue'
import IconButton from '@/components/ui/IconButton.vue'
import { MAX_ACP_ADDITIONAL_DIRECTORIES, normalizeAdditionalDirectories } from '@/pages/chat/acpSessionControls'
import { useToastsStore } from '@/stores/toasts'

const props = defineProps<{
  open: boolean
  sessionTitle: string
  loading: boolean
  supported: boolean
  directories: readonly string[]
  saving: boolean
  loadError?: string
  updateDirectories: (directories: string[]) => Promise<string[]>
}>()

const emit = defineEmits<{
  (e: 'update:open', value: boolean): void
}>()

const { t } = useI18n()
const toasts = useToastsStore()

const directoryDraft = ref('')
const directoriesError = ref('')

const directoriesList = computed(() => props.directories ?? [])
const canAddMoreDirectories = computed(() => directoriesList.value.length < MAX_ACP_ADDITIONAL_DIRECTORIES)

watch(
  () => props.open,
  (isOpen) => {
    if (!isOpen) {
      directoryDraft.value = ''
      directoriesError.value = ''
    } else {
      directoriesError.value = ''
    }
  },
)

async function addAdditionalDirectory() {
  const path = directoryDraft.value.trim()
  if (!path || props.saving || props.loading || !props.supported) return
  directoriesError.value = ''
  const next = normalizeAdditionalDirectories([...directoriesList.value, path])
  if (next.length === directoriesList.value.length && directoriesList.value.includes(path)) {
    directoryDraft.value = ''
    return
  }
  try {
    await props.updateDirectories(next)
    directoryDraft.value = ''
    toasts.push('success', String(t('chat.nativeAgent.directoriesSavedToast')))
  } catch (reason) {
    directoriesError.value = reason instanceof Error ? reason.message : String(reason)
  }
}

async function removeAdditionalDirectory(directory: string) {
  if (props.saving || props.loading || !props.supported) return
  directoriesError.value = ''
  const next = directoriesList.value.filter((item) => item !== directory)
  try {
    await props.updateDirectories(next)
    toasts.push('success', String(t('chat.nativeAgent.directoriesSavedToast')))
  } catch (reason) {
    directoriesError.value = reason instanceof Error ? reason.message : String(reason)
  }
}
</script>

<template>
  <Dialog
    :open="open"
    :title="String(t('chat.nativeAgent.directories'))"
    :description="sessionTitle || undefined"
    max-width="max-w-md"
    @update:open="emit('update:open', $event)"
  >
    <div class="grid gap-3 text-xs" :aria-busy="loading || saving">
      <div v-if="loading" role="status" class="flex items-center gap-2 py-2 text-muted-foreground">
        <RiLoader4Line class="h-4 w-4 shrink-0 animate-spin" aria-hidden="true" />
        <span>{{ t('chat.composer.status.loading') }}</span>
      </div>

      <p
        v-else-if="loadError"
        role="alert"
        class="whitespace-pre-wrap break-words rounded-md border border-destructive/30 bg-destructive/10 px-2.5 py-2 text-destructive"
      >
        {{ loadError }}
      </p>

      <p v-else-if="!supported" class="text-muted-foreground">
        {{ t('chat.nativeAgent.directoriesUnsupported') }}
      </p>

      <template v-else>
        <p
          v-if="directoriesError"
          role="alert"
          class="whitespace-pre-wrap break-words rounded-md border border-destructive/30 bg-destructive/10 px-2.5 py-2 text-destructive"
        >
          {{ directoriesError }}
        </p>

        <ul v-if="directoriesList.length" class="grid gap-1.5">
          <li
            v-for="dir in directoriesList"
            :key="dir"
            class="flex items-center gap-1.5 rounded-md border border-border/70 bg-muted/20 px-2.5 py-1.5"
          >
            <span class="min-w-0 flex-1 break-all font-mono text-[11px] text-foreground">{{ dir }}</span>
            <IconButton
              size="sm"
              variant="ghost"
              class="h-6 w-6 shrink-0 text-muted-foreground hover:text-destructive"
              :disabled="saving"
              :tooltip="String(t('chat.nativeAgent.removeDirectoryAction'))"
              :aria-label="String(t('chat.nativeAgent.removeDirectoryAction'))"
              @click="removeAdditionalDirectory(dir)"
            >
              <RiCloseLine class="h-3.5 w-3.5" />
            </IconButton>
          </li>
        </ul>
        <p v-else class="text-muted-foreground">
          {{ t('chat.nativeAgent.noAdditionalDirectories') }}
        </p>

        <form v-if="canAddMoreDirectories" class="flex items-center gap-1.5" @submit.prevent="addAdditionalDirectory">
          <input
            v-model="directoryDraft"
            type="text"
            class="h-8 min-w-0 flex-1 rounded-md border border-input bg-background px-2.5 font-mono text-xs text-foreground placeholder:text-muted-foreground focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring disabled:opacity-50"
            :placeholder="String(t('chat.nativeAgent.addDirectoryPlaceholder'))"
            :aria-label="String(t('chat.nativeAgent.directories'))"
            :disabled="saving"
            autocomplete="off"
            spellcheck="false"
          />
          <Button
            type="submit"
            size="sm"
            variant="outline"
            class="h-8 shrink-0 px-2.5 text-xs"
            :disabled="saving || !directoryDraft.trim()"
          >
            <RiLoader4Line v-if="saving" class="mr-1 h-3.5 w-3.5 animate-spin" />
            <RiAddLine v-else class="mr-1 h-3.5 w-3.5" />
            {{ t('chat.nativeAgent.addDirectoryAction') }}
          </Button>
        </form>

        <p class="text-[11px] text-muted-foreground">
          {{ t('chat.nativeAgent.directoriesHint') }}
        </p>
      </template>
    </div>

    <template #footer>
      <div class="flex w-full items-center justify-end">
        <Button size="sm" variant="outline" @click="emit('update:open', false)">
          {{ t('common.close') }}
        </Button>
      </div>
    </template>
  </Dialog>
</template>
