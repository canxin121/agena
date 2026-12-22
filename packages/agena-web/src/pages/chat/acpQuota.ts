import { apiJson } from '@/lib/api'
import type { ExternalAgent } from '@/types/chat'

export type ExternalAgentQuotaBucket = {
  id: string
  name: string
  description?: string
  window: string
  remaining_fraction: number
  reset_time?: string
}

export type ExternalAgentQuotaGroup = {
  name: string
  description?: string
  buckets: ExternalAgentQuotaBucket[]
}

export type ExternalAgentQuota = {
  supported: boolean
  cached: boolean
  fetched_at?: string
  account_email?: string
  description?: string
  groups: ExternalAgentQuotaGroup[]
}

export type QuotaSeverityTone = 'normal' | 'warn' | 'critical'

export type QuotaPaceStatus = 'ahead' | 'on' | 'under'

export type QuotaPaceInfo = {
  status: QuotaPaceStatus
  usedPercent: number
  elapsedPercent: number
}

export type QuotaSummaryPick = {
  percent: number
  remainingFraction: number
  tone: QuotaSeverityTone
  groupName: string
  bucket: ExternalAgentQuotaBucket
}

export function shouldShowAcpQuotaChip(agent?: ExternalAgent): boolean {
  return agent === 'antigravity'
}

export async function fetchExternalAgentQuota(
  agent: ExternalAgent,
  options?: { refresh?: boolean; signal?: AbortSignal },
): Promise<ExternalAgentQuota> {
  const query = options?.refresh ? '?refresh=true' : ''
  return apiJson<ExternalAgentQuota>(
    `/api/v1/acp/agents/${encodeURIComponent(agent)}/quota${query}`,
    { signal: options?.signal },
  )
}

export function quotaRemainingPercent(remainingFraction: number): number {
  if (!Number.isFinite(remainingFraction)) return 0
  const clamped = Math.max(0, Math.min(1, remainingFraction))
  return Math.round(clamped * 100)
}

export function quotaSeverityTone(remainingFraction: number): QuotaSeverityTone {
  if (!Number.isFinite(remainingFraction) || remainingFraction <= 0.1) return 'critical'
  if (remainingFraction <= 0.2) return 'warn'
  return 'normal'
}

function groupMatchesModelLabel(group: ExternalAgentQuotaGroup, modelLabel: string): boolean {
  const needle = modelLabel.trim().toLowerCase()
  if (!needle) return false
  const haystack = `${group.name} ${group.description ?? ''}`.toLowerCase()
  if (haystack.includes(needle)) return true
  if (/(claude|opus|sonnet|haiku|gpt|o1|o3|o4)/i.test(needle)) {
    return /(claude|gpt)/i.test(haystack)
  }
  if (/(gemini|neon|carbon|helium|hydrogen|orchestrator)/i.test(needle)) {
    return /gemini/i.test(haystack)
  }
  return false
}

export function pickQuotaSummaryBucket(
  quota: ExternalAgentQuota | null | undefined,
  selectedModelLabel?: string,
): QuotaSummaryPick | null {
  if (!quota?.supported || !Array.isArray(quota.groups) || quota.groups.length === 0) {
    return null
  }
  const preferredGroups = selectedModelLabel
    ? quota.groups.filter((group) => groupMatchesModelLabel(group, selectedModelLabel))
    : []
  const pool = preferredGroups.length > 0 ? preferredGroups : quota.groups

  let best: { groupName: string; bucket: ExternalAgentQuotaBucket } | null = null
  for (const group of pool) {
    for (const bucket of group.buckets) {
      if (!Number.isFinite(bucket.remaining_fraction)) continue
      if (!best || bucket.remaining_fraction < best.bucket.remaining_fraction) {
        best = { groupName: group.name, bucket }
      }
    }
  }
  if (!best) return null

  const clamped = Math.max(0, Math.min(1, best.bucket.remaining_fraction))
  return {
    percent: quotaRemainingPercent(clamped),
    remainingFraction: clamped,
    tone: quotaSeverityTone(clamped),
    groupName: best.groupName,
    bucket: best.bucket,
  }
}

export function formatQuotaWindowLabel(window: string): string {
  const normalized = window.trim().toLowerCase()
  if (normalized === '5h') return '5h'
  if (normalized === 'weekly') return '7d'
  return window.trim() || 'window'
}

export function quotaWindowDurationMs(window: string): number | null {
  const normalized = window.trim().toLowerCase()
  if (normalized === '5h') return 5 * 60 * 60 * 1000
  if (normalized === 'weekly') return 7 * 24 * 60 * 60 * 1000
  return null
}

export function isQuotaWindowUntouched(bucket: Pick<ExternalAgentQuotaBucket, 'remaining_fraction' | 'reset_time'>): boolean {
  if (bucket.remaining_fraction < 0.999) return false
  if (!bucket.reset_time) return true
  const targetMs = Date.parse(bucket.reset_time)
  return !Number.isFinite(targetMs) || targetMs <= 0
}

export function computeQuotaPace(
  bucket: Pick<ExternalAgentQuotaBucket, 'window' | 'remaining_fraction' | 'reset_time'>,
  nowMs = Date.now(),
): QuotaPaceInfo | null {
  const durationMs = quotaWindowDurationMs(bucket.window)
  if (!durationMs || !bucket.reset_time) return null
  const resetMs = Date.parse(bucket.reset_time)
  if (!Number.isFinite(resetMs) || resetMs <= 0) return null
  const remainingMs = resetMs - nowMs
  if (remainingMs <= 0 || remainingMs > durationMs) return null
  const elapsedFraction = Math.max(0, Math.min(1, 1 - remainingMs / durationMs))
  const usedFraction = Math.max(0, Math.min(1, 1 - bucket.remaining_fraction))
  // Skip pace until at least 5% of the window has elapsed to avoid noisy early spikes.
  if (elapsedFraction < 0.05) return null
  const delta = usedFraction - elapsedFraction
  const status: QuotaPaceStatus = delta >= 0.12 ? 'ahead' : delta <= -0.12 ? 'under' : 'on'
  return {
    status,
    usedPercent: Math.round(usedFraction * 100),
    elapsedPercent: Math.round(elapsedFraction * 100),
  }
}

export function formatQuotaResetAbsolute(resetTime?: string): string {
  if (!resetTime) return ''
  const targetMs = Date.parse(resetTime)
  if (!Number.isFinite(targetMs) || targetMs <= 0) return ''
  return new Date(targetMs).toLocaleString(undefined, {
    month: 'short',
    day: 'numeric',
    hour: '2-digit',
    minute: '2-digit',
  })
}

export function formatQuotaResetRelative(resetTime?: string, nowMs = Date.now()): string {
  if (!resetTime) return ''
  const targetMs = Date.parse(resetTime)
  if (!Number.isFinite(targetMs) || targetMs <= 0) return ''
  const diffMs = targetMs - nowMs
  if (diffMs <= 0) return ''
  const totalMinutes = Math.floor(diffMs / 60_000)
  if (totalMinutes < 1) return '<1m'
  const days = Math.floor(totalMinutes / (60 * 24))
  const hours = Math.floor((totalMinutes % (60 * 24)) / 60)
  const minutes = totalMinutes % 60
  if (days > 0) return hours > 0 ? `${days}d ${hours}h` : `${days}d`
  if (hours > 0) return minutes > 0 ? `${hours}h ${minutes}m` : `${hours}h`
  return `${minutes}m`
}
