export const HTML_PREVIEW_ERROR_MESSAGE_TYPE = 'agena:html-preview-error'

const SHIM_MARKER = 'data-agena-html-preview-shim="1"'
const BASE_TAG_RE = /<base\b[^>]*>/i
const HEAD_OPEN_RE = /<head\b[^>]*>/i
const HTML_OPEN_RE = /<html\b[^>]*>/i
const DOCTYPE_RE = /<!doctype\b[^>]*>/i
const META_CHARSET_RE = /<meta\b[^>]*charset\s*=/i

function escapeHtmlAttr(value: string): string {
  return value
    .replace(/&/g, '&amp;')
    .replace(/"/g, '&quot;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
}

function buildSandboxShimScript(): string {
  // Sandboxed iframes without allow-same-origin have an opaque origin where
  // accessing window.localStorage / window.sessionStorage throws SecurityError.
  // Provide an in-memory fallback and forward uncaught runtime errors via postMessage.
  return `<script ${SHIM_MARKER}>(function(){function m(){var s=Object.create(null);return{get length(){return Object.keys(s).length},key:function(i){return Object.keys(s)[i]||null},getItem:function(k){return Object.prototype.hasOwnProperty.call(s,String(k))?s[String(k)]:null},setItem:function(k,v){s[String(k)]=String(v)},removeItem:function(k){delete s[String(k)]},clear:function(){s=Object.create(null)}}}function p(n){try{var t=window[n];if(t){t.setItem('__agena_probe__','1');t.removeItem('__agena_probe__');return}}catch(_e){}try{Object.defineProperty(window,n,{value:m(),configurable:true,writable:true})}catch(_e){}}p('localStorage');p('sessionStorage');function r(msg,src,line,col){try{if(window.parent&&window.parent!==window){window.parent.postMessage({type:'${HTML_PREVIEW_ERROR_MESSAGE_TYPE}',message:String(msg||'Runtime error'),source:src?String(src):undefined,line:typeof line==='number'?line:undefined,column:typeof col==='number'?col:undefined},'*')}}catch(_e){}}window.addEventListener('error',function(e){if(!e)return;r(e.message||(e.error&&e.error.message)||'Script error',e.filename,e.lineno,e.colno)});window.addEventListener('unhandledrejection',function(e){var reason=e&&e.reason;var msg=reason&&typeof reason==='object'&&'message' in reason?reason.message:String(reason||'Unhandled promise rejection');r(msg)})})();<\/script>`
}

function injectIntoHead(html: string, snippet: string): string {
  if (!snippet) return html
  const headMatch = HEAD_OPEN_RE.exec(html)
  if (headMatch) {
    const insertAt = headMatch.index + headMatch[0].length
    return `${html.slice(0, insertAt)}${snippet}${html.slice(insertAt)}`
  }
  const htmlMatch = HTML_OPEN_RE.exec(html)
  if (htmlMatch) {
    const insertAt = htmlMatch.index + htmlMatch[0].length
    return `${html.slice(0, insertAt)}<head>${snippet}</head>${html.slice(insertAt)}`
  }
  const doctypeMatch = DOCTYPE_RE.exec(html)
  if (doctypeMatch) {
    const insertAt = doctypeMatch.index + doctypeMatch[0].length
    return `${html.slice(0, insertAt)}\n<head>${snippet}</head>${html.slice(insertAt)}`
  }
  return `${snippet}${html}`
}

/**
 * Prepares unsaved draft HTML for rendering inside a sandboxed iframe via `srcdoc`.
 * - Injects `<base href="...">` when `baseUrl` is provided and the HTML has no `<base>` tag.
 * - Injects an in-memory `localStorage`/`sessionStorage` fallback shim and a `postMessage`
 *   runtime error reporter.
 * - Idempotent: calling repeatedly with the same output produces the identical string.
 */
export function buildDraftHtmlSrcdoc(html: string, baseUrl?: string): string {
  const source = typeof html === 'string' ? html : ''
  const trimmedBase = String(baseUrl || '').trim()
  const needsBase = Boolean(trimmedBase) && !BASE_TAG_RE.test(source)
  const needsShim = !source.includes(SHIM_MARKER)
  if (!needsBase && !needsShim) return source

  const parts: string[] = []
  if (needsBase) {
    parts.push(`<base href="${escapeHtmlAttr(trimmedBase)}">`)
  }
  if (needsShim) {
    parts.push(buildSandboxShimScript())
  }
  return injectIntoHead(source, parts.join(''))
}

/**
 * Wraps raw HTML snippets into a valid standalone UTF-8 HTML document suitable
 * for opening safely in a new browser tab (via Blob URL).
 */
export function buildSafeNewTabHtml(html: string): string {
  const source = typeof html === 'string' ? html : ''
  const trimmed = source.trim()
  const hasHtmlShell = DOCTYPE_RE.test(trimmed) || HTML_OPEN_RE.test(trimmed)
  if (!hasHtmlShell) {
    return `<!DOCTYPE html>
<html>
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
</head>
<body>
${source}
</body>
</html>`
  }

  if (META_CHARSET_RE.test(source)) {
    return source
  }
  return injectIntoHead(source, '<meta charset="utf-8">')
}

export function appendCacheBustParam(url: string, version: number): string {
  const raw = String(url || '').trim()
  if (!raw) return ''
  const safeVersion = Math.max(0, Math.floor(version))
  if (safeVersion <= 0) return raw
  const isRelative = raw.startsWith('/')
  try {
    const parsed = isRelative ? new URL(raw, 'https://preview.local') : new URL(raw)
    parsed.searchParams.set('v', String(safeVersion))
    return isRelative ? `${parsed.pathname}${parsed.search}${parsed.hash}` : parsed.href
  } catch {
    const sep = raw.includes('?') ? '&' : '?'
    return `${raw}${sep}v=${safeVersion}`
  }
}
