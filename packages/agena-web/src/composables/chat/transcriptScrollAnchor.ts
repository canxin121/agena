const ANCHOR_ROW_SELECTOR = '[data-transcript-key], [data-part-id], [data-message-id]'

export type SemanticAnchorDescriptor = {
  transcriptKey: string | null
  partId: string | null
  messageId: string | null
  element: HTMLElement | null
  viewportOffsetTop: number
  scrollTop: number
  scrollHeight: number
}

export type TranscriptScrollAnchor = SemanticAnchorDescriptor & {
  /** Alias for viewportOffsetTop kept for backward compatibility. */
  offset: number
  /** Alias for scrollTop kept for backward compatibility. */
  top: number
  /** Alias for scrollHeight kept for backward compatibility. */
  height: number
}

function escapeAttrValue(value: string): string {
  if (typeof CSS !== 'undefined' && typeof CSS.escape === 'function') {
    return CSS.escape(value)
  }
  return value.replace(/\\/g, '\\\\').replace(/"/g, '\\"')
}

function readAnchorKey(el: HTMLElement | null, attr: 'transcriptKey' | 'partId' | 'messageId'): string | null {
  if (!el) return null
  const value = el.dataset?.[attr]
  return typeof value === 'string' && value.length > 0 ? value : null
}

/** Resolve a semantic anchor back to its live DOM element inside the scroller. */
export function resolveSemanticAnchorElement(
  scroller: HTMLElement,
  anchor: Pick<SemanticAnchorDescriptor, 'element' | 'transcriptKey' | 'partId' | 'messageId'>,
): HTMLElement | null {
  if (anchor.element && scroller.contains(anchor.element)) {
    return anchor.element
  }
  if (anchor.transcriptKey) {
    const byKey = scroller.querySelector<HTMLElement>(`[data-transcript-key="${escapeAttrValue(anchor.transcriptKey)}"]`)
    if (byKey) return byKey
  }
  if (anchor.partId) {
    const byPart = scroller.querySelector<HTMLElement>(`[data-part-id="${escapeAttrValue(anchor.partId)}"]`)
    if (byPart) return byPart
  }
  if (anchor.messageId) {
    const byMessage = scroller.querySelector<HTMLElement>(`[data-message-id="${escapeAttrValue(anchor.messageId)}"]`)
    if (byMessage) return byMessage
  }
  return null
}

/** Find a visible DOM anchor for a specific part id (e.g. fold anchor part). */
export function findVisibleAnchorElementForPart(
  scroller: HTMLElement,
  partId: string | null | undefined,
): HTMLElement | null {
  const id = typeof partId === 'string' ? partId.trim() : ''
  if (!id) return null
  const el = scroller.querySelector<HTMLElement>(`[data-part-id="${escapeAttrValue(id)}"]`)
  if (!el || !scroller.contains(el)) return null
  const scrollerTop = scroller.getBoundingClientRect().top
  const scrollerBottom = scrollerTop + scroller.clientHeight
  const rect = el.getBoundingClientRect()
  if (rect.bottom <= scrollerTop || rect.top >= scrollerBottom) return null
  return el
}

/** Anchor a visible content row rather than the changing height of the tail. */
export function captureTranscriptScrollAnchor(
  scroller: HTMLElement,
  preferredElement?: HTMLElement | null,
): TranscriptScrollAnchor {
  const scrollerTop = scroller.getBoundingClientRect().top
  let element: HTMLElement | null = null

  if (preferredElement && scroller.contains(preferredElement)) {
    element = preferredElement
  } else {
    const rows = Array.from(scroller.querySelectorAll<HTMLElement>(ANCHOR_ROW_SELECTOR))
    const bottom = scrollerTop + scroller.clientHeight
    // Transcript siblings are vertically ordered. Read O(log n) boxes instead
    // of laying out every preceding content-visibility subtree when a tab hides.
    const firstVisible = (candidates: HTMLElement[]) => {
      let low = 0
      let high = candidates.length
      while (low < high) {
        const middle = (low + high) >>> 1
        if (candidates[middle]!.getBoundingClientRect().bottom <= scrollerTop) low = middle + 1
        else high = middle
      }
      const row = candidates[low]
      return row && row.getBoundingClientRect().top < bottom ? row : null
    }
    const leaves: HTMLElement[] = []
    const parents: HTMLElement[] = []
    for (const row of rows) {
      if (row.querySelector(ANCHOR_ROW_SELECTOR)) parents.push(row)
      else leaves.push(row)
    }
    element = firstVisible(leaves) || firstVisible(parents)
  }

  const viewportOffsetTop = element ? element.getBoundingClientRect().top - scrollerTop : 0
  const scrollTop = scroller.scrollTop
  const scrollHeight = scroller.scrollHeight

  return {
    transcriptKey: readAnchorKey(element, 'transcriptKey'),
    partId: readAnchorKey(element, 'partId'),
    messageId: readAnchorKey(element, 'messageId'),
    element,
    viewportOffsetTop,
    scrollTop,
    scrollHeight,
    offset: viewportOffsetTop,
    top: scrollTop,
    height: scrollHeight,
  }
}

/**
 * Synchronously compensate `scroller.scrollTop` so the anchored row remains
 * visually pinned at `anchor.viewportOffsetTop` after layout/content changes.
 * Returns the scroll delta applied (0 if no adjustment was needed).
 */
export function compensateTranscriptScrollAnchor(
  scroller: HTMLElement,
  anchor: TranscriptScrollAnchor,
  opts?: { includeInFlightScrollDelta?: boolean },
): number {
  const el = resolveSemanticAnchorElement(scroller, anchor)
  if (el) {
    anchor.element = el
    const currentOffset = el.getBoundingClientRect().top - scroller.getBoundingClientRect().top
    const delta = currentOffset - anchor.viewportOffsetTop
    const adjust = opts?.includeInFlightScrollDelta ? delta + (scroller.scrollTop - anchor.scrollTop) : delta
    if (Math.abs(adjust) > 0.5) {
      scroller.scrollTop += adjust
    }
    anchor.scrollTop = scroller.scrollTop
    anchor.top = scroller.scrollTop
    anchor.scrollHeight = scroller.scrollHeight
    anchor.height = scroller.scrollHeight
    return Math.abs(adjust) > 0.5 ? adjust : 0
  }

  const heightDelta = scroller.scrollHeight - anchor.scrollHeight
  if (Math.abs(heightDelta) > 0.5) {
    scroller.scrollTop += heightDelta
  }
  anchor.scrollTop = scroller.scrollTop
  anchor.top = scroller.scrollTop
  anchor.scrollHeight = scroller.scrollHeight
  anchor.height = scroller.scrollHeight
  return Math.abs(heightDelta) > 0.5 ? heightDelta : 0
}

export function restoreTranscriptScrollAnchor(scroller: HTMLElement, anchor: TranscriptScrollAnchor): number {
  return compensateTranscriptScrollAnchor(scroller, anchor, { includeInFlightScrollDelta: true })
}
