import { afterEach, describe, expect, test } from 'bun:test'
import { i18n } from '../src/i18n'
import { formatFailureDisplay, localizeFailureMessage } from '../src/lib/failurePresentation'

const initialLocale = i18n.global.locale.value

afterEach(() => {
  i18n.global.locale.value = initialLocale
})

describe('failure presentation localization and formatting', () => {
  test('localizes semantic provider errors and legacy persisted errors in zh-CN without losing custom messages', () => {
    i18n.global.locale.value = 'zh-CN'

    const missingModel = formatFailureDisplay({
      id: '0497574c-ffff-47ef-90b6-1b34317f363a',
      code: 'provider.invalid_request',
      category: 'invalid_input',
      responsibility: 'caller',
      impact: 'request_rejected',
      recovery: 'choose_alternative',
      retry: 'after_user_action',
      user: {
        key: 'provider.model_not_available',
        fallback: 'The selected model is not available on this provider. Refresh models or choose another model.',
      },
    })
    expect(missingModel.message).toBe('当前服务商不支持所选模型，请刷新模型列表或切换其他模型。')
    expect(missingModel.suggestedAction).toBe('切换其他模型或服务商')
    expect(missingModel.retryHint).toBe('排查处理后再重试')
    expect(missingModel.isUnexpected).toBe(false)
    expect(missingModel.technicalFacts.map((fact) => fact.label)).toEqual([
      '错误分类',
      '建议操作',
      '重试策略',
      '问题来源',
      '影响范围',
      '错误代码',
      '关联 ID',
    ])
    expect(missingModel.technicalFacts.find((fact) => fact.key === 'category')?.value).toBe('请求或配置无效')
    expect(missingModel.copyText).toContain('provider.invalid_request')

    // Legacy persisted reqwest timeout string from earlier sessions is cleaned & localized.
    const legacyTimeout = localizeFailureMessage({
      code: 'provider.connection_failed',
      category: 'timeout',
      user: {
        key: 'provider.connection_failed',
        fallback: 'error decoding response body: operation timed out',
      },
    })
    expect(legacyTimeout).toBe('服务商响应超时，请检查网络连接后重试。')

    // Trailing request-id tags are stripped before matching stock prose.
    const taggedRateLimit = localizeFailureMessage({
      code: 'provider.rate_limited',
      user: {
        key: 'provider.rate_limited',
        fallback: 'Provider rate limit exceeded. [x-request-id=req_123] [cf-ray=abc]',
      },
    })
    expect(taggedRateLimit).toBe('服务商触发了速率限制，请稍后重试。')

    // Specific per-instance error details stay verbatim.
    const customToolError = localizeFailureMessage({
      code: 'tool.invalid_input',
      user: {
        key: 'tool.invalid_input',
        fallback: 'The required file_path argument is missing.',
      },
    })
    expect(customToolError).toBe('The required file_path argument is missing.')
  })

  test('marks internal and data_corruption failures as unexpected and omits none/unknown hints', () => {
    i18n.global.locale.value = 'en-US'

    const unexpected = formatFailureDisplay({
      id: '5f4a2d2c-c65c-4b8d-8155-105f982daa3a',
      code: 'internal.unexpected',
      category: 'internal',
      responsibility: 'system',
      impact: 'operation_failed',
      recovery: 'none',
      retry: 'unknown',
      user: {
        key: 'internal.unexpected',
        fallback: 'An internal error occurred. Review the logs for details.',
      },
    })
    expect(unexpected.isUnexpected).toBe(true)
    expect(unexpected.referenceId).toBe('5f4a2d2c-c65c-4b8d-8155-105f982daa3a')
    expect(unexpected.suggestedAction).toBe('')
    expect(unexpected.retryHint).toBe('')
    expect(unexpected.technicalFacts.some((fact) => fact.key === 'recovery')).toBe(false)
    expect(unexpected.technicalFacts.some((fact) => fact.key === 'retry')).toBe(false)
  })
})
