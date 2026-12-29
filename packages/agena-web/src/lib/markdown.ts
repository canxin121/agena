import MarkdownIt from 'markdown-it'
import texmath from 'markdown-it-texmath'
import katex from 'katex'

import { highlightCodeToHtml } from '@/lib/highlight'
import {
  CODE_COLLAPSE_CHAR_LIMIT,
  CODE_COLLAPSE_LINE_LIMIT,
  CODE_PREVIEW_MAX_CHARS,
  CODE_PREVIEW_MAX_LINES,
  codeBlockPreview,
  codeLineCount,
  normalizeNewlines,
} from '@/lib/textPreview'
import {
  applyCjkFriendlyEmphasis,
  applyGfmAlerts,
  applyInlineDollarGuard,
  applyMathTablePipeProtection,
  applyTaskLists,
  protectFileLinkDestinations,
  repairNestedCodeFences,
} from '@/lib/markdownPlugins'
import { mediaKindFromHref } from '@/lib/workspaceLinks'

function safeLangClass(lang: string | undefined | null): string {
  const raw = typeof lang === 'string' ? lang.trim().toLowerCase() : ''
  if (!raw) return ''
  // Keep class safe + predictable.
  return raw.replace(/[^a-z0-9_+-]/g, '')
}

function escapeHtml(text: string): string {
  return String(text)
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;')
}

/** Preserve the entire source while a rich renderer is deferred or unavailable. */
export function renderMarkdownPlainText(content: string): string {
  return `<div class="whitespace-pre-wrap break-words">${escapeHtml(content)}</div>`
}

export function markdownCodePreview(code: string): string {
  return codeBlockPreview(code, CODE_PREVIEW_MAX_LINES, CODE_PREVIEW_MAX_CHARS)
}

function inlineIcon(name: 'copy' | 'check' | 'chevronDown' | 'chevronUp'): string {
  // Inline SVGs so markdown output stays self-contained (v-html).
  // Keep them simple + consistent with the rest of the UI.
  switch (name) {
    case 'copy':
      return `
<svg class="oc-md-codeblock__icon oc-md-codeblock__icon--copy" viewBox="0 0 24 24" fill="none" xmlns="http://www.w3.org/2000/svg" aria-hidden="true">
  <path d="M8 8V6.2C8 5.54 8.54 5 9.2 5H17.8C18.46 5 19 5.54 19 6.2V14.8C19 15.46 18.46 16 17.8 16H16" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"/>
  <path d="M7.2 9H14.8C15.46 9 16 9.54 16 10.2V17.8C16 18.46 15.46 19 14.8 19H7.2C6.54 19 6 18.46 6 17.8V10.2C6 9.54 6.54 9 7.2 9Z" stroke="currentColor" stroke-width="1.8"/>
</svg>`.trim()
    case 'check':
      return `
<svg class="oc-md-codeblock__icon oc-md-codeblock__icon--check" viewBox="0 0 24 24" fill="none" xmlns="http://www.w3.org/2000/svg" aria-hidden="true">
  <path d="M20 7L10.5 16.5L4 10" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>
</svg>`.trim()
    case 'chevronDown':
      return `
<svg class="oc-md-codeblock__icon oc-md-codeblock__icon--down" viewBox="0 0 24 24" fill="none" xmlns="http://www.w3.org/2000/svg" aria-hidden="true">
  <path d="M6 9L12 15L18 9" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>
</svg>`.trim()
    case 'chevronUp':
      return `
<svg class="oc-md-codeblock__icon oc-md-codeblock__icon--up" viewBox="0 0 24 24" fill="none" xmlns="http://www.w3.org/2000/svg" aria-hidden="true">
  <path d="M6 15L12 9L18 15" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>
</svg>`.trim()
  }
}

export type MarkdownUiLabels = {
  copyTitle: string
  copyCodeAria: string
  copyDiagramSourceAria: string
  toggleCodeAria: string
  toggleDiagramAria: string
  expandTitle: string
  expandCodeAria: string
  expandDiagramAria: string
  expandLinesTitle: (lines: number) => string
}

const DEFAULT_LABELS: MarkdownUiLabels = {
  copyTitle: 'Copy',
  copyCodeAria: 'Copy code',
  copyDiagramSourceAria: 'Copy diagram source',
  toggleCodeAria: 'Toggle code block',
  toggleDiagramAria: 'Toggle diagram',
  expandTitle: 'Expand',
  expandCodeAria: 'Expand code block',
  expandDiagramAria: 'Expand diagram',
  expandLinesTitle: (lines: number) => `Expand (${lines} lines)`,
}

let currentLabels: MarkdownUiLabels = DEFAULT_LABELS

function renderMermaidBlock(code: string): string {
  const normalized = normalizeNewlines(String(code ?? '')).trimEnd()
  const lines = codeLineCount(normalized)
  const large = lines > 24 || normalized.length > 1800
  const expanded = !large

  const srcEsc = escapeHtml(normalized)
  const linesEsc = escapeHtml(String(lines))

  const toggleBtn = large
    ? `
<button tabindex="0" type="button" class="oc-md-codeblock__iconbtn part-action part-action-icon" data-oc-code-action="toggle" aria-expanded="${expanded ? 'true' : 'false'}" aria-label="${escapeHtml(currentLabels.toggleDiagramAria)}" title="${escapeHtml(currentLabels.expandLinesTitle(lines))}">
  ${inlineIcon('chevronDown')}
  ${inlineIcon('chevronUp')}
</button>`.trim()
    : ''

  const moreBtn = large
    ? `
<div class="oc-md-mermaid__morewrap">
  <button tabindex="0" type="button" class="oc-md-codeblock__more part-action part-action-icon" data-oc-code-action="toggle" aria-expanded="${expanded ? 'true' : 'false'}" aria-label="${escapeHtml(currentLabels.expandDiagramAria)}" title="${escapeHtml(currentLabels.expandTitle)}">
    ${inlineIcon('chevronDown')}
  </button>
</div>`.trim()
    : ''

  return `
<div class="not-prose oc-md-mermaid" data-oc-mermaidblock="1" data-oc-expanded="${expanded ? '1' : '0'}" data-oc-large="${large ? '1' : '0'}" data-oc-lines="${linesEsc}" data-oc-mermaid-status="pending">
  <div class="oc-md-codeblock__header part-toolbar">
    <span class="oc-md-codeblock__lang" title="mermaid">mermaid</span>
    <div class="oc-md-codeblock__actions part-actionbar">
      ${toggleBtn}
      <button tabindex="0" type="button" class="oc-md-codeblock__iconbtn part-action part-action-icon" data-oc-code-action="copy" aria-label="${escapeHtml(currentLabels.copyDiagramSourceAria)}" title="${escapeHtml(currentLabels.copyTitle)}">
        ${inlineIcon('copy')}
        ${inlineIcon('check')}
      </button>
    </div>
  </div>
  <div class="oc-md-mermaid__body">
    <div class="oc-md-mermaid__render" data-oc-mermaid-render="1"></div>
    <pre class="oc-md-mermaid__fallback" data-oc-mermaid-fallback="1"><code>${srcEsc}</code></pre>
    <pre class="oc-md-mermaid__source" data-oc-mermaid-source="1">${srcEsc}</pre>
    <div class="oc-md-mermaid__fade" aria-hidden="true"></div>
    ${moreBtn}
  </div>
</div>`.trim()
}

function renderFencedCodeBlock(code: string, lang?: string): string {
  const langClass = safeLangClass(lang)
  const label = langClass || 'text'
  const normalized = normalizeNewlines(String(code ?? ''))
  const lines = codeLineCount(normalized)
  const large = lines > CODE_COLLAPSE_LINE_LIMIT || normalized.length > CODE_COLLAPSE_CHAR_LIMIT
  const expanded = !large
  const preview = large ? markdownCodePreview(normalized) : normalized
  const highlighted = highlightCodeToHtml(preview, langClass)
  const source = preview === normalized ? '' : `<template data-oc-code-source>${escapeHtml(normalized)}</template>`
  const classAttr = langClass ? `language-${langClass}` : ''

  const langEsc = escapeHtml(label)
  const titleEsc = escapeHtml(label)
  const linesEsc = escapeHtml(String(lines))

  const toggleBtn = large
    ? `
<button tabindex="0" type="button" class="oc-md-codeblock__iconbtn part-action part-action-icon" data-oc-code-action="toggle" aria-expanded="${expanded ? 'true' : 'false'}" aria-label="${escapeHtml(currentLabels.toggleCodeAria)}" title="${escapeHtml(currentLabels.expandLinesTitle(lines))}">
  ${inlineIcon('chevronDown')}
  ${inlineIcon('chevronUp')}
</button>`.trim()
    : ''

  const moreBtn = large
    ? `
<div class="oc-md-codeblock__morewrap">
  <button tabindex="0" type="button" class="oc-md-codeblock__more part-action part-action-icon" data-oc-code-action="toggle" aria-expanded="${expanded ? 'true' : 'false'}" aria-label="${escapeHtml(currentLabels.expandCodeAria)}" title="${escapeHtml(currentLabels.expandTitle)}">
    ${inlineIcon('chevronDown')}
  </button>
</div>`.trim()
    : ''

  return `
<div class="not-prose oc-md-codeblock" data-oc-codeblock="1" data-oc-expanded="${expanded ? '1' : '0'}" data-oc-large="${large ? '1' : '0'}" data-oc-lang="${langClass}" data-oc-lines="${linesEsc}">
  <div class="oc-md-codeblock__header part-toolbar">
    <span class="oc-md-codeblock__lang" title="${titleEsc}">${langEsc}</span>
    <div class="oc-md-codeblock__actions part-actionbar">
      ${toggleBtn}
      <button tabindex="0" type="button" class="oc-md-codeblock__iconbtn part-action part-action-icon" data-oc-code-action="copy" aria-label="${escapeHtml(currentLabels.copyCodeAria)}" title="${escapeHtml(currentLabels.copyTitle)}">
        ${inlineIcon('copy')}
        ${inlineIcon('check')}
      </button>
    </div>
  </div>
  <div class="oc-md-codeblock__body">
    <pre class="oc-md-pre" tabindex="0" data-transcript-keyboard-owner="true"><code class="hljs ${classAttr}">${highlighted}</code></pre>
    ${source}
    <div class="oc-md-codeblock__fade" aria-hidden="true"></div>
    ${moreBtn}
  </div>
</div>`.trim()
}

function renderEmbeddedMediaFromImage(kind: 'video' | 'audio', src: string, title: string, alt: string): string {
  const srcEsc = escapeHtml(src)
  const titleAttr = title ? ` title="${escapeHtml(title)}"` : ''
  const ariaAttr = alt ? ` aria-label="${escapeHtml(alt)}"` : ''

  if (kind === 'video') {
    return `<video class="oc-md-media oc-md-media--video" controls preload="none"${titleAttr}${ariaAttr}><source data-oc-md-raw-src="${srcEsc}" /></video>`
  }

  return `<audio class="oc-md-media oc-md-media--audio" controls preload="none"${titleAttr}${ariaAttr}><source data-oc-md-raw-src="${srcEsc}" /></audio>`
}

const BAD_LINK_PROTO_RE = /^(vbscript|javascript|file|data):/
const GOOD_DATA_LINK_RE = /^data:image\/(gif|png|jpeg|webp);/
const GOOD_FILE_LINK_RE = /^file:\/\/\S/

export function validateMarkdownLink(url: string): boolean {
  const normalized = String(url ?? '').trim().toLowerCase()
  return BAD_LINK_PROTO_RE.test(normalized)
    ? GOOD_DATA_LINK_RE.test(normalized) || GOOD_FILE_LINK_RE.test(normalized)
    : true
}

const md = new MarkdownIt({
  html: false,
  breaks: true,
  linkify: true,
  typographer: true,
})
md.validateLink = validateMarkdownLink
// Disable fuzzy domain linkification so bare filenames like `stdio.rs`, `README.md`,
// `script.py`, or `run.sh` are not turned into fake `http://` links.
md.linkify.set({ fuzzyLink: false })
applyCjkFriendlyEmphasis(md)
applyMathTablePipeProtection(md)

// Math: render $...$ and $$...$$ using KaTeX.
// Keep throwOnError disabled so partial/invalid math doesn't break rendering.
md.use(texmath, {
  engine: katex,
  // Support both $...$/$$...$$ and \(...\)/\[...\].
  delimiters: ['dollars', 'brackets'],
  katexOptions: { throwOnError: false },
})
applyInlineDollarGuard(md)
applyTaskLists(md)
applyGfmAlerts(md)

// Render fenced/indented code blocks with a custom UI (lang label, copy, expand).
// This returns fully-formed HTML (safe: markdown-it `html:false` prevents raw HTML injection).
md.renderer.rules.fence = (tokens, idx) => {
  const t = tokens[idx]
  const info = typeof t?.info === 'string' ? t.info : ''
  const lang = info.trim().split(/\s+/).filter(Boolean)[0] || ''
  if (String(lang).trim().toLowerCase() === 'mermaid') {
    return renderMermaidBlock(String(t?.content || ''))
  }
  return renderFencedCodeBlock(String(t?.content || ''), lang)
}
md.renderer.rules.code_block = (tokens, idx) => {
  const t = tokens[idx]
  return renderFencedCodeBlock(String(t?.content || ''), '')
}

const defaultImage = md.renderer.rules.image
md.renderer.rules.image = (tokens, idx, options, env, self) => {
  const token = tokens[idx]
  if (token) {
    const src = String(token.attrGet('src') || '').trim()
    const mediaKind = mediaKindFromHref(src)
    if (mediaKind === 'video' || mediaKind === 'audio') {
      const title = String(token.attrGet('title') || '').trim()
      const alt = String(token.content || '').trim()
      return renderEmbeddedMediaFromImage(mediaKind, src, title, alt)
    }

    token.attrSet('decoding', 'async')
    token.attrSet('loading', 'lazy')
    // Never put the real source into v-html before the visibility observer
    // runs: the browser may start downloading it immediately on insertion.
    token.attrSet('data-oc-md-raw-src', src)
    token.attrSet('src', 'data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==')
  }

  if (defaultImage) return defaultImage(tokens, idx, options, env, self)
  return self.renderToken(tokens, idx, options)
}

// Open links safely by default.
const defaultLinkOpen = md.renderer.rules.link_open
md.renderer.rules.link_open = (tokens, idx, options, env, self) => {
  const token = tokens[idx]
  if (token) {
    token.attrSet('tabindex', '0')
    const href = token.attrGet('href')
    if (href && !href.startsWith('#')) {
      token.attrSet('target', '_blank')
      token.attrSet('rel', 'noreferrer noopener')
    }
  }
  if (defaultLinkOpen) return defaultLinkOpen(tokens, idx, options, env, self)
  return self.renderToken(tokens, idx, options)
}

function slugify(text: string): string {
  return (
    text
      .toLowerCase()
      .trim()
      .replace(/\s+/g, '-')
      // Remove all non-word characters (including ASCII and Unicode punctuation)
      // Keep letters (L), numbers (N), marks (M), and hyphens
      .replace(/[^\p{L}\p{N}\p{M}\-]/gu, '')
      .replace(/\-\-+/g, '-')
      .replace(/^-+|-+$/g, '')
  )
}

// Add IDs to headings for TOC navigation.
md.core.ruler.push('add_heading_ids', (state) => {
  const tokens = state.tokens
  for (let i = 0; i < tokens.length; i++) {
    const token = tokens[i]
    if (token?.type === 'heading_open') {
      const inline = tokens[i + 1]
      if (inline && inline.type === 'inline') {
        const text = inline.content
        const slug = slugify(text)
        if (slug) {
          token.attrSet('data-oc-id', slug)
          // We don't set 'id' to avoid potential global collisions in the DOM,
          // instead we handle clicks on anchors manually in Markdown.vue.
        }
      }
    }
  }
})

export type MarkdownReferences = Record<string, { href: string; title: string }>

function renderMarkdownWithOptions(
  content: string,
  labels?: Partial<MarkdownUiLabels>,
  references?: MarkdownReferences,
  streaming = false,
): string {
  currentLabels = { ...DEFAULT_LABELS, ...(labels || {}) }
  try {
    const normalized = protectFileLinkDestinations(repairNestedCodeFences(String(content ?? ''), { streaming }))
    return md.render(normalized, references ? { references: { ...references } } : {})
  } finally {
    currentLabels = DEFAULT_LABELS
  }
}

export function renderMarkdown(
  content: string,
  labels?: Partial<MarkdownUiLabels>,
  references?: MarkdownReferences,
): string {
  return renderMarkdownWithOptions(content, labels, references, false)
}

/** Cache complete top-level blocks while reparsing the last two blocks.
 * Future reference definitions can change earlier inline content, so those
 * documents deliberately use a whole-document parse. Markdown semantics
 * decide reuse; arbitrary blank lines are never treated as safe boundaries.
 */
export class MarkdownStreamRenderer {
  private source = ''
  private committedOffset = 0
  private stable: string[] = []
  private labelsKey = ''
  parsedBytes = 0

  get retainedCharacters(): number {
    return this.source.length
  }

  render(content: string, labels?: Partial<MarkdownUiLabels>): string[] {
    const key = JSON.stringify({ ...labels, expandLinesTitle: labels?.expandLinesTitle?.(123) })
    if (key !== this.labelsKey || !content.startsWith(this.source)) {
      this.committedOffset = 0
      this.stable = []
    }
    this.labelsKey = key
    this.source = content
    // Reference links, reference images and bracket math may have dependencies
    // outside the tail. Preserve their full-document interpretation.
    if (content.includes('[')) {
      this.committedOffset = 0
      this.stable = []
      this.parsedBytes += content.length
      return [renderMarkdownWithOptions(content, labels, undefined, true)]
    }
    const tail = content.slice(this.committedOffset)
    this.parsedBytes += tail.length
    currentLabels = { ...DEFAULT_LABELS, ...(labels || {}) }
    try {
      const environment = {}
      const normalizedTail = protectFileLinkDestinations(repairNestedCodeFences(tail, { streaming: true }))
      const tokens = md.parse(normalizedTail, environment)
      const blocks = tokens.flatMap((token, index) =>
        token.level === 0 && token.nesting >= 0 && token.map ? [{ token, index }] : [],
      )
      const boundary = blocks.at(-2)
      if (!boundary || boundary.token.map![0] === 0) {
        return [...this.stable, md.renderer.render(tokens, md.options, environment)]
      }
      const line = boundary.token.map![0]
      let offset = 0
      for (let i = 0; i < line; i++) {
        const newline = tail.indexOf('\n', offset)
        if (newline < 0) return [...this.stable, md.renderer.render(tokens, md.options, environment)]
        offset = newline + 1
      }
      this.stable.push(md.renderer.render(tokens.slice(0, boundary.index), md.options, environment))
      this.committedOffset += offset
      return [...this.stable, md.renderer.render(tokens.slice(boundary.index), md.options, environment)]
    } finally {
      currentLabels = DEFAULT_LABELS
    }
  }
}

// Convert markdown into plain text for reasoning parts.
// We intentionally drop fenced/code blocks and images to avoid noisy UI.
export function stripMarkdownToText(content: string): string {
  const src = protectFileLinkDestinations(repairNestedCodeFences(String(content ?? '')))
  if (!src.trim()) return ''

  const tokens = md.parse(src, {})
  const out: string[] = []

  const push = (v: string) => {
    if (!v) return
    out.push(v)
  }

  for (const t of tokens) {
    if (!t) continue
    if (t.type === 'fence' || t.type === 'code_block') continue

    if (t.type === 'inline' && Array.isArray(t.children)) {
      for (const c of t.children) {
        if (!c) continue
        if (c.type === 'text' || c.type === 'code_inline') push(String(c.content || ''))
        if (c.type === 'softbreak' || c.type === 'hardbreak') push('\n')
        // Skip images; link text is already captured by text nodes.
      }
      continue
    }

    // Insert breaks after block-level boundaries.
    if (
      t.type === 'paragraph_close' ||
      t.type === 'heading_close' ||
      t.type === 'blockquote_close' ||
      t.type === 'list_item_close'
    ) {
      push('\n')
    }
  }

  return out
    .join('')
    .split('\n')
    .map((line) => line.trimEnd())
    .join('\n')
    .replace(/\n{3,}/g, '\n\n')
    .trim()
}
