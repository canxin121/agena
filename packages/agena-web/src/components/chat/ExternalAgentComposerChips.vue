<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import {
  RiBrainAi3Line,
  RiCheckLine,
  RiEqualizerLine,
  RiFlashlightLine,
  RiLoader4Line,
  RiRefreshLine,
  RiSettings3Line,
  RiSpeedUpLine,
  RiStackLine,
} from '@remixicon/vue'

import { PopoverTrigger } from 'radix-vue'

import OptionMenu from '@/components/ui/OptionMenu.vue'
import PopoverSurface from '@/components/ui/PopoverSurface.vue'
import type { OptionMenuGroup, OptionMenuItem } from '@/components/ui/optionMenu.types'
import { sessionApiPath } from '@/lib/acpSession'
import { apiJson } from '@/lib/api'
import { optionOpenEdge } from '@/lib/keyboardNavigation'
import {
  computeQuotaPace,
  fetchExternalAgentQuota,
  formatQuotaResetAbsolute,
  formatQuotaResetRelative,
  formatQuotaWindowLabel,
  isQuotaWindowUntouched,
  pickQuotaSummaryBucket,
  quotaRemainingPercent,
  quotaSeverityTone,
  shouldShowAcpQuotaChip,
  type ExternalAgentQuota,
  type ExternalAgentQuotaBucket,
} from '@/pages/chat/acpQuota'
import {
  canPerformAcpComposerAction,
  groupAcpOptionChoices,
  mergeLiveAcpOptions,
  orderExtraAcpOptions,
  shouldAutoFetchAcpOptions,
  shouldHideAcpComposerOption,
  shouldRefreshAcpOptionsForMenu,
} from '@/pages/chat/acpSessionControls'
import { useToastsStore } from '@/stores/toasts'
import { useUiStore } from '@/stores/ui'
import type { ExternalAgent, ExternalAgentOption, ExternalAgentOptions } from '@/types/chat'

type OptionRow = ExternalAgentOption & { selected: string }

const props = withDefaults(
  defineProps<{
    sessionId: string
    label: string
    agent?: ExternalAgent
    liveOptions?: ExternalAgentOptions
    executionReady?: boolean
    disabled?: boolean
    modelChipTextClass?: string
    modeChipTextClass?: string
    guardOptionChange?: (change: {
      kind: string
      label: string
      fromLabel: string
      toLabel: string
      apply: () => Promise<void>
    }) => Promise<boolean | void>
  }>(),
  {
    executionReady: true,
    disabled: false,
  },
)

const { t } = useI18n()
const ui = useUiStore()
const toasts = useToastsStore()

const options = ref<ExternalAgentOptions>()
const loading = ref(false)
const savingKind = ref('')
const error = ref('')

const openKind = ref<string | null>(null)
const openAt = ref<'selected' | 'first' | 'last'>('selected')
const searchQuery = ref('')
const activeAnchorEl = ref<HTMLElement | null>(null)

const modelTriggerRef = ref<HTMLElement | null>(null)
const thinkingTriggerRef = ref<HTMLElement | null>(null)
const modeTriggerRef = ref<HTMLElement | null>(null)

const quota = ref<ExternalAgentQuota | null>(null)
const quotaLoading = ref(false)
const quotaError = ref('')
const quotaOpen = ref(false)
const quotaDisplayMode = ref<'remaining' | 'used'>('remaining')

let loadController: AbortController | null = null
let requestToken = 0
let autoRefreshedMissingModelSession = ''
let quotaController: AbortController | null = null
let quotaRequestToken = 0

const rows = computed<OptionRow[]>(() => {
  if (!options.value) return []
  const { selection, options: available } = options.value
  const advertised: OptionRow[] = available.map((option) => ({
    ...option,
    selected: selection[option.kind] ?? '',
  }))
  const missing: OptionRow[] = Object.entries(selection).flatMap(([kind, selected]) => {
    if (!selected || advertised.some((option) => option.kind === kind)) return []
    return [
      {
        id: kind,
        kind,
        type: 'select' as const,
        selected,
        name: kind.startsWith('config:') ? kind.slice(7) : kind,
        description: undefined,
        current_value: '',
        choices: [],
      },
    ]
  })
  return [...advertised, ...missing].filter((row) => !shouldHideAcpComposerOption(props.agent, row.kind))
})

const modelRow = computed(() => rows.value.find((row) => row.kind === 'model') ?? null)
const thoughtRow = computed(() => rows.value.find((row) => row.kind === 'thought_level') ?? null)
const modeRow = computed(() => rows.value.find((row) => row.kind === 'mode') ?? null)
const extraRows = computed(() =>
  orderExtraAcpOptions(
    rows.value.filter((row) => row.kind !== 'model' && row.kind !== 'thought_level' && row.kind !== 'mode'),
  ),
)

function isBooleanOption(row: OptionRow): boolean {
  if (row.type === 'boolean') return true
  if (row.choices.length === 2) {
    const values = new Set(row.choices.map((c) => c.value.toLowerCase()))
    return values.has('true') && values.has('false')
  }
  return false
}

function effectiveValue(row: OptionRow): string {
  return row.selected || row.current_value || ''
}

function booleanEffectiveValue(row: OptionRow): boolean {
  return effectiveValue(row).toLowerCase() === 'true'
}

function displayLabelForRow(row: OptionRow): string {
  const value = effectiveValue(row)
  if (!value) return String(t('common.default'))
  return row.choices.find((choice) => choice.value === value)?.name || value
}

const modelDisplayLabel = computed(() => {
  if (modelRow.value) return displayLabelForRow(modelRow.value)
  if (loading.value) return String(t('chat.composer.status.loading'))
  return String(t('chat.composer.picker.modelTitle'))
})

const activeRow = computed<OptionRow | null>(() => {
  if (!openKind.value) return null
  return rows.value.find((row) => row.kind === openKind.value) ?? null
})

const menuTitle = computed(() => {
  if (activeRow.value?.name) return activeRow.value.name
  if (openKind.value === 'model') return String(t('chat.composer.picker.modelTitle'))
  if (openKind.value === 'thought_level') return String(t('chat.composer.picker.thinkingTitle'))
  return String(t('chat.composer.picker.optionsTitle'))
})

const menuSearchable = computed(() => {
  if (openKind.value === 'model') return true
  return (activeRow.value?.choices.length ?? 0) > 6
})

const menuSearchPlaceholder = computed(() => {
  if (openKind.value === 'model') return String(t('chat.composer.picker.searchModels'))
  if (openKind.value === 'thought_level') return String(t('chat.composer.picker.searchThinkingModes'))
  return String(t('chat.composer.picker.searchOptions'))
})

const menuEmptyText = computed(() => {
  if (error.value) return error.value
  if (openKind.value === 'model') return String(t('chat.composer.picker.emptyModels'))
  if (openKind.value === 'thought_level') return String(t('chat.composer.picker.emptyThinkingModes'))
  return String(t('chat.composer.picker.emptyOptions'))
})

const menuHelperText = computed(() => {
  if (error.value) return error.value
  if (activeRow.value?.description) return activeRow.value.description
  return ''
})

const menuGroups = computed<OptionMenuGroup[]>(() => {
  const row = activeRow.value
  if (!row) return []
  const query = searchQuery.value.trim().toLowerCase()
  const activeVal = effectiveValue(row)
  const filteredChoices = row.choices.filter((choice) => {
    if (!query) return true
    return `${choice.name} ${choice.value} ${choice.description || ''} ${choice.group || ''}`
      .toLowerCase()
      .includes(query)
  })
  const toMenuItem = (choice: (typeof row.choices)[number]): OptionMenuItem => ({
    id: `choice:${choice.value}`,
    label: choice.name,
    description: choice.description || (choice.value !== choice.name ? choice.value : undefined),
    checked: choice.value === activeVal,
    keywords: `${choice.name} ${choice.value} ${choice.description || ''} ${choice.group || ''}`,
    monospace: row.kind === 'model',
  })
  const missingItem: OptionMenuItem | null =
    row.selected && !row.choices.some((choice) => choice.value === row.selected)
      ? {
          id: `choice:${row.selected}`,
          label: row.selected,
          checked: true,
          disabled: true,
          monospace: row.kind === 'model',
        }
      : null

  const groups: OptionMenuGroup[] = []
  if (row.selected) {
    const defaultName =
      row.current_value && row.current_value !== row.selected
        ? row.choices.find((choice) => choice.value === row.current_value)?.name || row.current_value
        : ''
    const defaultLabel = String(t('chat.composer.picker.agentSettings'))
    if (!query || `${defaultLabel} ${defaultName} default`.toLowerCase().includes(query)) {
      groups.push({
        id: 'default',
        title: String(t('common.default')),
        items: [
          {
            id: 'reset',
            label: defaultLabel,
            description: defaultName || undefined,
            checked: false,
            keywords: `${defaultLabel} ${defaultName} default`,
          },
        ],
      })
    }
  }

  const choiceBuckets = groupAcpOptionChoices(filteredChoices)
  if (choiceBuckets.length > 1 || choiceBuckets.some((bucket) => bucket.group)) {
    if (missingItem) {
      groups.push({
        id: `options:${row.kind}:selected`,
        title: row.name,
        items: [missingItem],
      })
    }
    for (const [index, bucket] of choiceBuckets.entries()) {
      const bucketItems = bucket.choices.map(toMenuItem)
      if (!bucketItems.length) continue
      groups.push({
        id: `options:${row.kind}:group:${index}`,
        title: bucket.group || row.name,
        subtitle: String(t('chat.composer.picker.availableCount', { count: bucketItems.length })),
        items: bucketItems,
      })
    }
  } else {
    const items = filteredChoices.map(toMenuItem)
    if (missingItem) items.unshift(missingItem)
    if (items.length) {
      groups.push({
        id: `options:${row.kind}`,
        title: row.name,
        subtitle: String(t('chat.composer.picker.availableCount', { count: items.length })),
        items,
      })
    }
  }
  return groups
})

async function load(change?: { kind: string; value: string | null }, opts?: { refresh?: boolean }) {
  const sid = props.sessionId
  if (!sid || props.disabled) return
  if (!change) {
    loadController?.abort()
  }
  const controller = new AbortController()
  if (!change) loadController = controller
  const token = ++requestToken
  loading.value = true
  if (change) savingKind.value = change.kind
  error.value = ''
  try {
    const body = change ? { change } : opts?.refresh ? { refresh: true } : {}
    const next = await apiJson<ExternalAgentOptions>(`${sessionApiPath(sid)}/agent-options`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(body),
      signal: controller.signal,
    })
    if (controller.signal.aborted || props.sessionId !== sid) return
    if (token === requestToken || change) {
      options.value = mergeLiveAcpOptions(options.value, next)
    }
  } catch (reason) {
    if (controller.signal.aborted || props.sessionId !== sid) return
    const message = reason instanceof Error ? reason.message : String(reason)
    error.value = message
    if (change) {
      toasts.push('error', message)
    }
  } finally {
    if (!change && loadController === controller) loadController = null
    if (token === requestToken) {
      loading.value = false
      savingKind.value = ''
    }
  }
}

function closeMenu() {
  openKind.value = null
  searchQuery.value = ''
}

function setMenuOpen(next: boolean) {
  if (!next) closeMenu()
}

function anchorForKind(kind: string, event?: Event): HTMLElement | null {
  if (kind === 'model') return modelTriggerRef.value
  if (kind === 'thought_level') return thinkingTriggerRef.value
  if (kind === 'mode') return modeTriggerRef.value
  return event?.currentTarget instanceof HTMLElement ? event.currentTarget : null
}

function toggleOptionMenu(kind: string, event?: Event) {
  if (!canPerformAcpComposerAction(props.disabled, 'option_change')) return
  quotaOpen.value = false
  if (openKind.value === kind) {
    closeMenu()
    return
  }
  openAt.value = 'selected'
  searchQuery.value = ''
  activeAnchorEl.value = anchorForKind(kind, event)
  openKind.value = kind
  const menuLoad = shouldRefreshAcpOptionsForMenu(options.value, kind)
  if (menuLoad.load) {
    void load(undefined, { refresh: menuLoad.refresh })
  }
}

function handleChipKeydown(kind: string, event: KeyboardEvent) {
  if (!canPerformAcpComposerAction(props.disabled, 'option_change')) return
  const edge = optionOpenEdge(event)
  if (!edge) return
  event.preventDefault()
  event.stopPropagation()
  openAt.value = edge
  searchQuery.value = ''
  activeAnchorEl.value = anchorForKind(kind, event)
  openKind.value = kind
  const menuLoad = shouldRefreshAcpOptionsForMenu(options.value, kind)
  if (menuLoad.load) {
    void load(undefined, { refresh: menuLoad.refresh })
  }
}

function applyGuardedOptionChange(row: OptionRow | null, kind: string, nextValue: string | null) {
  if (!canPerformAcpComposerAction(props.disabled, 'option_change')) return
  const fromValue = row ? effectiveValue(row) : ''
  const targetValue = nextValue ?? ''
  if (nextValue !== null && targetValue === fromValue) return
  if (nextValue === null && !row?.selected) return
  const fromLabel = row ? displayLabelForRow(row) : String(t('common.default'))
  const toLabel =
    nextValue === null
      ? String(t('chat.composer.picker.agentSettings'))
      : row?.choices.find((choice) => choice.value === nextValue)?.name || nextValue
  const apply = () => load({ kind, value: nextValue })
  if (props.guardOptionChange) {
    void props.guardOptionChange({
      kind,
      label: row?.name || kind,
      fromLabel,
      toLabel,
      apply,
    })
    return
  }
  void apply()
}

function handleMenuSelect(item: OptionMenuItem) {
  if (!canPerformAcpComposerAction(props.disabled, 'option_change')) return
  const kind = openKind.value
  if (!kind) return
  const row = activeRow.value
  closeMenu()
  if (item.id === 'reset') {
    applyGuardedOptionChange(row, kind, null)
    return
  }
  if (item.id.startsWith('choice:')) {
    const value = item.id.slice('choice:'.length)
    applyGuardedOptionChange(row, kind, value)
  }
}

function toggleBooleanOption(row: OptionRow) {
  if (!canPerformAcpComposerAction(props.disabled, 'option_change') || loading.value) return
  const next = !booleanEffectiveValue(row)
  applyGuardedOptionChange(row, row.kind, next ? 'true' : 'false')
}

watch(
  () => props.disabled,
  (isDisabled) => {
    if (isDisabled) {
      closeMenu()
      loadController?.abort()
      loadController = null
    }
  },
)

watch(
  () => props.liveOptions,
  (live) => {
    if (live) {
      options.value = mergeLiveAcpOptions(options.value, live)
      const autoFetch = shouldAutoFetchAcpOptions({
        sessionId: props.sessionId,
        executionReady: props.executionReady,
        disabled: props.disabled,
        options: options.value,
        liveOptions: live,
        agent: props.agent,
        autoRefreshedSession: autoRefreshedMissingModelSession,
      })
      if (autoFetch.load && autoFetch.refresh && props.sessionId) {
        autoRefreshedMissingModelSession = props.sessionId
        void load(undefined, { refresh: true })
      }
    }
  },
  { immediate: true },
)

watch(
  () => [props.sessionId, props.executionReady, props.disabled] as const,
  ([sid, ready, isDisabled], prev) => {
    if (sid !== prev?.[0]) {
      closeMenu()
      error.value = ''
      autoRefreshedMissingModelSession = ''
      options.value = props.liveOptions
    }
    const autoFetch = shouldAutoFetchAcpOptions({
      sessionId: sid,
      executionReady: ready,
      disabled: isDisabled,
      options: options.value,
      liveOptions: props.liveOptions,
      agent: props.agent,
      autoRefreshedSession: autoRefreshedMissingModelSession,
    })
    if (autoFetch.load) {
      if (autoFetch.refresh && sid) {
        autoRefreshedMissingModelSession = sid
      }
      void load(undefined, autoFetch.refresh ? { refresh: true } : undefined)
    }
  },
  { immediate: true },
)

const showQuotaChip = computed(() => shouldShowAcpQuotaChip(props.agent))
const quotaSummary = computed(() => pickQuotaSummaryBucket(quota.value, modelDisplayLabel.value))
const quotaToneClass = computed(() => {
  if (!quotaSummary.value) return ''
  if (quotaSummary.value.tone === 'critical') return 'text-destructive'
  if (quotaSummary.value.tone === 'warn') return 'text-amber-500'
  return ''
})

function quotaBarFillClass(remainingFraction: number): string {
  const tone = quotaSeverityTone(remainingFraction)
  if (tone === 'critical') return 'bg-destructive'
  if (tone === 'warn') return 'bg-amber-500'
  return 'bg-primary'
}

async function loadQuota(refresh = false) {
  if (!props.agent || !shouldShowAcpQuotaChip(props.agent)) return
  quotaController?.abort()
  const controller = new AbortController()
  quotaController = controller
  const token = ++quotaRequestToken
  quotaLoading.value = true
  quotaError.value = ''
  try {
    const result = await fetchExternalAgentQuota(props.agent, {
      refresh,
      signal: controller.signal,
    })
    if (token !== quotaRequestToken) return
    quota.value = result
  } catch (err) {
    if (token !== quotaRequestToken || controller.signal.aborted) return
    quotaError.value = err instanceof Error ? err.message : String(err)
  } finally {
    if (token === quotaRequestToken) {
      quotaLoading.value = false
    }
  }
}

function closeQuotaPopover() {
  quotaOpen.value = false
}

function handleQuotaOpenChange(open: boolean) {
  if (props.disabled) {
    quotaOpen.value = false
    return
  }
  if (open) {
    closeMenu()
  }
  quotaOpen.value = open
  if (open && !quota.value && !quotaLoading.value) {
    void loadQuota(false)
  }
}

function quotaDisplayedPercent(remainingFraction: number): number {
  const remaining = quotaRemainingPercent(remainingFraction)
  return quotaDisplayMode.value === 'used' ? 100 - remaining : remaining
}

function quotaPaceBadge(bucket: ExternalAgentQuotaBucket): { label: string; className: string; title: string } | null {
  const pace = computeQuotaPace(bucket)
  if (!pace) return null
  if (pace.status === 'ahead') {
    return {
      label: 'Ahead',
      className: 'bg-amber-500/15 text-amber-600 dark:text-amber-400',
      title: `${pace.usedPercent}% used · ${pace.elapsedPercent}% of window elapsed`,
    }
  }
  if (pace.status === 'under') {
    return {
      label: 'Under',
      className: 'bg-emerald-500/15 text-emerald-600 dark:text-emerald-400',
      title: `${pace.usedPercent}% used · ${pace.elapsedPercent}% of window elapsed`,
    }
  }
  return {
    label: 'On pace',
    className: 'bg-secondary text-muted-foreground',
    title: `${pace.usedPercent}% used · ${pace.elapsedPercent}% of window elapsed`,
  }
}

watch(
  () => [props.agent, props.executionReady, props.disabled] as const,
  ([agent, ready, isDisabled], prev) => {
    if (agent !== prev?.[0]) {
      closeQuotaPopover()
      quota.value = null
      quotaError.value = ''
    }
    if (isDisabled) {
      closeQuotaPopover()
      quotaController?.abort()
      quotaController = null
      return
    }
    if (agent && shouldShowAcpQuotaChip(agent) && ready && !quota.value && !quotaLoading.value) {
      void loadQuota(false)
    }
  },
  { immediate: true },
)

onBeforeUnmount(() => {
  loadController?.abort()
  loadController = null
  quotaController?.abort()
  quotaController = null
})
</script>

<template>
  <span class="inline-flex items-center gap-1 whitespace-nowrap">
    <!-- Model chip (matches Agena Chat model chip) -->
    <button
      ref="modelTriggerRef"
      type="button"
      data-oc-keyboard-tap="blur"
      class="pointer-events-auto flex min-h-7 touch-manipulation items-center gap-1 rounded px-1 py-0.5 text-muted-foreground"
      :class="[
        disabled
          ? 'cursor-not-allowed opacity-50'
          : 'hover:bg-secondary/50 hover:text-foreground',
        !disabled && openKind === 'model' ? 'bg-secondary/60 text-foreground' : '',
      ]"
      :disabled="disabled"
      :title="modelRow ? `${modelRow.name}: ${modelDisplayLabel}` : t('chat.composer.picker.modelTitle')"
      :aria-label="t('chat.composer.picker.modelTitle')"
      aria-haspopup="dialog"
      :aria-expanded="!disabled && openKind === 'model'"
      @mousedown.prevent
      @click.stop="toggleOptionMenu('model', $event)"
      @keydown="handleChipKeydown('model', $event)"
    >
      <RiLoader4Line v-if="savingKind === 'model' || (loading && !modelRow)" class="h-3 w-3 shrink-0 animate-spin" />
      <RiStackLine v-else class="h-3 w-3 shrink-0" />
      <span :class="modelChipTextClass || 'max-w-52 truncate font-mono text-[11px] font-medium'">
        {{ modelDisplayLabel }}
      </span>
    </button>

    <!-- Thinking level chip (matches Agena Chat thinking chip) -->
    <template v-if="thoughtRow">
      <span class="text-muted-foreground/50">|</span>
      <button
        ref="thinkingTriggerRef"
        type="button"
        data-oc-keyboard-tap="blur"
        class="pointer-events-auto flex min-h-7 touch-manipulation items-center gap-1 rounded px-1 py-0.5 text-muted-foreground"
        :class="[
          disabled
            ? 'cursor-not-allowed opacity-50'
            : 'hover:bg-secondary/50 hover:text-foreground',
          !disabled && openKind === 'thought_level' ? 'bg-secondary/60 text-foreground' : '',
        ]"
        :disabled="disabled"
        :title="`${thoughtRow.name}: ${displayLabelForRow(thoughtRow)}`"
        :aria-label="thoughtRow.name || t('chat.composer.picker.thinkingTitle')"
        aria-haspopup="dialog"
        :aria-expanded="!disabled && openKind === 'thought_level'"
        @mousedown.prevent
        @click.stop="toggleOptionMenu('thought_level', $event)"
        @keydown="handleChipKeydown('thought_level', $event)"
      >
        <RiLoader4Line v-if="savingKind === 'thought_level'" class="h-3 w-3 shrink-0 animate-spin" />
        <RiBrainAi3Line v-else class="h-3 w-3 shrink-0" />
        <span :class="modeChipTextClass || 'max-w-32 truncate font-mono text-[11px] font-medium'">
          {{ displayLabelForRow(thoughtRow) }}
        </span>
      </button>
    </template>

    <!-- Mode chip (matches Agena Chat mode/speed chip) -->
    <template v-if="modeRow">
      <span class="text-muted-foreground/50">|</span>
      <button
        ref="modeTriggerRef"
        type="button"
        data-oc-keyboard-tap="blur"
        class="pointer-events-auto flex min-h-7 touch-manipulation items-center gap-1 rounded px-1 py-0.5 text-muted-foreground"
        :class="[
          disabled
            ? 'cursor-not-allowed opacity-50'
            : 'hover:bg-secondary/50 hover:text-foreground',
          !disabled && openKind === 'mode' ? 'bg-secondary/60 text-foreground' : '',
        ]"
        :disabled="disabled"
        :title="`${modeRow.name}: ${displayLabelForRow(modeRow)}`"
        :aria-label="modeRow.name"
        aria-haspopup="dialog"
        :aria-expanded="!disabled && openKind === 'mode'"
        @mousedown.prevent
        @click.stop="toggleOptionMenu('mode', $event)"
        @keydown="handleChipKeydown('mode', $event)"
      >
        <RiLoader4Line v-if="savingKind === 'mode'" class="h-3 w-3 shrink-0 animate-spin" />
        <RiEqualizerLine v-else class="h-3 w-3 shrink-0" />
        <span :class="modeChipTextClass || 'max-w-32 truncate font-mono text-[11px] font-medium'">
          {{ displayLabelForRow(modeRow) }}
        </span>
      </button>
    </template>

    <!-- Extra agent-specific config options (only rendered if advertised beyond model/thought_level/mode) -->
    <template v-for="row in extraRows" :key="row.kind">
      <span class="text-muted-foreground/50">|</span>
      <button
        v-if="isBooleanOption(row)"
        type="button"
        data-oc-keyboard-tap="blur"
        class="pointer-events-auto flex min-h-7 touch-manipulation items-center gap-1 rounded px-1 py-0.5"
        :class="[
          disabled
            ? 'cursor-not-allowed text-muted-foreground opacity-50'
            : booleanEffectiveValue(row)
              ? 'text-foreground hover:bg-secondary/50'
              : 'text-muted-foreground hover:bg-secondary/50 hover:text-foreground',
        ]"
        :title="row.description || row.name"
        :aria-label="row.name"
        :aria-pressed="booleanEffectiveValue(row)"
        :disabled="disabled || loading"
        @mousedown.prevent
        @click.stop="toggleBooleanOption(row)"
      >
        <RiLoader4Line v-if="savingKind === row.kind" class="h-3 w-3 shrink-0 animate-spin" />
        <RiCheckLine v-else-if="booleanEffectiveValue(row)" class="h-3 w-3 shrink-0 text-primary" />
        <RiFlashlightLine v-else-if="row.category === 'speed'" class="h-3 w-3 shrink-0" />
        <RiSettings3Line v-else class="h-3 w-3 shrink-0" />
        <span :class="modeChipTextClass || 'max-w-32 truncate font-mono text-[11px] font-medium'">
          {{ row.name }}
        </span>
      </button>

      <button
        v-else
        type="button"
        data-oc-keyboard-tap="blur"
        class="pointer-events-auto flex min-h-7 touch-manipulation items-center gap-1 rounded px-1 py-0.5 text-muted-foreground"
        :class="[
          disabled
            ? 'cursor-not-allowed opacity-50'
            : 'hover:bg-secondary/50 hover:text-foreground',
          !disabled && openKind === row.kind ? 'bg-secondary/60 text-foreground' : '',
        ]"
        :disabled="disabled"
        :title="`${row.name}: ${displayLabelForRow(row)}`"
        :aria-label="row.name"
        aria-haspopup="dialog"
        :aria-expanded="!disabled && openKind === row.kind"
        @mousedown.prevent
        @click.stop="toggleOptionMenu(row.kind, $event)"
        @keydown="handleChipKeydown(row.kind, $event)"
      >
        <RiLoader4Line v-if="savingKind === row.kind" class="h-3 w-3 shrink-0 animate-spin" />
        <RiFlashlightLine v-else-if="row.category === 'speed'" class="h-3 w-3 shrink-0" />
        <RiSettings3Line v-else class="h-3 w-3 shrink-0" />
        <span :class="modeChipTextClass || 'max-w-32 truncate font-mono text-[11px] font-medium'">
          {{ displayLabelForRow(row) }}
        </span>
      </button>
    </template>

    <!-- Antigravity live quota chip & portalled popover -->
    <template v-if="showQuotaChip">
      <span class="text-muted-foreground/50">|</span>
      <PopoverSurface
        :open="!disabled && quotaOpen"
        side="top"
        align="end"
        :side-offset="8"
        :collision-padding="10"
        sticky="always"
        class="flex w-[min(92vw,22rem)] flex-col gap-2.5 overflow-hidden p-3 text-popover-foreground"
        :aria-label="t('settings.tabs.usage')"
        data-transcript-chrome="true"
        @update:open="handleQuotaOpenChange"
      >
        <template #trigger>
          <PopoverTrigger as-child>
            <button
              type="button"
              data-oc-keyboard-tap="blur"
              class="pointer-events-auto flex min-h-7 shrink-0 touch-manipulation items-center gap-1 rounded px-1 py-0.5 text-muted-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
              :class="[
                disabled
                  ? 'cursor-not-allowed opacity-50'
                  : 'hover:bg-secondary/50 hover:text-foreground',
                !disabled && quotaOpen ? 'bg-secondary/60 text-foreground' : '',
                quotaToneClass,
              ]"
              :disabled="disabled"
              :title="
                quotaSummary
                  ? `${quotaSummary.groupName} (${formatQuotaWindowLabel(quotaSummary.bucket.window)}): ${quotaSummary.percent}%`
                  : t('settings.tabs.usage')
              "
              :aria-label="t('settings.tabs.usage')"
              @mousedown.prevent
            >
              <RiLoader4Line v-if="quotaLoading && !quotaSummary" class="h-3 w-3 shrink-0 animate-spin" />
              <RiSpeedUpLine v-else class="h-3 w-3 shrink-0" />
              <span class="font-mono text-[11px] font-medium">
                {{ quotaSummary ? `${quotaSummary.percent}%` : t('settings.tabs.usage') }}
              </span>
            </button>
          </PopoverTrigger>
        </template>

        <div class="flex items-start justify-between gap-2">
          <div class="min-w-0">
            <div class="truncate text-xs font-semibold text-foreground">
              {{ label }} · {{ t('settings.tabs.usage') }}
            </div>
            <div
              v-if="quota?.account_email"
              class="truncate font-mono text-[10px] text-muted-foreground"
              :title="quota.account_email"
            >
              {{ quota.account_email }}
            </div>
          </div>
          <div class="flex shrink-0 items-center gap-1">
            <button
              v-if="quota && quota.groups.length > 0"
              type="button"
              class="rounded border border-border/70 px-1.5 py-0.5 font-mono text-[10px] text-muted-foreground hover:bg-secondary/60 hover:text-foreground"
              @click="quotaDisplayMode = quotaDisplayMode === 'remaining' ? 'used' : 'remaining'"
            >
              {{ quotaDisplayMode === 'remaining' ? 'Rem' : 'Used' }}
            </button>
            <button
              type="button"
              class="inline-flex h-6 w-6 items-center justify-center rounded text-muted-foreground hover:bg-secondary/60 hover:text-foreground disabled:opacity-50"
              :title="t('common.refresh')"
              :aria-label="t('common.refresh')"
              :disabled="quotaLoading"
              @click="loadQuota(true)"
            >
              <RiRefreshLine class="h-3.5 w-3.5" :class="{ 'animate-spin': quotaLoading }" />
            </button>
          </div>
        </div>

        <div v-if="quotaError" class="space-y-2 text-xs text-muted-foreground">
          <p class="break-words text-destructive">{{ quotaError }}</p>
          <button
            type="button"
            class="rounded border border-border px-2 py-1 text-[11px] font-medium text-foreground hover:bg-secondary/60"
            @click="loadQuota(true)"
          >
            {{ t('common.retry') }}
          </button>
        </div>

        <div v-else-if="quotaLoading && !quota" class="flex items-center gap-1.5 py-2 text-xs text-muted-foreground">
          <RiLoader4Line class="h-3.5 w-3.5 animate-spin" />
          <span>{{ t('common.loading') }}</span>
        </div>

        <div v-else-if="quota && quota.groups.length > 0" class="max-h-[min(60dvh,28rem)] space-y-3 overflow-y-auto pr-0.5">
          <div v-for="group in quota.groups" :key="group.name" class="space-y-1.5">
            <div class="space-y-0.5">
              <div class="truncate text-[11px] font-semibold text-foreground" :title="group.name">
                {{ group.name }}
              </div>
              <p
                v-if="group.description"
                class="text-[10px] leading-snug text-muted-foreground"
              >
                {{ group.description }}
              </p>
            </div>
            <div v-for="bucket in group.buckets" :key="bucket.id" class="space-y-1">
              <div class="flex items-center justify-between gap-2 text-[11px] text-muted-foreground">
                <span class="flex items-center gap-1.5">
                  <span class="font-mono font-medium text-foreground/90">
                    {{ formatQuotaWindowLabel(bucket.window) }}
                  </span>
                  <span
                    v-if="quotaPaceBadge(bucket)"
                    class="rounded px-1 py-0.5 text-[9px] font-medium leading-none"
                    :class="quotaPaceBadge(bucket)!.className"
                    :title="quotaPaceBadge(bucket)!.title"
                  >
                    {{ quotaPaceBadge(bucket)!.label }}
                  </span>
                </span>
                <span class="flex items-center gap-1.5 font-mono tabular-nums">
                  <span
                    v-if="isQuotaWindowUntouched(bucket)"
                    class="text-[10px] opacity-75"
                  >
                    Not started
                  </span>
                  <span
                    v-else-if="formatQuotaResetRelative(bucket.reset_time)"
                    class="text-[10px] opacity-80"
                    :title="formatQuotaResetAbsolute(bucket.reset_time) || bucket.description"
                  >
                    {{ formatQuotaResetRelative(bucket.reset_time) }}
                  </span>
                  <span class="font-medium text-foreground">
                    {{ quotaDisplayedPercent(bucket.remaining_fraction) }}%
                  </span>
                </span>
              </div>
              <div
                class="h-1.5 w-full overflow-hidden rounded-full bg-secondary"
                :title="bucket.description || bucket.name"
              >
                <div
                  class="h-full rounded-full transition-all"
                  :class="quotaBarFillClass(bucket.remaining_fraction)"
                  :style="{ width: `${quotaDisplayedPercent(bucket.remaining_fraction)}%` }"
                />
              </div>
            </div>
          </div>
          <p
            v-if="quota.description"
            class="border-t border-border/50 pt-2 text-[10px] leading-snug text-muted-foreground"
          >
            {{ quota.description }}
          </p>
        </div>
      </PopoverSurface>
    </template>

    <!-- Single-level direct OptionMenu matching Agena Chat composer picker -->
    <OptionMenu
      :open="!disabled && Boolean(openKind)"
      :open-at="openAt"
      :close-on-select="true"
      :query="searchQuery"
      :groups="menuGroups"
      :title="menuTitle"
      :mobile-title="menuTitle"
      :searchable="menuSearchable"
      :search-placeholder="menuSearchPlaceholder"
      :empty-text="menuEmptyText"
      :helper-text="menuHelperText"
      :loading="loading && !activeRow"
      :refreshable="true"
      :on-refresh="() => load(undefined, { refresh: true })"
      :is-compact-touch="ui.isCompactTouch"
      :desktop-fixed="true"
      :desktop-anchor-el="activeAnchorEl"
      :desktop-gap-px="10"
      :desktop-viewport-margin-px="8"
      desktop-placement="top-start"
      desktop-class="w-[min(420px,calc(100vw-1rem))]"
      filter-mode="external"
      @update:open="setMenuOpen"
      @update:query="(v) => (searchQuery = v)"
      @select="handleMenuSelect"
    />
  </span>
</template>
