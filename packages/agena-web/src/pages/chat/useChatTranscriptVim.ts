import {
  computed,
  nextTick,
  onBeforeUnmount,
  onMounted,
  reactive,
  ref,
  shallowRef,
  useId,
  watch,
  type ComputedRef,
  type Ref,
} from 'vue'
import { syncKeySet } from '@/lib/reactiveKeySet'

import type { RenderBlock, TranscriptDisplayPart } from '@/components/chat/messageList.types'
import { copyTextToClipboard } from '@/lib/clipboard'
import { isImeComposing } from '@/lib/imeKeyboard'
import { hasOpenKeyboardOverlay } from '@/lib/keyboardNavigation'
import { getComposerInput, type ComposerExpose } from './composerInput'
import {
  lastTranscriptMessagePart,
  resolveTranscriptPageTarget,
  transcriptScrollBoundary,
} from './transcriptNavigation'
import { resolveTranscriptVimAction, type TranscriptVimAction, type TranscriptVimMode } from './transcriptVim'
import { copySelectionBelongsToRoot } from './transcriptCopyOwnership'
import {
  collectTranscriptSearchMatches,
  nextTranscriptSearchMatchIndex,
  type TranscriptSearchMatch,
} from './transcriptSearch'
import { MAX_TRANSCRIPT_SEARCH_HIGHLIGHT_RANGES, transcriptSearchHighlightRanges } from './transcriptSearchHighlights'
import {
  clampTranscriptOffset,
  findTranscriptCharacter,
  moveTranscriptGrapheme,
  moveTranscriptWord,
  transcriptGraphemes,
  transcriptLinePosition,
  transcriptLineRange,
  transcriptOffsetAtLineColumn,
  transcriptParagraphRange,
  transcriptSelectionEnd,
  transcriptSelectionText,
  transcriptVisualLineRange,
  transcriptWordRange,
} from './transcriptTextCursor'
import {
  transcriptBoundaryOnVisualRow,
  transcriptCaretBoundaryAtPoint,
  transcriptDomBoundaryForOffset,
  transcriptProjectionOffsetForBoundary,
  transcriptTextProjection,
  transcriptVisualRows,
  type TranscriptDomBoundary,
  type TranscriptTextProjection,
  type TranscriptVisualRow,
} from './transcriptDomCursor'
import { focusTranscriptPartControl, transcriptNativeControl } from './transcriptControls'
import {
  actionCursorNeighbour,
  focusTranscriptAction,
  transcriptActionControl,
  transcriptActionControls,
  transcriptActionRect,
  type ActionCursorDirection,
} from './transcriptActionCursor'

type ToastsLike = { push: (kind: 'success' | 'error' | 'info', message: string, duration?: number) => void }

type PendingFind = { direction: 'forward' | 'backward'; till: boolean; count: number }
type LastFind = PendingFind & { target: string }
type CursorPoint = { key: string; offset: number }
type TextEntry = CursorPoint & {
  element: HTMLElement
  projection: TranscriptTextProjection
  text: string
  start: number
  end: number
}
type TextModel = { entries: TextEntry[]; text: string }

const NODE_SELECTOR = '[data-transcript-node][data-transcript-key]'
const MESSAGE_SELECTOR = '[data-transcript-node="message"][data-transcript-key]'

type CssHighlightRegistry = {
  set: (name: string, highlight: unknown) => void
  delete: (name: string) => boolean
}

type HighlightConstructor = new (...ranges: Range[]) => unknown

function isEditable(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false
  return target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement || target.isContentEditable
}

function cssEscape(value: string): string {
  if (typeof CSS !== 'undefined' && typeof CSS.escape === 'function') return CSS.escape(value)
  return value.replace(/["\\]/g, '\\$&')
}

function ensureTranscriptHighlightStyle(id: string, visual: string, search: string, active: string) {
  if (typeof document === 'undefined' || document.getElementById(id)) return
  const head = document.head
  if (!head) return
  const style = document.createElement('style')
  style.id = id
  style.textContent = `
::highlight(${visual}) {
  background: oklch(var(--primary) / 0.24);
  color: inherit;
}
::highlight(${search}) {
  background: rgb(251 191 36 / 0.32);
  color: inherit;
}
::highlight(${active}) {
  background: rgb(245 158 11 / 0.65);
  color: inherit;
}`
  head.append(style)
}

export function useChatTranscriptVim(opts: {
  enabled?: Readonly<Ref<boolean>>
  pageRef: Ref<HTMLElement | null>
  scrollEl: Ref<HTMLElement | null>
  composerRef: Ref<ComposerExpose | null>
  searchInputRef: Ref<HTMLInputElement | null>
  selectedSessionId: ComputedRef<string | null>
  renderBlocks: ComputedRef<RenderBlock[]>
  draft: Ref<string>
  clearComposer: () => void
  canAbort: ComputedRef<boolean>
  abortRun: () => void | Promise<void>
  toggleHelp: () => void
  openPlan: () => void
  togglePart: (part: TranscriptDisplayPart, expanded: boolean) => void
  isPartExpanded: (part: TranscriptDisplayPart) => boolean
  toasts: ToastsLike
}) {
  const highlightId = useId().replace(/[^a-zA-Z0-9_-]/g, '-')
  const VISUAL_BLOCK_HIGHLIGHT = `agena-vim-block-${highlightId}`
  const SEARCH_HIGHLIGHT = `agena-search-${highlightId}`
  const ACTIVE_SEARCH_HIGHLIGHT = `agena-search-active-${highlightId}`
  const highlightStyleId = `agena-transcript-highlights-${highlightId}`
  const mode = ref<TranscriptVimMode>('NAVIGATE')
  const activeNodeKey = ref('')
  const visualAnchorKey = ref('')
  const cursorOffset = ref(0)
  const preferredViewportX = ref<number | null>(null)
  const visualAnchorOffset = ref(0)
  const countPrefix = ref('')
  const pendingCommand = ref('')
  const pendingFind = ref<PendingFind | null>(null)
  const lastFind = ref<LastFind | null>(null)
  const lastVisualRange = ref<{ anchor: CursorPoint; head: CursorPoint; mode: TranscriptVimMode } | null>(null)
  const searchOpen = ref(false)
  const searchQuery = ref('')
  const searchForward = ref(true)
  const searchMatches = shallowRef<TranscriptSearchMatch[]>([])
  const searchKeys = reactive(new Set<string>())
  watch(
    searchMatches,
    (matches) =>
      syncKeySet(
        searchKeys,
        matches.map((match) => match.key),
      ),
    { flush: 'sync' },
  )
  const searchMatchIndex = ref(-1)
  const jumpHistory = ref<CursorPoint[]>([])
  const jumpHistoryIndex = ref(0)
  const commandEcho = ref('')
  let placementFrame = 0
  let scrollFollowFrame = 0
  let scrollSuppressionFrame = 0
  let scrollFollowSuppressed = false
  let cursorScreenAnchor: { x: number; y: number } | null = null
  let mouseSelecting = false
  let mouseSelection: { anchor: CursorPoint; head: CursorPoint } | null = null
  let mouseSelectionPointerStart: { x: number; y: number } | null = null
  let mouseSelectionMoved = false
  let suppressMouseClickUntil = 0
  const mounted = ref(false)
  let transcriptResizeObserver: ResizeObserver | null = null
  let cachedTextModel: TextModel | null = null
  let textProjections = new WeakMap<HTMLElement, TranscriptTextProjection>()

  function textProjection(element: HTMLElement): TranscriptTextProjection {
    let projection = textProjections.get(element)
    if (!projection) {
      projection = transcriptTextProjection(element)
      // Do not cache an empty projection when the node actually holds text
      // (e.g. skipped layout under content-visibility: auto while offscreen).
      if (projection.text || !element.textContent?.trim()) {
        textProjections.set(element, projection)
      }
    }
    return projection
  }

  // Vim mode is a switch, not a constant. Every visual side effect below is
  // gated on the same source of truth the key handler uses, so the transcript
  // can run as an ordinary scrollable document without modal chrome.
  function vimActive(): boolean {
    return !opts.enabled || opts.enabled.value
  }

  function invalidateTextModel() {
    cachedTextModel = null
  }

  function suppressScrollFollow() {
    scrollFollowSuppressed = true
    if (scrollSuppressionFrame) window.cancelAnimationFrame(scrollSuppressionFrame)
    scrollSuppressionFrame = window.requestAnimationFrame(() => {
      scrollSuppressionFrame = window.requestAnimationFrame(() => {
        scrollSuppressionFrame = 0
        scrollFollowSuppressed = false
        scheduleCursorPlacement()
      })
    })
  }

  function scheduleCursorPlacement() {
    if (placementFrame) window.cancelAnimationFrame(placementFrame)
    placementFrame = window.requestAnimationFrame(() => {
      placementFrame = 0
      syncNativeSelection()
    })
  }

  function nodeElements(): HTMLElement[] {
    const root = opts.pageRef.value
    if (!root) return []
    return Array.from(root.querySelectorAll<HTMLElement>(NODE_SELECTOR)).filter(
      (element) => element.offsetParent !== null,
    )
  }

  function messageElements(): HTMLElement[] {
    const root = opts.pageRef.value
    if (!root) return []
    return Array.from(root.querySelectorAll<HTMLElement>(MESSAGE_SELECTOR)).filter(
      (element) => element.offsetParent !== null,
    )
  }

  function cursorElements(): HTMLElement[] {
    const nodes = nodeElements()
    // Part rows own the cursor model. The synthetic folded-activity row is a
    // part row as well: it carries the "load more parts" control, so the
    // keyboard must be able to move onto it and activate it with Enter.
    const parts = nodes.filter((element) => element.dataset.transcriptNode === 'part')
    if (parts.length) return parts
    return nodes.filter((element) => element.dataset.transcriptNode === 'message')
  }

  function keyForElement(element: HTMLElement | null | undefined): string {
    return String(element?.dataset.transcriptKey || '').trim()
  }

  function elementForKey(key: string): HTMLElement | null {
    const root = opts.pageRef.value
    if (!root || !key) return null
    return root.querySelector<HTMLElement>(`[data-transcript-key="${cssEscape(key)}"]`)
  }

  function activeElement(): HTMLElement | null {
    return elementForKey(activeNodeKey.value)
  }

  function textEntries(): TextModel {
    if (cachedTextModel) return cachedTextModel
    const entries: TextEntry[] = []
    let combined = ''
    for (const element of cursorElements()) {
      const key = keyForElement(element)
      const projection = textProjection(element)
      const value = projection.text
      if (!key || !value) continue
      if (combined) combined += '\n'
      const start = combined.length
      combined += value
      entries.push({ key, offset: 0, element, projection, text: value, start, end: combined.length })
    }
    cachedTextModel = { entries, text: combined }
    return cachedTextModel
  }

  // Pointer selection and cursor painting only need one row. Building the
  // document model here forces layout of every offscreen message, including
  // content-visibility subtrees, on every disclosure click.
  function textEntryForKey(key: string): TextEntry | null {
    const element = elementForKey(key)
    if (!element || element.offsetParent === null) return null
    if (element.dataset.transcriptNode === 'message' && element.querySelector('[data-transcript-node="part"]'))
      return null
    const projection = textProjection(element)
    if (!projection.text) return null
    return { key, offset: 0, element, projection, text: projection.text, start: 0, end: projection.text.length }
  }

  function activeTextEntry(preferTail = false): TextEntry | null {
    const active = textEntryForKey(activeNodeKey.value)
    if (active) return active
    const model = textEntries()
    let entry = model.entries.find((candidate) => candidate.key === activeNodeKey.value)
    if (!entry) {
      const messageId = activeElement()?.dataset.messageId || ''
      const matching = model.entries.filter((candidate) => candidate.element.dataset.messageId === messageId)
      entry = preferTail ? matching.at(-1) : matching[0]
    }
    return entry || (preferTail ? model.entries.at(-1) : model.entries[0]) || null
  }

  function cursorPoint(): CursorPoint | null {
    const entry = activeTextEntry()
    if (!entry) return null
    return { key: entry.key, offset: clampTranscriptOffset(entry.text, cursorOffset.value) }
  }

  function globalOffsetForPoint(point: CursorPoint, model = textEntries()): number | null {
    const entry = model.entries.find((candidate) => candidate.key === point.key)
    if (!entry) return null
    return entry.start + clampTranscriptOffset(entry.text, point.offset)
  }

  function pointForGlobalOffset(
    offset: number,
    direction: 'forward' | 'backward' = 'forward',
    model = textEntries(),
  ): CursorPoint | null {
    if (!model.entries.length) return null
    const target = Math.max(0, Math.min(model.text.length, offset))
    let entry = model.entries.find((candidate) => target >= candidate.start && target < candidate.end)
    if (!entry) {
      entry =
        direction === 'backward'
          ? [...model.entries].reverse().find((candidate) => candidate.end <= target) || model.entries[0]
          : model.entries.find((candidate) => candidate.start >= target) || model.entries.at(-1)
    }
    if (!entry) return null
    return { key: entry.key, offset: clampTranscriptOffset(entry.text, target - entry.start) }
  }

  function setCursorPoint(point: CursorPoint | null, options?: { center?: boolean; preserveX?: boolean }) {
    if (!point) return
    const entry = textEntries().entries.find((candidate) => candidate.key === point.key)
    if (!entry) return
    activeNodeKey.value = point.key
    cursorOffset.value = clampTranscriptOffset(entry.text, point.offset)
    suppressScrollFollow()
    entry.element.focus({ preventScroll: true })
    revealCursorPoint({ key: entry.key, offset: cursorOffset.value }, Boolean(options?.center))
    syncNativeSelection({ updatePreferredX: !options?.preserveX })
  }

  function ensureActive(preferTail = true): HTMLElement | null {
    const existing = activeElement()
    if (existing) return existing
    const nodes = cursorElements()
    const selected = preferTail ? nodes.at(-1) : nodes[0]
    if (!selected) {
      activeNodeKey.value = ''
      return null
    }
    activeNodeKey.value = keyForElement(selected)
    const text = transcriptTextProjection(selected).text
    cursorOffset.value = preferTail && text ? transcriptLineRange(text, text.length).start : 0
    preferredViewportX.value = null
    return selected
  }

  function pushJumpMark() {
    const point = cursorPoint()
    if (!point) return
    const current = jumpHistory.value.slice(0, jumpHistoryIndex.value)
    const previous = current.at(-1)
    if (!previous || previous.key !== point.key || previous.offset !== point.offset) current.push(point)
    jumpHistory.value = current.slice(-80)
    jumpHistoryIndex.value = jumpHistory.value.length
  }

  function selectElement(
    element: HTMLElement | null,
    options?: { center?: boolean; recordJump?: boolean; offset?: number; preserveX?: boolean },
  ) {
    if (!element) return
    const key = keyForElement(element)
    if (!key) return
    if (options?.recordJump) pushJumpMark()
    const changed = activeNodeKey.value !== key
    activeNodeKey.value = key
    const text = transcriptTextProjection(element).text
    if (typeof options?.offset === 'number') cursorOffset.value = clampTranscriptOffset(text, options.offset)
    else if (changed) cursorOffset.value = 0
    suppressScrollFollow()
    element.focus({ preventScroll: true })
    if (textEntries().entries.some((entry) => entry.key === key)) {
      revealCursorPoint({ key, offset: cursorOffset.value }, Boolean(options?.center))
    } else {
      element.scrollIntoView({ behavior: 'auto', block: options?.center ? 'center' : 'nearest', inline: 'nearest' })
    }
    if (mode.value.startsWith('VISUAL') && !visualAnchorKey.value) visualAnchorKey.value = key
    syncNativeSelection({ updatePreferredX: !options?.preserveX })
  }

  function selectNode(key: string) {
    if (!vimActive() || !key) return
    const changed = activeNodeKey.value !== key
    activeNodeKey.value = key
    if (changed) {
      cursorOffset.value = 0
      preferredViewportX.value = null
    }
    if (mode.value.startsWith('VISUAL') && !visualAnchorKey.value) {
      visualAnchorKey.value = key
      visualAnchorOffset.value = cursorOffset.value
    }
    // pointerdown, focus and click can all select the same disclosure. Wait
    // for Vue's patch and paint the cursor once against the final DOM.
    scheduleCursorPlacement()
  }

  function nodeIndex(key: string, nodes = nodeElements()): number {
    return nodes.findIndex((element) => keyForElement(element) === key)
  }

  function pointForDomBoundary(boundary: TranscriptDomBoundary, model = textEntries()): CursorPoint | null {
    const owner = boundary.node.parentElement?.closest<HTMLElement>(NODE_SELECTOR)
    let entry = owner ? model.entries.find((candidate) => candidate.key === keyForElement(owner)) : undefined
    if (!entry) entry = model.entries.find((candidate) => candidate.element.contains(boundary.node))
    if (!entry) return null

    let offset = transcriptProjectionOffsetForBoundary(entry.element, boundary, entry.projection)
    if (offset === null) return null
    // A browser caret at the end of a text node belongs to the character on
    // its left in Normal mode. This also keeps synthetic block separators out
    // of the set of cursor destinations.
    const segment = entry.projection.segments.find(
      (candidate) =>
        candidate.node === boundary.node &&
        boundary.offset >= candidate.nodeStart &&
        boundary.offset <= candidate.nodeEnd,
    )
    if (segment && boundary.offset === segment.nodeEnd && segment.nodeEnd > segment.nodeStart) {
      offset = Math.max(segment.start, offset - 1)
    }
    return { key: entry.key, offset: clampTranscriptOffset(entry.text, offset) }
  }

  function rowIndexForRect(rows: TranscriptVisualRow[], rect: DOMRect): number {
    const centerY = (rect.top + rect.bottom) / 2
    let bestIndex = -1
    let bestDistance = Number.POSITIVE_INFINITY
    for (let index = 0; index < rows.length; index += 1) {
      const row = rows[index]
      if (!row) continue
      const overlap = Math.min(row.bottom, rect.bottom) - Math.max(row.top, rect.top)
      const distance = overlap > 0 ? 0 : Math.abs(row.centerY - centerY)
      if (distance < bestDistance) {
        bestDistance = distance
        bestIndex = index
      }
    }
    return bestIndex
  }

  function rectIsOnVisualRow(row: TranscriptVisualRow, rect: DOMRect): boolean {
    const overlap = Math.min(row.bottom, rect.bottom) - Math.max(row.top, rect.top)
    return overlap >= Math.min(row.height, rect.height) * 0.4
  }

  function pointForVisualRow(row: TranscriptVisualRow, preferredX: number): CursorPoint | null {
    const model = textEntries()
    const boundary = transcriptBoundaryOnVisualRow(row, preferredX)
    return boundary ? pointForDomBoundary(boundary, model) : null
  }

  function visualRowsForMove(direction: 'up' | 'down', count: number): TranscriptVisualRow[] {
    const elements = cursorElements()
    const point = cursorPoint()
    const index = point ? elements.findIndex((element) => keyForElement(element) === point.key) : -1
    if (index < 0) return []
    const reach = Math.max(2, count + 1)
    const start = direction === 'up' ? Math.max(0, index - reach) : Math.max(0, index - 1)
    const end =
      direction === 'down' ? Math.min(elements.length, index + reach + 1) : Math.min(elements.length, index + 2)
    return transcriptVisualRows(elements.slice(start, end))
  }

  function takeCount(defaultValue = 1): number {
    const parsed = Number.parseInt(countPrefix.value, 10)
    countPrefix.value = ''
    return Number.isFinite(parsed) && parsed > 0 ? parsed : defaultValue
  }

  function moveHorizontal(forward: boolean, count = takeCount()) {
    const entry = activeTextEntry()
    if (!entry) return
    const offset = moveTranscriptGrapheme(entry.text, cursorOffset.value, forward, count)
    const boundary = transcriptDomBoundaryForOffset(entry.element, offset, 'forward', entry.projection)
    const control = transcriptActionControl(boundary?.node.parentElement || null)
    if (!mode.value.startsWith('VISUAL') && control && transcriptActionControls(entry.element).includes(control)) {
      focusTranscriptAction(control)
      return
    }
    setCursorPoint({ key: entry.key, offset })
  }

  function moveVisualLines(direction: 'up' | 'down', count = takeCount(), options?: { reveal?: boolean }) {
    const point = cursorPoint()
    const rect = point ? cursorRectForPoint(point) : null
    const rows = visualRowsForMove(direction, count)
    if (!point || !rect || !rows.length) return
    const currentIndex = rowIndexForRect(rows, rect)
    if (currentIndex < 0) return
    const delta = (direction === 'down' ? 1 : -1) * Math.max(1, count)
    const targetIndex = Math.max(0, Math.min(rows.length - 1, currentIndex + delta))
    const targetX = preferredViewportX.value ?? rect.left
    const target = rows[targetIndex] ? pointForVisualRow(rows[targetIndex], targetX) : null
    if (!target) return
    if (options?.reveal === false) {
      installCursorWithoutReveal(target, { updatePreferredX: false })
    } else {
      setCursorPoint(target, { preserveX: true })
    }
    preferredViewportX.value = targetX
  }

  function moveWord(action: Extract<TranscriptVimAction, { type: 'word' }>, count = takeCount()) {
    const model = textEntries()
    const point = cursorPoint()
    if (!point) return
    const global = globalOffsetForPoint(point, model)
    if (global === null) return
    const target = moveTranscriptWord(model.text, global, {
      forward: action.direction === 'forward',
      toEnd: action.edge === 'end',
      bigWord: action.big,
      count,
    })
    setCursorPoint(pointForGlobalOffset(target, action.direction, model))
  }

  function moveToLineEdge(edge: 'start' | 'first-non-blank' | 'end') {
    const point = cursorPoint()
    const rect = point ? cursorRectForPoint(point) : null
    const element = point ? elementForKey(point.key) : null
    const rows = element ? transcriptVisualRows([element]) : []
    if (!point || !rect || !rows.length) return
    const row = rows[rowIndexForRect(rows, rect)]
    if (!row) return
    const targetX = edge === 'end' ? row.right : row.left
    let target = pointForVisualRow(row, targetX)
    if (!target) return

    if (edge === 'first-non-blank') {
      const entry = textEntries().entries.find((candidate) => candidate.key === target?.key)
      if (entry) {
        const graphemes = transcriptGraphemes(entry.text)
        let index = graphemes.findIndex((grapheme) => target && grapheme.start === target.offset)
        while (index >= 0 && /^\s$/u.test(graphemes[index]?.text || '')) {
          const next = graphemes[index + 1]
          if (!next) break
          const candidate = { key: entry.key, offset: next.start }
          const candidateRect = cursorRectForPoint(candidate)
          if (!candidateRect || !rectIsOnVisualRow(row, candidateRect)) break
          target = candidate
          index += 1
        }
      }
    }
    setCursorPoint(target)
  }

  function moveMessage(delta: number, count = takeCount()) {
    const messages = messageElements()
    if (!messages.length) return
    const activeMessageId = activeElement()?.dataset.messageId || ''
    let index = messages.findIndex((element) => element.dataset.messageId === activeMessageId)
    if (index < 0) index = delta > 0 ? -1 : messages.length
    const next = Math.max(0, Math.min(messages.length - 1, index + delta * count))
    pushJumpMark()
    const message = messages[next]
    const messageId = message?.dataset.messageId || ''
    // Message jumps are conversation-level navigation, not activity-fold
    // navigation. The first visible row of an assistant reply may be the
    // synthetic "expand N more" marker, which is useful for normal movement
    // but is not the content the user is trying to read. Always land on the
    // newest visible real part of the destination message; this keeps Ctrl+J
    // and Ctrl+K useful when a reply has a folded activity prefix.
    const candidates = textEntries().entries.filter((entry) => entry.element.dataset.messageId === messageId)
    const target = lastTranscriptMessagePart(
      candidates,
      (entry) => entry.element.dataset.partKind === 'activity_summary',
    )
    if (target)
      setCursorPoint({
        key: target.key,
        offset: transcriptLineRange(target.text, target.text.length).start,
      })
    else selectElement(message)
  }

  function toggleCurrentPart() {
    const entry = activeTextEntry()
    const boundary = entry
      ? transcriptDomBoundaryForOffset(entry.element, cursorOffset.value, 'forward', entry.projection)
      : null
    const control = transcriptActionControl(boundary?.node.parentElement || null)
    // Enter belongs to the object under the cursor. In particular, prose in
    // an expanded part must never collapse its containing operation.
    if (control && !control.matches(':disabled, [aria-disabled="true"]')) {
      control.click()
      return
    }
    if (activeElement()?.dataset.partKind === 'activity_summary')
      activeElement()?.querySelector<HTMLButtonElement>('[data-transcript-toggle="true"]')?.click()
  }

  function focusedAction(): HTMLElement | null {
    const target = document.activeElement
    if (!(target instanceof HTMLElement) || !opts.scrollEl.value?.contains(target)) return null
    return transcriptActionControl(target)
  }

  type ActionStop = { control: HTMLElement } | { row: TranscriptVisualRow }

  /** Text keeps its grapheme cursor; native actions are atomic spatial stops. */
  function moveActionCursor(direction: ActionCursorDirection): boolean {
    const horizontal = direction === 'left' || direction === 'right'
    const nativeFocus = document.activeElement
    if (
      horizontal &&
      nativeFocus instanceof HTMLElement &&
      nativeFocus.matches(`${NODE_SELECTOR}[data-part-kind="activity_summary"]`)
    ) {
      const group = nativeFocus.querySelector<HTMLElement>('[data-part-controls="true"]')
      if (group && focusTranscriptPartControl(group, direction === 'right' ? 1 : -1)) {
        takeCount()
        removeCursorOverlay()
        return true
      }
    }
    const focused = focusedAction()
    const point = cursorPoint()
    const entry = activeTextEntry()
    const boundary =
      entry && point ? transcriptDomBoundaryForOffset(entry.element, point.offset, 'forward', entry.projection) : null
    const candidate = focused || transcriptActionControl(boundary?.node.parentElement || null)
    const current = candidate && !candidate.matches(':disabled, [aria-disabled="true"]') ? candidate : null
    const origin = current ? transcriptActionRect(current) : point ? cursorRectForPoint(point) : null
    if (!origin) return false
    if (horizontal && !current) return false
    // Loading rows have an explicit DOM-order control group. Entering the
    // row from its native summary starts at the first loading action; spatial
    // distance must not skip that action in favour of its adjacent input.
    const loadingGroup = current?.closest<HTMLElement>('[data-part-controls="true"]')
    const loadingOwner = current?.closest<HTMLElement>(NODE_SELECTOR)
    if (
      horizontal &&
      current &&
      loadingGroup &&
      focusTranscriptPartControl(loadingGroup, direction === 'right' ? 1 : -1, current)
    ) {
      takeCount()
      removeCursorOverlay()
      return true
    }
    if (horizontal && current && !loadingGroup && loadingOwner?.dataset.partKind === 'activity_summary') {
      const group = loadingOwner.querySelector<HTMLElement>('[data-part-controls="true"]')
      if (group && focusTranscriptPartControl(group, direction === 'right' ? 1 : -1)) {
        takeCount()
        removeCursorOverlay()
        return true
      }
    }

    const elements = cursorElements()
    const owner = current?.closest<HTMLElement>(NODE_SELECTOR) || activeElement()
    const index = owner ? elements.indexOf(owner) : -1
    const count = Math.max(1, Number.parseInt(countPrefix.value, 10) || 1)
    const nearby =
      index < 0
        ? [opts.scrollEl.value].filter((el): el is HTMLElement => Boolean(el))
        : elements.slice(Math.max(0, index - count - 2), index + count + 3)
    const controls = [...new Set(nearby.flatMap(transcriptActionControls))]
    const controlSet = new Set(controls)
    const rows = transcriptVisualRows(nearby).flatMap((row) => {
      const fragments = row.fragments.filter((fragment) => {
        const control = transcriptActionControl(fragment.node.parentElement)
        return !control || !controlSet.has(control)
      })
      if (!fragments.length) return []
      return [
        {
          ...row,
          fragments,
          left: Math.min(...fragments.map((fragment) => fragment.rect.left)),
          right: Math.max(...fragments.map((fragment) => fragment.rect.right)),
        },
      ]
    })
    const stops: { value: ActionStop; rect: DOMRect | TranscriptVisualRow }[] = [
      ...controls
        .filter((control) => control !== current)
        .map((control) => ({ value: { control }, rect: transcriptActionRect(control) })),
      ...rows.map((row) => ({ value: { row }, rect: row })),
    ]
    const x = preferredViewportX.value ?? origin.left
    let target = actionCursorNeighbour(origin, stops, direction, x)
    if (!target && horizontal && current) {
      // A single-column choice list still supports h/l, one choice per step.
      const position = controls.indexOf(current)
      const next = controls[position + (direction === 'right' ? 1 : -1)]
      if (next) target = { control: next }
    }
    if (!target) {
      if (current) takeCount()
      return Boolean(current)
    }
    takeCount()
    let destination: ActionStop = target
    for (let step = 1; step < count; step++) {
      const currentStop: ActionStop = destination
      const rect = 'control' in currentStop ? transcriptActionRect(currentStop.control) : currentStop.row
      let next: ActionStop | null = actionCursorNeighbour(
        rect,
        stops.filter((stop) =>
          'control' in currentStop && 'control' in stop.value
            ? stop.value.control !== currentStop.control
            : 'row' in currentStop && 'row' in stop.value
              ? stop.value.row !== currentStop.row
              : true,
        ),
        direction,
        x,
      )
      if (!next && horizontal && 'control' in currentStop) {
        const position = controls.indexOf(currentStop.control)
        const control = controls[position + (direction === 'right' ? 1 : -1)]
        if (control) next = { control }
      }
      if (!next) break
      destination = next
    }
    if ('control' in destination) {
      const part = destination.control.closest<HTMLElement>(NODE_SELECTOR)
      if (part) activeNodeKey.value = keyForElement(part)
      focusTranscriptAction(destination.control)
      removeCursorOverlay()
    } else {
      setCursorPoint(pointForVisualRow(destination.row, x), { preserveX: true })
    }
    preferredViewportX.value = x
    return true
  }

  function onActionCursorKeydown(event: KeyboardEvent) {
    if (
      !vimActive() ||
      isImeComposing(event) ||
      event.defaultPrevented ||
      event.ctrlKey ||
      event.metaKey ||
      event.altKey ||
      event.shiftKey ||
      pendingFind.value ||
      pendingCommand.value ||
      mode.value.startsWith('VISUAL') ||
      !(event.target instanceof Element) ||
      !opts.scrollEl.value?.contains(event.target) ||
      (isEditable(event.target) && !event.target.matches('input[type="radio"], input[type="checkbox"]')) ||
      event.target.closest(
        'select, .xterm, [data-transcript-native-keys="true"], [data-transcript-keyboard-owner="true"]',
      )
    )
      return
    if (focusedAction() && (/^[1-9]$/.test(event.key) || (event.key === '0' && countPrefix.value))) {
      countPrefix.value += event.key
      commandEcho.value = ''
      event.preventDefault()
      event.stopPropagation()
      return
    }
    const directions: Record<string, ActionCursorDirection> = {
      h: 'left',
      ArrowLeft: 'left',
      l: 'right',
      ArrowRight: 'right',
      k: 'up',
      ArrowUp: 'up',
      j: 'down',
      ArrowDown: 'down',
    }
    const direction = directions[event.key]
    // Questionnaires own horizontal page navigation. Keep the shared cursor
    // for vertical movement so users can still move into and out of the prose.
    if (
      (direction === 'left' || direction === 'right') &&
      event.target.closest('[data-interaction-question-flow="true"] [data-interaction-control="true"]')
    ) {
      countPrefix.value = ''
      commandEcho.value = ''
      return
    }
    if (direction && moveActionCursor(direction)) {
      event.preventDefault()
      event.stopPropagation()
    } else if (!direction && focusedAction()) {
      countPrefix.value = ''
      commandEcho.value = ''
    }
  }

  function onActionFocus(event: FocusEvent) {
    if (!vimActive() || !(event.target instanceof Element)) return
    countPrefix.value = ''
    opts.scrollEl.value
      ?.querySelectorAll('[data-transcript-action-cursor]')
      .forEach((element) => element.removeAttribute('data-transcript-action-cursor'))
    const control = transcriptActionControl(event.target)
    if (!control) return
    control.setAttribute('data-transcript-action-cursor', 'true')
    const part = control.closest<HTMLElement>(NODE_SELECTOR)
    if (part) activeNodeKey.value = keyForElement(part)
    removeCursorOverlay()
  }

  function visibleVisualRows(): TranscriptVisualRow[] {
    const scroll = opts.scrollEl.value
    if (!scroll) return []
    const bounds = scroll.getBoundingClientRect()
    const visibleElements = cursorElements().filter((element) => {
      const rect = element.getBoundingClientRect()
      return rect.bottom > bounds.top && rect.top < bounds.bottom
    })
    return transcriptVisualRows(visibleElements).filter((row) => row.bottom > bounds.top && row.top < bounds.bottom)
  }

  function pointAtViewportPosition(x: number, y: number): CursorPoint | null {
    const scroll = opts.scrollEl.value
    if (!scroll) return null
    const bounds = scroll.getBoundingClientRect()
    const model = textEntries()
    const directBoundary = transcriptCaretBoundaryAtPoint(x, y)
    const direct = directBoundary ? pointForDomBoundary(directBoundary, model) : null
    const directRect = direct ? cursorRectForPoint(direct) : null
    if (
      direct &&
      directRect &&
      rectIntersects(directRect, bounds) &&
      Math.abs((directRect.top + directRect.bottom) / 2 - y) <= Math.max(24, directRect.height * 1.5)
    ) {
      return direct
    }
    const rows = visibleVisualRows()
    if (!rows.length) return null
    const targetY = Math.max(bounds.top + 1, Math.min(bounds.bottom - 1, y))
    const row = rows.reduce((best, candidate) => {
      const distance =
        targetY < candidate.top ? candidate.top - targetY : targetY > candidate.bottom ? targetY - candidate.bottom : 0
      const bestDistance = targetY < best.top ? best.top - targetY : targetY > best.bottom ? targetY - best.bottom : 0
      return distance < bestDistance ? candidate : best
    })
    const targetX = Math.max(bounds.left + 1, Math.min(bounds.right - 1, x))
    return pointForVisualRow(row, targetX)
  }

  function pointAtViewportRatio(ratio: number): CursorPoint | null {
    const scroll = opts.scrollEl.value
    if (!scroll) return null
    const bounds = scroll.getBoundingClientRect()
    const x = preferredViewportX.value ?? bounds.left + Math.min(32, bounds.width / 4)
    return pointAtViewportPosition(x, bounds.top + bounds.height * ratio)
  }

  function movePage(direction: 'up' | 'down', half: boolean) {
    const scroll = opts.scrollEl.value
    if (!scroll) return
    const target = resolveTranscriptPageTarget({
      scrollTop: scroll.scrollTop,
      clientHeight: scroll.clientHeight,
      scrollHeight: scroll.scrollHeight,
      direction,
      half,
      count: takeCount(),
    })
    suppressScrollFollow()
    scroll.scrollTo({ top: target.top, behavior: 'auto' })
    window.requestAnimationFrame(() => {
      if (target.boundary) {
        const entries = textEntries().entries
        const entry = target.boundary === 'end' ? entries.at(-1) : entries[0]
        if (!entry) return
        setCursorPoint({
          key: entry.key,
          offset: target.boundary === 'end' ? transcriptLineRange(entry.text, entry.text.length).start : 0,
        })
        return
      }
      const preferredX = preferredViewportX.value
      setCursorPoint(pointAtViewportRatio(direction === 'down' ? 0.75 : 0.25), { preserveX: true })
      preferredViewportX.value = preferredX
    })
  }

  function scrollLine(direction: 'up' | 'down') {
    const count = takeCount()
    if (!cursorScreenAnchor) syncNativeSelection()
    const scroll = opts.scrollEl.value
    const point = cursorPoint()
    if (!scroll || !point) return
    suppressScrollFollow()
    scroll.scrollBy({ top: (direction === 'down' ? 1 : -1) * count * 24, behavior: 'auto' })
    window.requestAnimationFrame(() => {
      const rect = cursorRectForPoint(point)
      const bounds = scroll.getBoundingClientRect()
      if (rect && rectIntersects(rect, bounds) && cursorRectIsVisible(point, rect)) {
        syncNativeSelection()
        return
      }
      const x = preferredViewportX.value ?? cursorScreenAnchor?.x ?? bounds.left + 1
      const y = direction === 'down' ? bounds.top + 5 : bounds.bottom - 5
      const target = pointAtViewportPosition(x, y)
      if (target) installCursorWithoutReveal(target, { updatePreferredX: false })
    })
  }

  function moveView(row: 'top' | 'middle' | 'bottom', place = false) {
    if (place) {
      const scroll = opts.scrollEl.value
      const point = cursorPoint()
      const rect = point ? cursorRectForPoint(point) : null
      if (!scroll || !point || !rect) return
      const bounds = contentViewport(scroll)
      const targetY =
        row === 'top' ? bounds.top + 4 : row === 'middle' ? (bounds.top + bounds.bottom) / 2 : bounds.bottom - 4
      const sourceY = row === 'top' ? rect.top : row === 'middle' ? (rect.top + rect.bottom) / 2 : rect.bottom
      suppressScrollFollow()
      scroll.scrollTop += sourceY - targetY
      syncNativeSelection()
      return
    }

    const ratio = row === 'top' ? 0.08 : row === 'middle' ? 0.5 : 0.92
    const preferredX = preferredViewportX.value
    const point = pointAtViewportRatio(ratio)
    if (!point) return
    setCursorPoint(point, { preserveX: true })
    preferredViewportX.value = preferredX
  }

  function gotoTopOrLine() {
    const model = textEntries()
    if (!model.entries.length) return
    const count = takeCount(0)
    pushJumpMark()
    if (count > 0) {
      setCursorPoint(pointForGlobalOffset(transcriptOffsetAtLineColumn(model.text, count - 1, 0), 'forward', model), {
        center: true,
      })
    } else {
      setCursorPoint({ key: model.entries[0]!.key, offset: 0 }, { center: true })
    }
  }

  function gotoBottomOrLine() {
    const model = textEntries()
    if (!model.entries.length) return
    const count = takeCount(0)
    pushJumpMark()
    if (count > 0) {
      setCursorPoint(pointForGlobalOffset(transcriptOffsetAtLineColumn(model.text, count - 1, 0), 'forward', model), {
        center: true,
      })
    } else {
      const last = model.entries.at(-1)!
      setCursorPoint({ key: last.key, offset: transcriptLineRange(last.text, last.text.length).start })
    }
  }

  function visibleMessageText(element: HTMLElement): string {
    const messageId = String(element.dataset.messageId || '').trim()
    const parts = textEntries()
      .entries.filter((entry) => entry.element.dataset.messageId === messageId)
      .map((entry) => entry.text)
      .filter(Boolean)
    return parts.length ? parts.join('\n\n') : transcriptTextProjection(element).text
  }

  let cursorOverlay: HTMLDivElement | null = null
  let ownsNativeSelection = false

  function removeCursorOverlay() {
    cursorOverlay?.remove()
    cursorOverlay = null
  }

  function domBoundary(
    point: CursorPoint,
    direction: 'forward' | 'backward' = 'forward',
    model?: TextModel,
  ): TranscriptDomBoundary | null {
    const entry = model ? model.entries.find((candidate) => candidate.key === point.key) : textEntryForKey(point.key)
    if (!entry) return null
    return transcriptDomBoundaryForOffset(entry.element, point.offset, direction, entry.projection)
  }

  function rangeBetweenPoints(anchor: CursorPoint, head: CursorPoint, includeHead: boolean): Range | null {
    const model = anchor.key === head.key ? undefined : textEntries()
    const anchorGlobal = model ? globalOffsetForPoint(anchor, model) : anchor.offset
    const headGlobal = model ? globalOffsetForPoint(head, model) : head.offset
    if (anchorGlobal === null || headGlobal === null) return null
    const startPoint = anchorGlobal <= headGlobal ? anchor : head
    const endPoint = anchorGlobal <= headGlobal ? head : anchor
    const start = domBoundary(startPoint, 'forward', model)
    const end = domBoundary(endPoint, 'forward', model)
    if (!start || !end) return null
    const range = document.createRange()
    range.setStart(start.node, Math.min(start.node.data.length, start.offset))
    let endOffset = Math.min(end.node.data.length, end.offset)
    if (includeHead) {
      const tail = transcriptGraphemes(end.node.data).find((item) => endOffset >= item.start && endOffset < item.end)
      endOffset = tail?.end ?? endOffset
    }
    range.setEnd(end.node, endOffset)
    return range
  }

  function cursorRectForPoint(point: CursorPoint): DOMRect | null {
    const range = rangeBetweenPoints(point, point, true)
    return range?.getClientRects()[0] || range?.getBoundingClientRect() || null
  }

  function scrollableOverflow(value: string): boolean {
    return value === 'auto' || value === 'scroll' || value === 'overlay'
  }

  function clippingOverflow(value: string): boolean {
    return scrollableOverflow(value) || value === 'hidden' || value === 'clip'
  }

  function contentViewport(element: HTMLElement): { left: number; right: number; top: number; bottom: number } {
    const rect = element.getBoundingClientRect()
    const left = rect.left + element.clientLeft
    const top = rect.top + element.clientTop
    return {
      left,
      right: left + element.clientWidth,
      top,
      bottom: top + element.clientHeight,
    }
  }

  function revealCursorPoint(point: CursorPoint, center: boolean) {
    const outer = opts.scrollEl.value
    const range = rangeBetweenPoints(point, point, true)
    let current = range?.startContainer.parentElement || null
    if (!outer || !range || !current) return

    while (current) {
      const style = window.getComputedStyle(current)
      const scrollsX =
        (current === outer || scrollableOverflow(style.overflowX)) && current.scrollWidth > current.clientWidth
      const scrollsY =
        (current === outer || scrollableOverflow(style.overflowY)) && current.scrollHeight > current.clientHeight
      if (scrollsX || scrollsY) {
        const viewport = contentViewport(current)
        const rect = range.getClientRects()[0] || range.getBoundingClientRect()
        if (scrollsX) {
          if (rect.left < viewport.left + 4) current.scrollLeft += rect.left - viewport.left - 4
          else if (rect.right > viewport.right - 4) current.scrollLeft += rect.right - viewport.right + 4
        }
        if (scrollsY) {
          if (center && current === outer) {
            current.scrollTop += (rect.top + rect.bottom - viewport.top - viewport.bottom) / 2
          } else if (rect.top < viewport.top + 4) {
            current.scrollTop += rect.top - viewport.top - 4
          } else if (rect.bottom > viewport.bottom - 4) {
            current.scrollTop += rect.bottom - viewport.bottom + 4
          }
        }
      }
      if (current === outer) break
      current = current.parentElement
    }
  }

  function cursorRectIsVisible(point: CursorPoint, rect: DOMRect): boolean {
    const outer = opts.scrollEl.value
    const boundary = domBoundary(point)
    let current = boundary?.node.parentElement || null
    if (!outer || !current) return false
    while (current) {
      const style = window.getComputedStyle(current)
      const viewport = contentViewport(current)
      if (clippingOverflow(style.overflowX) && (rect.right <= viewport.left || rect.left >= viewport.right))
        return false
      if (clippingOverflow(style.overflowY) && (rect.bottom <= viewport.top || rect.top >= viewport.bottom))
        return false
      if (current === outer) return true
      current = current.parentElement
    }
    return false
  }

  function visualBlockSelection(anchor: CursorPoint, head: CursorPoint): { ranges: Range[]; text: string } | null {
    const anchorRect = cursorRectForPoint(anchor)
    const headRect = cursorRectForPoint(head)
    const elements = cursorElements()
    const anchorElement = elements.findIndex((element) => keyForElement(element) === anchor.key)
    const headElement = elements.findIndex((element) => keyForElement(element) === head.key)
    if (!anchorRect || !headRect || anchorElement < 0 || headElement < 0) return null

    const rows = transcriptVisualRows(
      elements.slice(Math.min(anchorElement, headElement), Math.max(anchorElement, headElement) + 1),
    )
    const anchorRow = rowIndexForRect(rows, anchorRect)
    const headRow = rowIndexForRect(rows, headRect)
    if (anchorRow < 0 || headRow < 0) return null

    const left = Math.min(anchorRect.left, headRect.left)
    const right = Math.max(anchorRect.left, headRect.left)
    const model = textEntries()
    const ranges: Range[] = []
    const lines: string[] = []
    for (const row of rows.slice(Math.min(anchorRow, headRow), Math.max(anchorRow, headRow) + 1)) {
      const startPoint = pointForVisualRow(row, left)
      const endPoint = pointForVisualRow(row, right)
      if (!startPoint || !endPoint) continue
      const range = rangeBetweenPoints(startPoint, endPoint, true)
      const start = globalOffsetForPoint(startPoint, model)
      const end = globalOffsetForPoint(endPoint, model)
      if (!range || start === null || end === null) continue
      ranges.push(range)
      lines.push(transcriptSelectionText(model.text, start, end))
    }
    return ranges.length ? { ranges, text: lines.join('\n') } : null
  }

  function visualBlockHighlightSupport(): {
    registry: CssHighlightRegistry
    Constructor: HighlightConstructor
  } | null {
    if (typeof CSS === 'undefined') return null
    const registry = (CSS as typeof CSS & { highlights?: CssHighlightRegistry }).highlights
    const Constructor = (globalThis as typeof globalThis & { Highlight?: HighlightConstructor }).Highlight
    if (!registry || !Constructor) return null
    ensureTranscriptHighlightStyle(highlightStyleId, VISUAL_BLOCK_HIGHLIGHT, SEARCH_HIGHLIGHT, ACTIVE_SEARCH_HIGHLIGHT)
    return { registry, Constructor }
  }

  function clearVisualBlockHighlight() {
    visualBlockHighlightSupport()?.registry.delete(VISUAL_BLOCK_HIGHLIGHT)
  }

  function installVisualBlockHighlight(ranges: Range[]): boolean {
    const support = visualBlockHighlightSupport()
    if (!support) return false
    support.registry.set(VISUAL_BLOCK_HIGHLIGHT, new support.Constructor(...ranges))
    return true
  }

  function rectIntersects(left: DOMRect, right: DOMRect): boolean {
    return left.right > right.left && left.left < right.right && left.bottom > right.top && left.top < right.bottom
  }

  function syncNativeSelection(options?: { updatePreferredX?: boolean; preserveScreenAnchor?: boolean }) {
    if (!vimActive()) {
      clearVisualBlockHighlight()
      removeCursorOverlay()
      return
    }
    if (typeof document === 'undefined' || mode.value === 'INSERT' || mode.value === 'SEARCH') {
      clearVisualBlockHighlight()
      removeCursorOverlay()
      return
    }
    if (focusedAction()) {
      removeCursorOverlay()
      return
    }
    const head = cursorPoint()
    if (!head) {
      removeCursorOverlay()
      return
    }

    const headRect = cursorRectForPoint(head)
    const viewport = opts.scrollEl.value?.getBoundingClientRect() || null
    const headIsVisible = Boolean(
      headRect && viewport && rectIntersects(headRect, viewport) && cursorRectIsVisible(head, headRect),
    )
    if (headRect && headIsVisible && !options?.preserveScreenAnchor) {
      cursorScreenAnchor = { x: headRect.left, y: (headRect.top + headRect.bottom) / 2 }
    }
    if (headRect && headIsVisible && options?.updatePreferredX) preferredViewportX.value = headRect.left

    if (mode.value.startsWith('VISUAL') && visualAnchorKey.value) {
      removeCursorOverlay()
      const anchorPoint = { key: visualAnchorKey.value, offset: visualAnchorOffset.value }
      if (mode.value === 'VISUAL BLOCK') {
        const block = visualBlockSelection(anchorPoint, head)
        if (block && installVisualBlockHighlight(block.ranges)) {
          window.getSelection()?.removeAllRanges()
          ownsNativeSelection = false
          return
        }
      } else {
        clearVisualBlockHighlight()
      }
      let range: Range | null
      if (mode.value === 'VISUAL LINE') {
        const model = textEntries()
        const anchorGlobal = globalOffsetForPoint(anchorPoint, model)
        const headGlobal = globalOffsetForPoint(head, model)
        if (anchorGlobal === null || headGlobal === null) {
          range = null
        } else {
          const lineRange = transcriptVisualLineRange(model.text, anchorGlobal, headGlobal)
          const start = pointForGlobalOffset(lineRange.start, 'forward', model)
          const finalGrapheme = transcriptGraphemes(model.text.slice(0, lineRange.end)).at(-1)
          const end = finalGrapheme
            ? pointForGlobalOffset(finalGrapheme.start, 'backward', model)
            : pointForGlobalOffset(lineRange.end, 'backward', model)
          range = start && end ? rangeBetweenPoints(start, end, true) : null
        }
      } else {
        range = rangeBetweenPoints(anchorPoint, head, true)
      }
      const selection = window.getSelection()
      if (range && selection) {
        selection.removeAllRanges()
        selection.addRange(range)
        ownsNativeSelection = true
      }
      return
    }

    clearVisualBlockHighlight()

    if (ownsNativeSelection && !mouseSelection) {
      window.getSelection()?.removeAllRanges()
      ownsNativeSelection = false
    }
    const range = rangeBetweenPoints(head, head, true)
    const rect = range?.getClientRects()[0] || range?.getBoundingClientRect()
    if (
      !rect ||
      (!rect.width && !rect.height) ||
      !viewport ||
      !rectIntersects(rect, viewport) ||
      !cursorRectIsVisible(head, rect)
    ) {
      removeCursorOverlay()
      return
    }
    if (!cursorOverlay) {
      cursorOverlay = document.createElement('div')
      cursorOverlay.dataset.agenaVimCursor = 'true'
      cursorOverlay.style.cssText =
        'position:fixed;pointer-events:none;z-index:69;background:oklch(var(--primary) / 0.3);border-bottom:2px solid oklch(var(--primary));will-change:left,top;'
      document.body.append(cursorOverlay)
    }
    cursorOverlay.dataset.transcriptKey = head.key
    cursorOverlay.dataset.transcriptOffset = String(head.offset)
    const left = Math.max(rect.left, viewport.left)
    const top = Math.max(rect.top, viewport.top)
    const right = Math.min(rect.right, viewport.right)
    const bottom = Math.min(rect.bottom, viewport.bottom)
    cursorOverlay.style.left = `${left}px`
    cursorOverlay.style.top = `${top}px`
    cursorOverlay.style.width = `${Math.max(2, right - left)}px`
    cursorOverlay.style.height = `${Math.max(2, bottom - top)}px`

    // Mouse drag selections persist independently of the vim cursor; re-apply
    // the highlight so cursor updates and scrolls don't drop it.
    if (mouseSelection && !mode.value.startsWith('VISUAL')) {
      applyMouseSelectionHighlight()
    }
  }

  function installCursorWithoutReveal(
    point: CursorPoint,
    options?: { preserveScreenAnchor?: boolean; updatePreferredX?: boolean },
  ) {
    const entry = textEntries().entries.find((candidate) => candidate.key === point.key)
    if (!entry) return
    activeNodeKey.value = entry.key
    cursorOffset.value = clampTranscriptOffset(entry.text, point.offset)
    if (mode.value.startsWith('VISUAL') && !visualAnchorKey.value) {
      visualAnchorKey.value = entry.key
      visualAnchorOffset.value = cursorOffset.value
    }
    syncNativeSelection(options)
  }

  function isCursorVisibleInViewport(scroll: HTMLElement): boolean {
    const point = cursorPoint()
    if (!point) return false
    const rect = cursorRectForPoint(point)
    if (!rect) return false
    const viewport = scroll.getBoundingClientRect()
    return rectIntersects(rect, viewport) && cursorRectIsVisible(point, rect)
  }

  function landCursorAtBoundary(boundary: 'top' | 'bottom'): boolean {
    const model = textEntries()
    const entry = boundary === 'bottom' ? model.entries.at(-1) : model.entries[0]
    if (!entry) return false
    const offset = boundary === 'bottom' ? transcriptLineRange(entry.text, entry.text.length).start : 0
    installCursorWithoutReveal({ key: entry.key, offset }, { updatePreferredX: false })
    return true
  }

  function followCursorAfterScroll() {
    scrollFollowFrame = 0
    if (!vimActive()) return
    if (mouseSelecting) return
    if (scrollFollowSuppressed) {
      scheduleCursorPlacement()
      return
    }
    if (mode.value === 'INSERT' || mode.value === 'SEARCH') {
      removeCursorOverlay()
      return
    }
    const scroll = opts.scrollEl.value
    if (!scroll) {
      syncNativeSelection()
      return
    }

    // The cursor follows a fixed screen anchor while the viewport scrolls, so
    // content that never passes through the anchor (the very last/first line
    // when the anchor sits above/below it) would be unreachable by wheel.
    // Match the TUI's move_cursor_by_wheel clamping: once the viewport reaches
    // the top/bottom of the scrollable range, land the cursor on the boundary
    // line instead of leaving it glued to the stale anchor row.
    const boundary = transcriptScrollBoundary({
      scrollTop: scroll.scrollTop,
      clientHeight: scroll.clientHeight,
      scrollHeight: scroll.scrollHeight,
    })
    if (boundary && landCursorAtBoundary(boundary)) {
      return
    }

    if (!cursorScreenAnchor) {
      ensureActive(true)
      if (!isCursorVisibleInViewport(scroll)) {
        const fallback = pointAtViewportRatio(0.5)
        if (fallback) {
          installCursorWithoutReveal(fallback)
          return
        }
      }
      syncNativeSelection()
      return
    }
    const target = pointAtViewportPosition(cursorScreenAnchor.x, cursorScreenAnchor.y)
    if (!target) {
      syncNativeSelection({ preserveScreenAnchor: true })
      return
    }
    installCursorWithoutReveal(target, { preserveScreenAnchor: true })
  }

  function onTranscriptScroll() {
    if (scrollFollowFrame) return
    scrollFollowFrame = window.requestAnimationFrame(followCursorAfterScroll)
  }

  const WHEEL_CURSOR_LINES = 3

  // The cursor follows the viewport while a wheel gesture scrolls the
  // transcript. A transcript that fits its viewport never scrolls, and a
  // viewport already parked at the edge the gesture points at cannot scroll
  // further either, so the wheel has to move the cursor itself and stop at the
  // first/last line instead of leaving the gesture without any effect.
  function onTranscriptWheel(event: WheelEvent) {
    const scroll = opts.scrollEl.value
    if (!scroll || !event.deltaY) return
    if (!vimActive()) return
    if (mode.value === 'INSERT' || mode.value === 'SEARCH' || mouseSelecting) return

    const direction = event.deltaY < 0 ? 'up' : 'down'
    const maxScroll = Math.max(0, scroll.scrollHeight - scroll.clientHeight)
    const atEdge = direction === 'up' ? scroll.scrollTop <= 0 : scroll.scrollTop >= maxScroll - 1
    if (maxScroll > 1 && !atEdge) return

    event.preventDefault()

    // A continuous wheel/trackpad scroll that just hit the boundary can fire
    // another wheel event before the queued scroll-follow rAF runs (or after
    // INSERT-mode scrolling left the cursor offscreen). Sync the cursor to the
    // visible boundary and never let an edge wheel gesture scroll the viewport
    // back toward a stale offscreen cursor.
    if (scrollFollowFrame) {
      window.cancelAnimationFrame(scrollFollowFrame)
      scrollFollowFrame = 0
    }
    if (maxScroll > 1 && atEdge && !isCursorVisibleInViewport(scroll)) {
      landCursorAtBoundary(direction === 'down' ? 'bottom' : 'top')
      return
    }

    moveVisualLines(direction, WHEEL_CURSOR_LINES, { reveal: false })
  }

  function samePoint(left: CursorPoint, right: CursorPoint): boolean {
    return left.key === right.key && left.offset === right.offset
  }

  function mouseSelectionRange(): Range | null {
    const selection = mouseSelection
    if (!selection) return null
    return rangeBetweenPoints(selection.anchor, selection.head, true)
  }

  function mouseSelectionText(): string {
    const selection = mouseSelection
    if (!selection) return ''
    const model = textEntries()
    const anchor = globalOffsetForPoint(selection.anchor, model)
    const head = globalOffsetForPoint(selection.head, model)
    if (anchor === null || head === null) return ''
    return transcriptSelectionText(model.text, anchor, head)
  }

  function applyMouseSelectionHighlight() {
    if (!mouseSelection) return
    const range = mouseSelectionRange()
    const selection = window.getSelection()
    if (!range || !selection) return
    selection.removeAllRanges()
    selection.addRange(range)
    ownsNativeSelection = true
  }

  function clearMouseSelection() {
    suppressMouseClickUntil = 0
    mouseSelecting = false
    mouseSelectionPointerStart = null
    mouseSelectionMoved = false
    if (mouseSelection) {
      mouseSelection = null
      if (ownsNativeSelection) {
        window.getSelection()?.removeAllRanges()
        ownsNativeSelection = false
      }
    }
  }

  function onTranscriptPointerMove(event: PointerEvent) {
    if (!mouseSelecting || !mouseSelection) return
    event.preventDefault()
    if (
      mouseSelectionPointerStart &&
      (event.clientX !== mouseSelectionPointerStart.x || event.clientY !== mouseSelectionPointerStart.y)
    ) {
      mouseSelectionMoved = true
    }
    const scroll = opts.scrollEl.value
    if (!scroll) return
    const bounds = scroll.getBoundingClientRect()
    if (event.clientY < bounds.top || event.clientY > bounds.bottom) {
      const delta = event.clientY < bounds.top ? event.clientY - bounds.top : event.clientY - bounds.bottom
      scroll.scrollTop = Math.max(0, Math.min(scroll.scrollHeight - scroll.clientHeight, scroll.scrollTop + delta))
    }
    const model = textEntries()
    const boundary = transcriptCaretBoundaryAtPoint(event.clientX, event.clientY)
    const point =
      (boundary ? pointForDomBoundary(boundary, model) : null) || pointAtViewportPosition(event.clientX, event.clientY)
    if (!point) return
    mouseSelection = { anchor: mouseSelection.anchor, head: point }
    installCursorWithoutReveal(point, { updatePreferredX: false, preserveScreenAnchor: true })
  }

  function onTranscriptPointerUp(event: PointerEvent) {
    if (!mouseSelecting) return
    mouseSelecting = false
    window.removeEventListener('pointermove', onTranscriptPointerMove, true)
    window.removeEventListener('pointerup', onTranscriptPointerUp, true)
    window.removeEventListener('pointercancel', onTranscriptPointerCancel, true)
    event.preventDefault()
    if (!mouseSelection) return

    // Pointer moves can be coalesced by the browser, especially when the drag
    // spans exactly one grapheme. Resolve the release position once more so
    // the logical cursor cannot remain at the pre-drag location, and remember
    // the physical movement separately from the normalized character point.
    if (
      mouseSelectionPointerStart &&
      (event.clientX !== mouseSelectionPointerStart.x || event.clientY !== mouseSelectionPointerStart.y)
    ) {
      mouseSelectionMoved = true
    }
    const model = textEntries()
    const boundary = transcriptCaretBoundaryAtPoint(event.clientX, event.clientY)
    const point =
      (boundary ? pointForDomBoundary(boundary, model) : null) || pointAtViewportPosition(event.clientX, event.clientY)
    if (point) {
      mouseSelection = { anchor: mouseSelection.anchor, head: point }
      installCursorWithoutReveal(point, { updatePreferredX: false, preserveScreenAnchor: true })
    }

    // A genuine click has no physical movement. A one-grapheme drag can have
    // the same normalized anchor/head because both DOM endpoints map to that
    // grapheme, so it must remain a selection instead of being treated as a
    // click.
    if (samePoint(mouseSelection.anchor, mouseSelection.head) && !mouseSelectionMoved) {
      clearMouseSelection()
      scheduleCursorPlacement()
      return
    }
    applyMouseSelectionHighlight()
    // A browser still dispatches `click` after a drag; suppress it so a drag
    // ending on a link or toggle does not trigger navigation/activation.
    suppressMouseClickUntil = Date.now() + 350
  }

  function onTranscriptPointerCancel() {
    if (!mouseSelecting) return
    mouseSelecting = false
    window.removeEventListener('pointermove', onTranscriptPointerMove, true)
    window.removeEventListener('pointerup', onTranscriptPointerUp, true)
    window.removeEventListener('pointercancel', onTranscriptPointerCancel, true)
    clearMouseSelection()
    scheduleCursorPlacement()
  }

  function onTranscriptPointerDown(event: PointerEvent) {
    // With the mode off the transcript must keep the browser's own selection
    // and drag behaviour instead of owning the pointer.
    if (!vimActive()) return
    if (event.button !== 0 || !(event.target instanceof Element)) return
    const scroll = opts.scrollEl.value
    if (!scroll) return
    if (event.target.closest('[data-transcript-chrome="true"]')) {
      suppressMouseClickUntil = 0
      return
    }
    // Do not turn a button click or terminal selection into a transcript
    // drag. Live output may move its text boundaries between down and up.
    if (transcriptNativeControl(event.target)) {
      // This is a fresh control gesture, not the release click of the
      // previous text drag. Do not carry its suppression into this click.
      suppressMouseClickUntil = 0
      return
    }
    const transcriptNode = event.target.closest<HTMLElement>(NODE_SELECTOR)
    const insideTranscript =
      Boolean(transcriptNode && opts.pageRef.value?.contains(transcriptNode)) || scroll.contains(event.target)
    if (!insideTranscript) return

    const model = textEntries()
    const boundary = transcriptCaretBoundaryAtPoint(event.clientX, event.clientY)
    const point =
      (boundary ? pointForDomBoundary(boundary, model) : null) || pointAtViewportPosition(event.clientX, event.clientY)
    if (!point) return
    // Mouse interaction always positions the cursor (keyboard navigation stays
    // gated by the focused pane), matching the TUI. A drag becomes the mouse
    // selection, so any active vim visual selection is released first.
    if (mode.value.startsWith('VISUAL')) cancelVisual()
    if (mode.value === 'INSERT') mode.value = 'NAVIGATE'
    installCursorWithoutReveal(point, { updatePreferredX: true })
    const targetElement = elementForKey(point.key)
    if (targetElement && document.activeElement !== targetElement) {
      targetElement.focus({ preventScroll: true })
    }
    clearMouseSelection()
    mouseSelection = { anchor: point, head: point }
    mouseSelecting = true
    mouseSelectionPointerStart = { x: event.clientX, y: event.clientY }
    mouseSelectionMoved = false
    // Own the selection: suppress the browser's native selection/drag so the
    // transcript selection model stays consistent.
    event.preventDefault()
    window.addEventListener('pointermove', onTranscriptPointerMove, true)
    window.addEventListener('pointerup', onTranscriptPointerUp, true)
    window.addEventListener('pointercancel', onTranscriptPointerCancel, true)
    scheduleCursorPlacement()
  }

  /**
   * The listener below is on the document, and a mouse selection stays in the
   * pane that made it.  A copy anywhere else - the other pane's transcript, the
   * composer - must not be answered with this pane's stale selection.
   */
  function ownsDocumentCopy(): boolean {
    return copySelectionBelongsToRoot(opts.scrollEl.value, window.getSelection())
  }

  function onTranscriptCopy(event: ClipboardEvent) {
    if (!mouseSelection) return
    if (!ownsDocumentCopy()) return
    const text = mouseSelectionText()
    if (!text) return
    event.preventDefault()
    clearMouseSelection()
    scheduleCursorPlacement()
    void copyRawText(text)
  }

  function onTranscriptClickCapture(event: MouseEvent) {
    if (Date.now() >= suppressMouseClickUntil) return
    const target = event.target
    if (!(target instanceof Element)) return
    if (!opts.scrollEl.value?.contains(target)) return
    event.preventDefault()
    event.stopImmediatePropagation()
  }

  const selectedNodeKeys = computed(() => {
    if (!mode.value.startsWith('VISUAL') || !visualAnchorKey.value || !activeNodeKey.value) return new Set<string>()
    const nodes = cursorElements()
    const anchor = nodeIndex(visualAnchorKey.value, nodes)
    const head = nodeIndex(activeNodeKey.value, nodes)
    if (anchor < 0 || head < 0) return new Set<string>()
    const start = Math.min(anchor, head)
    const end = Math.max(anchor, head)
    return new Set(
      nodes
        .slice(start, end + 1)
        .map(keyForElement)
        .filter(Boolean),
    )
  })

  function visualSelectionText(): string {
    const model = textEntries()
    const anchor = globalOffsetForPoint({ key: visualAnchorKey.value, offset: visualAnchorOffset.value }, model)
    const head = globalOffsetForPoint({ key: activeNodeKey.value, offset: cursorOffset.value }, model)
    if (anchor === null || head === null) return ''

    if (mode.value === 'VISUAL LINE') {
      const range = transcriptVisualLineRange(model.text, anchor, head)
      return model.text.slice(range.start, range.end)
    }

    if (mode.value === 'VISUAL BLOCK') {
      if (visualBlockHighlightSupport()) {
        const block = visualBlockSelection(
          { key: visualAnchorKey.value, offset: visualAnchorOffset.value },
          { key: activeNodeKey.value, offset: cursorOffset.value },
        )
        if (block) return block.text
      }
    }

    return transcriptSelectionText(model.text, anchor, head)
  }

  async function copyRawText(value: string) {
    if (!value) return
    const ok = await copyTextToClipboard(value)
    opts.toasts.push(
      ok ? 'success' : 'error',
      ok ? 'Copied transcript selection' : 'Failed to copy transcript selection',
    )
  }

  const selectedKeys = reactive(new Set<string>())
  watch(selectedNodeKeys, (keys) => syncKeySet(selectedKeys, keys), { flush: 'sync' })
  function isNodeSelected(key: string): boolean {
    return selectedKeys.has(key)
  }

  function startVisual(nextMode: 'character' | 'line' | 'block') {
    ensureActive()
    const mapped: TranscriptVimMode =
      nextMode === 'line' ? 'VISUAL LINE' : nextMode === 'block' ? 'VISUAL BLOCK' : 'VISUAL'
    if (mode.value === mapped) {
      mode.value = 'NAVIGATE'
      visualAnchorKey.value = ''
      visualAnchorOffset.value = 0
      syncNativeSelection()
      return
    }
    mode.value = mapped
    visualAnchorKey.value = activeNodeKey.value
    visualAnchorOffset.value = cursorOffset.value
    pendingCommand.value = ''
    syncNativeSelection()
  }

  function cancelVisual() {
    if (mode.value.startsWith('VISUAL') && visualAnchorKey.value && activeNodeKey.value) {
      lastVisualRange.value = {
        anchor: { key: visualAnchorKey.value, offset: visualAnchorOffset.value },
        head: { key: activeNodeKey.value, offset: cursorOffset.value },
        mode: mode.value,
      }
    }
    mode.value = 'NAVIGATE'
    visualAnchorKey.value = ''
    visualAnchorOffset.value = 0
    syncNativeSelection()
  }

  function swapVisualEndpoint() {
    if (!mode.value.startsWith('VISUAL') || !visualAnchorKey.value) return
    const head = activeNodeKey.value
    const headOffset = cursorOffset.value
    activeNodeKey.value = visualAnchorKey.value
    cursorOffset.value = visualAnchorOffset.value
    visualAnchorKey.value = head
    visualAnchorOffset.value = headOffset
    selectElement(elementForKey(activeNodeKey.value), { offset: cursorOffset.value })
  }

  async function yankSelectionOrStartOperator() {
    if (mode.value.startsWith('VISUAL')) {
      await copyRawText(visualSelectionText())
      cancelVisual()
      return
    }
    pendingCommand.value = 'y'
    commandEcho.value = 'y'
  }

  async function yankCurrentLines() {
    const model = textEntries()
    const point = cursorPoint()
    if (!point) return
    const global = globalOffsetForPoint(point, model)
    if (global === null) return
    const count = takeCount()
    const start = transcriptLineRange(model.text, global).start
    const position = transcriptLinePosition(model.text, global)
    const finalLine = position.line + Math.max(1, count) - 1
    const finalOffset = transcriptOffsetAtLineColumn(model.text, finalLine, 0)
    const end = transcriptLineRange(model.text, finalOffset).end
    await copyRawText(model.text.slice(start, end))
    pendingCommand.value = ''
  }

  function textObjectRange(
    scope: 'markdown' | 'message' | 'paragraph' | 'word',
    around: boolean,
  ): {
    text: string
    range: { start: number; end: number }
    entry?: TextEntry
  } | null {
    const active = ensureActive()
    const entry = activeTextEntry()
    if (!active || !entry) return null
    if (scope === 'message') {
      const messageId = active.dataset.messageId || ''
      const message = messageElements().find((element) => element.dataset.messageId === messageId)
      const text = message ? visibleMessageText(message) : entry.text
      return { text, range: { start: 0, end: text.length } }
    }
    if (scope === 'markdown') return { text: entry.text, range: { start: 0, end: entry.text.length }, entry }
    const range =
      scope === 'word'
        ? transcriptWordRange(entry.text, cursorOffset.value, around)
        : transcriptParagraphRange(entry.text, cursorOffset.value, around)
    return { text: entry.text, range, entry }
  }

  async function yankTextObject(scope: 'markdown' | 'message' | 'paragraph' | 'word', around: boolean) {
    const object = textObjectRange(scope, around)
    if (!object) return
    await copyRawText(object.text.slice(object.range.start, object.range.end))
    pendingCommand.value = ''
    commandEcho.value = ''
  }

  function selectTextObject(scope: 'markdown' | 'message' | 'paragraph' | 'word', around: boolean) {
    if (scope === 'message') {
      const messageId = activeElement()?.dataset.messageId || activeTextEntry()?.element.dataset.messageId || ''
      const entries = textEntries().entries.filter((entry) => entry.element.dataset.messageId === messageId)
      const first = entries[0]
      const last = entries.at(-1)
      if (!first || !last) return
      visualAnchorKey.value = first.key
      visualAnchorOffset.value = 0
      const graphemes = transcriptGraphemes(last.text)
      setCursorPoint({ key: last.key, offset: graphemes.at(-1)?.start ?? 0 })
      return
    }
    const object = textObjectRange(scope, around)
    if (!object) return
    if (!object.entry) return
    visualAnchorKey.value = object.entry.key
    visualAnchorOffset.value = object.range.start
    const graphemes = transcriptGraphemes(object.text.slice(object.range.start, object.range.end))
    const headOffset = object.range.start + (graphemes.at(-1)?.start ?? 0)
    setCursorPoint({ key: object.entry.key, offset: headOffset })
  }

  let searchHighlightQueued = false
  let applyingSearchHighlight = false
  let searchHighlightObserver: MutationObserver | null = null

  function removeSearchHighlights(root: HTMLElement) {
    const support = visualBlockHighlightSupport()
    support?.registry.delete(SEARCH_HIGHLIGHT)
    support?.registry.delete(ACTIVE_SEARCH_HIGHLIGHT)
    for (const mark of Array.from(root.querySelectorAll<HTMLElement>('mark[data-agena-search-match]'))) {
      const parent = mark.parentNode
      if (!parent) continue
      const element = mark.closest<HTMLElement>(NODE_SELECTOR)
      if (element) textProjections.delete(element)
      parent.replaceChild(document.createTextNode(mark.textContent || ''), mark)
      parent.normalize()
    }
  }

  function wrapSearchRange(startNode: Text, startOffset: number, endNode: Text, endOffset: number, active: boolean) {
    const range = document.createRange()
    range.setStart(startNode, Math.max(0, Math.min(startNode.data.length, startOffset)))
    range.setEnd(endNode, Math.max(0, Math.min(endNode.data.length, endOffset)))
    if (range.collapsed) return
    const mark = document.createElement('mark')
    mark.dataset.agenaSearchMatch = 'true'
    if (active) mark.dataset.agenaSearchActive = 'true'
    mark.append(range.extractContents())
    range.insertNode(mark)
  }

  function applySearchHighlightNow() {
    const root = opts.pageRef.value
    if (!root) return
    applyingSearchHighlight = true
    try {
      removeSearchHighlights(root)
      invalidateTextModel()
      const query = searchQuery.value.trim()
      if (!query || !searchMatches.value.length) return
      const activeMatch = searchMatchIndex.value >= 0 ? searchMatches.value[searchMatchIndex.value] : null
      const activeKey = activeMatch?.key || ''
      const support = visualBlockHighlightSupport()
      const ordinaryRanges: Range[] = []
      const activeRanges: Range[] = []
      let budget = MAX_TRANSCRIPT_SEARCH_HIGHLIGHT_RANGES
      const byKey = new Map<string, TranscriptSearchMatch[]>()
      for (const match of searchMatches.value) {
        const entries = byKey.get(match.key)
        if (entries) entries.push(match)
        else byKey.set(match.key, [match])
      }
      const elements = Array.from(
        root.querySelectorAll<HTMLElement>('[data-transcript-node="part"][data-transcript-key]'),
      )
      // The selected occurrence takes priority over decorative previews.
      elements.sort(
        (left, right) => Number(keyForElement(right) === activeKey) - Number(keyForElement(left) === activeKey),
      )
      for (const element of elements) {
        const key = keyForElement(element)
        const keyMatches = byKey.get(key)
        if (!keyMatches) continue
        if (key !== activeKey && (budget <= 0 || element.closest('[data-near-viewport="false"]'))) continue
        const projection = textProjection(element)
        if (!projection.segments.length) continue
        const ranges = transcriptSearchHighlightRanges(
          projection.segments,
          keyMatches,
          activeKey === key ? activeMatch : null,
          budget,
        )
        if (!ranges.length) continue
        budget = Math.max(0, budget - ranges.filter((range) => !range.active).length)
        for (let rangeIndex = ranges.length - 1; rangeIndex >= 0; rangeIndex -= 1) {
          const descriptor = ranges[rangeIndex]!
          if (support) {
            const range = document.createRange()
            range.setStart(descriptor.node, descriptor.start)
            range.setEnd(descriptor.node, descriptor.end)
            ;(descriptor.active ? activeRanges : ordinaryRanges).push(range)
          } else {
            wrapSearchRange(descriptor.node, descriptor.start, descriptor.node, descriptor.end, descriptor.active)
            textProjections.delete(element)
          }
        }
      }
      if (support) {
        support.registry.set(SEARCH_HIGHLIGHT, new support.Constructor(...ordinaryRanges))
        support.registry.set(ACTIVE_SEARCH_HIGHLIGHT, new support.Constructor(...activeRanges))
      }
    } finally {
      invalidateTextModel()
      scheduleCursorPlacement()
      queueMicrotask(() => {
        applyingSearchHighlight = false
      })
    }
  }

  function scheduleSearchHighlight() {
    if (searchHighlightQueued) return
    searchHighlightQueued = true
    void nextTick(() => {
      searchHighlightQueued = false
      applySearchHighlightNow()
    })
  }

  let searchRefreshTimer: ReturnType<typeof setTimeout> | undefined
  function scheduleSearchRefresh() {
    if (!searchOpen.value && !searchQuery.value.trim()) return
    if (searchRefreshTimer === undefined) searchRefreshTimer = setTimeout(() => refreshSearchMatches(true), 120)
  }
  function refreshSearchMatches(preserveActive = false) {
    if (searchRefreshTimer !== undefined) clearTimeout(searchRefreshTimer)
    searchRefreshTimer = undefined
    const query = searchQuery.value.trim()
    if (!query) {
      searchMatches.value = []
      searchMatchIndex.value = -1
      scheduleSearchHighlight()
      return
    }
    const active = preserveActive ? searchMatches.value[searchMatchIndex.value] : undefined
    searchMatches.value = collectTranscriptSearchMatches(textEntries().entries, query)
    searchMatchIndex.value = active
      ? searchMatches.value.findIndex(
          (match) =>
            match.key === active.key && match.textStart === active.textStart && match.textEnd === active.textEnd,
        )
      : -1
    scheduleSearchHighlight()
  }

  function isNodeSearchMatch(key: string): boolean {
    return searchKeys.has(key)
  }

  function openSearch(forward: boolean) {
    searchForward.value = forward
    searchOpen.value = true
    mode.value = 'SEARCH'
    searchMatchIndex.value = -1
    removeCursorOverlay()
    commandEcho.value = forward ? '/' : '?'
    refreshSearchMatches()
    nextTick(() => {
      opts.searchInputRef.value?.focus()
      opts.searchInputRef.value?.select()
    })
  }

  function setSearchQuery(query: string) {
    searchQuery.value = query
    if (searchRefreshTimer !== undefined) clearTimeout(searchRefreshTimer)
    searchRefreshTimer = setTimeout(refreshSearchMatches, 120)
  }

  function closeSearch(clear = false) {
    if (searchRefreshTimer !== undefined) refreshSearchMatches()
    searchOpen.value = false
    mode.value = 'NAVIGATE'
    if (clear) {
      searchQuery.value = ''
      searchMatches.value = []
      searchMatchIndex.value = -1
      scheduleSearchHighlight()
    }
    ensureActive()?.focus({ preventScroll: true })
    syncNativeSelection()
  }

  function selectSearchMatch(match: TranscriptSearchMatch, recordJump: boolean) {
    const element = elementForKey(match.key)
    if (!element) return
    searchMatchIndex.value = searchMatches.value.indexOf(match)
    selectElement(element, { center: true, recordJump, offset: match.textStart })
    scheduleSearchHighlight()
  }

  function jumpSearch(reverse: boolean) {
    if (searchRefreshTimer !== undefined) refreshSearchMatches()
    if (!searchMatches.value.length) refreshSearchMatches()
    if (!searchMatches.value.length) return
    const forward = searchForward.value !== reverse
    const point = cursorPoint()
    const activeMatch = searchMatchIndex.value >= 0 ? searchMatches.value[searchMatchIndex.value] : null
    const cursorGlobal = point ? globalOffsetForPoint(point) : 0
    let anchor = cursorGlobal ?? 0
    if (
      activeMatch &&
      cursorGlobal !== null &&
      cursorGlobal >= activeMatch.globalStart &&
      cursorGlobal < activeMatch.globalEnd
    ) {
      anchor = forward ? activeMatch.globalEnd : activeMatch.globalStart
    }
    const next = nextTranscriptSearchMatchIndex(searchMatches.value, anchor, forward)
    const match = searchMatches.value[next]
    if (!match) return
    selectSearchMatch(match, true)
    if (searchOpen.value) {
      void nextTick(() => {
        if (!searchOpen.value) return
        opts.searchInputRef.value?.focus()
        opts.searchInputRef.value?.setSelectionRange(searchQuery.value.length, searchQuery.value.length)
      })
    }
  }

  function handleSearchKeydown(event: KeyboardEvent) {
    // Search owns a real text input: an IME confirm must only commit the
    // composed query, never jump to a match or close the search bar.
    if (isImeComposing(event)) return
    event.stopPropagation()
    if (event.key === 'Escape') {
      event.preventDefault()
      closeSearch(false)
      return
    }
    if (event.key === 'Enter') {
      event.preventDefault()
      jumpSearch(false)
      closeSearch(false)
      return
    }
    if (event.key === 'ArrowDown') {
      event.preventDefault()
      jumpSearch(false)
      return
    }
    if (event.key === 'ArrowUp') {
      event.preventDefault()
      jumpSearch(true)
    }
  }

  function findTarget(target: string, find: PendingFind) {
    const entry = activeTextEntry()
    if (!entry) return
    const offset = findTranscriptCharacter(entry.text, cursorOffset.value, target, {
      forward: find.direction === 'forward',
      till: find.till,
      count: find.count,
    })
    setCursorPoint({ key: entry.key, offset })
    lastFind.value = { ...find, target }
  }

  function repeatFind(reverse: boolean) {
    const previous = lastFind.value
    if (!previous) return
    findTarget(previous.target, {
      ...previous,
      direction: reverse ? (previous.direction === 'forward' ? 'backward' : 'forward') : previous.direction,
      count: takeCount(),
    })
  }

  function jumpHistoryMove(direction: 'backward' | 'forward') {
    if (!jumpHistory.value.length) return
    if (direction === 'backward') jumpHistoryIndex.value = Math.max(0, jumpHistoryIndex.value - 1)
    else jumpHistoryIndex.value = Math.min(jumpHistory.value.length, jumpHistoryIndex.value + 1)
    const point = jumpHistory.value[jumpHistoryIndex.value]
    if (point) setCursorPoint(point, { center: true })
  }

  function enterInsertMode() {
    mode.value = 'INSERT'
    pendingCommand.value = ''
    countPrefix.value = ''
    removeCursorOverlay()
    if (ownsNativeSelection) {
      window.getSelection()?.removeAllRanges()
      ownsNativeSelection = false
    }
    nextTick(() => getComposerInput(opts.composerRef.value)?.focus())
  }

  function returnToNavigate() {
    mode.value = 'NAVIGATE'
    pendingCommand.value = ''
    pendingFind.value = null
    countPrefix.value = ''
    const active = ensureActive()
    if (active) active.focus({ preventScroll: true })
    else getComposerInput(opts.composerRef.value)?.blur()
    syncNativeSelection()
  }

  function clearPending() {
    pendingCommand.value = ''
    pendingFind.value = null
    countPrefix.value = ''
    commandEcho.value = ''
  }

  async function yankByMotion(action: Extract<TranscriptVimAction, { type: 'move' | 'line' | 'word' }>) {
    const origin = cursorPoint()
    if (!origin) return
    const count = takeCount()
    const linewise = action.type === 'move' && (action.direction === 'up' || action.direction === 'down')

    if (action.type === 'move') {
      if (action.direction === 'up') moveVisualLines('up', count)
      else if (action.direction === 'down') moveVisualLines('down', count)
      else moveHorizontal(action.direction === 'right', count)
    } else if (action.type === 'line') {
      moveToLineEdge(action.edge)
    } else {
      moveWord(action, count)
    }

    const destination = cursorPoint()
    const model = textEntries()
    const originGlobal = globalOffsetForPoint(origin, model)
    const destinationGlobal = destination ? globalOffsetForPoint(destination, model) : null
    if (originGlobal !== null && destinationGlobal !== null) {
      if (linewise) {
        const start = transcriptLineRange(model.text, Math.min(originGlobal, destinationGlobal)).start
        const end = transcriptLineRange(model.text, Math.max(originGlobal, destinationGlobal)).end
        await copyRawText(model.text.slice(start, end))
      } else {
        const start = Math.min(originGlobal, destinationGlobal)
        const forwardWordExclusive =
          action.type === 'word' &&
          action.direction === 'forward' &&
          action.edge === 'start' &&
          destinationGlobal > originGlobal
        const end = forwardWordExclusive
          ? destinationGlobal
          : transcriptSelectionEnd(model.text, Math.max(originGlobal, destinationGlobal))
        await copyRawText(model.text.slice(start, end))
      }
    }
    setCursorPoint(origin)
    clearPending()
  }

  function handlePendingKey(event: KeyboardEvent, action: TranscriptVimAction | null): boolean {
    if (pendingFind.value) {
      const find = pendingFind.value
      pendingFind.value = null
      if (event.key.length === 1 && !event.metaKey && !event.ctrlKey && !event.altKey) findTarget(event.key, find)
      clearPending()
      return true
    }

    if (pendingCommand.value === 'g') {
      pendingCommand.value = ''
      if (event.key === 'g') gotoTopOrLine()
      else if (event.key === 'v' && lastVisualRange.value) {
        countPrefix.value = ''
        mode.value = lastVisualRange.value.mode
        visualAnchorKey.value = lastVisualRange.value.anchor.key
        visualAnchorOffset.value = lastVisualRange.value.anchor.offset
        setCursorPoint(lastVisualRange.value.head)
      } else if (event.key === 'e' || event.key === 'E') {
        moveWord(
          {
            type: 'word',
            direction: 'backward',
            edge: 'end',
            big: event.key === 'E',
          },
          takeCount(),
        )
      } else clearPending()
      commandEcho.value = ''
      return true
    }

    if (pendingCommand.value === 'z') {
      pendingCommand.value = ''
      if (event.key === 'z') moveView('middle', true)
      else if (event.key === 't') moveView('top', true)
      else if (event.key === 'b') moveView('bottom', true)
      clearPending()
      return true
    }

    if (pendingCommand.value === 'y') {
      if (action?.type === 'count') {
        countPrefix.value += String(action.digit)
        return true
      }
      if (event.key === 'y') {
        void yankCurrentLines()
        return true
      }
      if (event.key === 'a' || event.key === 'i') {
        pendingCommand.value = `y${event.key}`
        commandEcho.value = pendingCommand.value
        return true
      }
      if (event.key === 'g') {
        pendingCommand.value = 'yg'
        commandEcho.value = pendingCommand.value
        return true
      }
      if (action?.type === 'move' || action?.type === 'line' || action?.type === 'word') {
        void yankByMotion(action)
        return true
      }
      clearPending()
      return true
    }

    if (pendingCommand.value === 'yg') {
      if (event.key === 'e' || event.key === 'E') {
        void yankByMotion({
          type: 'word',
          direction: 'backward',
          edge: 'end',
          big: event.key === 'E',
        })
      } else clearPending()
      return true
    }

    if (pendingCommand.value === 'ya' || pendingCommand.value === 'yi') {
      const around = pendingCommand.value === 'ya'
      if (event.key === 'M') void yankTextObject('message', around)
      else if (event.key === 'm') void yankTextObject('markdown', around)
      else if (event.key === 'p') void yankTextObject('paragraph', around)
      else if (event.key === 'w') void yankTextObject('word', around)
      else clearPending()
      return true
    }

    if (pendingCommand.value === 'va' || pendingCommand.value === 'vi') {
      const around = pendingCommand.value === 'va'
      if (event.key === 'M') selectTextObject('message', around)
      else if (event.key === 'm') selectTextObject('markdown', around)
      else if (event.key === 'p') selectTextObject('paragraph', around)
      else if (event.key === 'w') selectTextObject('word', around)
      else clearPending()
      pendingCommand.value = ''
      commandEcho.value = ''
      return true
    }
    return false
  }

  function executeAction(event: KeyboardEvent, action: TranscriptVimAction): boolean {
    if (action.type === 'interrupt') {
      // With an active mouse selection, Ctrl+C means copy — leave it to the
      // browser's `copy` event instead of aborting the run.
      if (mouseSelection) return false
      if (opts.draft.value.trim()) opts.clearComposer()
      else if (opts.canAbort.value) void opts.abortRun()
      return true
    }
    if (action.type === 'copy') {
      if (mouseSelection) {
        const text = mouseSelectionText()
        clearMouseSelection()
        scheduleCursorPlacement()
        if (text) void copyRawText(text)
        return true
      }
      void yankSelectionOrStartOperator()
      return true
    }
    if (action.type === 'cancel') {
      if (mouseSelection) {
        clearMouseSelection()
        scheduleCursorPlacement()
        return true
      }
      if (mode.value.startsWith('VISUAL')) cancelVisual()
      else clearPending()
      return true
    }
    // Any other action replaces the mouse selection, mirroring the TUI where a
    // pointer selection is cancelled once the cursor moves or the mode changes.
    clearMouseSelection()

    if (action.type === 'count') {
      countPrefix.value += String(action.digit)
      commandEcho.value = ''
      return true
    }
    if (action.type === 'insert') {
      if (mode.value.startsWith('VISUAL')) {
        pendingCommand.value = 'vi'
        commandEcho.value = 'vi'
        return true
      }
      enterInsertMode()
      return true
    }
    if (action.type === 'visual') {
      startVisual(action.mode)
      return true
    }
    if (action.type === 'yank-line') {
      void yankCurrentLines()
      return true
    }
    if (action.type === 'toggle') {
      toggleCurrentPart()
      clearPending()
      return true
    }
    if (action.type === 'move') {
      if (action.direction === 'up') moveVisualLines('up')
      else if (action.direction === 'down') moveVisualLines('down')
      else moveHorizontal(action.direction === 'right')
      return true
    }
    if (action.type === 'message') {
      moveMessage(action.direction === 'previous' ? -1 : 1)
      return true
    }
    if (action.type === 'line') {
      if (event.key === '0' && countPrefix.value) {
        countPrefix.value += '0'
        commandEcho.value = ''
      } else moveToLineEdge(action.edge)
      return true
    }
    if (action.type === 'word') {
      moveWord(action)
      return true
    }
    if (action.type === 'find') {
      pendingFind.value = { direction: action.direction, till: action.till, count: takeCount() }
      commandEcho.value = event.key
      return true
    }
    if (action.type === 'repeat-find') {
      repeatFind(action.reverse)
      return true
    }
    if (action.type === 'goto-prefix') {
      pendingCommand.value = 'g'
      commandEcho.value = 'g'
      return true
    }
    if (action.type === 'end') {
      gotoBottomOrLine()
      return true
    }
    if (action.type === 'viewport-prefix') {
      pendingCommand.value = 'z'
      commandEcho.value = 'z'
      return true
    }
    if (action.type === 'view') {
      moveView(action.row)
      return true
    }
    if (action.type === 'swap-endpoint') {
      swapVisualEndpoint()
      return true
    }
    if (action.type === 'text-object') {
      if (mode.value.startsWith('VISUAL') && action.scope === 'around') {
        pendingCommand.value = 'va'
        commandEcho.value = 'va'
        return true
      }
      clearPending()
      return false
    }
    if (action.type === 'page') {
      movePage(action.direction, action.half)
      return true
    }
    if (action.type === 'scroll-line') {
      scrollLine(action.direction)
      return true
    }
    if (action.type === 'jump') {
      jumpHistoryMove(action.direction)
      return true
    }
    if (action.type === 'search') {
      openSearch(action.direction === 'forward')
      return true
    }
    if (action.type === 'search-repeat') {
      jumpSearch(action.reverse)
      return true
    }
    if (action.type === 'help') {
      opts.toggleHelp()
      return true
    }
    if (action.type === 'open-plan') {
      opts.openPlan()
      return true
    }
    if (action.type === 'new-session') {
      // Session creation remains centralized in the application shortcut so
      // embedded workspace routing keeps the same behavior.
      return false
    }
    // Unknown future actions remain available to application-level shortcuts.
    return false
  }

  function onKeydown(event: KeyboardEvent) {
    if (opts.enabled && !opts.enabled.value) return
    if (!opts.pageRef.value?.isConnected || event.defaultPrevented) return
    const target = event.target
    const textarea = getComposerInput(opts.composerRef.value)?.element

    if (target === opts.searchInputRef.value) return
    const inComposer = Boolean(textarea && target instanceof Node && (target === textarea || textarea.contains(target)))
    if (inComposer) {
      mode.value = 'INSERT'
      if (event.key === 'Escape') {
        event.preventDefault()
        event.stopPropagation()
        returnToNavigate()
        return
      }
      const action = resolveTranscriptVimAction(event)
      if (action?.type === 'interrupt') {
        // An active mouse selection means Ctrl+C copies the selection; let the
        // browser's `copy` event handle it instead of clearing the composer.
        if (mouseSelection) return
        event.preventDefault()
        event.stopPropagation()
        if (opts.draft.value.trim()) opts.clearComposer()
        else if (opts.canAbort.value) void opts.abortRun()
      } else if (action?.type === 'open-plan') {
        event.preventDefault()
        event.stopPropagation()
        opts.openPlan()
      }
      return
    }

    if (isEditable(target)) return
    // Scrollable content owns its focused keys while remaining selectable text.
    if (
      target instanceof Element &&
      target.closest('[data-transcript-chrome="true"], [data-transcript-keyboard-owner="true"]')
    )
      return
    if (target instanceof Element) {
      // A focused disclosure has native Enter/Space activation. The text
      // cursor's active key may belong to a different row during a remount.
      if (
        target.closest('[data-transcript-vim-toggle="true"]') &&
        !event.ctrlKey &&
        !event.metaKey &&
        !event.altKey &&
        !event.shiftKey &&
        (event.key === 'Enter' || event.key === ' ')
      )
        return
      const owningControl = target.closest('button, a, select, [role="button"], [role="menuitem"], [role="option"]')
      if (
        owningControl &&
        !owningControl.matches('[data-transcript-toggle="true"], [data-transcript-vim-toggle="true"]')
      ) {
        return
      }
      const transcriptTarget = target.closest('[data-transcript-root="true"], [data-transcript-node]')
      const page = opts.pageRef.value
      const scroll = opts.scrollEl.value
      const passiveSurfaceTarget =
        target === page ||
        target === scroll ||
        target === document.body ||
        target === document.documentElement ||
        Boolean(page && target.contains(page)) ||
        Boolean(page && page.contains(target) && target.closest('[data-vim-chat-surface="true"]'))
      if (!transcriptTarget && !passiveSurfaceTarget) return
      if (!transcriptTarget && hasOpenKeyboardOverlay()) return
    }

    if (mode.value === 'INSERT') mode.value = 'NAVIGATE'
    ensureActive()

    if (pendingFind.value || pendingCommand.value) {
      const action = resolveTranscriptVimAction(event)
      event.preventDefault()
      event.stopPropagation()
      handlePendingKey(event, action)
      return
    }

    const action = resolveTranscriptVimAction(event)
    if (!action) return
    const handled = executeAction(event, action)
    if (handled) {
      event.preventDefault()
      event.stopPropagation()
    }
  }

  const modeLabel = computed(() => mode.value)
  const commandLabel = computed(() => {
    if (mode.value === 'SEARCH') return `${searchForward.value ? '/' : '?'}${searchQuery.value}`
    return `${countPrefix.value}${commandEcho.value || pendingCommand.value}`
  })
  const searchSummary = computed(() => {
    if (!searchQuery.value.trim()) return ''
    const total = searchMatches.value.length
    const current = total && searchMatchIndex.value >= 0 ? searchMatchIndex.value + 1 : 0
    return `${current}/${total}`
  })

  function onTranscriptResize() {
    textProjections = new WeakMap()
    invalidateTextModel()
    scheduleSearchRefresh()
    scheduleCursorPlacement()
  }

  function invalidateElementTextProjection(parent: HTMLElement) {
    const node = parent.closest<HTMLElement>(NODE_SELECTOR)
    if (node) textProjections.delete(node)
    // Visibility/clipping can change at an ancestor without replacing text
    // nodes. Clear only its descendant projections, keeping other rows warm.
    for (const child of parent.querySelectorAll<HTMLElement>(NODE_SELECTOR)) textProjections.delete(child)
    invalidateTextModel()
  }

  function onTranscriptMediaLoad(event: Event) {
    if (!(event.target instanceof HTMLElement)) return
    invalidateElementTextProjection(event.target)
    scheduleSearchRefresh()
    scheduleCursorPlacement()
  }

  function onPageFocusIn(event: FocusEvent) {
    if (!vimActive()) return
    const target = event.target
    if (!(target instanceof Node)) return
    const textarea = getComposerInput(opts.composerRef.value)?.element
    if (textarea && (target === textarea || textarea.contains(target))) {
      if (mode.value !== 'INSERT') {
        mode.value = 'INSERT'
        pendingCommand.value = ''
        pendingFind.value = null
        countPrefix.value = ''
        commandEcho.value = ''
        removeCursorOverlay()
      }
      return
    }
    if (target === opts.searchInputRef.value) return
    if (target instanceof Element && target.closest(NODE_SELECTOR) && mode.value === 'INSERT') {
      mode.value = 'NAVIGATE'
      scheduleCursorPlacement()
    }
  }

  function restoreCursorOnActivation() {
    nextTick(() => {
      if (!vimActive() || !opts.pageRef.value?.isConnected) return
      const textarea = getComposerInput(opts.composerRef.value)?.element
      const active = document.activeElement
      if (textarea && active instanceof Node && (active === textarea || textarea.contains(active))) {
        mode.value = 'INSERT'
        return
      }
      if (mode.value === 'SEARCH' || active === opts.searchInputRef.value) return
      if (mode.value === 'INSERT') mode.value = 'NAVIGATE'
      ensureActive(true)
      syncNativeSelection({ updatePreferredX: true })
    })
  }

  watch(
    () => opts.selectedSessionId.value,
    () => {
      textProjections = new WeakMap()
      invalidateTextModel()
      activeNodeKey.value = ''
      visualAnchorKey.value = ''
      cursorOffset.value = 0
      preferredViewportX.value = null
      cursorScreenAnchor = null
      clearMouseSelection()
      visualAnchorOffset.value = 0
      searchQuery.value = ''
      searchMatches.value = []
      searchMatchIndex.value = -1
      scheduleSearchHighlight()
      jumpHistory.value = []
      jumpHistoryIndex.value = 0
      clearPending()
      mode.value = 'NAVIGATE'
      nextTick(() => {
        if (!vimActive()) return
        ensureActive(true)
        syncNativeSelection({ updatePreferredX: true })
      })
    },
  )

  watch(
    () => opts.renderBlocks.value.map((block) => block.key).join('|'),
    () =>
      nextTick(() => {
        invalidateTextModel()
        if (!vimActive()) {
          scheduleSearchHighlight()
          return
        }
        ensureActive(true)
        syncNativeSelection({ updatePreferredX: true })
        scheduleSearchHighlight()
      }),
  )

  watch(
    () => (opts.enabled ? opts.enabled.value : true),
    (enabled) => {
      if (enabled) {
        restoreCursorOnActivation()
        return
      }
      // Switching the mode off leaves no modal chrome behind: the transcript
      // returns to plain browser scrolling and selection.
      removeCursorOverlay()
      clearVisualBlockHighlight()
      clearMouseSelection()
      if (ownsNativeSelection) {
        window.getSelection()?.removeAllRanges()
        ownsNativeSelection = false
      }
      mode.value = 'NAVIGATE'
      activeNodeKey.value = ''
      visualAnchorKey.value = ''
      commandEcho.value = ''
      clearPending()
    },
  )

  const stopRootWatch = watch(
    [mounted, () => opts.pageRef.value],
    ([isMounted, root], _previous, onCleanup) => {
      if (!isMounted || !root) return
      textProjections = new WeakMap()
      invalidateTextModel()
      let observer: MutationObserver | null = null
      if (typeof MutationObserver !== 'undefined') {
        observer = new MutationObserver((records) => {
          if (
            records.every((record) => record.type === 'attributes' && record.attributeName === 'data-near-viewport')
          ) {
            for (const record of records) {
              if (record.target instanceof HTMLElement) invalidateElementTextProjection(record.target)
            }
            if (vimActive()) scheduleCursorPlacement()
            if (searchQuery.value.trim()) scheduleSearchHighlight()
            return
          }
          let changed = false
          for (const record of records) {
            if (record.type === 'attributes' && record.attributeName === 'data-near-viewport') {
              if (record.target instanceof HTMLElement) invalidateElementTextProjection(record.target)
              continue
            }
            const parent = record.target instanceof HTMLElement ? record.target : record.target.parentElement
            if (!parent) continue
            if (record.type === 'attributes') {
              // Selection/search colors on row wrappers and excluded chrome
              // do not affect the laid-out text or its cursor coordinates.
              if (record.attributeName === 'class' && parent.matches(NODE_SELECTOR)) continue
              if (parent.closest('[data-transcript-chrome="true"]')) continue
            }
            invalidateElementTextProjection(parent)
            changed = true
          }
          if (!changed || applyingSearchHighlight) return
          scheduleSearchRefresh()
          if (vimActive()) scheduleCursorPlacement()
        })
        observer.observe(root, {
          childList: true,
          subtree: true,
          characterData: true,
          attributes: true,
          attributeFilter: ['data-near-viewport', 'class', 'style', 'hidden', 'aria-hidden', 'open'],
        })
        searchHighlightObserver = observer
      }
      root.addEventListener('pointerdown', onTranscriptPointerDown, true)
      root.addEventListener('load', onTranscriptMediaLoad, true)
      root.addEventListener('focusin', onPageFocusIn, true)
      if (vimActive()) restoreCursorOnActivation()
      onCleanup(() => {
        observer?.disconnect()
        if (searchHighlightObserver === observer) searchHighlightObserver = null
        root.removeEventListener('pointerdown', onTranscriptPointerDown, true)
        root.removeEventListener('load', onTranscriptMediaLoad, true)
        root.removeEventListener('focusin', onPageFocusIn, true)
        removeSearchHighlights(root)
        removeCursorOverlay()
      })
    },
    { flush: 'post' },
  )

  const stopScrollWatch = watch(
    [mounted, () => opts.scrollEl.value],
    ([isMounted, scroll], _previous, onCleanup) => {
      if (!isMounted || !scroll) return
      let resizeObserver: ResizeObserver | null = null
      if (typeof ResizeObserver !== 'undefined') {
        resizeObserver = new ResizeObserver(onTranscriptResize)
        resizeObserver.observe(scroll)
        transcriptResizeObserver = resizeObserver
      }
      scroll.addEventListener('focusin', onActionFocus)
      scroll.addEventListener('scroll', onTranscriptScroll, { passive: true })
      scroll.addEventListener('wheel', onTranscriptWheel, { passive: false })
      if (vimActive()) restoreCursorOnActivation()
      onCleanup(() => {
        resizeObserver?.disconnect()
        if (transcriptResizeObserver === resizeObserver) transcriptResizeObserver = null
        scroll.removeEventListener('focusin', onActionFocus)
        scroll.removeEventListener('scroll', onTranscriptScroll)
        scroll.removeEventListener('wheel', onTranscriptWheel)
      })
    },
    { flush: 'post' },
  )

  onMounted(() => {
    window.addEventListener('keydown', onActionCursorKeydown, true)
    window.addEventListener('keydown', onKeydown)
    window.addEventListener('resize', onTranscriptResize)
    document.addEventListener('copy', onTranscriptCopy)
    document.addEventListener('click', onTranscriptClickCapture, true)
    mounted.value = true
  })
  onBeforeUnmount(() => {
    mounted.value = false
    stopRootWatch()
    stopScrollWatch()
    if (searchRefreshTimer !== undefined) clearTimeout(searchRefreshTimer)
    searchHighlightObserver?.disconnect()
    searchHighlightObserver = null
    transcriptResizeObserver?.disconnect()
    transcriptResizeObserver = null
    window.removeEventListener('keydown', onActionCursorKeydown, true)
    window.removeEventListener('keydown', onKeydown)
    window.removeEventListener('resize', onTranscriptResize)
    document.removeEventListener('copy', onTranscriptCopy)
    document.removeEventListener('click', onTranscriptClickCapture, true)
    if (placementFrame) window.cancelAnimationFrame(placementFrame)
    if (scrollFollowFrame) window.cancelAnimationFrame(scrollFollowFrame)
    if (scrollSuppressionFrame) window.cancelAnimationFrame(scrollSuppressionFrame)
    clearMouseSelection()
    clearVisualBlockHighlight()
    document.getElementById(highlightStyleId)?.remove()
    removeCursorOverlay()
    if (ownsNativeSelection) window.getSelection()?.removeAllRanges()
  })

  return {
    mode,
    modeLabel,
    commandLabel,
    activeNodeKey,
    selectedNodeKeys,
    searchOpen,
    searchQuery,
    searchSummary,
    searchMatches,
    searchMatchIndex,
    searchForward,
    selectNode,
    isNodeSelected,
    isNodeSearchMatch,
    setSearchQuery,
    handleSearchKeydown,
    openSearch,
    jumpSearch,
    closeSearch,
    enterInsertMode,
    returnToNavigate,
  }
}
