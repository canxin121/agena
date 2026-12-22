import { afterEach, beforeEach, describe, expect, mock, spyOn, test } from 'bun:test'
import { createPinia, disposePinia, setActivePinia, type Pinia } from 'pinia'
import { effectScope, nextTick, ref, watch } from 'vue'
import {
  captureTranscriptScrollAnchor,
  compensateTranscriptScrollAnchor,
  findVisibleAnchorElementForPart,
} from '../src/composables/chat/transcriptScrollAnchor'
import { usePinnedScroll } from '../src/composables/chat/usePinnedScroll'
import { NAV_TARGET_TOP_OFFSET_PX, useChatScrollNav } from '../src/pages/chat/useChatScrollNav'
import { useChatStore } from '../src/stores/chat'
import * as chatApi from '../src/stores/chat/api'
import type { MessageFold } from '../src/types/chat'

type MockRow = {
  id?: string
  transcriptKey?: string
  partId?: string
  messageId?: string
  /** Document Y coordinate relative to scroller content top. */
  docTop: number
  height: number
  detached?: boolean
}

class FakeResizeObserver {
  static instances: FakeResizeObserver[] = []
  callback: ResizeObserverCallback
  observed = new Set<Element>()

  constructor(callback: ResizeObserverCallback) {
    this.callback = callback
    FakeResizeObserver.instances.push(this)
  }

  observe(target: Element) {
    this.observed.add(target)
  }

  unobserve(target: Element) {
    this.observed.delete(target)
  }

  disconnect() {
    this.observed.clear()
  }

  static triggerAll() {
    for (const inst of FakeResizeObserver.instances) {
      if (inst.observed.size > 0) {
        inst.callback([], inst as unknown as ResizeObserver)
      }
    }
  }
}

class FakeRowElement {
  id: string
  dataset: Record<string, string | undefined>
  private row: MockRow
  private scroller: FakeScrollerElement

  constructor(row: MockRow, scroller: FakeScrollerElement) {
    this.row = row
    this.scroller = scroller
    this.id = row.id ?? ''
    this.dataset = {
      transcriptKey: row.transcriptKey,
      partId: row.partId,
      messageId: row.messageId,
    }
  }

  getBoundingClientRect(): DOMRect {
    const top = this.scroller.viewportTop + this.row.docTop - this.scroller.scrollTop
    return {
      top,
      bottom: top + this.row.height,
      left: 0,
      right: 800,
      width: 800,
      height: this.row.height,
      x: 0,
      y: top,
      toJSON: () => ({}),
    } as DOMRect
  }

  querySelector(): HTMLElement | null {
    return null
  }

  scrollIntoView(): void {
    throw new Error('scrollIntoView must not be called by deterministic scroll navigation')
  }
}

class FakeScrollerElement {
  viewportTop = 100
  clientHeight = 500
  scrollTop = 0
  rows: MockRow[] = []
  private elements = new WeakMap<MockRow, FakeRowElement>()
  private listeners = new Map<string, Set<EventListener>>()

  get scrollHeight(): number {
    return this.rows.reduce((max, row) => Math.max(max, row.docTop + row.height), this.clientHeight)
  }

  elementFor(row: MockRow): HTMLElement {
    let el = this.elements.get(row)
    if (!el) {
      el = new FakeRowElement(row, this)
      this.elements.set(row, el)
    }
    return el as unknown as HTMLElement
  }

  replaceRowElement(row: MockRow): HTMLElement {
    const fresh = new FakeRowElement(row, this)
    this.elements.set(row, fresh)
    return fresh as unknown as HTMLElement
  }

  contains(node: Node | null): boolean {
    if (!node) return false
    return this.rows.some((row) => !row.detached && this.elements.get(row) === (node as unknown as FakeRowElement))
  }

  getBoundingClientRect(): DOMRect {
    return {
      top: this.viewportTop,
      bottom: this.viewportTop + this.clientHeight,
      left: 0,
      right: 800,
      width: 800,
      height: this.clientHeight,
      x: 0,
      y: this.viewportTop,
      toJSON: () => ({}),
    } as DOMRect
  }

  querySelectorAll<T extends Element = HTMLElement>(selector: string): T[] {
    const out: T[] = []
    for (const row of this.rows) {
      if (row.detached) continue
      if (this.matchesRow(row, selector)) {
        out.push(this.elementFor(row) as unknown as T)
      }
    }
    return out
  }

  querySelector<T extends Element = HTMLElement>(selector: string): T | null {
    return this.querySelectorAll<T>(selector)[0] ?? null
  }

  getElementById(id: string): HTMLElement | null {
    const row = this.rows.find((entry) => !entry.detached && entry.id === id)
    return row ? this.elementFor(row) : null
  }

  private matchesRow(row: MockRow, selector: string): boolean {
    const keyMatch = selector.match(/\[data-transcript-key="([^"]+)"\]/)
    if (keyMatch) return row.transcriptKey === keyMatch[1]
    const partMatch = selector.match(/\[data-part-id="([^"]+)"\]/)
    if (partMatch) return row.partId === partMatch[1]
    const msgMatch = selector.match(/\[data-message-id="([^"]+)"\]/)
    if (msgMatch) return row.messageId === msgMatch[1]
    return Boolean(row.transcriptKey || row.partId || row.messageId)
  }

  scrollTo(opts: ScrollToOptions) {
    if (typeof opts.top === 'number') {
      const max = Math.max(0, this.scrollHeight - this.clientHeight)
      this.scrollTop = Math.max(0, Math.min(max, opts.top))
    }
  }

  addEventListener(type: string, listener: EventListener) {
    let set = this.listeners.get(type)
    if (!set) this.listeners.set(type, (set = new Set()))
    set.add(listener)
  }

  removeEventListener(type: string, listener: EventListener) {
    this.listeners.get(type)?.delete(listener)
  }

  dispatch(type: string) {
    for (const fn of this.listeners.get(type) ?? []) {
      fn(new Event(type))
    }
  }

  growRowHeight(rowIndex: number, deltaPx: number) {
    const row = this.rows[rowIndex]
    if (!row) return
    row.height += deltaPx
    for (let i = rowIndex + 1; i < this.rows.length; i += 1) {
      this.rows[i]!.docTop += deltaPx
    }
  }

  prependRows(newRows: Array<Omit<MockRow, 'docTop'>>) {
    const addedHeight = newRows.reduce((sum, r) => sum + r.height, 0)
    for (const existing of this.rows) {
      existing.docTop += addedHeight
    }
    let y = 0
    const positioned: MockRow[] = newRows.map((r) => {
      const item: MockRow = { ...r, docTop: y }
      y += r.height
      return item
    })
    this.rows.unshift(...positioned)
  }
}

const savedGlobals = ['window', 'document', 'ResizeObserver', 'localStorage', 'sessionStorage'] as const
const originalDescriptors = new Map(savedGlobals.map((key) => [key, Object.getOwnPropertyDescriptor(globalThis, key)]))

let rafQueue: Array<{ id: number; cb: FrameRequestCallback }> = []
let nextRafId = 1
const scopes: ReturnType<typeof effectScope>[] = []
let activeScroller: FakeScrollerElement | null = null

function flushAnimationFrames(count = 1) {
  for (let i = 0; i < count; i += 1) {
    const batch = rafQueue.splice(0)
    for (const entry of batch) {
      entry.cb(performance.now())
    }
  }
}

function memoryStorage() {
  const values = new Map<string, string>()
  return {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => values.set(key, value),
    removeItem: (key: string) => values.delete(key),
  }
}

beforeEach(() => {
  FakeResizeObserver.instances = []
  rafQueue = []
  nextRafId = 1
  activeScroller = null

  const fakeWindow = Object.assign(new EventTarget(), {
    location: {
      origin: 'https://agena.test',
      href: 'https://agena.test/chat',
      pathname: '/chat',
      search: '',
      hash: '',
    },
    setTimeout,
    clearTimeout,
    requestAnimationFrame: (cb: FrameRequestCallback) => {
      const id = nextRafId++
      rafQueue.push({ id, cb })
      return id
    },
    cancelAnimationFrame: (id: number) => {
      rafQueue = rafQueue.filter((item) => item.id !== id)
    },
  })

  const fakeDocument = {
    getElementById: (id: string) => activeScroller?.getElementById(id) ?? null,
  }

  Object.defineProperty(globalThis, 'window', { configurable: true, writable: true, value: fakeWindow })
  Object.defineProperty(globalThis, 'document', { configurable: true, writable: true, value: fakeDocument })
  Object.defineProperty(globalThis, 'ResizeObserver', {
    configurable: true,
    writable: true,
    value: FakeResizeObserver,
  })
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, writable: true, value: memoryStorage() })
  Object.defineProperty(globalThis, 'sessionStorage', { configurable: true, writable: true, value: memoryStorage() })
})

afterEach(() => {
  for (const scope of scopes.splice(0)) scope.stop()
  mock.restore()
  for (const key of savedGlobals) {
    const desc = originalDescriptors.get(key)
    if (desc) Object.defineProperty(globalThis, key, desc)
    else Reflect.deleteProperty(globalThis, key)
  }
})

describe('transcriptScrollAnchor semantic resolution & compensation', () => {
  test('resolves semantic anchor across DOM node replacement using data-part-id and data-message-id fallbacks', () => {
    const scroller = new FakeScrollerElement()
    scroller.rows = [
      { partId: 'p1', messageId: 'm1', docTop: 0, height: 300 },
      { partId: 'p2', messageId: 'm2', docTop: 300, height: 400 },
      { partId: 'p3', messageId: 'm3', docTop: 700, height: 400 },
    ]
    scroller.scrollTop = 320

    const anchor = captureTranscriptScrollAnchor(scroller as unknown as HTMLElement)
    expect(anchor.partId).toBe('p2')
    expect(anchor.messageId).toBe('m2')
    expect(anchor.viewportOffsetTop).toBe(-20)

    // Simulate Vue recreating the DOM node for p2 and content above growing by 180px.
    scroller.replaceRowElement(scroller.rows[1]!)
    scroller.growRowHeight(0, 180)

    const delta = compensateTranscriptScrollAnchor(scroller as unknown as HTMLElement, anchor)
    expect(delta).toBe(180)
    expect(scroller.scrollTop).toBe(500)
    const offsetAfter = scroller.elementFor(scroller.rows[1]!).getBoundingClientRect().top - scroller.viewportTop
    expect(offsetAfter).toBe(-20)
  })

  test('findVisibleAnchorElementForPart returns only visible part anchors', () => {
    const scroller = new FakeScrollerElement()
    scroller.rows = [
      { partId: 'p1', docTop: 0, height: 200 },
      { partId: 'p2', docTop: 200, height: 200 },
      { partId: 'p3', docTop: 1200, height: 200 },
    ]
    scroller.scrollTop = 0

    expect(findVisibleAnchorElementForPart(scroller as unknown as HTMLElement, 'p2')).toBe(
      scroller.elementFor(scroller.rows[1]!),
    )
    expect(findVisibleAnchorElementForPart(scroller as unknown as HTMLElement, 'p3')).toBeNull()
  })
})

describe('usePinnedScroll continuous anchor & viewport state machine', () => {
  test('continuously compensates ResizeObserver growth above viewport in anchored_reading mode', async () => {
    const scroller = new FakeScrollerElement()
    scroller.rows = [
      { transcriptKey: 'k1', partId: 'p1', messageId: 'm1', docTop: 0, height: 400 },
      { transcriptKey: 'k2', partId: 'p2', messageId: 'm2', docTop: 400, height: 400 },
      { transcriptKey: 'k3', partId: 'p3', messageId: 'm3', docTop: 800, height: 600 },
    ]

    const scope = effectScope()
    scopes.push(scope)
    const ctrl = scope.run(() => usePinnedScroll({ bottomThresholdPx: 140 }))!

    ctrl.scrollEl.value = scroller as unknown as HTMLDivElement
    ctrl.contentEl.value = {} as HTMLDivElement
    await nextTick()

    // User scrolls up to read row k2 at offset -50px from viewport top.
    scroller.scrollTop = 450
    ctrl.handleScroll()
    expect(ctrl.viewportMode.value).toBe('anchored_reading')
    expect(ctrl.isAtBottom.value).toBe(false)

    // Async Markdown/Mermaid/image growth occurs above the viewport in two waves.
    scroller.growRowHeight(0, 125)
    FakeResizeObserver.triggerAll()
    expect(scroller.scrollTop).toBe(575)
    expect(scroller.elementFor(scroller.rows[1]!).getBoundingClientRect().top - scroller.viewportTop).toBe(-50)

    scroller.growRowHeight(0, 210)
    FakeResizeObserver.triggerAll()
    expect(scroller.scrollTop).toBe(785)
    expect(scroller.elementFor(scroller.rows[1]!).getBoundingClientRect().top - scroller.viewportTop).toBe(-50)
  })

  test('runWithAnchorLock preserves fold anchor across async expansion and subsequent async growth', async () => {
    const scroller = new FakeScrollerElement()
    scroller.rows = [
      { transcriptKey: 'k1', partId: 'p1', messageId: 'm1', docTop: 0, height: 300 },
      { transcriptKey: 'k-anchor', partId: 'p-anchor', messageId: 'm2', docTop: 300, height: 400 },
      { transcriptKey: 'k-tail', partId: 'p-tail', messageId: 'm2', docTop: 700, height: 500 },
    ]
    scroller.scrollTop = 260 // p-anchor is at viewport offset +40px

    const scope = effectScope()
    scopes.push(scope)
    const ctrl = scope.run(() => usePinnedScroll({ bottomThresholdPx: 140 }))!
    ctrl.scrollEl.value = scroller as unknown as HTMLDivElement
    ctrl.contentEl.value = {} as HTMLDivElement
    await nextTick()

    const preferredAnchor = scroller.elementFor(scroller.rows[1]!)
    await ctrl.runWithAnchorLock(async () => {
      // Simulate fold expansion inserting 450px of activity above p-anchor.
      scroller.growRowHeight(0, 450)
    }, preferredAnchor)

    expect(ctrl.viewportMode.value).toBe('anchored_reading')
    expect(scroller.scrollTop).toBe(710)
    expect(preferredAnchor.getBoundingClientRect().top - scroller.viewportTop).toBe(40)

    // Subsequent async tool detail / Markdown growth inside the expanded fold
    // continues to be compensated automatically by ResizeObserver.
    scroller.growRowHeight(0, 160)
    FakeResizeObserver.triggerAll()
    expect(scroller.scrollTop).toBe(870)
    expect(preferredAnchor.getBoundingClientRect().top - scroller.viewportTop).toBe(40)
  })

  test('scrollToBottomOnceAfterLoad waits for 2 quiet frames before revealing initial list', async () => {
    const scroller = new FakeScrollerElement()
    scroller.rows = [
      { transcriptKey: 'k1', docTop: 0, height: 400 },
      { transcriptKey: 'k2', docTop: 400, height: 600 },
    ]

    const scope = effectScope()
    scopes.push(scope)
    const ctrl = scope.run(() => usePinnedScroll({ bottomThresholdPx: 140 }))!
    ctrl.scrollEl.value = scroller as unknown as HTMLDivElement
    ctrl.contentEl.value = {} as HTMLDivElement
    await nextTick()

    ctrl.requestInitialScroll('s1')
    expect(ctrl.pendingInitialScrollSessionId.value).toBe('s1')
    expect(ctrl.viewportMode.value).toBe('follow_tail')

    const landing = ctrl.scrollToBottomOnceAfterLoad('s1')
    await nextTick()
    expect(scroller.scrollTop).toBe(500)
    expect(ctrl.pendingInitialScrollSessionId.value).toBe('s1')

    // Frame 1: async content grows by 200px -> resets quiet counter, stays hidden & pinned.
    scroller.growRowHeight(1, 200)
    flushAnimationFrames(1)
    await Promise.resolve()
    expect(scroller.scrollTop).toBe(700)
    expect(ctrl.pendingInitialScrollSessionId.value).toBe('s1')

    // Frame 2: quiet frame 1 -> still waiting for second quiet frame.
    flushAnimationFrames(1)
    await Promise.resolve()
    expect(ctrl.pendingInitialScrollSessionId.value).toBe('s1')

    // Frame 3: quiet frame 2 -> reveals cleanly at bottom.
    flushAnimationFrames(1)
    await landing
    expect(ctrl.pendingInitialScrollSessionId.value).toBeNull()
    expect(ctrl.viewportMode.value).toBe('follow_tail')
    expect(scroller.scrollTop).toBe(700)
  })
})

describe('useChatScrollNav deterministic navigation state machine', () => {
  test('aligns directly to targetTop - 72px, re-pins across layout shifts, and settles into anchored_reading after 2 quiet frames', async () => {
    const scroller = new FakeScrollerElement()
    activeScroller = scroller
    scroller.rows = [
      { id: 'page-msg-u1', messageId: 'u1', docTop: 0, height: 400 },
      { id: 'page-msg-a1', messageId: 'a1', docTop: 400, height: 600 },
      { id: 'page-msg-u2', messageId: 'u2', docTop: 1000, height: 400 },
      { id: 'page-msg-a2', messageId: 'a2', docTop: 1400, height: 800 },
    ]
    scroller.scrollTop = 1700

    const messages = ref([
      { info: { id: 'u1', role: 'user', userMessageOrdinal: 1 }, parts: [{ type: 'text', text: 'first' }] },
      { info: { id: 'a1', role: 'assistant' }, parts: [{ type: 'text', text: 'reply 1' }] },
      { info: { id: 'u2', role: 'user', userMessageOrdinal: 2 }, parts: [{ type: 'text', text: 'second' }] },
      { info: { id: 'a2', role: 'assistant' }, parts: [{ type: 'text', text: 'reply 2' }] },
    ])

    const scope = effectScope()
    scopes.push(scope)
    const nav = scope.run(() =>
      useChatScrollNav({
        chat: {
          selectedSessionId: 's1',
          get messages() {
            return messages.value
          },
          messagesLoading: false,
          selectedHistory: { loading: false, exhausted: true, userMessageCount: 2 },
          loadOlderMessages: async () => false,
        },
        ui: { isCompactLayout: false, isCompactTouch: false },
        composerFullscreenActive: ref(false),
        composerShellHeight: ref(120),
        composerDividerHitPx: 8,
      }),
    )!

    nav.scrollEl.value = scroller as unknown as HTMLDivElement
    nav.contentEl.value = {} as HTMLDivElement
    nav.navIndex.value = 1
    await nextTick()

    // Jump to u1 (docTop=0 -> clamped to 0) then navNext to u2 (docTop=1000 -> 1000 - 72 = 928).
    nav.navNext()
    expect(nav.navIndex.value).toBe(1)
    expect(nav.viewportMode.value).toBe('navigating_to_target')
    expect(scroller.scrollTop).toBe(1000 - NAV_TARGET_TOP_OFFSET_PX)

    // Mid-navigation async height growth above u2 (+150px) -> ResizeObserver re-pins u2 at +72px!
    scroller.growRowHeight(1, 150)
    FakeResizeObserver.triggerAll()
    expect(nav.viewportMode.value).toBe('navigating_to_target')
    expect(scroller.scrollTop).toBe(1150 - NAV_TARGET_TOP_OFFSET_PX)

    // Two quiet frames settle cleanly into anchored_reading.
    flushAnimationFrames(1)
    expect(nav.viewportMode.value).toBe('navigating_to_target')
    flushAnimationFrames(1)
    expect(nav.viewportMode.value).toBe('anchored_reading')
    expect(scroller.scrollTop).toBe(1150 - NAV_TARGET_TOP_OFFSET_PX)
  })

  test('user wheel or pointerdown interrupts navigating_to_target immediately', async () => {
    const scroller = new FakeScrollerElement()
    activeScroller = scroller
    scroller.rows = [
      { id: 'page-msg-u1', messageId: 'u1', docTop: 0, height: 500 },
      { id: 'page-msg-u2', messageId: 'u2', docTop: 500, height: 800 },
    ]

    const scope = effectScope()
    scopes.push(scope)
    const nav = scope.run(() =>
      useChatScrollNav({
        chat: {
          selectedSessionId: 's1',
          messages: [
            { info: { id: 'u1', role: 'user' }, parts: [{ type: 'text', text: 'first' }] },
            { info: { id: 'u2', role: 'user' }, parts: [{ type: 'text', text: 'second' }] },
          ],
          messagesLoading: false,
          selectedHistory: { loading: false, exhausted: true, userMessageCount: 2 },
          loadOlderMessages: async () => false,
        },
        ui: { isCompactLayout: false, isCompactTouch: false },
        composerFullscreenActive: ref(false),
        composerShellHeight: ref(120),
        composerDividerHitPx: 8,
      }),
    )!

    nav.scrollEl.value = scroller as unknown as HTMLDivElement
    nav.contentEl.value = {} as HTMLDivElement
    nav.navIndex.value = 0
    await nextTick()

    nav.navNext()
    expect(nav.viewportMode.value).toBe('navigating_to_target')

    scroller.dispatch('pointerdown')
    expect(nav.viewportMode.value).toBe('anchored_reading')
  })

  test('navPrev at boundary fetches multiple sparse older pages without timer sleep and jumps once', async () => {
    const scroller = new FakeScrollerElement()
    activeScroller = scroller
    scroller.rows = [
      { id: 'page-msg-u2', messageId: 'u2', docTop: 0, height: 400 },
      { id: 'page-msg-a2', messageId: 'a2', docTop: 400, height: 500 },
    ]

    const messages = ref<Array<{ info: { id: string; role: string }; parts: Array<{ type: string; text: string }> }>>([
      { info: { id: 'u2', role: 'user' }, parts: [{ type: 'text', text: 'second' }] },
      { info: { id: 'a2', role: 'assistant' }, parts: [{ type: 'text', text: 'reply 2' }] },
    ])
    const history = ref({ loading: false, exhausted: false, userMessageCount: 2 })
    let fetchCalls = 0

    const scope = effectScope()
    scopes.push(scope)
    const nav = scope.run(() =>
      useChatScrollNav({
        chat: {
          selectedSessionId: 's1',
          get messages() {
            return messages.value
          },
          messagesLoading: false,
          get selectedHistory() {
            return history.value
          },
          loadOlderMessages: async () => {
            fetchCalls += 1
            if (fetchCalls === 1) {
              // First older page has only an assistant message (sparse page).
              scroller.prependRows([{ id: 'page-msg-a1', messageId: 'a1', height: 300 }])
              messages.value = [
                { info: { id: 'a1', role: 'assistant' }, parts: [{ type: 'text', text: 'reply 1' }] },
                ...messages.value,
              ]
              return true
            }
            // Second older page contains the previous user message u1.
            scroller.prependRows([
              { id: 'page-msg-u1', messageId: 'u1', height: 200 },
              { id: 'page-msg-pad', messageId: 'pad', height: 200 },
            ])
            messages.value = [
              { info: { id: 'u1', role: 'user' }, parts: [{ type: 'text', text: 'first' }] },
              ...messages.value,
            ]
            history.value = { loading: false, exhausted: true, userMessageCount: 2 }
            return true
          },
        },
        ui: { isCompactLayout: false, isCompactTouch: false },
        composerFullscreenActive: ref(false),
        composerShellHeight: ref(120),
        composerDividerHitPx: 8,
      }),
    )!

    nav.scrollEl.value = scroller as unknown as HTMLDivElement
    nav.contentEl.value = {} as HTMLDivElement
    nav.navIndex.value = 0
    await nextTick()

    const startedAt = Date.now()
    await nav.navPrev()
    const elapsedMs = Date.now() - startedAt

    // Both pages loaded immediately without waiting on 250ms throttle or 920ms sleep.
    expect(fetchCalls).toBe(2)
    expect(elapsedMs).toBeLessThan(200)
    expect(nav.navIndex.value).toBe(0)
    expect(nav.navigableMessageIds.value).toEqual(['u1', 'u2'])
    expect(nav.viewportMode.value).toBe('navigating_to_target')
    expect(scroller.scrollTop).toBe(0)
  })

  test('navPrev at boundary passes untilUserMessageOrdinal and jumps in a single request when ordinal metadata is present', async () => {
    const scroller = new FakeScrollerElement()
    activeScroller = scroller
    scroller.rows = [
      { id: 'page-msg-u5', messageId: 'u5', docTop: 0, height: 400 },
      { id: 'page-msg-a5', messageId: 'a5', docTop: 400, height: 500 },
    ]

    const messages = ref<
      Array<{
        info: { id: string; role: string; userMessageOrdinal?: number }
        parts: Array<{ type: string; text: string }>
      }>
    >([
      { info: { id: 'u5', role: 'user', userMessageOrdinal: 5 }, parts: [{ type: 'text', text: 'fifth' }] },
      { info: { id: 'a5', role: 'assistant' }, parts: [{ type: 'text', text: 'reply 5' }] },
    ])
    const history = ref({ loading: false, exhausted: false, userMessageCount: 5 })
    const receivedOptions: Array<chatApi.ListMessagesOptions | undefined> = []

    const scope = effectScope()
    scopes.push(scope)
    const nav = scope.run(() =>
      useChatScrollNav({
        chat: {
          selectedSessionId: 's1',
          get messages() {
            return messages.value
          },
          messagesLoading: false,
          get selectedHistory() {
            return history.value
          },
          loadOlderMessages: async (_sid, options) => {
            receivedOptions.push(options)
            // Backend satisfies until_user_message_ordinal=4 in one single request,
            // returning both the intervening assistant turns and user message u4.
            scroller.prependRows([
              { id: 'page-msg-u4', messageId: 'u4', height: 220 },
              { id: 'page-msg-a4-1', messageId: 'a4-1', height: 300 },
              { id: 'page-msg-a4-2', messageId: 'a4-2', height: 300 },
            ])
            messages.value = [
              { info: { id: 'u4', role: 'user', userMessageOrdinal: 4 }, parts: [{ type: 'text', text: 'fourth' }] },
              { info: { id: 'a4-1', role: 'assistant' }, parts: [{ type: 'text', text: 'tool step' }] },
              { info: { id: 'a4-2', role: 'assistant' }, parts: [{ type: 'text', text: 'reply 4' }] },
              ...messages.value,
            ]
            return true
          },
        },
        ui: { isCompactLayout: false, isCompactTouch: false },
        composerFullscreenActive: ref(false),
        composerShellHeight: ref(120),
        composerDividerHitPx: 8,
      }),
    )!

    nav.scrollEl.value = scroller as unknown as HTMLDivElement
    nav.contentEl.value = {} as HTMLDivElement
    nav.navIndex.value = 0
    await nextTick()

    await nav.navPrev()

    expect(receivedOptions).toEqual([{ untilUserMessageOrdinal: 4 }])
    expect(nav.navIndex.value).toBe(0)
    expect(nav.navigableMessageIds.value).toEqual(['u4', 'u5'])
    expect(nav.viewportMode.value).toBe('navigating_to_target')
    expect(scroller.scrollTop).toBe(0)
  })

  test('navToMessage jumps directly to a loaded user message and loads older pages for an unloaded ordinal', async () => {
    const scroller = new FakeScrollerElement()
    activeScroller = scroller
    scroller.rows = [
      { id: 'page-msg-u4', messageId: 'u4', docTop: 0, height: 300 },
      { id: 'page-msg-a4', messageId: 'a4', docTop: 300, height: 400 },
      { id: 'page-msg-u5', messageId: 'u5', docTop: 700, height: 300 },
      { id: 'page-msg-a5', messageId: 'a5', docTop: 1000, height: 500 },
    ]

    const messages = ref<
      Array<{
        info: { id: string; role: string; userMessageOrdinal?: number }
        parts: Array<{ type: string; text: string }>
      }>
    >([
      { info: { id: 'u4', role: 'user', userMessageOrdinal: 4 }, parts: [{ type: 'text', text: 'fourth' }] },
      { info: { id: 'a4', role: 'assistant' }, parts: [{ type: 'text', text: 'reply 4' }] },
      { info: { id: 'u5', role: 'user', userMessageOrdinal: 5 }, parts: [{ type: 'text', text: 'fifth' }] },
    ])
    const history = ref({ loading: false, exhausted: false, userMessageCount: 5 })
    const receivedOptions: Array<chatApi.ListMessagesOptions | undefined> = []

    const scope = effectScope()
    scopes.push(scope)
    const nav = scope.run(() =>
      useChatScrollNav({
        chat: {
          selectedSessionId: 's1',
          get messages() {
            return messages.value
          },
          messagesLoading: false,
          get selectedHistory() {
            return history.value
          },
          loadOlderMessages: async (_sid, options) => {
            receivedOptions.push(options)
            scroller.prependRows([
              { id: 'page-msg-u1', messageId: 'u1', height: 200 },
              { id: 'page-msg-u2', messageId: 'u2', height: 200 },
              { id: 'page-msg-u3', messageId: 'u3', height: 200 },
            ])
            messages.value = [
              { info: { id: 'u1', role: 'user', userMessageOrdinal: 1 }, parts: [{ type: 'text', text: 'first' }] },
              { info: { id: 'u2', role: 'user', userMessageOrdinal: 2 }, parts: [{ type: 'text', text: 'second' }] },
              { info: { id: 'u3', role: 'user', userMessageOrdinal: 3 }, parts: [{ type: 'text', text: 'third' }] },
              ...messages.value,
            ]
            history.value = { loading: false, exhausted: true, userMessageCount: 5 }
            return true
          },
        },
        ui: { isCompactLayout: false, isCompactTouch: false },
        composerFullscreenActive: ref(false),
        composerShellHeight: ref(120),
        composerDividerHitPx: 8,
      }),
    )!

    nav.scrollEl.value = scroller as unknown as HTMLDivElement
    nav.contentEl.value = {} as HTMLDivElement
    nav.navIndex.value = 0
    await nextTick()

    // Direct jump to an already-loaded message requires zero network fetches.
    await nav.navToMessage({ id: 'u5', ordinal: 5 })
    expect(receivedOptions).toEqual([])
    expect(nav.navIndex.value).toBe(1)
    expect(scroller.scrollTop).toBe(700 - NAV_TARGET_TOP_OFFSET_PX)

    // Jump to an unloaded historical message fetches with untilUserMessageOrdinal=2 and lands on u2.
    await nav.navToMessage({ id: 'u2', ordinal: 2 })
    expect(receivedOptions).toEqual([{ untilUserMessageOrdinal: 2 }])
    expect(nav.navIndex.value).toBe(1)
    expect(nav.navCurrentOrdinal.value).toBe(2)
    expect(nav.navigableMessageIds.value).toEqual(['u1', 'u2', 'u3', 'u4', 'u5'])
    expect(scroller.scrollTop).toBe(200 - NAV_TARGET_TOP_OFFSET_PX)
  })
})

describe('chat store loadFoldedActivity atomic single commit', () => {
  let pinia: Pinia

  beforeEach(() => {
    pinia = createPinia()
    setActivePinia(pinia)
  })

  afterEach(() => {
    disposePinia(pinia)
    setActivePinia(undefined)
  })

  test('loadFoldedActivity(..., all=true) accumulates all pages and commits reactively exactly once', async () => {
    const store = useChatStore()
    const sid = '1'
    const fold: MessageFold = {
      runId: 100,
      runIds: [100],
      anchorPartId: '105',
      hiddenCount: 4,
      nextCursor: 'cursor-1',
    }

    spyOn(chatApi, 'listMessages').mockResolvedValue({
      entries: [
        {
          info: { id: '105', sessionID: sid, role: 'assistant', runId: 100, time: { created: 100 } },
          parts: [{ id: '105', type: 'text', text: 'final answer', runId: 100 }],
          folds: [fold],
        },
      ],
      hasMore: false,
      nextCursor: null,
      userMessageCount: 1,
    })
    store.selectedSessionId = sid
    await store.refreshMessages(sid)

    let pageCalls = 0
    const listFoldSpy = spyOn(chatApi, 'listTranscriptFoldParts').mockImplementation(
      async (_sessionId, _runIds, _limit, cursor) => {
        pageCalls += 1
        if (cursor === 'cursor-1') {
          return {
            entries: [
              {
                info: { id: '105', sessionID: sid, role: 'assistant', runId: 100, time: { created: 100 } },
                parts: [
                  { id: '103', type: 'text', text: 'step 3', runId: 100 },
                  { id: '104', type: 'text', text: 'step 4', runId: 100 },
                ],
              },
            ],
            hasMore: true,
            nextCursor: 'cursor-2',
            userMessageCount: 1,
          }
        }
        return {
          entries: [
            {
              info: { id: '105', sessionID: sid, role: 'assistant', runId: 100, time: { created: 100 } },
              parts: [
                { id: '101', type: 'text', text: 'step 1', runId: 100 },
                { id: '102', type: 'text', text: 'step 2', runId: 100 },
              ],
            },
          ],
          hasMore: false,
          nextCursor: null,
          userMessageCount: 1,
        }
      },
    )
    const reconcileSpy = spyOn(chatApi, 'getLoadedParts').mockImplementation(async () => [])

    // Track reactive mutations to the session's message list.
    let reactiveCommitCount = 0
    const stop = watch(
      () => store.messages.map((m) => `${m.info.id}:${m.parts.length}:${m.folds?.length ?? 0}`).join('|'),
      () => {
        reactiveCommitCount += 1
      },
      { flush: 'sync' },
    )

    const ok = await store.loadFoldedActivity(sid, fold, true)
    stop()

    expect(ok).toBe(true)
    expect(pageCalls).toBe(2)
    expect(listFoldSpy).toHaveBeenCalledTimes(2)
    // Single atomic reactive commit across both pages!
    expect(reactiveCommitCount).toBe(1)
    // No unnecessary second-pass reconcileExecutionParts call.
    expect(reconcileSpy).toHaveBeenCalledTimes(0)

    const committed = store.messages
    expect(committed).toHaveLength(1)
    expect(committed[0]!.parts.map((p) => p.id)).toEqual(['101', '102', '103', '104', '105'])
    expect(committed[0]!.folds).toBeUndefined()
  })

  test('loadOlderMessages forwards untilUserMessageOrdinal and untilPartId to listMessages', async () => {
    const store = useChatStore()
    const sid = '2'
    const listSpy = spyOn(chatApi, 'listMessages')
      .mockResolvedValueOnce({
        entries: [
          {
            info: {
              id: '205',
              sessionID: sid,
              role: 'user',
              runId: 205,
              userMessageOrdinal: 5,
              time: { created: 205 },
            },
            parts: [{ id: '205', type: 'text', text: 'fifth', runId: 205 }],
          },
        ],
        hasMore: true,
        nextCursor: 'cursor-5',
        userMessageCount: 5,
      })
      .mockResolvedValueOnce({
        entries: [
          {
            info: {
              id: '204',
              sessionID: sid,
              role: 'user',
              runId: 204,
              userMessageOrdinal: 4,
              time: { created: 204 },
            },
            parts: [{ id: '204', type: 'text', text: 'fourth', runId: 204 }],
          },
        ],
        hasMore: false,
        nextCursor: null,
        userMessageCount: 5,
      })

    store.selectedSessionId = sid
    await store.refreshMessages(sid)
    const ok = await store.loadOlderMessages(sid, { untilUserMessageOrdinal: 4, untilPartId: 204 })

    expect(ok).toBe(true)
    expect(listSpy).toHaveBeenCalledTimes(2)
    expect(listSpy.mock.calls[1]?.[2]).toBe('cursor-5')
    expect(listSpy.mock.calls[1]?.[5]).toEqual({ untilUserMessageOrdinal: 4, untilPartId: 204 })
  })
})
