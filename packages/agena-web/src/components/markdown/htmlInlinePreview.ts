import MarkdownIt from 'markdown-it'
import { repairNestedCodeFences } from '@/lib/markdownPlugins'
import { apiFetch, apiJson, apiUrl } from '@/lib/api'
import { fsPathStartsWith, normalizeFsPath, trimTrailingFsSlashes } from '@/lib/path'

/**
 * Sandbox flags for inline chat HTML preview iframes.
 * Intentionally omits `allow-same-origin` so previewed content runs in an
 * opaque origin and can never access workbench cookies, storage, or APIs.
 */
export const INLINE_HTML_IFRAME_SANDBOX =
  'allow-scripts allow-forms allow-downloads allow-popups allow-modals'

/**
 * Sandbox flags for the nested iframe inside a Blob new-tab shell.
 * Because a `blob:` URL inherits the creator's origin, rendering untrusted HTML
 * inside a sandboxed `srcdoc` iframe without `allow-same-origin` ensures the
 * new tab never executes previewed scripts in the workbench origin.
 */
export const NEW_TAB_IFRAME_SANDBOX = 'allow-scripts allow-forms allow-popups allow-modals'

export const DEFAULT_INLINE_PREVIEW_HEIGHT = 440
export const MIN_INLINE_PREVIEW_HEIGHT = 180
export const MAX_INLINE_PREVIEW_HEIGHT = 960
export const MAX_INLINE_HTML_PREVIEWS = 24

export type HtmlPreviewDirective = {
  path?: string
  rootDir?: string
  url?: string
  title?: string
  height?: number
}

export type HtmlInlineSegment =
  | { kind: 'markdown'; key: string; content: string }
  | {
      kind: 'html-snippet'
      key: string
      lang: 'html' | 'htm'
      code: string
      title?: string
      height?: number
    }
  | {
      kind: 'workspace-preview'
      key: string
      directive: HtmlPreviewDirective
      raw: string
      lang: 'agena-preview' | 'html-preview'
    }

export type StaticPreviewAccessRequest = {
  rootDir: string
  entryPath: string
  workbenchOrigin: string
}

export type StaticPreviewAccessResponse = {
  url: string
  baseUrl: string
  token: string
  expiresAt: number
  mode: 'static-path'
}

export type TargetPreviewAccessResponse = {
  url: string
  token: string
  expiresAt: number
  mode: 'proxy-path'
}

export type StaticPreviewTarget = {
  rootDir: string
  entryPath: string
}

const markdownParser = new MarkdownIt({ html: true })
const STORAGE_SHIM_MARKER = 'data-agena-storage-shim'

const STORAGE_SHIM_BODY = `(function(){function makeStore(){var d=Object.create(null);return{get length(){return Object.keys(d).length;},key:function(i){var k=Object.keys(d);return i>=0&&i<k.length?k[i]:null;},getItem:function(k){k=String(k);return Object.prototype.hasOwnProperty.call(d,k)?d[k]:null;},setItem:function(k,v){d[String(k)]=String(v);},removeItem:function(k){delete d[String(k)];},clear:function(){d=Object.create(null);}};}function ensure(name){try{var s=window[name];if(s){var p='__agena_storage_probe__';s.setItem(p,'1');s.removeItem(p);return;}}catch(_e){}try{Object.defineProperty(window,name,{configurable:true,enumerable:true,value:makeStore()});}catch(_e2){}}ensure('localStorage');ensure('sessionStorage');try{void navigator.serviceWorker;}catch(_){try{var sw={controller:null,ready:new Promise(function(){}),register:function(){return Promise.resolve({installing:null,waiting:null,active:null,scope:'/',updateViaCache:'imports',update:function(){return Promise.resolve();},unregister:function(){return Promise.resolve(false);},addEventListener:function(){},removeEventListener:function(){}});},getRegistration:function(){return Promise.resolve(undefined);},getRegistrations:function(){return Promise.resolve([]);},addEventListener:function(){},removeEventListener:function(){},startMessages:function(){}};Object.defineProperty(navigator,'serviceWorker',{configurable:true,enumerable:true,get:function(){return sw;}});}catch(__){}}if(typeof window.origin==='string'&&window.origin==='null'){try{var dc={match:function(){return Promise.resolve(undefined);},matchAll:function(){return Promise.resolve([]);},add:function(){return Promise.resolve();},addAll:function(){return Promise.resolve();},put:function(){return Promise.resolve();},delete:function(){return Promise.resolve(false);},keys:function(){return Promise.resolve([]);}};var cs={open:function(){return Promise.resolve(dc);},match:function(){return Promise.resolve(undefined);},has:function(){return Promise.resolve(false);},delete:function(){return Promise.resolve(false);},keys:function(){return Promise.resolve([]);}};Object.defineProperty(window,'caches',{configurable:true,enumerable:true,value:cs});}catch(_){}}})();`

export const STORAGE_SHIM_TAG = `<script ${STORAGE_SHIM_MARKER}>${STORAGE_SHIM_BODY}</script>`

export function clampPreviewHeight(value: unknown): number | undefined {
  if (typeof value === 'number') {
    if (!Number.isFinite(value) || value <= 0) return undefined
    return Math.min(MAX_INLINE_PREVIEW_HEIGHT, Math.max(MIN_INLINE_PREVIEW_HEIGHT, Math.round(value)))
  }
  if (typeof value === 'string') {
    const trimmed = value.trim().replace(/px$/i, '').trim()
    if (!trimmed) return undefined
    const parsed = Number(trimmed)
    if (!Number.isFinite(parsed) || parsed <= 0) return undefined
    return Math.min(MAX_INLINE_PREVIEW_HEIGHT, Math.max(MIN_INLINE_PREVIEW_HEIGHT, Math.round(parsed)))
  }
  return undefined
}

function stripOptionalQuotes(raw: string): string {
  const trimmed = raw.trim()
  if (
    trimmed.length >= 2 &&
    ((trimmed.startsWith('"') && trimmed.endsWith('"')) || (trimmed.startsWith("'") && trimmed.endsWith("'")))
  ) {
    return trimmed.slice(1, -1).trim()
  }
  return trimmed
}

function isAbsoluteFsPath(path: string): boolean {
  return path.startsWith('/') || /^[A-Za-z]:\//.test(path)
}

function hasDisallowedScheme(raw: string): boolean {
  const trimmed = raw.trim()
  if (/^[A-Za-z]:[\\/]/.test(trimmed)) return false
  return /^[A-Za-z][A-Za-z0-9+.-]*:/.test(trimmed)
}

function hasPathTraversal(normalizedPath: string): boolean {
  return normalizedPath.split('/').some((segment) => segment === '..')
}

function sanitizeDirectivePath(raw: unknown): string | null {
  if (typeof raw !== 'string') return null
  const trimmed = raw.trim()
  if (!trimmed || trimmed.includes('\0') || hasDisallowedScheme(trimmed)) return null
  const normalized = normalizeFsPath(trimmed).replace(/\/{2,}/g, '/')
  const cleaned = normalized.startsWith('./') ? normalized.slice(2) : normalized
  if (!cleaned || hasPathTraversal(cleaned)) return null
  return cleaned
}

function sanitizeRootDir(raw: unknown): string | undefined {
  if (typeof raw !== 'string') return undefined
  const trimmed = raw.trim()
  if (!trimmed || trimmed.includes('\0') || hasDisallowedScheme(trimmed)) return undefined
  const normalized = trimTrailingFsSlashes(trimmed)
  if (!normalized || hasPathTraversal(normalized)) return undefined
  return normalized
}

const DIRECTIVE_FIELD_NAMES = new Set([
  'path',
  'entrypath',
  'entry_path',
  'file',
  'url',
  'target',
  'targeturl',
  'target_url',
  'rootdir',
  'root_dir',
  'root',
  'title',
  'height',
  'port',
  'host',
  'hostname',
  'protocol',
  'scheme',
])

function isBareHostPortUrl(raw: string, allowAnyLabel = false): boolean {
  // Match bare `host:port[/...]` (IPv4, [IPv6], localhost, dotted host, or single-label service host) without a scheme.
  const match =
    /^(localhost|(?:\d{1,3}\.){3}\d{1,3}|\[[0-9a-fA-F:]+\]|[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*):(\d{1,5})(?:[/?#].*)?$/.exec(
      raw,
    )
  if (!match) return false
  const host = match[1]!.toLowerCase()
  const port = Number(match[2]!)
  if (!Number.isInteger(port) || port < 1 || port > 65535) return false
  if (!allowAnyLabel && DIRECTIVE_FIELD_NAMES.has(host)) return false
  return true
}

function sanitizeDirectiveUrl(raw: unknown): string | null {
  if (typeof raw !== 'string') return null
  const trimmed = raw.trim()
  if (!trimmed || trimmed.includes('\0') || /[\r\n]/.test(trimmed)) return null
  const candidate = isBareHostPortUrl(trimmed, true) ? `http://${trimmed}` : trimmed
  let parsed: URL
  try {
    parsed = new URL(candidate)
  } catch {
    return null
  }
  if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return null
  if (!parsed.hostname) return null
  return parsed.href
}

function sanitizePortTargetUrl(
  rawPort: unknown,
  rawHost: unknown,
  rawScheme: unknown,
  rawSubpath: unknown,
): string | null {
  const portNum =
    typeof rawPort === 'number'
      ? rawPort
      : typeof rawPort === 'string' && /^\d{1,5}$/.test(rawPort.trim())
        ? Number(rawPort.trim())
        : NaN
  if (!Number.isInteger(portNum) || portNum < 1 || portNum > 65535) return null
  const schemeRaw = typeof rawScheme === 'string' ? rawScheme.trim().replace(/:$/, '').toLowerCase() : 'http'
  if (schemeRaw !== 'http' && schemeRaw !== 'https') return null
  const hostRaw = typeof rawHost === 'string' && rawHost.trim() ? rawHost.trim() : '127.0.0.1'
  if (/[\s/?#@]/.test(hostRaw)) return null
  const hostFormatted = hostRaw.includes(':') && !hostRaw.startsWith('[') ? `[${hostRaw}]` : hostRaw
  let subpath = '/'
  if (typeof rawSubpath === 'string' && rawSubpath.trim()) {
    const cleanSub = rawSubpath.trim()
    subpath = cleanSub.startsWith('/') ? cleanSub : `/${cleanSub}`
  }
  return sanitizeDirectiveUrl(`${schemeRaw}://${hostFormatted}:${portNum}${subpath}`)
}

/**
 * Parses an `agena-preview` or `html-preview` fenced directive body.
 * Accepts either a JSON object, line-oriented `key: value` pairs
 * (`path` / `entryPath` / `file`, `url` / `target`, `host` + `port`, `rootDir` / `root`, `title`, `height`),
 * or a single-line bare HTML path or `http(s)://` / `host:port` URL.
 */
export function parseHtmlPreviewDirective(raw: string): HtmlPreviewDirective | null {
  const trimmed = String(raw || '').trim()
  if (!trimmed) return null

  let record: Record<string, unknown> | null = null

  if (trimmed.startsWith('{')) {
    try {
      const parsed = JSON.parse(trimmed)
      if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return null
      record = parsed as Record<string, unknown>
    } catch {
      return null
    }
  } else {
    const lines = trimmed
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter((line) => line.length > 0 && !line.startsWith('#') && line !== '---')

    if (lines.length === 0) return null

    if (lines.length === 1) {
      const single = stripOptionalQuotes(lines[0]!)
      if (/^https?:\/\//i.test(single) || isBareHostPortUrl(single, false)) {
        const url = sanitizeDirectiveUrl(single)
        return url ? { url } : null
      }
      if (/^[A-Za-z][A-Za-z0-9+.-]*:\/\//.test(single)) {
        return null
      }
      if (!lines[0]!.includes(':')) {
        const bare = sanitizeDirectivePath(single)
        if (!bare || !/\.html?$/i.test(bare)) return null
        return { path: bare }
      }
    }

    const parsed: Record<string, unknown> = {}
    for (const line of lines) {
      const colonIdx = line.indexOf(':')
      if (colonIdx <= 0) return null
      if (line.slice(colonIdx, colonIdx + 3) === '://') return null
      const key = line.slice(0, colonIdx).trim().toLowerCase()
      const value = stripOptionalQuotes(line.slice(colonIdx + 1))
      if (!key) return null
      parsed[key] = value
    }
    record = parsed
  }

  const getField = (...keys: string[]): unknown => {
    for (const key of keys) {
      if (Object.prototype.hasOwnProperty.call(record, key)) return record![key]
      const lower = key.toLowerCase()
      for (const [k, v] of Object.entries(record!)) {
        if (k.toLowerCase() === lower) return v
      }
    }
    return undefined
  }

  const rawTitle = getField('title')
  const title = typeof rawTitle === 'string' && rawTitle.trim() ? rawTitle.trim() : undefined
  const height = clampPreviewHeight(getField('height'))

  const rawUrl = getField('url', 'target', 'targetUrl', 'target_url')
  if (rawUrl !== undefined) {
    const url = sanitizeDirectiveUrl(rawUrl)
    if (!url) return null
    const directive: HtmlPreviewDirective = { url }
    if (title) directive.title = title
    if (height !== undefined) directive.height = height
    return directive
  }

  const rawPort = getField('port')
  if (rawPort !== undefined) {
    const url = sanitizePortTargetUrl(
      rawPort,
      getField('host', 'hostname'),
      getField('protocol', 'scheme'),
      getField('path'),
    )
    if (!url) return null
    const directive: HtmlPreviewDirective = { url }
    if (title) directive.title = title
    if (height !== undefined) directive.height = height
    return directive
  }

  const path = sanitizeDirectivePath(getField('path', 'entryPath', 'entry_path', 'file'))
  if (!path) return null

  const rootDir = sanitizeRootDir(getField('rootDir', 'root_dir', 'root'))
  const directive: HtmlPreviewDirective = { path }
  if (rootDir) directive.rootDir = rootDir
  if (title) directive.title = title
  if (height !== undefined) directive.height = height
  return directive
}

/**
 * Resolves a parsed directive + optional current workspace directory into the
 * `{ rootDir, entryPath }` pair expected by `POST /api/v1/workbench/preview/static/access`.
 */
export function resolveStaticPreviewTarget(
  directive: HtmlPreviewDirective,
  workspaceDir?: string | null,
): StaticPreviewTarget | null {
  const cleanWorkspace = workspaceDir ? trimTrailingFsSlashes(workspaceDir) : ''
  const path = sanitizeDirectivePath(directive.path)
  if (!path) return null

  if (directive.rootDir) {
    const rootDir = trimTrailingFsSlashes(directive.rootDir)
    let entryPath = path
    if (isAbsoluteFsPath(path)) {
      if (!fsPathStartsWith(path, rootDir)) return null
      entryPath = path.slice(rootDir.length).replace(/^\/+/, '')
    } else {
      entryPath = path.replace(/^\/+/, '')
    }
    if (!entryPath || hasPathTraversal(entryPath)) return null
    return { rootDir, entryPath }
  }

  if (isAbsoluteFsPath(path)) {
    if (cleanWorkspace && fsPathStartsWith(path, cleanWorkspace) && path.length > cleanWorkspace.length) {
      const entryPath = path.slice(cleanWorkspace.length).replace(/^\/+/, '')
      if (entryPath && !hasPathTraversal(entryPath)) {
        return { rootDir: cleanWorkspace, entryPath }
      }
    }
    const lastSlash = path.lastIndexOf('/')
    if (lastSlash <= 0 || lastSlash === path.length - 1) return null
    const rootDir = trimTrailingFsSlashes(path.slice(0, lastSlash))
    const entryPath = path.slice(lastSlash + 1)
    if (!rootDir || !entryPath || hasPathTraversal(entryPath)) return null
    return { rootDir, entryPath }
  }

  if (!cleanWorkspace) return null
  const entryPath = path.replace(/^\/+/, '')
  if (!entryPath || hasPathTraversal(entryPath)) return null
  return { rootDir: cleanWorkspace, entryPath }
}

/**
 * Injects an idempotent in-memory `localStorage` / `sessionStorage` fallback shim
 * so scripts inside an opaque-origin sandboxed iframe do not crash with SecurityError.
 */
export function injectStorageShim(html: string): string {
  const source = String(html || '')
  if (source.includes(STORAGE_SHIM_MARKER)) return source

  const headOpen = /<head(?:\s[^>]*)?>/i.exec(source)
  if (headOpen) {
    const insertAt = headOpen.index + headOpen[0].length
    return `${source.slice(0, insertAt)}\n${STORAGE_SHIM_TAG}\n${source.slice(insertAt)}`
  }

  const htmlOpen = /<html(?:\s[^>]*)?>/i.exec(source)
  if (htmlOpen) {
    const insertAt = htmlOpen.index + htmlOpen[0].length
    return `${source.slice(0, insertAt)}\n${STORAGE_SHIM_TAG}\n${source.slice(insertAt)}`
  }

  const doctype = /<!doctype\s+[^>]*>/i.exec(source)
  if (doctype) {
    const insertAt = doctype.index + doctype[0].length
    return `${source.slice(0, insertAt)}\n${STORAGE_SHIM_TAG}\n${source.slice(insertAt)}`
  }

  return `${STORAGE_SHIM_TAG}\n${source}`
}

export function escapeHtmlAttr(value: string): string {
  return String(value || '')
    .replace(/&/g, '&amp;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
}

export function escapeHtmlText(value: string): string {
  return String(value || '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
}

/**
 * Builds a minimal Blob-compatible HTML shell that hosts the preview inside a
 * sandboxed `srcdoc` iframe (without `allow-same-origin`) so opening in a new
 * tab never runs untrusted preview scripts in the workbench origin.
 */
export function buildSandboxedNewTabHtml(html: string, title = 'HTML Preview'): string {
  const safeTitle = escapeHtmlText(title || 'HTML Preview')
  const shimmed = injectStorageShim(html)
  const safeSrcdoc = escapeHtmlAttr(shimmed)
  return `<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>${safeTitle}</title>
  <style>html,body{margin:0;padding:0;width:100%;height:100%;overflow:hidden;background:#ffffff}iframe{display:block;border:0;width:100%;height:100%}</style>
</head>
<body>
  <iframe sandbox="${NEW_TAB_IFRAME_SANDBOX}" referrerpolicy="no-referrer" srcdoc="${safeSrcdoc}"></iframe>
</body>
</html>`
}

export function openSandboxedHtmlInNewTab(html: string, title = 'HTML Preview'): boolean {
  if (typeof window === 'undefined' || typeof Blob === 'undefined' || typeof URL === 'undefined') {
    return false
  }
  const shellHtml = buildSandboxedNewTabHtml(html, title)
  const blob = new Blob([shellHtml], { type: 'text/html;charset=utf-8' })
  const blobUrl = URL.createObjectURL(blob)
  const opened = window.open(blobUrl, '_blank', 'noopener,noreferrer')
  window.setTimeout(() => {
    URL.revokeObjectURL(blobUrl)
  }, 60_000)
  return opened !== null
}

/**
 * Determines whether a fenced block is closed and safe to render as a live preview.
 * Prevents half-streamed fences (unclosed at EOF) from mounting broken iframes.
 */
export function isFenceClosed(
  lines: string[],
  fromLine: number,
  toLine: number,
  markup: string,
): boolean {
  if (toLine <= fromLine + 1 || !markup) return false
  const closingLine = lines[toLine - 1] || ''
  const fenceChar = markup[0]
  const closingRe =
    fenceChar === '~' ? /^ {0,3}(~{3,})[ \t]*\r?$/ : /^ {0,3}(`{3,})[ \t]*\r?$/
  const match = closingRe.exec(closingLine)
  return !!match && match[1]!.length >= markup.length
}

/**
 * Splits Markdown content into ordinary Markdown segments and complete inline
 * HTML preview cards (`html`/`htm` snippets and `agena-preview`/`html-preview`
 * workspace file directives).
 *
 * Unclosed fences (including actively streaming fences mid-block) are always
 * kept as ordinary Markdown until their closing fence arrives.
 */
export function splitHtmlPreviewSegments(
  content: string,
  streaming = false,
): HtmlInlineSegment[] {
  if (!content || (!content.includes('```') && !content.includes('~~~'))) {
    return [{ kind: 'markdown', key: 'text:0', content }]
  }

  const normalized = repairNestedCodeFences(content, { streaming })
  const lines = normalized.split('\n')
  const offsets = [0]
  for (const line of lines) {
    offsets.push(offsets[offsets.length - 1]! + line.length + 1)
  }

  const segments: HtmlInlineSegment[] = []
  let previous = 0
  let count = 0

  for (const token of markdownParser.parse(normalized, {})) {
    if (token.level !== 0 || !token.map || token.type !== 'fence') continue
    const [from, to] = token.map
    const start = offsets[from]!
    const end = Math.min(offsets[to]!, normalized.length)

    const lang = (token.info.trim().split(/\s+/)[0] || '').toLowerCase()
    if (lang !== 'html' && lang !== 'htm' && lang !== 'agena-preview' && lang !== 'html-preview') {
      continue
    }

    const closed = isFenceClosed(lines, from, to, token.markup)
    // Streaming guard: never preview an unclosed fence; also when streaming,
    // wait until the fence is explicitly closed before mounting an iframe.
    if (!closed) {
      if (streaming && end === normalized.length) continue
      continue
    }

    let next: HtmlInlineSegment | null = null
    if (lang === 'html' || lang === 'htm') {
      if (token.content.trim().length > 0) {
        next = {
          kind: 'html-snippet',
          key: `html-snippet:${start}`,
          lang,
          code: token.content,
        }
      }
    } else {
      const directive = parseHtmlPreviewDirective(token.content)
      if (directive) {
        next = {
          kind: 'workspace-preview',
          key: `workspace-preview:${start}`,
          directive,
          raw: token.content,
          lang,
        }
      }
    }

    if (!next) continue
    if (start > previous) {
      segments.push({
        kind: 'markdown',
        key: `text:${previous}`,
        content: normalized.slice(previous, start),
      })
    }
    segments.push(next)
    previous = end
    if (++count >= MAX_INLINE_HTML_PREVIEWS) break
  }

  if (previous < content.length || segments.length === 0) {
    segments.push({
      kind: 'markdown',
      key: `text:${previous}`,
      content: normalized.slice(previous),
    })
  }

  return segments
}

export async function requestStaticPreviewAccess(
  request: StaticPreviewAccessRequest,
  signal?: AbortSignal,
): Promise<StaticPreviewAccessResponse> {
  return await apiJson<StaticPreviewAccessResponse>('/api/v1/workbench/preview/static/access', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(request),
    signal,
  })
}

export async function requestTargetPreviewAccess(
  targetUrl: string,
  workbenchOrigin: string,
  signal?: AbortSignal,
): Promise<TargetPreviewAccessResponse> {
  return await apiJson<TargetPreviewAccessResponse>('/api/v1/workbench/preview/target/access', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ targetUrl, workbenchOrigin }),
    signal,
  })
}

export async function renewStaticPreviewAccess(token: string): Promise<boolean> {
  const clean = String(token || '').trim()
  if (!clean) return false
  try {
    const resp = await apiFetch(`/api/v1/workbench/preview/static/${encodeURIComponent(clean)}/renew`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: '{}',
    })
    if (resp.status === 404 || resp.status === 403) {
      return false
    }
    return true
  } catch {
    // Transient network error: keep current iframe state rather than tearing it down.
    return true
  }
}

export async function releaseStaticPreviewAccess(token: string): Promise<void> {
  const clean = String(token || '').trim()
  if (!clean) return
  try {
    await apiFetch(`/api/v1/workbench/preview/static/${encodeURIComponent(clean)}`, {
      method: 'DELETE',
      keepalive: true,
    })
  } catch {
    // Best-effort lease release on unmount or refresh.
  }
}

export function resolveStaticPreviewUrl(rawUrl: string): string {
  const trimmed = String(rawUrl || '').trim()
  if (!trimmed) return ''
  if (/^https?:\/\//i.test(trimmed)) return trimmed
  return apiUrl(trimmed)
}
