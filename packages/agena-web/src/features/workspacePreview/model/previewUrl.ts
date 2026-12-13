export type WorkspacePreviewViewport = 'desktop' | 'mobile'

const PREVIEW_PROXY_BASE_PREFIX = '/api/v1/workbench/preview/s/'
const PREVIEW_ORIGIN = 'https://preview.local'

const RESERVED_BARE_SCHEMES = new Set([
  'http',
  'https',
  'ws',
  'wss',
  'ftp',
  'ftps',
  'file',
  'javascript',
  'vbscript',
  'data',
  'blob',
  'about',
  'mailto',
  'tel',
  'ssh',
  'git',
])

/**
 * Normalizes bare `host:port[/...]` inputs (such as `127.0.0.1:5173`, `[::1]:3000`,
 * `0.0.0.0:8080`, `192.168.1.50:3000/app`, or `web:3000`) to `http://host:port[/...]`.
 */
export function normalizePreviewTargetInput(raw: string): string {
  const trimmed = String(raw || '').trim()
  if (!trimmed || trimmed.includes('://') || /[\0\r\n]/.test(trimmed)) return trimmed

  const splitIdx = trimmed.search(/[/?#]/)
  const authority = splitIdx >= 0 ? trimmed.slice(0, splitIdx) : trimmed
  if (!authority || authority.includes('@')) return trimmed

  let hostPart = ''
  let portPart = ''
  if (authority.startsWith('[')) {
    const closeIdx = authority.indexOf(']:')
    if (closeIdx < 0) return trimmed
    hostPart = authority.slice(0, closeIdx + 1)
    portPart = authority.slice(closeIdx + 2)
  } else {
    const colonIdx = authority.lastIndexOf(':')
    if (colonIdx <= 0) return trimmed
    hostPart = authority.slice(0, colonIdx)
    portPart = authority.slice(colonIdx + 1)
    if (hostPart.includes(':')) return trimmed
  }

  if (!/^\d{1,5}$/.test(portPart)) return trimmed
  const port = Number(portPart)
  if (!Number.isInteger(port) || port < 1 || port > 65535) return trimmed

  if (!hostPart.startsWith('[')) {
    if (RESERVED_BARE_SCHEMES.has(hostPart.toLowerCase())) return trimmed
    if (!/^[A-Za-z0-9._-]+$/.test(hostPart)) return trimmed
  }

  return `http://${trimmed}`
}

export function normalizePreviewProxyBasePath(input: string): string {
  const raw = String(input || '').trim()
  if (!raw || !raw.startsWith('/')) return ''

  let parsed: URL
  try {
    parsed = new URL(raw, PREVIEW_ORIGIN)
  } catch {
    return ''
  }

  if (parsed.origin !== PREVIEW_ORIGIN) return ''
  if (!parsed.pathname.startsWith(PREVIEW_PROXY_BASE_PREFIX)) return ''

  const pathname = parsed.pathname.endsWith('/') ? parsed.pathname : `${parsed.pathname}/`
  return `${pathname}${parsed.search}${parsed.hash}`
}

/** Legacy control-origin path for authenticated diagnostics only; never load it in an iframe. */
export function buildPreviewFrameSrc(proxyBasePath: string, refreshToken: number): string {
  const normalized = normalizePreviewProxyBasePath(proxyBasePath)
  if (!normalized) return ''

  const parsed = new URL(normalized, PREVIEW_ORIGIN)
  parsed.searchParams.set('__oc_preview_refresh', String(Math.max(0, Math.floor(refreshToken))))
  return `${parsed.pathname}${parsed.search}${parsed.hash}`
}
