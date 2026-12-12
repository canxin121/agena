import { i18n } from '@/i18n'
import type { JsonValue } from '@/types/json'

type JsonRecord = Record<string, JsonValue>

export type FailureTechnicalFact = {
  key: 'category' | 'recovery' | 'retry' | 'responsibility' | 'impact' | 'code' | 'correlation'
  label: string
  value: string
  mono?: boolean
}

export type FailureDisplay = {
  message: string
  suggestedAction: string
  retryHint: string
  isUnexpected: boolean
  referenceId: string
  technicalFacts: FailureTechnicalFact[]
  copyText: string
}

const STATIC_KEY_TO_MESSAGE: Record<string, string> = {
  'provider.model_not_available': 'chat.failure.messages.providerModelNotAvailable',
  'provider.media_rejected': 'chat.failure.messages.providerMediaRejected',
  'provider.content_filtered': 'chat.failure.messages.providerContentFiltered',
  'provider.tools_unsupported': 'chat.failure.messages.providerToolsUnsupported',
  'provider.unsupported_operation': 'chat.failure.messages.providerUnsupportedOperation',
  'provider.billing_required': 'chat.failure.messages.providerBillingRequired',
  'provider.quota_exceeded': 'chat.failure.messages.providerQuotaExceeded',
  'provider.rate_limited': 'chat.failure.messages.providerRateLimited',
  'provider.authentication_required': 'chat.failure.messages.providerAuthenticationRequired',
  'provider.context_overflow': 'chat.failure.messages.providerContextOverflow',
  'provider.request_too_large': 'chat.failure.messages.providerRequestTooLarge',
  'provider.timeout': 'chat.failure.messages.providerTimeout',
  'provider.stream_interrupted': 'chat.failure.messages.providerStreamInterrupted',
  'provider.tls_error': 'chat.failure.messages.providerTlsError',
  'provider.service_unavailable': 'chat.failure.messages.providerServiceUnavailable',
  'provider.refused': 'chat.failure.messages.providerRefused',
  'provider.misconfigured': 'chat.failure.messages.providerMisconfigured',
  'provider.empty_response': 'chat.failure.messages.providerEmptyResponse',
  'database.busy': 'chat.failure.messages.databaseBusy',
  'session.busy': 'chat.failure.messages.sessionBusy',
  'session.conflict': 'chat.failure.messages.sessionConflict',
}

/**
 * Known stock English fallbacks produced by backend/legacy rows that carry no
 * per-instance variable payload and can be localized safely in every locale.
 */
const STOCK_FALLBACK_TO_MESSAGE: Record<string, string> = {
  'the selected model is not available on this provider. refresh models or choose another model.':
    'chat.failure.messages.providerModelNotAvailable',
  'the provider rejected an unsupported or invalid media attachment.': 'chat.failure.messages.providerMediaRejected',
  'the provider blocked this request under its content or safety policy.':
    'chat.failure.messages.providerContentFiltered',
  'the selected model or provider does not support tool calling.': 'chat.failure.messages.providerToolsUnsupported',
  'this provider endpoint does not support the requested operation.':
    'chat.failure.messages.providerUnsupportedOperation',
  'provider account balance or billing is insufficient. check your billing settings or choose another provider.':
    'chat.failure.messages.providerBillingRequired',
  'provider quota exceeded. check the plan and billing settings.': 'chat.failure.messages.providerQuotaExceeded',
  'provider quota exceeded. check the quota settings.': 'chat.failure.messages.providerQuotaExceeded',
  'the provider quota has been reached. review the provider plan or choose another provider.':
    'chat.failure.messages.providerQuotaExceeded',
  'provider rate limit exceeded.': 'chat.failure.messages.providerRateLimited',
  'provider is temporarily enforcing a quota.': 'chat.failure.messages.providerRateLimited',
  'the provider is rate-limiting requests. try again shortly.': 'chat.failure.messages.providerRateLimited',
  'provider rejected authentication.': 'chat.failure.messages.providerAuthenticationRequired',
  'provider authentication failed. sign in again or review the provider settings.':
    'chat.failure.messages.providerAuthenticationRequired',
  'provider authentication failed. review the provider settings.':
    'chat.failure.messages.providerAuthenticationRequired',
  'input exceeds the model context window.': 'chat.failure.messages.providerContextOverflow',
  'the conversation is too large for the selected model. compact the conversation or choose a model with a larger context window.':
    'chat.failure.messages.providerContextOverflow',
  "the request exceeds the provider's payload size limit. remove or reduce large attachments, or shorten the request.":
    'chat.failure.messages.providerRequestTooLarge',
  "http request payload exceeds the provider's size limit.": 'chat.failure.messages.providerRequestTooLarge',
  'provider request timed out.': 'chat.failure.messages.providerTimeout',
  'the provider timed out before completing the response. check the connection and try again.':
    'chat.failure.messages.providerTimeout',
  'the provider could not be reached in time. check the connection and try again.':
    'chat.failure.messages.providerTimeout',
  'error decoding response body: operation timed out': 'chat.failure.messages.providerTimeout',
  'provider connection failed.': 'chat.failure.messages.providerConnectionFailed',
  'could not connect to the provider. check the endpoint url and network connection.':
    'chat.failure.messages.providerConnectionFailed',
  'the connection to the provider was interrupted before the response completed. try again.':
    'chat.failure.messages.providerStreamInterrupted',
  'provider reported a stream error.': 'chat.failure.messages.providerStreamInterrupted',
  "could not verify the provider's tls certificate. check the endpoint url and certificate settings.":
    'chat.failure.messages.providerTlsError',
  'provider service is unavailable.': 'chat.failure.messages.providerServiceUnavailable',
  'provider rejected the request.': 'chat.failure.messages.providerInvalidRequest',
  'the provider rejected the request.': 'chat.failure.messages.providerInvalidRequest',
  'the provider rejected the request. review the model settings or choose another model.':
    'chat.failure.messages.providerInvalidRequest',
  'the provider returned an invalid or unexpected response. try again or choose another model.':
    'chat.failure.messages.providerInvalidResponse',
  'the provider returned an incomplete or unreadable response. try again.':
    'chat.failure.messages.providerInvalidResponse',
  'the provider could not complete the response. try again or choose another model.':
    'chat.failure.messages.providerRequestFailed',
  'the provider refused or filtered the response.': 'chat.failure.messages.providerRefused',
  'the provider is not configured correctly. review the provider settings.':
    'chat.failure.messages.providerMisconfigured',
  'the model returned an empty response. it may be temporarily unavailable or misconfigured; try again or choose another model.':
    'chat.failure.messages.providerEmptyResponse',
  'the database is busy. try again in a moment.': 'chat.failure.messages.databaseBusy',
  'this session is busy applying another change. try again shortly.': 'chat.failure.messages.sessionBusy',
  'the session changed while the request was running. refresh and try again.': 'chat.failure.messages.sessionConflict',
  'an internal error occurred. review the logs for details.': 'chat.failure.messages.internalUnexpected',
  'the operation failed. review the logs for details.': 'chat.failure.messages.internalUnexpected',
}

const KNOWN_ENUMS = {
  category: new Set([
    'invalid_input',
    'permission_required',
    'permission_denied',
    'authentication_required',
    'not_found',
    'conflict',
    'rate_limited',
    'quota_exceeded',
    'timeout',
    'dependency_unavailable',
    'protocol_failure',
    'data_corruption',
    'internal',
  ]),
  responsibility: new Set(['caller', 'policy', 'dependency', 'system']),
  impact: new Set([
    'request_rejected',
    'operation_failed',
    'partial_success',
    'state_reconciled',
    'runtime_degraded',
    'background_task_failed',
    'system_degraded',
  ]),
  recovery: new Set([
    'none',
    'retry',
    'refresh',
    'reauthenticate',
    'open_settings',
    'ask_user',
    'choose_alternative',
    'reconcile_state',
    'inspect_logs',
    'restart_runtime',
  ]),
  retry: new Set([
    'never',
    'immediate',
    'backoff',
    'after_refresh',
    'after_user_action',
    'correct_input',
    'use_alternative',
    'unknown',
  ]),
} as const

function record(value: unknown): Record<string, unknown> {
  return value && typeof value === 'object' && !Array.isArray(value) ? (value as Record<string, unknown>) : {}
}

function text(value: unknown): string {
  return typeof value === 'string' ? value.trim() : ''
}

function stripRequestIdTags(message: string): string {
  let current = message.trim()
  while (current.endsWith(']')) {
    const open = current.lastIndexOf(' [')
    if (open < 0) break
    const tag = current.slice(open + 2, -1)
    const eq = tag.indexOf('=')
    if (eq <= 0) break
    const name = tag.slice(0, eq)
    if (
      [
        'x-request-id',
        'request-id',
        'openai-request-id',
        'x-goog-request-id',
        'x-amzn-requestid',
        'x-amz-request-id',
        'cf-ray',
      ].includes(name)
    ) {
      current = current.slice(0, open).trimEnd()
    } else {
      break
    }
  }
  return current
}

function translateEnum(group: keyof typeof KNOWN_ENUMS, raw: string): string {
  if (!raw) return ''
  if (KNOWN_ENUMS[group].has(raw as never)) {
    return String(i18n.global.t(`chat.failure.${group}.${raw}`))
  }
  return raw.replace(/_/g, ' ')
}

/**
 * Localize a `UserProblem` message safely:
 * - Translates known self-contained semantic keys and legacy stock English copy.
 * - Preserves custom per-instance messages (tool arguments, specific model quota
 *   details, permission rules, etc.) verbatim so no actionable detail is lost.
 */
export function localizeFailureMessage(problem: JsonRecord, fallbackWhenEmpty = ''): string {
  const user = record(problem.user)
  const key = text(user.key)
  const rawFallback = text(user.fallback)
  const cleanedFallback = stripRequestIdTags(rawFallback)
  const normalizedFallback = cleanedFallback.toLowerCase()

  const stockKey = STOCK_FALLBACK_TO_MESSAGE[normalizedFallback]
  if (stockKey) {
    return String(i18n.global.t(stockKey))
  }

  // Legacy persisted reqwest body-decode timeouts ("error decoding response body: operation timed out").
  if (
    normalizedFallback &&
    (normalizedFallback.includes('operation timed out') || normalizedFallback.includes('timed out')) &&
    (normalizedFallback.startsWith('error decoding response body') ||
      normalizedFallback.startsWith('error sending request'))
  ) {
    return String(i18n.global.t('chat.failure.messages.providerTimeout'))
  }

  const staticKey = STATIC_KEY_TO_MESSAGE[key]
  if (staticKey) {
    return String(i18n.global.t(staticKey))
  }

  if (cleanedFallback) return cleanedFallback

  const code = text(problem.code)
  const codeKey = STATIC_KEY_TO_MESSAGE[code]
  if (codeKey) {
    return String(i18n.global.t(codeKey))
  }
  return fallbackWhenEmpty || String(i18n.global.t('chat.partStatus.failed'))
}

/** Build localized, structured display data for an error part or problem card. */
export function formatFailureDisplay(problem: JsonRecord): FailureDisplay {
  const t = i18n.global.t
  const message = localizeFailureMessage(problem)
  const code = text(problem.code)
  const category = text(problem.category)
  const responsibility = text(problem.responsibility)
  const impact = text(problem.impact)
  const recovery = text(problem.recovery)
  const retry = text(problem.retry)
  const referenceId = text(problem.id)
  const isUnexpected = category === 'internal' || category === 'data_corruption'

  const suggestedAction = recovery && recovery !== 'none' ? translateEnum('recovery', recovery) : ''
  const retryHint = retry && retry !== 'unknown' ? translateEnum('retry', retry) : ''

  const technicalFacts: FailureTechnicalFact[] = []
  if (category) {
    technicalFacts.push({
      key: 'category',
      label: String(t('chat.failure.labels.category')),
      value: translateEnum('category', category),
    })
  }
  if (suggestedAction) {
    technicalFacts.push({
      key: 'recovery',
      label: String(t('chat.failure.labels.recovery')),
      value: suggestedAction,
    })
  }
  if (retryHint) {
    technicalFacts.push({
      key: 'retry',
      label: String(t('chat.failure.labels.retry')),
      value: retryHint,
    })
  }
  if (responsibility) {
    technicalFacts.push({
      key: 'responsibility',
      label: String(t('chat.failure.labels.responsibility')),
      value: translateEnum('responsibility', responsibility),
    })
  }
  if (impact) {
    technicalFacts.push({
      key: 'impact',
      label: String(t('chat.failure.labels.impact')),
      value: translateEnum('impact', impact),
    })
  }
  if (code) {
    technicalFacts.push({
      key: 'code',
      label: String(t('chat.failure.labels.code')),
      value: code,
      mono: true,
    })
  }
  if (referenceId) {
    technicalFacts.push({
      key: 'correlation',
      label: String(t('chat.failure.labels.correlation')),
      value: referenceId,
      mono: true,
    })
  }

  const copyLines = [message]
  if (technicalFacts.length) {
    copyLines.push('')
    for (const fact of technicalFacts) {
      copyLines.push(`${fact.label}: ${fact.value}`)
    }
  }

  return {
    message,
    suggestedAction,
    retryHint,
    isUnexpected,
    referenceId,
    technicalFacts,
    copyText: copyLines.join('\n'),
  }
}
