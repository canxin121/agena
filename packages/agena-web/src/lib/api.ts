import type { JsonValue as JsonLike } from '@/types/json'

import { emitAuthRequired } from './authEvents.ts'
import { isBackendUrl, readActiveBackendBaseUrl, resolveBackendUrl } from './backend'
import { localizeFailureMessage } from './failurePresentation'
import { buildActiveServerAuthHeaders, readServerAuthTokenVersion } from './serverAuthToken'

export class ApiError extends Error {
  status: number
  bodyText?: string
  bodyJson?: JsonLike
  code?: string
  hint?: string

  constructor(message: string, status: number, bodyText?: string) {
    super(message)
    this.status = status
    this.bodyText = bodyText
  }
}

export function apiUrl(path: string): string {
  return resolveBackendUrl(path, readActiveBackendBaseUrl())
}

function asRecord(value: JsonLike): Record<string, JsonLike> | null {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return null
  return value as Record<string, JsonLike>
}

function nonEmptyString(value: JsonLike): string {
  return typeof value === 'string' ? value.trim() : ''
}

function apiErrorDetails(bodyJson: JsonLike, fallbackMessage: string): { message: string; code: string; hint: string } {
  const body = asRecord(bodyJson)
  if (!body) return { message: fallbackMessage, code: '', hint: '' }

  const errorValue = body.error
  const errorRecord = asRecord(errorValue)
  const problem = asRecord(body.problem)
  const user = asRecord(problem?.user)
  const problemFallback = nonEmptyString(user?.fallback)
  const localizedProblemMessage =
    problem && problemFallback
      ? localizeFailureMessage(problem as Record<string, JsonLike>, problemFallback)
      : problemFallback

  // Workbench endpoints return { error, code, hint }; resource endpoints use
  // { problem: { code, user: { fallback } } }.
  const message =
    nonEmptyString(errorValue) ||
    nonEmptyString(body.message) ||
    nonEmptyString(errorRecord?.message) ||
    localizedProblemMessage ||
    fallbackMessage
  const code = nonEmptyString(body.code) || nonEmptyString(problem?.code)
  const hint = nonEmptyString(body.hint) || nonEmptyString(problem?.hint)

  return {
    message: hint ? `${message}\n${hint}` : message,
    code,
    hint,
  }
}

async function throwApiResponseError(resp: Response, url: string, authTokenVersion: number): Promise<never> {
  const bodyText = await resp.text().catch(() => '')

  // Decode once for the public message and the endpoint-specific diagnostics.
  let bodyJson: JsonLike = undefined
  const contentType = (resp.headers.get('content-type') || '').toLowerCase()
  const looksJson =
    contentType.includes('application/json') || bodyText.trim().startsWith('{') || bodyText.trim().startsWith('[')
  if (bodyText && looksJson) {
    try {
      bodyJson = JSON.parse(bodyText)
    } catch {
      bodyJson = undefined
    }
  }

  const details = apiErrorDetails(bodyJson, bodyText || `Request failed (${resp.status})`)
  const error = new ApiError(details.message, resp.status, bodyText)
  if (bodyJson !== undefined) error.bodyJson = bodyJson
  if (details.code) error.code = details.code
  if (details.hint) error.hint = details.hint

  if (error.status === 401 && details.code === 'auth.required') {
    emitAuthRequired({
      message: error.message,
      status: error.status,
      code: details.code,
      url,
      authTokenVersion,
    })
  }
  throw error
}

export function apiErrorBodyRecord(error: Error | JsonLike): Record<string, JsonLike> | null {
  if (!(error instanceof ApiError)) return null
  return asRecord(error.bodyJson)
}

async function fetchBackendResponse(
  url: string,
  init: RequestInit | undefined,
  headers = new Headers(init?.headers),
): Promise<Response> {
  const trustedBackend = isBackendUrl(url)
  const authHeaders = trustedBackend ? buildActiveServerAuthHeaders() : {}
  if (authHeaders.authorization && !headers.has('authorization'))
    headers.set('authorization', authHeaders.authorization)
  return await fetch(apiUrl(url), {
    ...init,
    // Token auth works without cookies; keep cookie compatibility unless caller overrides.
    credentials: init?.credentials ?? (!trustedBackend || authHeaders.authorization ? 'omit' : 'include'),
    headers,
  })
}

/** Authenticated fetch with standard HTTP status semantics and an unread body.
 * Callers that consume streamed bodies can impose a limit before reading them. */
export async function apiFetch(url: string, init?: RequestInit): Promise<Response> {
  const headers = new Headers(init?.headers)
  if (!headers.has('accept')) headers.set('accept', 'application/json')
  return await fetchBackendResponse(url, init, headers)
}

export async function apiResponse(url: string, init?: RequestInit): Promise<Response> {
  const authTokenVersion = readServerAuthTokenVersion()
  const resp = await apiFetch(url, init)

  if (!resp.ok && resp.status !== 304) {
    await throwApiResponseError(resp, url, authTokenVersion)
  }

  return resp
}

export async function apiJson<T>(url: string, init?: RequestInit): Promise<T> {
  return (await (await apiResponse(url, init)).json()) as T
}

export async function apiText(url: string, init?: RequestInit): Promise<string> {
  const authTokenVersion = readServerAuthTokenVersion()
  const resp = await fetchBackendResponse(url, init)
  if (!resp.ok) {
    await throwApiResponseError(resp, url, authTokenVersion)
  }

  return await resp.text()
}

export async function apiBlob(url: string, init?: RequestInit): Promise<Blob> {
  const authTokenVersion = readServerAuthTokenVersion()
  const resp = await fetchBackendResponse(url, init)
  if (!resp.ok) {
    await throwApiResponseError(resp, url, authTokenVersion)
  }

  return await resp.blob()
}
