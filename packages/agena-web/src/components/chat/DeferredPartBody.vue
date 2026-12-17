<script setup lang="ts">
import { computed, onBeforeUnmount, provide, ref, watch } from 'vue'
import { afterPaint } from '@/lib/afterPaint'
import { useWorkspacePaneContext, workspacePaneContextKey } from '@/app/workspace/workspacePaneContext'
import PartLoadingIndicator from './PartLoadingIndicator.vue'

const props = defineProps<{ active: boolean; loading?: boolean }>()
const mounted = ref(props.active)
const pane = useWorkspacePaneContext()
if (pane)
  provide(workspacePaneContextKey, {
    ...pane,
    isVisible: computed(() => props.active && pane.isVisible.value),
  })
let cancel: (() => void) | undefined
watch([() => props.active, () => !pane || pane.isVisible.value], ([active, visible]) => {
  cancel?.()
  cancel = undefined
  if (active) {
    if (!visible) return
    // Mount synchronously on the first frame so locally available bodies never
    // flash a loading placeholder or jump in height when expanding.
    mounted.value = true
    return
  }
  // Closing hides the body immediately via v-show and releases heavy
  // editors/terminals after paint; a rapid reopen cancels release and reuses it.
  cancel = afterPaint(() => {
    mounted.value = false
    cancel = undefined
  })
})
onBeforeUnmount(() => cancel?.())
</script>

<template>
  <div v-show="active" :aria-busy="active && Boolean(loading)">
    <PartLoadingIndicator v-if="active && loading" class="min-h-8 py-1" />
    <slot v-else-if="mounted" />
  </div>
</template>
