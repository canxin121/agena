const NON_MEDIA_TEXT_EXTENSIONS = new Set([
  'ts',
  'tsx',
  'mts',
  'cts',
  'js',
  'jsx',
  'mjs',
  'cjs',
  'html',
  'htm',
  'xhtml',
  'css',
  'scss',
  'sass',
  'less',
  'styl',
  'stylus',
  'vue',
  'svelte',
  'astro',
  'xml',
  'xsl',
  'xslt',
  'xsd',
  'dtd',
  'plist',
  'qml',
  'rs',
  'go',
  'mod',
  'sum',
  'py',
  'pyi',
  'pyw',
  'pyx',
  'pxd',
  'pxi',
  'rb',
  'erb',
  'rake',
  'gemspec',
  'php',
  'phtml',
  'java',
  'kt',
  'kts',
  'scala',
  'sc',
  'groovy',
  'gradle',
  'c',
  'h',
  'cc',
  'cpp',
  'cxx',
  'hh',
  'hpp',
  'hxx',
  'm',
  'mm',
  'cs',
  'fs',
  'fsi',
  'fsx',
  'swift',
  'dart',
  'lua',
  'pl',
  'pm',
  'pod',
  'r',
  'rmd',
  'jl',
  'hs',
  'lhs',
  'ex',
  'exs',
  'erl',
  'hrl',
  'clj',
  'cljs',
  'cljc',
  'edn',
  'lisp',
  'cl',
  'el',
  'scm',
  'ss',
  'rkt',
  'ml',
  'mli',
  're',
  'rei',
  'nim',
  'zig',
  'v',
  'sv',
  'svh',
  'vhdl',
  'vhd',
  'cr',
  'sol',
  'asm',
  's',
  'dts',
  'dtsi',
  'proto',
  'thrift',
  'graphql',
  'gql',
  'sql',
  'psql',
  'plsql',
  'wgsl',
  'glsl',
  'hlsl',
  'cmake',
  'mk',
  'nix',
  'tf',
  'tfvars',
  'hcl',
  'pp',
  'sh',
  'bash',
  'zsh',
  'fish',
  'ps1',
  'psm1',
  'bat',
  'cmd',
  'json',
  'jsonc',
  'json5',
  'jsonl',
  'ndjson',
  'geojson',
  'yaml',
  'yml',
  'toml',
  'ini',
  'cfg',
  'conf',
  'config',
  'env',
  'properties',
  'csv',
  'tsv',
  'lock',
  'md',
  'mdx',
  'markdown',
  'mdown',
  'mkd',
  'txt',
  'text',
  'rst',
  'adoc',
  'asciidoc',
  'org',
  'tex',
  'latex',
  'bib',
  'log',
  'diff',
  'patch',
  'srt',
  'vtt',
])

export type AttachmentResourceKind = 'file' | 'image' | 'audio' | 'video' | 'pdf'
export type AttachmentPreviewMediaKind = 'image' | 'video' | 'audio' | 'file'

function extensionFromHint(value: string): string {
  const base = (String(value || '').trim().split(/[\\/]/).pop() || '').split(/[?#]/)[0]?.trim() || ''
  const dot = base.lastIndexOf('.')
  return dot > 0 && dot < base.length - 1 ? base.slice(dot + 1).toLowerCase() : ''
}

function baseMimeType(mime: string): string {
  return String(mime || '')
    .split(';')[0]
    ?.trim()
    .toLowerCase() || ''
}

export function isNonMediaCodeOrTextFilename(filenameOrPath: string): boolean {
  const ext = extensionFromHint(filenameOrPath)
  return ext !== '' && NON_MEDIA_TEXT_EXTENSIONS.has(ext)
}

export function textMimeForFilename(filenameOrPath: string): string {
  switch (extensionFromHint(filenameOrPath)) {
    case 'ts':
    case 'mts':
    case 'cts':
      return 'text/typescript'
    case 'tsx':
      return 'text/tsx'
    case 'js':
    case 'mjs':
    case 'cjs':
      return 'text/javascript'
    case 'jsx':
      return 'text/jsx'
    case 'json':
    case 'jsonc':
    case 'json5':
    case 'jsonl':
    case 'ndjson':
    case 'geojson':
      return 'application/json'
    case 'yaml':
    case 'yml':
      return 'text/yaml'
    case 'md':
    case 'mdx':
    case 'markdown':
    case 'mdown':
    case 'mkd':
      return 'text/markdown'
    case 'html':
    case 'htm':
    case 'xhtml':
      return 'text/html'
    case 'css':
      return 'text/css'
    case 'csv':
      return 'text/csv'
    case 'xml':
    case 'xsl':
    case 'xslt':
    case 'xsd':
    case 'plist':
      return 'application/xml'
    default:
      return 'text/plain'
  }
}

/**
 * Corrects OS/browser/IANA extension-collision media MIME types for known
 * source-code and plain-text files (for example `.ts`/`.mts` reported as
 * `video/mp2t`, `.dts` as `audio/vnd.dts`, or `go.mod` as `audio/x-mod`).
 */
export function normalizeAttachmentMime(mime: string, filenameOrPath: string): string {
  const trimmed = String(mime || '').trim()
  const base = baseMimeType(trimmed)
  if (
    (base.startsWith('video/') || base.startsWith('audio/') || base.startsWith('image/')) &&
    isNonMediaCodeOrTextFilename(filenameOrPath)
  ) {
    return textMimeForFilename(filenameOrPath)
  }
  return trimmed
}

export function attachmentResourceKind(mime: string, filenameOrPath: string): AttachmentResourceKind {
  const normalized = normalizeAttachmentMime(mime, filenameOrPath)
  if (isNonMediaCodeOrTextFilename(filenameOrPath)) return 'file'
  const mediaType = baseMimeType(normalized)
  if (mediaType.startsWith('image/')) return 'image'
  if (mediaType.startsWith('audio/')) return 'audio'
  if (mediaType.startsWith('video/')) return 'video'
  if (mediaType === 'application/pdf' || extensionFromHint(filenameOrPath) === 'pdf') return 'pdf'
  return 'file'
}

export function classifyAttachmentPreviewMedia(attachment: {
  kind?: string
  mime?: string
  label?: string
  path?: string
}): AttachmentPreviewMediaKind {
  const hint = attachment.path || attachment.label || ''
  if (isNonMediaCodeOrTextFilename(hint)) return 'file'
  const mime = baseMimeType(normalizeAttachmentMime(attachment.mime || '', hint))
  const kind = String(attachment.kind || '')
    .trim()
    .toLowerCase()
  const label = String(attachment.label || '').trim()
  const isImage =
    mime && mime !== 'application/octet-stream'
      ? mime.startsWith('image/')
      : kind === 'image' || /\.(png|jpe?g|gif|webp|avif|svg|bmp|ico|tiff?)$/i.test(label)
  if (isImage) return 'image'
  if (kind === 'video' || mime.startsWith('video/') || /\.(mp4|webm|mov|m4v|ogv)$/i.test(label)) {
    return 'video'
  }
  if (kind === 'audio' || mime.startsWith('audio/') || /\.(mp3|wav|m4a|ogg|flac|aac|opus)$/i.test(label)) {
    return 'audio'
  }
  return 'file'
}
