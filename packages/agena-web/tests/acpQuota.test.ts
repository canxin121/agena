import { describe, expect, test } from 'bun:test'

import {
  formatQuotaResetRelative,
  formatQuotaWindowLabel,
  pickQuotaSummaryBucket,
  quotaRemainingPercent,
  quotaSeverityTone,
  shouldShowAcpQuotaChip,
  type ExternalAgentQuota,
} from '../src/pages/chat/acpQuota'

const SAMPLE_QUOTA: ExternalAgentQuota = {
  supported: true,
  cached: false,
  fetched_at: '2026-12-20T18:00:00Z',
  description: 'Within each group, models share a weekly limit and a 5-hour limit.',
  groups: [
    {
      name: 'Gemini Models',
      description: 'Models within this group: Gemini Neon, Gemini Carbon',
      buckets: [
        {
          id: 'gemini-weekly',
          name: 'Weekly Limit Remaining',
          window: 'weekly',
          remaining_fraction: 0.92,
          reset_time: '2026-12-26T23:12:29Z',
        },
        {
          id: 'gemini-5h',
          name: 'Five Hour Limit Remaining',
          window: '5h',
          remaining_fraction: 0.98,
          reset_time: '2026-12-20T22:14:33Z',
        },
      ],
    },
    {
      name: 'Claude and GPT models',
      description: 'Models within this group: Claude Opus 5.5, Claude Sonnet 5.5',
      buckets: [
        {
          id: '3p-weekly',
          name: 'Weekly Limit Remaining',
          window: 'weekly',
          remaining_fraction: 0.18,
          reset_time: '2026-12-26T23:12:29Z',
        },
        {
          id: '3p-5h',
          name: 'Five Hour Limit Remaining',
          window: '5h',
          remaining_fraction: 0.08,
          reset_time: '2026-12-20T20:30:00Z',
        },
      ],
    },
  ],
}

describe('acpQuota helpers', () => {
  test('only enables quota chip for antigravity', () => {
    expect(shouldShowAcpQuotaChip('antigravity')).toBe(true)
    expect(shouldShowAcpQuotaChip('claude_code')).toBe(false)
    expect(shouldShowAcpQuotaChip(undefined)).toBe(false)
  })

  test('picks tightest bucket for the active model family or overall', () => {
    const gemini = pickQuotaSummaryBucket(SAMPLE_QUOTA, 'Gemini Carbon')
    expect(gemini?.groupName).toBe('Gemini Models')
    expect(gemini?.percent).toBe(92)
    expect(gemini?.tone).toBe('normal')

    const claude = pickQuotaSummaryBucket(SAMPLE_QUOTA, 'Claude Sonnet 5.5')
    expect(claude?.groupName).toBe('Claude and GPT models')
    expect(claude?.percent).toBe(8)
    expect(claude?.tone).toBe('critical')

    const overall = pickQuotaSummaryBucket(SAMPLE_QUOTA)
    expect(overall?.percent).toBe(8)
    expect(overall?.bucket.id).toBe('3p-5h')
  })

  test('computes severity tones and clamped percentages', () => {
    expect(quotaRemainingPercent(1.2)).toBe(100)
    expect(quotaRemainingPercent(-0.4)).toBe(0)
    expect(quotaSeverityTone(0.05)).toBe('critical')
    expect(quotaSeverityTone(0.1)).toBe('critical')
    expect(quotaSeverityTone(0.15)).toBe('warn')
    expect(quotaSeverityTone(0.2)).toBe('warn')
    expect(quotaSeverityTone(0.5)).toBe('normal')
  })

  test('formats quota windows and relative reset countdowns', () => {
    expect(formatQuotaWindowLabel('5h')).toBe('5h')
    expect(formatQuotaWindowLabel('weekly')).toBe('7d')
    const now = Date.parse('2026-12-20T18:00:00Z')
    expect(formatQuotaResetRelative('2026-12-26T22:00:00Z', now)).toBe('6d 4h')
    expect(formatQuotaResetRelative('2026-12-20T21:15:00Z', now)).toBe('3h 15m')
    expect(formatQuotaResetRelative('2026-12-20T18:00:20Z', now)).toBe('<1m')
    expect(formatQuotaResetRelative('2026-12-20T17:00:00Z', now)).toBe('')
  })
})
