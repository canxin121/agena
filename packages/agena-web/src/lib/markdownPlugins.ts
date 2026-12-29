import type MarkdownIt from 'markdown-it'
import type Token from 'markdown-it/lib/token.mjs'

const CJK_OR_NON_SPACE_SCRIPT_RE =
  /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}\p{Script=Bopomofo}\p{Script=Thai}\p{Script=Lao}\p{Script=Khmer}\p{Script=Myanmar}\uFF66-\uFF9F]/u
const CJK_PUNCT_RE =
  /[\u3001-\u303F\uFE30-\uFE6F\uFF01-\uFF0F\uFF1A-\uFF20\uFF3B-\uFF40\uFF5B-\uFF65\u2014\u2018-\u201F\u2026\u00B7]/u
const ASCII_WORD_RE = /[A-Za-z0-9_]/
const FILE_SCHEME_RE = /^file:\/\//i
const TRAILING_QUOTED_TITLE_RE = /^(.+?)([ \t]+(?:"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'))$/
const REF_DEF_FILE_RE = /^([ \t]{0,3}\[[^\]\r\n]+\]:[ \t]*)(file:\/\/[^\r\n]+)$/i
const TASK_MARKER_RE = /^\[([ xX])\] /
const ALERT_MARKER_RE = /^\[!(NOTE|TIP|IMPORTANT|WARNING|CAUTION)\]$/i

const ALERT_LABELS: Record<string, string> = {
  note: 'Note',
  tip: 'Tip',
  important: 'Important',
  warning: 'Warning',
  caution: 'Caution',
}

function isEscaped(text: string, index: number): boolean {
  let backslashes = 0
  for (let i = index - 1; i >= 0 && text.charCodeAt(i) === 0x5c; i--) {
    backslashes++
  }
  return backslashes % 2 === 1
}

function stripBlockquotePrefix(line: string): string {
  let pos = 0
  while (pos < line.length) {
    const start = pos
    let spaces = 0
    while (pos < line.length && spaces < 3 && line.charCodeAt(pos) === 0x20) {
      pos++
      spaces++
    }
    if (line.charCodeAt(pos) !== 0x3e) {
      pos = start
      break
    }
    pos++
    if (line.charCodeAt(pos) === 0x20 || line.charCodeAt(pos) === 0x09) {
      pos++
    }
  }
  return line.slice(pos)
}

function openingFence(line: string): { marker: string; len: number } | null {
  const rest = stripBlockquotePrefix(line)
  let indent = 0
  while (indent < rest.length && rest.charCodeAt(indent) === 0x20) indent++
  if (indent > 3) return null
  const marker = rest[indent]
  if (marker !== '`' && marker !== '~') return null
  let len = 0
  while (indent + len < rest.length && rest[indent + len] === marker) len++
  if (len < 3) return null
  if (marker === '`' && rest.slice(indent + len).includes('`')) return null
  return { marker, len }
}

function isClosingFence(line: string, fence: { marker: string; len: number }): boolean {
  const rest = stripBlockquotePrefix(line)
  let indent = 0
  while (indent < rest.length && rest.charCodeAt(indent) === 0x20) indent++
  if (indent > 3) return false
  let len = 0
  while (indent + len < rest.length && rest[indent + len] === fence.marker) len++
  return len >= fence.len && rest.slice(indent + len).trim() === ''
}

const NESTABLE_FENCE_LANGS = new Set([
  '',
  'markdown',
  'md',
  'mkd',
  'mdown',
  'mdx',
  'text',
  'txt',
  'plain',
  'prompt',
])

const STREAMING_NESTABLE_FENCE_LANGS = new Set(['markdown', 'md', 'mkd', 'mdown', 'mdx'])

type ParsedFenceLine = {
  blockquotePrefix: string
  prefix: string
  marker: '`' | '~'
  len: number
  info: string
  lang: string
  isClosing: boolean
  rawRest: string
}

function parseFenceLine(line: string): ParsedFenceLine | null {
  const rest = stripBlockquotePrefix(line)
  const blockquotePrefix = line.slice(0, line.length - rest.length)
  let indent = 0
  while (indent < rest.length && rest.charCodeAt(indent) === 0x20) indent++
  if (indent > 3) return null
  const marker = rest[indent]
  if (marker !== '`' && marker !== '~') return null
  let len = 0
  while (indent + len < rest.length && rest[indent + len] === marker) len++
  if (len < 3) return null
  const rawRest = rest.slice(indent + len)
  const info = rawRest.trim()
  if (marker === '`' && info.includes('`')) return null
  const lang = (info.split(/\s+/, 1)[0] || '').toLowerCase()
  return {
    blockquotePrefix,
    prefix: line.slice(0, blockquotePrefix.length + indent),
    marker,
    len,
    info,
    lang,
    isClosing: info === '',
    rawRest,
  }
}

function hasUnclosedCommonMarkFence(lines: string[], startIndex: number): boolean {
  let open: { blockquotePrefix: string; marker: '`' | '~'; len: number } | null = null
  for (let i = startIndex; i < lines.length; i++) {
    const parsed = parseFenceLine(lines[i]!)
    if (!parsed) continue
    if (open) {
      if (
        parsed.isClosing &&
        parsed.blockquotePrefix === open.blockquotePrefix &&
        parsed.marker === open.marker &&
        parsed.len >= open.len
      ) {
        open = null
      }
      continue
    }
    open = {
      blockquotePrefix: parsed.blockquotePrefix,
      marker: parsed.marker,
      len: parsed.len,
    }
  }
  return open !== null
}

/** Upgrade outer container fences (e.g. ```markdown) to a longer delimiter when
 * they wrap nested same-length language-tagged fences (e.g. ```bash ... ```),
 * preventing CommonMark from prematurely closing the outer block on the first
 * inner closing fence and leaving a dangling empty code block at the end. */
export function repairNestedCodeFences(markdown: string, options?: { streaming?: boolean }): string {
  if (!markdown || (!markdown.includes('```') && !markdown.includes('~~~'))) return markdown

  const lines = markdown.split('\n')
  const streaming = options?.streaming === true
  let changed = false

  for (let i = 0; i < lines.length; i++) {
    const outer = parseFenceLine(lines[i]!)
    if (!outer) continue

    if (!NESTABLE_FENCE_LANGS.has(outer.lang)) {
      for (let j = i + 1; j < lines.length; j++) {
        const candidate = parseFenceLine(lines[j]!)
        if (
          candidate &&
          candidate.isClosing &&
          candidate.blockquotePrefix === outer.blockquotePrefix &&
          candidate.marker === outer.marker &&
          candidate.len >= outer.len
        ) {
          i = j
          break
        }
        if (j === lines.length - 1) i = j
      }
      continue
    }

    const innerStack: number[] = []
    let matchedInnerCount = 0
    let maxInnerLen = 0
    let outerCloseIdx = -1
    let firstCommonMarkCloseIdx = -1

    for (let j = i + 1; j < lines.length; j++) {
      const candidate = parseFenceLine(lines[j]!)
      if (
        !candidate ||
        candidate.blockquotePrefix !== outer.blockquotePrefix ||
        candidate.marker !== outer.marker
      ) {
        continue
      }

      if (candidate.isClosing) {
        if (firstCommonMarkCloseIdx === -1 && candidate.len >= outer.len) {
          firstCommonMarkCloseIdx = j
        }
        if (innerStack.length > 0) {
          if (candidate.len >= innerStack[innerStack.length - 1]!) {
            innerStack.pop()
            matchedInnerCount++
            if (candidate.len > maxInnerLen) maxInnerLen = candidate.len
          }
        } else if (candidate.len >= outer.len) {
          outerCloseIdx = j
          break
        }
      } else if (candidate.len >= outer.len) {
        innerStack.push(candidate.len)
        if (candidate.len > maxInnerLen) maxInnerLen = candidate.len
      }
    }

    if (outerCloseIdx !== -1 && matchedInnerCount > 0) {
      const bareGuardTriggered =
        outer.lang === '' &&
        !hasUnclosedCommonMarkFence(lines, i) &&
        hasUnclosedCommonMarkFence(lines, outerCloseIdx + 1)

      if (!bareGuardTriggered) {
        const targetLen = Math.max(outer.len, maxInnerLen) + 1
        const closing = parseFenceLine(lines[outerCloseIdx]!)!
        lines[i] = outer.prefix + outer.marker.repeat(targetLen) + outer.rawRest
        lines[outerCloseIdx] = closing.prefix + closing.marker.repeat(targetLen) + closing.rawRest
        changed = true
        i = outerCloseIdx
        continue
      }
    } else if (
      outerCloseIdx === -1 &&
      matchedInnerCount > 0 &&
      streaming &&
      STREAMING_NESTABLE_FENCE_LANGS.has(outer.lang)
    ) {
      const targetLen = Math.max(outer.len, maxInnerLen) + 1
      lines[i] = outer.prefix + outer.marker.repeat(targetLen) + outer.rawRest
      changed = true
      break
    }

    i = firstCommonMarkCloseIdx !== -1 ? firstCommonMarkCloseIdx : lines.length - 1
  }

  return changed ? lines.join('\n') : markdown
}

function wrapBareFileDestination(rawInner: string): string | null {
  const trimmed = rawInner.trim()
  if (!FILE_SCHEME_RE.test(trimmed)) return null
  let urlPart = trimmed
  let titlePart = ''
  const titleMatch = TRAILING_QUOTED_TITLE_RE.exec(trimmed)
  if (titleMatch) {
    urlPart = titleMatch[1]!
    titlePart = titleMatch[2]!
  }
  if (!FILE_SCHEME_RE.test(urlPart)) return null
  if (!/[ \t()]/.test(urlPart)) return null
  if (/[<>\r\n]/.test(urlPart)) return null
  return `<${urlPart}>${titlePart}`
}

function protectFileLinksInLine(line: string): string {
  if (!/file:\/\//i.test(line)) return line

  const refMatch = REF_DEF_FILE_RE.exec(line)
  if (refMatch) {
    const wrapped = wrapBareFileDestination(refMatch[2]!)
    if (wrapped) return `${refMatch[1]}${wrapped}`
    return line
  }

  let out = ''
  let i = 0
  let codeSpanLen = 0

  while (i < line.length) {
    if (line.charCodeAt(i) === 0x60 && !isEscaped(line, i)) {
      let run = 0
      while (i + run < line.length && line.charCodeAt(i + run) === 0x60) run++
      if (codeSpanLen === run) codeSpanLen = 0
      else if (codeSpanLen === 0) codeSpanLen = run
      out += line.slice(i, i + run)
      i += run
      continue
    }

    if (
      codeSpanLen === 0 &&
      line.charCodeAt(i) === 0x5d &&
      line.charCodeAt(i + 1) === 0x28 &&
      !isEscaped(line, i)
    ) {
      const destStart = i + 2
      if (FILE_SCHEME_RE.test(line.slice(destStart))) {
        let depth = 1
        let j = destStart
        while (j < line.length && depth > 0) {
          const code = line.charCodeAt(j)
          if (code === 0x5c) {
            j += 2
            continue
          }
          if (code === 0x28) depth++
          else if (code === 0x29) depth--
          j++
        }
        if (depth === 0) {
          const closeIdx = j - 1
          const inner = line.slice(destStart, closeIdx)
          const wrapped = wrapBareFileDestination(inner)
          if (wrapped) {
            out += `](${wrapped})`
            i = closeIdx + 1
            continue
          }
        }
      }
    }

    out += line[i]
    i++
  }

  return out
}

/** Wrap bare `file://` link destinations containing spaces or inner parentheses
 * in CommonMark `<...>` angle brackets so Markdown parsers do not fall back to
 * raw text. Skips fenced code blocks and inline code spans. */
export function protectFileLinkDestinations(markdown: string): string {
  if (!/file:\/\//i.test(markdown)) return markdown

  const lines = markdown.split('\n')
  let fence: { marker: string; len: number } | null = null
  let changed = false

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]!
    if (fence) {
      if (isClosingFence(line, fence)) fence = null
      continue
    }
    const opened = openingFence(line)
    if (opened) {
      fence = opened
      continue
    }
    const updated = protectFileLinksInLine(line)
    if (updated !== line) {
      lines[i] = updated
      changed = true
    }
  }

  return changed ? lines.join('\n') : markdown
}

function isCjkChar(codePoint: number): boolean {
  if (codePoint < 0x0e00) return false
  return CJK_OR_NON_SPACE_SCRIPT_RE.test(String.fromCodePoint(codePoint))
}

function isCjkPunct(codePoint: number): boolean {
  if (codePoint < 0x00b7) return false
  return CJK_PUNCT_RE.test(String.fromCodePoint(codePoint))
}

/** Enable CJK-friendly `*` emphasis flanking rules so Chinese/Japanese/Korean
 * prose with adjacent punctuation (e.g. `**中文（括号）**测试`, `**提示：**正文`,
 * `**「引号」**测试`, `**`code`（说明）**测试`) renders as emphasis instead of
 * literal asterisks, while keeping `_` intraword-safe (`foo_bar_baz`). */
export function applyCjkFriendlyEmphasis(md: MarkdownIt): void {
  const BaseState = md.inline.State
  const { isWhiteSpace, isPunctChar, isMdAsciiPunct } = md.utils

  class CjkFriendlyStateInline extends BaseState {
    override scanDelims(start: number, canSplitWord: boolean) {
      const marker = this.src.charCodeAt(start)
      if (marker !== 0x2a) {
        return super.scanDelims(start, canSplitWord)
      }

      const max = this.posMax

      let lastChar: number
      if (start === 0) {
        lastChar = 0x20
      } else if (start === 1) {
        lastChar = this.src.charCodeAt(0)
        if ((lastChar & 0xf800) === 0xd800) lastChar = 0xfffd
      } else {
        lastChar = this.src.charCodeAt(start - 1)
        if ((lastChar & 0xfc00) === 0xdc00) {
          const highSurr = this.src.charCodeAt(start - 2)
          lastChar =
            (highSurr & 0xfc00) === 0xd800
              ? 0x10000 + ((highSurr - 0xd800) << 10) + (lastChar - 0xdc00)
              : 0xfffd
        } else if ((lastChar & 0xfc00) === 0xd800) {
          lastChar = 0xfffd
        }
      }

      let pos = start
      while (pos < max && this.src.charCodeAt(pos) === marker) pos++
      const count = pos - start

      let nextChar = pos < max ? this.src.charCodeAt(pos) : 0x20
      if ((nextChar & 0xfc00) === 0xd800) {
        const lowSurr = this.src.charCodeAt(pos + 1)
        nextChar =
          (lowSurr & 0xfc00) === 0xdc00
            ? 0x10000 + ((nextChar - 0xd800) << 10) + (lowSurr - 0xdc00)
            : 0xfffd
      } else if ((nextChar & 0xfc00) === 0xdc00) {
        nextChar = 0xfffd
      }

      const isLastPunctChar = isMdAsciiPunct(lastChar) || isPunctChar(String.fromCodePoint(lastChar))
      const isNextPunctChar = isMdAsciiPunct(nextChar) || isPunctChar(String.fromCodePoint(nextChar))
      const isLastWhiteSpace = isWhiteSpace(lastChar)
      const isNextWhiteSpace = isWhiteSpace(nextChar)

      const cjkLeftFlanking =
        !isNextWhiteSpace && isNextPunctChar && (isCjkChar(lastChar) || isCjkPunct(nextChar))
      const cjkRightFlanking =
        !isLastWhiteSpace && isLastPunctChar && (isCjkChar(nextChar) || isCjkPunct(lastChar))

      const leftFlanking =
        (!isNextWhiteSpace && (!isNextPunctChar || isLastWhiteSpace || isLastPunctChar)) || cjkLeftFlanking
      const rightFlanking =
        (!isLastWhiteSpace && (!isLastPunctChar || isNextWhiteSpace || isNextPunctChar)) || cjkRightFlanking

      const can_open = leftFlanking && (canSplitWord || !rightFlanking || isLastPunctChar)
      const can_close = rightFlanking && (canSplitWord || !leftFlanking || isNextPunctChar)

      return { can_open, can_close, length: count }
    }
  }

  md.inline.State = CjkFriendlyStateInline as typeof md.inline.State
}

function findInlineMathClose(line: string, start: number, closing: '$' | '$$' | '\\)'): number {
  let i = start
  while (i < line.length) {
    if (closing === '\\)') {
      if (line.startsWith('\\)', i) && !isEscaped(line, i)) return i
      i++
      continue
    }
    const len = closing.length
    if (line.startsWith(closing, i) && !isEscaped(line, i)) {
      if (len === 2) return i
      const prev = i > 0 ? line[i - 1]! : ''
      const next = i + 1 < line.length ? line[i + 1]! : ''
      if (next !== '$' && prev !== '' && !/\s/.test(prev) && !ASCII_WORD_RE.test(next)) {
        return i
      }
    }
    i++
  }
  return -1
}

function protectMathPipesInLine(line: string, sentinel: string): string {
  if (!line.includes('|') || (!line.includes('$') && !line.includes('\\('))) return line

  let out = ''
  let i = 0
  let codeSpanLen = 0
  let changed = false

  while (i < line.length) {
    if (line.charCodeAt(i) === 0x60 && !isEscaped(line, i)) {
      let run = 0
      while (i + run < line.length && line.charCodeAt(i + run) === 0x60) run++
      if (codeSpanLen === run) codeSpanLen = 0
      else if (codeSpanLen === 0) codeSpanLen = run
      out += line.slice(i, i + run)
      i += run
      continue
    }

    if (codeSpanLen === 0) {
      let openLen = 0
      let closing: '$' | '$$' | '\\)' | null = null
      if (line.charCodeAt(i) === 0x24 && !isEscaped(line, i)) {
        let run = 0
        while (i + run < line.length && line.charCodeAt(i + run) === 0x24) run++
        if (run === 1 && i + 1 < line.length && !/\s/.test(line[i + 1]!)) {
          openLen = 1
          closing = '$'
        } else if (run === 2) {
          openLen = 2
          closing = '$$'
        } else {
          out += line.slice(i, i + run)
          i += run
          continue
        }
      } else if (line.startsWith('\\(', i) && !isEscaped(line, i)) {
        openLen = 2
        closing = '\\)'
      }

      if (closing) {
        const closeIdx = findInlineMathClose(line, i + openLen, closing)
        if (closeIdx > i + openLen) {
          const body = line.slice(i + openLen, closeIdx)
          const replaced = body.includes('|') ? body.replace(/\|/g, sentinel) : body
          if (replaced !== body) changed = true
          out += line.slice(i, i + openLen) + replaced + closing
          i = closeIdx + closing.length
          continue
        }
      }
    }

    out += line[i]
    i++
  }

  return changed ? out : line
}

function choosePipeSentinel(source: string): string {
  let code = 0xe001
  while (source.includes(String.fromCharCode(code))) code++
  return String.fromCharCode(code)
}

/** Prevent GFM table cell splitting from breaking inline math containing `|`
 * (such as `| $|x| + |y|$ | 1 |`). Restores the original `|` before inline rules run. */
export function applyMathTablePipeProtection(md: MarkdownIt): void {
  md.core.ruler.before('block', 'protect_math_table_pipes', (state) => {
    const src = state.src
    if (!src.includes('|') || (!src.includes('$') && !src.includes('\\('))) return

    const sentinel = choosePipeSentinel(src)
    const lines = src.split('\n')
    let fence: { marker: string; len: number } | null = null
    let changed = false

    for (let i = 0; i < lines.length; i++) {
      const line = lines[i]!
      if (fence) {
        if (isClosingFence(line, fence)) fence = null
        continue
      }
      const opened = openingFence(line)
      if (opened) {
        fence = opened
        continue
      }
      const updated = protectMathPipesInLine(line, sentinel)
      if (updated !== line) {
        lines[i] = updated
        changed = true
      }
    }

    if (changed) {
      state.src = lines.join('\n')
      ;(state.env as Record<string, unknown>).__ocMathPipeSentinel = sentinel
    }
  })

  md.core.ruler.before('inline', 'restore_math_table_pipes', (state) => {
    const sentinel = (state.env as Record<string, unknown>).__ocMathPipeSentinel
    if (typeof sentinel !== 'string' || !sentinel) return
    const restore = (tokens: Token[] | null) => {
      if (!tokens) return
      for (const token of tokens) {
        if (token.content && token.content.includes(sentinel)) {
          token.content = token.content.split(sentinel).join('|')
        }
        if (token.children) restore(token.children)
      }
    }
    restore(state.tokens)
  })
}

/** Guard single-dollar inline math against env vars / currency pairs such as
 * `$HOME/bin和$PATH/bin` or `成本 $a 和 $b` where the closing `$` is immediately
 * followed by an ASCII identifier/digit character. */
export function applyInlineDollarGuard(md: MarkdownIt): void {
  md.inline.ruler.before('math_inline', 'guard_inline_dollar_word_boundary', (state, silent) => {
    const pos = state.pos
    const src = state.src
    if (src.charCodeAt(pos) !== 0x24) return false
    // Leave `$$...$$` display math to texmath.
    if (src.charCodeAt(pos + 1) === 0x24) return false
    if (pos > 0 && isEscaped(src, pos)) return false

    const next = src[pos + 1]
    if (!next || /\s/.test(next)) return false

    // Find the first unescaped `$` on the same line that texmath would try to pair with.
    let close = pos + 1
    while (close < state.posMax) {
      const ch = src.charCodeAt(close)
      if (ch === 0x0a || ch === 0x0d) return false
      if (ch === 0x24 && !isEscaped(src, close)) {
        const afterClose = close + 1 < state.posMax ? src[close + 1]! : ''
        if (afterClose && ASCII_WORD_RE.test(afterClose)) {
          if (!silent) state.pending += '$'
          state.pos = pos + 1
          return true
        }
        return false
      }
      close++
    }
    return false
  })
}

/** Render GFM task list items (`- [ ] todo`, `- [x] done`) as accessible
 * disabled checkboxes, matching the TUI transcript renderer. */
export function applyTaskLists(md: MarkdownIt): void {
  md.core.ruler.after('inline', 'gfm_task_lists', (state) => {
    const tokens = state.tokens
    const listStack: Token[] = []

    for (let i = 0; i < tokens.length; i++) {
      const token = tokens[i]!
      if (token.type === 'bullet_list_open' || token.type === 'ordered_list_open') {
        listStack.push(token)
        continue
      }
      if (token.type === 'bullet_list_close' || token.type === 'ordered_list_close') {
        listStack.pop()
        continue
      }
      if (token.type !== 'list_item_open') continue

      const paragraph = tokens[i + 1]
      const inline = tokens[i + 2]
      if (paragraph?.type !== 'paragraph_open' || inline?.type !== 'inline' || !inline.children?.length) {
        continue
      }
      const firstChild = inline.children[0]
      if (!firstChild || firstChild.type !== 'text') continue
      const match = TASK_MARKER_RE.exec(firstChild.content)
      if (!match) continue

      const checked = match[1]!.toLowerCase() === 'x'
      firstChild.content = firstChild.content.slice(match[0].length)
      inline.content = inline.content.replace(TASK_MARKER_RE, '')

      const checkbox = new state.Token('html_inline', '', 0)
      checkbox.content = `<input class="oc-md-task-checkbox" type="checkbox" disabled${checked ? ' checked' : ''} aria-label="${checked ? 'Completed task' : 'Incomplete task'}" />`
      inline.children.unshift(checkbox)

      token.attrJoin('class', 'oc-md-task-item')
      const parentList = listStack[listStack.length - 1]
      if (parentList) {
        const existing = (parentList.attrGet('class') || '').split(/\s+/)
        if (!existing.includes('oc-md-task-list')) {
          parentList.attrJoin('class', 'oc-md-task-list')
        }
      }
    }
  })
}

/** Render GitHub-style blockquote alerts (`> [!NOTE]`, `> [!TIP]`, `> [!IMPORTANT]`,
 * `> [!WARNING]`, `> [!CAUTION]`) with semantic classes and a title bar. */
export function applyGfmAlerts(md: MarkdownIt): void {
  md.core.ruler.after('inline', 'gfm_alerts', (state) => {
    const tokens = state.tokens
    for (let i = 0; i < tokens.length; i++) {
      const quoteOpen = tokens[i]
      if (quoteOpen?.type !== 'blockquote_open') continue

      const paragraphOpen = tokens[i + 1]
      const inline = tokens[i + 2]
      const paragraphClose = tokens[i + 3]
      if (
        paragraphOpen?.type !== 'paragraph_open' ||
        inline?.type !== 'inline' ||
        paragraphClose?.type !== 'paragraph_close' ||
        !inline.children?.length
      ) {
        continue
      }

      const first = inline.children[0]
      if (!first || first.type !== 'text') continue
      const match = ALERT_MARKER_RE.exec(first.content.trim())
      if (!match) continue

      const second = inline.children[1]
      const hasBodyInSameParagraph = second && (second.type === 'softbreak' || second.type === 'hardbreak')
      if (inline.children.length > 1 && !hasBodyInSameParagraph) continue

      const kind = match[1]!.toLowerCase()
      const label = ALERT_LABELS[kind] || match[1]!
      quoteOpen.attrJoin('class', `oc-md-alert oc-md-alert--${kind}`)
      quoteOpen.attrSet('data-oc-alert', kind)

      const titleOpen = new state.Token('paragraph_open', 'p', 1)
      titleOpen.attrJoin('class', 'oc-md-alert__title')
      titleOpen.attrSet('data-oc-alert-title', kind)
      const titleInline = new state.Token('inline', '', 0)
      titleInline.content = label
      const titleText = new state.Token('text', '', 0)
      titleText.content = label
      titleInline.children = [titleText]
      const titleClose = new state.Token('paragraph_close', 'p', -1)

      if (hasBodyInSameParagraph) {
        inline.children = inline.children.slice(2)
        inline.content = inline.content.replace(/^\[!(?:NOTE|TIP|IMPORTANT|WARNING|CAUTION)\][ \t]*\r?\n?/i, '')
        tokens.splice(i + 1, 0, titleOpen, titleInline, titleClose)
        i += 3
      } else {
        tokens.splice(i + 1, 3, titleOpen, titleInline, titleClose)
        i += 2
      }
    }
  })
}
