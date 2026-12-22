<script setup lang="ts">
// The composer's context chip opens this panel: the live context window state
// the chip already shows, plus the conversation's recorded token and cost
// totals from the server's cost projection.
import { computed, ref, watch } from 'vue'
import { RiAlertLine, RiLoader4Line, RiPieChartLine } from '@remixicon/vue'

import SessionChip from './SessionChip.vue'
import Button from '@/components/ui/Button.vue'
import { sessionApiPath } from '@/lib/acpSession'
import { apiJson } from '@/lib/api'
import { settingsText as st } from '@/i18n/settingsText'
import { formatUsageCount, formatUsagePercent } from '@/lib/usageFormatting'
import { formatDurationMs, formatTokenRate, requestPerformanceMetrics } from '@/lib/usagePerformance'
import type { RequestPerformance } from '@/types/usage'

type ContextUsageView = {
  tokensValue?: number | null
  tokensLabel: string
  limitValue?: number | null
  remainingTokens?: number | null
  percentUsed: number | null
  percentLabel?: string
  capacityLabel?: string
  contextWindowTokens?: number | null
  reservedTokens?: number | null
  autoCompactionEnabled?: boolean | null
  autoCompactionThresholdTokens?: number | null
  autoCompactionThresholdPercent?: number | null
  compactionCount?: number | null
  lastCacheReadTokens?: number | null
  lastCacheInputTokens?: number | null
  lastCacheHitRate?: number | null
  previousCacheReadTokens?: number | null
  cacheReuseDropTokens?: number | null
  lastPerformance?: RequestPerformance | null
}

type ModelCostBreakdown = {
  provider_id?: string
  model_id: string
  requests?: number
  input_tokens?: number
  output_tokens?: number
  reasoning_tokens?: number
  cache_read_tokens?: number
  cache_write_tokens?: number
  cache_input_tokens?: number
  cache_hit_rate?: number
  total_tokens?: number
  total_cost_usd?: number
}

type CostSummary = {
  requests?: number
  input_tokens?: number
  output_tokens?: number
  reasoning_tokens?: number
  cache_read_tokens?: number
  cache_write_tokens?: number
  cache_input_tokens?: number
  cache_hit_rate?: number
  other_tokens?: number
  total_tokens?: number
  total_cost_usd?: number
  by_model?: ModelCostBreakdown[]
  external_agent_cost?: {
    amount: number
    currency: string
  } | null
}

const props = defineProps<{
  sessionId: string
  usage: ContextUsageView
  open: boolean
  busy?: boolean
  contextOnly?: boolean
  canCompact?: boolean
  compacting?: boolean
}>()
const emit = defineEmits<{
  (event: 'update:open', value: boolean): void
  (event: 'compact'): void
}>()

const cacheReuseDropTokens = computed(() => {
  const drop = Number(props.usage.cacheReuseDropTokens)
  return Number.isFinite(drop) && drop > 0 ? drop : null
})

const chipHint = computed(() => {
  const base = props.usage.capacityLabel || st('Context usage')
  if (cacheReuseDropTokens.value) {
    return `${base} · ${st('Likely cache drop (-{drop} cached)', { drop: formatUsageCount(cacheReuseDropTokens.value) })}`
  }
  return base
})

const percentDisplay = computed(() =>
  props.usage.percentLabel || (props.usage.percentUsed !== null ? `${props.usage.percentUsed}%` : ''),
)

const chipLabel = computed(() =>
  percentDisplay.value || props.usage.tokensLabel,
)

const autoCompactionMarkerPercent = computed(() => {
  const pct = props.usage.autoCompactionThresholdPercent
  if (typeof pct !== 'number' || !Number.isFinite(pct) || pct <= 0 || pct >= 100) return null
  if (props.usage.autoCompactionEnabled === false) return null
  return pct
})

const contextDetailRows = computed(() => {
  const usage = props.usage
  const items: { key: string; label: string; value: string; hint?: string }[] = []

  const windowTokens = usage.contextWindowTokens ?? usage.limitValue ?? null
  if (typeof windowTokens === 'number' && Number.isFinite(windowTokens) && windowTokens > 0) {
    items.push({
      key: 'window',
      label: st('Context window'),
      value: formatUsageCount(windowTokens),
      hint:
        usage.remainingTokens != null && usage.remainingTokens >= 0
          ? `${formatUsageCount(usage.remainingTokens)} / ${formatUsageCount(windowTokens)}`
          : undefined,
    })
  }

  if (
    usage.autoCompactionEnabled !== null &&
    usage.autoCompactionEnabled !== undefined
  ) {
    if (usage.autoCompactionEnabled) {
      const parts: string[] = [st('Enabled')]
      if (usage.autoCompactionThresholdTokens && usage.autoCompactionThresholdPercent) {
        parts.push(
          `${formatUsageCount(usage.autoCompactionThresholdTokens)} (${usage.autoCompactionThresholdPercent}%)`,
        )
      } else if (usage.autoCompactionThresholdPercent) {
        parts.push(`${usage.autoCompactionThresholdPercent}%`)
      } else if (usage.autoCompactionThresholdTokens) {
        parts.push(formatUsageCount(usage.autoCompactionThresholdTokens))
      }
      items.push({
        key: 'auto-compaction',
        label: st('Auto-compaction'),
        value: parts.join(' · '),
      })
    } else {
      items.push({
        key: 'auto-compaction',
        label: st('Auto-compaction'),
        value: st('Disabled'),
      })
    }
  } else if (usage.autoCompactionThresholdPercent || usage.autoCompactionThresholdTokens) {
    const val =
      usage.autoCompactionThresholdTokens && usage.autoCompactionThresholdPercent
        ? `${formatUsageCount(usage.autoCompactionThresholdTokens)} (${usage.autoCompactionThresholdPercent}%)`
        : usage.autoCompactionThresholdPercent
          ? `${usage.autoCompactionThresholdPercent}%`
          : formatUsageCount(usage.autoCompactionThresholdTokens)
    items.push({
      key: 'auto-compaction',
      label: st('Auto-compaction'),
      value: val,
    })
  }

  if (typeof usage.reservedTokens === 'number' && Number.isFinite(usage.reservedTokens) && usage.reservedTokens > 0) {
    items.push({
      key: 'reserved',
      label: st('Reserved headroom (tokens)'),
      value: formatUsageCount(usage.reservedTokens),
    })
  }

  if (typeof usage.compactionCount === 'number' && Number.isFinite(usage.compactionCount) && usage.compactionCount > 0) {
    items.push({
      key: 'compactions',
      label: st('Context compaction'),
      value: `×${formatUsageCount(usage.compactionCount)}`,
    })
  }

  return items
})

const summary = ref<CostSummary | null>(null)
const loading = ref(false)
const error = ref('')
let generation = 0

function finite(value: unknown): number {
  const number = Number(value)
  return Number.isFinite(number) && number >= 0 ? number : 0
}

// Keep the last request's cache measurements beside the live context state;
// the separate conversation grid contains the cumulative measurements.
const liveCacheRows = computed(() => {
  const usage = props.usage
  if (usage.lastCacheHitRate == null && usage.lastCacheReadTokens == null) return []
  return [
    { key: 'live-hit', label: st('Last request cache hit'), value: formatUsagePercent(usage.lastCacheHitRate) },
    {
      key: 'live-read',
      label: st('Last request cache read'),
      value: usage.lastCacheReadTokens == null ? '—' : formatUsageCount(usage.lastCacheReadTokens),
    },
  ]
})

const performanceRows = computed(() => {
  const metrics = requestPerformanceMetrics(props.usage.lastPerformance)
  return [
    {
      key: 'generation',
      label: st('Generation speed'),
      value: formatTokenRate(metrics.tokensPerSecond),
      hint: st('Output and reasoning tokens divided by the time between the first and last output chunks.'),
    },
    {
      key: 'ttft',
      label: st('First output latency'),
      value: formatDurationMs(metrics.ttftMs),
      hint: st('Time to the first non-empty text, reasoning, or tool-call output.'),
    },
    {
      key: 'duration',
      label: st('Request duration'),
      value: formatDurationMs(metrics.durationMs),
      hint: st('Time from sending the model request to its completion.'),
    },
    {
      key: 'throughput',
      label: st('End-to-end speed'),
      value: formatTokenRate(metrics.endToEndTokensPerSecond),
      hint: st('Output and reasoning tokens divided by the complete model request duration.'),
    },
    {
      key: 'generation-duration',
      label: st('Generation duration'),
      value: formatDurationMs(metrics.generationMs),
      hint: st('Time between the first and last output chunks, excluding trailing usage delivery.'),
    },
  ]
})

const rows = computed(() => {
  const value = summary.value
  if (!value) return []
  const input = finite(value.input_tokens)
  const output = finite(value.output_tokens)
  const reasoning = finite(value.reasoning_tokens)
  const cacheRead = finite(value.cache_read_tokens)
  const cacheWrite = finite(value.cache_write_tokens)
  const other = finite(value.other_tokens)
  const total = finite(value.total_tokens) || input + output + reasoning + cacheRead + cacheWrite + other
  return [
    { key: 'input', label: st('Uncached input tokens'), value: formatUsageCount(input) },
    { key: 'output', label: st('Output tokens'), value: formatUsageCount(output) },
    { key: 'reasoning', label: st('Reasoning tokens'), value: formatUsageCount(reasoning) },
    { key: 'cache-read', label: st('Cache read tokens'), value: formatUsageCount(cacheRead) },
    { key: 'cache-write', label: st('Cache write tokens'), value: formatUsageCount(cacheWrite) },
    ...(other > 0 ? [{ key: 'other', label: st('Other tokens'), value: formatUsageCount(other) }] : []),
    {
      key: 'cache-hit',
      label: st('Conversation cache hit'),
      value: formatUsagePercent(value.cache_input_tokens ? value.cache_hit_rate : null),
    },
    { key: 'requests', label: st('Requests'), value: formatUsageCount(value.requests) },
    { key: 'cacheable', label: st('Cacheable input'), value: formatUsageCount(value.cache_input_tokens) },
    { key: 'total', label: st('Total tokens'), value: formatUsageCount(total) },
  ]
})

const modelBreakdownRows = computed(() => {
  const models = summary.value?.by_model
  if (!Array.isArray(models) || models.length === 0) return []
  return models
    .map((item) => {
      const total = finite(item.total_tokens)
      return {
        key: `${item.provider_id || ''}:${item.model_id}`,
        modelId: item.model_id,
        requests: finite(item.requests),
        totalLabel: formatUsageCount(total),
        cacheHitLabel: item.cache_input_tokens ? formatUsagePercent(item.cache_hit_rate) : '',
      }
    })
    .filter((item) => item.modelId)
})

const costLabel = computed(() => {
  const total = summary.value?.total_cost_usd
  if (typeof total === 'number' && Number.isFinite(total) && total > 0) {
    return new Intl.NumberFormat(undefined, {
      style: 'currency',
      currency: 'USD',
      minimumFractionDigits: 2,
      maximumFractionDigits: 6,
    }).format(total)
  }
  const external = summary.value?.external_agent_cost
  if (external && typeof external.amount === 'number' && Number.isFinite(external.amount)) {
    return `${external.amount} ${external.currency}`
  }
  if (typeof total === 'number' && Number.isFinite(total)) {
    return new Intl.NumberFormat(undefined, {
      style: 'currency',
      currency: 'USD',
      minimumFractionDigits: 2,
      maximumFractionDigits: 6,
    }).format(total)
  }
  return ''
})

async function load() {
  if (props.contextOnly) return
  const sid = String(props.sessionId || '').trim()
  if (!sid) return
  const request = ++generation
  loading.value = true
  error.value = ''
  try {
    const value = await apiJson<CostSummary>(`${sessionApiPath(sid)}/cost`)
    if (request !== generation) return
    summary.value = value && typeof value === 'object' ? value : null
  } catch (reason) {
    if (request !== generation) return
    error.value = reason instanceof Error ? reason.message : String(reason)
  } finally {
    if (request === generation) loading.value = false
  }
}

// Refresh each time the panel opens so the totals match the conversation now,
// not whatever they were the first time the user looked.
watch(
  () => props.open,
  (open) => {
    if (open) void load()
  },
  { immediate: true },
)
watch(
  () => props.sessionId,
  () => {
    generation += 1
    summary.value = null
    loading.value = false
    error.value = ''
    if (props.open) void load()
  },
)
watch(
  () => props.busy,
  (busy, wasBusy) => {
    if (wasBusy && !busy && props.open) void load()
  },
)
</script>

<template>
  <SessionChip
    :title="$st('Context usage')"
    :label="chipLabel"
    :hint="chipHint"
    :open="open"
    :busy="busy || loading || compacting"
    panel-class="w-[min(92vw,34rem)]"
    @update:open="emit('update:open', $event)"
  >
    <template #icon>
      <span class="relative inline-flex items-center">
        <RiPieChartLine class="h-3 w-3" />
        <span
          v-if="cacheReuseDropTokens"
          class="absolute -right-0.5 -top-0.5 h-1.5 w-1.5 rounded-full bg-amber-500"
          aria-hidden="true"
        />
      </span>
    </template>
    <template v-if="canCompact" #actions>
      <Button
        size="sm"
        variant="outline"
        class="h-6 px-2 text-[11px]"
        :disabled="busy || compacting"
        @click="() => { emit('update:open', false); emit('compact') }"
      >
        <RiLoader4Line v-if="compacting" class="mr-1 h-3 w-3 animate-spin" />
        {{ $st('Compact now') }}
      </Button>
    </template>
    <div class="context-usage-panel space-y-2.5 text-xs">
      <div class="space-y-2">
        <div
          v-if="cacheReuseDropTokens"
          role="status"
          class="flex items-start gap-2 rounded-lg border border-amber-500/35 bg-amber-500/10 px-2.5 py-2 text-[11px] leading-4 text-amber-700 dark:text-amber-300"
        >
          <RiAlertLine class="mt-0.5 h-3.5 w-3.5 shrink-0" aria-hidden="true" />
          <div class="min-w-0 space-y-0.5">
            <p class="font-medium">
              {{ $st('Likely prompt cache bust (-{drop} cached tokens)', { drop: formatUsageCount(cacheReuseDropTokens) }) }}
            </p>
            <p class="text-amber-700/85 dark:text-amber-300/85">
              {{ $st('Cached tokens dropped sharply compared to the previous request while prompt size stayed similar.') }}
            </p>
          </div>
        </div>
        <div class="flex flex-wrap items-center justify-between gap-x-3 gap-y-1">
          <span class="text-muted-foreground">{{ $st('Current context') }}</span>
          <div class="flex min-w-0 flex-wrap items-center gap-2">
            <span class="font-mono tabular-nums [overflow-wrap:anywhere]">
              {{ usage.capacityLabel || (usage.tokensValue != null ? formatUsageCount(usage.tokensValue) : '—') }}
            </span>
            <span
              v-if="percentDisplay"
              class="rounded bg-muted px-1.5 py-0.5 font-mono text-[11px] font-medium tabular-nums"
            >
              {{ percentDisplay }}
            </span>
          </div>
        </div>
        <div
          v-if="usage.percentUsed !== null"
          class="relative h-1.5 overflow-hidden rounded-full bg-muted"
          role="meter"
          :aria-valuenow="usage.percentUsed"
          aria-valuemin="0"
          aria-valuemax="100"
          :aria-label="$st('Context usage')"
        >
          <div
            class="h-full rounded-full transition-[width]"
            :class="
              usage.percentUsed >= 85 ? 'bg-destructive' : usage.percentUsed >= 60 ? 'bg-amber-500' : 'bg-primary'
            "
            :style="{ width: `${usage.percentUsed}%` }"
          />
          <div
            v-if="autoCompactionMarkerPercent !== null"
            class="pointer-events-none absolute inset-y-0 w-0.5 bg-foreground/55"
            :style="{ left: `${autoCompactionMarkerPercent}%` }"
            :title="`${$st('Auto-compaction')}: ${autoCompactionMarkerPercent}%`"
            aria-hidden="true"
          />
        </div>
        <dl v-if="contextDetailRows.length" class="grid grid-cols-2 gap-x-4 gap-y-1.5 rounded-lg bg-muted/25 px-2.5 py-1.5">
          <div v-for="row in contextDetailRows" :key="row.key" class="flex min-w-0 items-baseline justify-between gap-2">
            <dt class="min-w-0 leading-4 text-muted-foreground [overflow-wrap:anywhere]" :title="row.hint">
              {{ row.label }}
            </dt>
            <dd class="max-w-[65%] shrink-0 text-right font-mono font-medium tabular-nums [overflow-wrap:anywhere]">
              {{ row.value }}
            </dd>
          </div>
        </dl>
        <dl v-if="liveCacheRows.length" class="grid grid-cols-2 gap-x-4 rounded-lg bg-muted/30 px-2.5 py-1.5">
          <div v-for="row in liveCacheRows" :key="row.key" class="flex min-w-0 items-baseline justify-between gap-2">
            <dt class="min-w-0 leading-4 text-muted-foreground [overflow-wrap:anywhere]">{{ row.label }}</dt>
            <dd class="max-w-[60%] shrink-0 text-right font-mono font-medium tabular-nums [overflow-wrap:anywhere]">
              {{ row.value }}
            </dd>
          </div>
        </dl>
      </div>

      <section
        v-if="!contextOnly"
        class="space-y-2 border-t border-border/50 pt-2.5"
        :aria-label="$st('Last completed request')"
      >
        <h3 class="font-medium">{{ $st('Last completed request') }}</h3>
        <dl v-if="usage.lastPerformance" class="context-performance-grid grid grid-cols-2 gap-x-4 gap-y-2">
          <div
            v-for="row in performanceRows"
            :key="row.key"
            class="min-w-0"
            :class="row.key === 'generation' ? 'context-performance-primary rounded-lg bg-primary/5' : 'space-y-0.5'"
          >
            <dt class="leading-4 text-muted-foreground [overflow-wrap:anywhere]" :title="row.hint">
              {{ row.label }}
            </dt>
            <dd
              class="font-mono tabular-nums [overflow-wrap:anywhere]"
              :class="row.key === 'generation' ? 'text-lg font-semibold text-primary' : 'text-sm font-medium leading-5'"
            >
              {{ row.value }}
            </dd>
          </div>
        </dl>
        <p v-else class="text-muted-foreground">{{ $st('Performance appears after a completed model request.') }}</p>
      </section>

      <section
        v-if="!contextOnly"
        class="space-y-2 border-t border-border/50 pt-2.5"
        :aria-label="$st('Conversation totals')"
      >
        <h3 class="font-medium">{{ $st('Conversation totals') }}</h3>
        <p v-if="error" role="alert" class="break-words text-destructive">{{ error }}</p>
        <p v-else-if="loading && !summary" class="text-muted-foreground">{{ $st('Loading…') }}</p>
        <dl v-else-if="rows.length" class="context-usage-grid grid grid-cols-2 gap-x-4 gap-y-2">
          <div v-for="row in rows" :key="row.key" class="flex min-w-0 items-baseline justify-between gap-2">
            <dt class="min-w-0 leading-4 text-muted-foreground [overflow-wrap:anywhere]">{{ row.label }}</dt>
            <dd
              class="max-w-[60%] shrink-0 text-right font-mono text-sm leading-5 tabular-nums [overflow-wrap:anywhere]"
              :class="row.key === 'total' ? 'font-semibold' : 'font-medium'"
            >
              {{ row.value }}
            </dd>
          </div>
        </dl>
        <p v-else class="text-muted-foreground">{{ $st('No recorded usage for this conversation yet.') }}</p>
        <div
          v-if="modelBreakdownRows.length"
          class="space-y-1.5 border-t border-border/50 pt-2"
        >
          <div class="text-[11px] font-medium text-muted-foreground">{{ $st('By model') }}</div>
          <ul class="space-y-1">
            <li
              v-for="item in modelBreakdownRows"
              :key="item.key"
              class="flex items-baseline justify-between gap-2 rounded bg-muted/25 px-2 py-1 text-[11px]"
            >
              <span class="min-w-0 truncate font-mono text-foreground" :title="item.modelId">
                {{ item.modelId }}
              </span>
              <span class="flex shrink-0 items-center gap-2 font-mono tabular-nums text-muted-foreground">
                <span :title="$st('Requests')">×{{ formatUsageCount(item.requests) }}</span>
                <span v-if="item.cacheHitLabel" :title="$st('Conversation cache hit')">{{ item.cacheHitLabel }}</span>
                <span class="font-medium text-foreground">{{ item.totalLabel }}</span>
              </span>
            </li>
          </ul>
        </div>
        <div
          v-if="costLabel"
          class="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1 border-t border-border/50 pt-2"
        >
          <span class="text-muted-foreground">{{ $st('Estimated cost') }}</span>
          <span class="min-w-0 font-mono text-sm font-semibold tabular-nums [overflow-wrap:anywhere]">{{
            costLabel
          }}</span>
        </div>
      </section>
    </div>
  </SessionChip>
</template>

<style scoped>
.context-usage-panel {
  container: context-usage / inline-size;
}

.context-performance-primary {
  grid-column: 1 / -1;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem;
  padding: 0.625rem 0.75rem;
}

/* Respond to the panel's usable width, including the user's font scale. */
@container context-usage (min-width: 25rem) {
  .context-performance-grid,
  .context-usage-grid {
    grid-template-columns: repeat(3, minmax(0, 1fr));
  }

  .context-performance-primary {
    grid-column: auto;
    grid-row: span 2;
    flex-direction: column;
    align-items: flex-start;
    justify-content: center;
  }
}
</style>
