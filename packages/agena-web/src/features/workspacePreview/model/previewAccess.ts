export type PreviewAccessMode = 'isolated-origin' | 'proxy-path'
export type PreviewAccessOrigins = { backendOrigin: string; workbenchOrigin: string }
export type WorkspacePreviewAccess = {
  url: string
  expiresAt: number
  generation: string
  mode?: PreviewAccessMode
}

const PREVIEW_PROXY_PATH_PREFIX = '/_preview/'
const PREVIEW_LOCAL_ORIGIN = 'https://preview.local'

export const PROXY_PATH_PREVIEW_IFRAME_SANDBOX =
  'allow-scripts allow-forms allow-downloads allow-popups allow-modals'
export const ISOLATED_ORIGIN_PREVIEW_IFRAME_SANDBOX =
  'allow-scripts allow-forms allow-same-origin allow-downloads allow-popups allow-modals'

/**
 * Enforces opaque-origin iframe sandboxing (no `allow-same-origin`) whenever a preview
 * renders on a same-origin `/_preview/{token}/...` path, while allowing `allow-same-origin`
 * only on dedicated `p-<uuid>.*` isolated preview origins.
 */
export function previewIframeSandboxForSrc(src: string): string {
  const trimmed = String(src || '').trim()
  if (!trimmed || trimmed.startsWith('/')) {
    return PROXY_PATH_PREVIEW_IFRAME_SANDBOX
  }
  return ISOLATED_ORIGIN_PREVIEW_IFRAME_SANDBOX
}

export function previewAccessOrigins(backendUrl: string, workbenchUrl: string): PreviewAccessOrigins {
  const workbench = new URL(workbenchUrl)
  const backend = new URL(backendUrl, workbench)
  if (
    ![workbench, backend].every((url) => ['http:', 'https:'].includes(url.protocol) && !url.username && !url.password)
  ) {
    throw new Error('Preview access requires HTTP(S) backend and workbench origins.')
  }
  return { backendOrigin: backend.origin, workbenchOrigin: workbench.origin }
}

function normalizeProxyPathPreviewUrl(rawUrl: string): string {
  const trimmed = rawUrl.trim()
  if (!trimmed.startsWith(PREVIEW_PROXY_PATH_PREFIX) || trimmed.startsWith('//') || trimmed.includes('\\')) {
    throw new Error('Proxy-path preview access must return a relative /_preview/ URL.')
  }
  let parsed: URL
  try {
    parsed = new URL(trimmed, PREVIEW_LOCAL_ORIGIN)
  } catch {
    throw new Error('Proxy-path preview access must return a valid relative /_preview/ URL.')
  }
  if (parsed.origin !== PREVIEW_LOCAL_ORIGIN || !parsed.pathname.startsWith(PREVIEW_PROXY_PATH_PREFIX)) {
    throw new Error('Proxy-path preview access must stay under /_preview/.')
  }
  return `${parsed.pathname}${parsed.search}${parsed.hash}`
}

/** Never turn a malformed response or legacy proxy path into a workbench iframe. */
export function normalizePreviewAccess(
  value: unknown,
  origins: PreviewAccessOrigins,
  now = Date.now(),
): WorkspacePreviewAccess {
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw new Error('Invalid preview access response.')
  const record = value as Record<string, unknown>
  if (typeof record.url !== 'string' || typeof record.generation !== 'string' || !record.generation.trim()) {
    throw new Error('Invalid preview access response.')
  }
  const rawMode = record.mode
  let mode: PreviewAccessMode | undefined
  if (rawMode !== undefined) {
    if (rawMode !== 'isolated-origin' && rawMode !== 'proxy-path') {
      throw new Error('Invalid preview access mode.')
    }
    mode = rawMode
  }

  const isProxyPathCandidate = mode === 'proxy-path' || (mode === undefined && record.url.startsWith(PREVIEW_PROXY_PATH_PREFIX))
  if (isProxyPathCandidate) {
    const normalizedUrl = normalizeProxyPathPreviewUrl(record.url)
    if (typeof record.expiresAt !== 'number' || !Number.isFinite(record.expiresAt) || record.expiresAt <= now) {
      throw new Error('Preview access has expired. Refresh the preview to authorize it again.')
    }
    return {
      url: normalizedUrl,
      expiresAt: record.expiresAt,
      generation: record.generation,
      mode: 'proxy-path',
    }
  }

  let url: URL
  try {
    url = new URL(record.url)
  } catch {
    throw new Error('Preview access must return an absolute isolated URL.')
  }
  if (
    !['http:', 'https:'].includes(url.protocol) ||
    url.username ||
    url.password ||
    url.pathname !== '/' ||
    url.search ||
    url.hash ||
    !/^p-[a-z0-9-]+\./.test(url.hostname) ||
    url.origin === origins.backendOrigin ||
    url.origin === origins.workbenchOrigin
  ) {
    throw new Error('Preview access must use an isolated preview origin.')
  }
  if (typeof record.expiresAt !== 'number' || !Number.isFinite(record.expiresAt) || record.expiresAt <= now) {
    throw new Error('Preview access has expired. Refresh the preview to authorize it again.')
  }
  return {
    url: url.href,
    expiresAt: record.expiresAt,
    generation: record.generation,
    ...(mode ? { mode } : {}),
  }
}

export function buildIsolatedPreviewFrameSrc(access: WorkspacePreviewAccess, refreshToken: number): string {
  const refresh = String(Math.max(0, Math.floor(refreshToken)))
  if (access.url.startsWith('/')) {
    const parsed = new URL(access.url, PREVIEW_LOCAL_ORIGIN)
    parsed.searchParams.set('__oc_preview_refresh', refresh)
    return `${parsed.pathname}${parsed.search}${parsed.hash}`
  }
  const url = new URL(access.url)
  url.searchParams.set('__oc_preview_refresh', refresh)
  return url.href
}

/** Match the launch properties that revoke the server's run-bound capability. */
export function previewRunIdentity(
  session: {
    id: string
    instanceId?: string
    directory: string
    runDirectory: string
    agenaSessionId?: string
    targetUrl: string
    command: string
    args: string[]
    pid?: number
    startedAt?: number
    state: string
  } | null,
): string {
  return session
    ? JSON.stringify([
        session.id,
        session.instanceId,
        session.directory,
        session.runDirectory,
        session.agenaSessionId,
        session.targetUrl,
        session.command,
        session.args,
        session.pid,
        session.startedAt,
        session.state,
      ])
    : ''
}
