import { formatUsageCount } from '@/lib/usageFormatting'

type Usage = {
  current_tokens?: number
  projected_tokens?: number | null
  input_limit_tokens?: number | null
  limit_tokens?: number | null
  limit_basis?: string | null
  reserved_tokens?: number | null
  model_context_window_tokens?: number | null
  auto_compaction_enabled?: boolean | null
  auto_compaction_threshold_tokens?: number | null
  auto_compaction_threshold_percent?: number | null
  compaction_count?: number | null
}

function finiteTokens(value: number | null | undefined): number | null {
  return typeof value === 'number' && Number.isFinite(value) && value >= 0 ? value : null
}

function finitePercent(value: number | null | undefined): number | null {
  return typeof value === 'number' && Number.isFinite(value) && value >= 1 && value <= 100
    ? Math.round(value)
    : null
}

/** The server owns request admission; its current usage and input budget also own the chip. */
export function sessionContextUsage(usage: Usage) {
  const tokens = finiteTokens(usage.current_tokens) ?? finiteTokens(usage.projected_tokens)
  const contextWindowTokens = finiteTokens(usage.model_context_window_tokens)
  const limit =
    finiteTokens(usage.input_limit_tokens) ??
    (usage.limit_basis === 'context_window' ? finiteTokens(usage.limit_tokens) : null) ??
    (contextWindowTokens && contextWindowTokens > 0 ? contextWindowTokens : null)
  const rawPercent =
    tokens !== null && limit !== null && limit > 0
      ? Math.max(0, Math.min(100, (tokens / limit) * 100))
      : null
  const percentUsed = rawPercent !== null ? Math.round(rawPercent) : null
  const percentLabel =
    rawPercent === null
      ? undefined
      : rawPercent > 0 && rawPercent < 10
        ? `${Number(rawPercent.toFixed(1))}%`
        : `${Math.round(rawPercent)}%`
  const remainingTokens =
    tokens !== null && limit !== null && limit > 0 ? Math.max(0, limit - tokens) : null
  const reservedTokens = finiteTokens(usage.reserved_tokens)
  const autoCompactionEnabled =
    typeof usage.auto_compaction_enabled === 'boolean' ? usage.auto_compaction_enabled : null
  const autoCompactionThresholdTokens = finiteTokens(usage.auto_compaction_threshold_tokens)
  const autoCompactionThresholdPercent = finitePercent(usage.auto_compaction_threshold_percent)
  const compactionCount =
    typeof usage.compaction_count === 'number' &&
    Number.isFinite(usage.compaction_count) &&
    usage.compaction_count > 0
      ? Math.floor(usage.compaction_count)
      : null

  return {
    tokensValue: tokens,
    tokensLabel: tokens !== null ? `${formatUsageCount(tokens)} used` : '--',
    limitValue: limit,
    remainingTokens,
    percentUsed,
    percentLabel,
    capacityLabel:
      tokens !== null && limit !== null && limit > 0
        ? `${formatUsageCount(tokens)} / ${formatUsageCount(limit)} tokens`
        : undefined,
    contextWindowTokens: contextWindowTokens && contextWindowTokens > 0 ? contextWindowTokens : null,
    reservedTokens: reservedTokens && reservedTokens > 0 ? reservedTokens : null,
    autoCompactionEnabled,
    autoCompactionThresholdTokens:
      autoCompactionThresholdTokens && autoCompactionThresholdTokens > 0
        ? autoCompactionThresholdTokens
        : null,
    autoCompactionThresholdPercent,
    compactionCount,
  }
}
