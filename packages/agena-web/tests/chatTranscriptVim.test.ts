import { afterEach, describe, expect, it } from 'bun:test'
import { computed, createRenderer, defineComponent, nextTick, ref } from 'vue'

import { useChatTranscriptVim } from '../src/pages/chat/useChatTranscriptVim'
import type { ComposerExpose } from '../src/pages/chat/composerInput'
import type { RenderBlock } from '../src/components/chat/messageList.types'

type Listener = {
  fn: EventListenerOrEventListenerObject
  capture: boolean
}

class MockEventTarget {
  private listeners = new Map<string, Listener[]>()

  addEventListener(type: string, fn: EventListenerOrEventListenerObject, options?: boolean | AddEventListenerOptions) {
    const capture = typeof options === 'boolean' ? options : Boolean(options?.capture)
    const list = this.listeners.get(type) ?? []
    list.push({ fn, capture })
    this.listeners.set(type, list)
  }

  removeEventListener(type: string, fn: EventListenerOrEventListenerObject, options?: boolean | EventListenerOptions) {
    const capture = typeof options === 'boolean' ? options : Boolean(options?.capture)
    const list = this.listeners.get(type) ?? []
    this.listeners.set(
      type,
      list.filter((entry) => !(entry.fn === fn && entry.capture === capture)),
    )
  }

  listenerCount(type: string): number {
    return (this.listeners.get(type) ?? []).length
  }

  dispatch(type: string, event: Record<string, unknown>, captureOnly?: boolean) {
    const list = [...(this.listeners.get(type) ?? [])]
    for (const entry of list) {
      if (captureOnly !== undefined && entry.capture !== captureOnly) continue
      if (typeof entry.fn === 'function') entry.fn(event as unknown as Event)
      else entry.fn.handleEvent(event as unknown as Event)
    }
  }
}

class MockNode extends MockEventTarget {
  nodeType: number
  parentNode: MockNode | null = null
  childNodes: MockNode[] = []

  get [Symbol.toStringTag](): string {
    return 'HTMLElement'
  }

  constructor(nodeType: number) {
    super()
    this.nodeType = nodeType
  }

  get parentElement(): MockElement | null {
    return this.parentNode instanceof MockElement ? this.parentNode : null
  }

  get isConnected(): boolean {
    let cur: MockNode | null = this
    while (cur) {
      if (cur === currentDoc?.documentElement || cur === currentDoc?.body) return true
      cur = cur.parentNode
    }
    return false
  }

  contains(other: unknown): boolean {
    let cur = other instanceof MockNode ? other : null
    while (cur) {
      if (cur === this) return true
      cur = cur.parentNode
    }
    return false
  }
}

class MockText extends MockNode {
  data: string

  constructor(data: string) {
    super(3)
    this.data = data
  }

  get textContent(): string {
    return this.data
  }
}

function makeRect(x: number, y: number, width: number, height: number): DOMRect {
  return {
    x,
    y,
    left: x,
    top: y,
    right: x + width,
    bottom: y + height,
    width,
    height,
    toJSON() {
      return this
    },
  } as DOMRect
}

function splitTopLevelSelectors(selector: string): string[] {
  return selector
    .split(',')
    .map((part) => part.trim())
    .filter(Boolean)
}

function elementMatchesSimple(el: MockElement, selector: string): boolean {
  const trimmed = selector.trim()
  if (!trimmed) return false
  // Handle simple descendant selector like "a b" by checking last segment + ancestor.
  const parts = trimmed.split(/\s+/).filter(Boolean)
  if (parts.length > 1) {
    const tail = parts[parts.length - 1]!
    if (!elementMatchesSimple(el, tail)) return false
    let ancestor = el.parentElement
    const rest = parts.slice(0, -1).join(' ')
    while (ancestor) {
      if (elementMatchesSimple(ancestor, rest)) return true
      ancestor = ancestor.parentElement
    }
    return false
  }
  let rest = trimmed
  const tagMatch = rest.match(/^([a-zA-Z0-9_-]+)/)
  if (tagMatch) {
    if (el.tagName.toLowerCase() !== tagMatch[1]!.toLowerCase()) return false
    rest = rest.slice(tagMatch[0].length)
  }
  const attrRegex = /\[([^\]=]+)(?:="([^"]*)")?\]/g
  let match: RegExpExecArray | null
  let consumed = ''
  while ((match = attrRegex.exec(rest)) !== null) {
    consumed += match[0]
    const attrName = match[1]!
    const expected = match[2]
    const actual = el.getAttribute(attrName)
    if (actual === null) return false
    if (expected !== undefined && actual !== expected) return false
  }
  if (consumed.length !== rest.length) return false
  return true
}

class MockElement extends MockNode {
  tagName: string
  attrs = new Map<string, string>()
  dataset: Record<string, string>
  style: Record<string, string> = {}
  rect: DOMRect = makeRect(10, 10, 400, 40)
  clientLeft = 0
  clientTop = 0
  clientWidth = 400
  clientHeight = 300
  scrollTop = 0
  scrollLeft = 0
  scrollHeight = 300
  scrollWidth = 400
  tabIndex = -1
  isContentEditable = false
  focusedCount = 0
  blurredCount = 0
  selectedCount = 0

  constructor(tagName = 'div') {
    super(1)
    this.tagName = tagName.toUpperCase()
    this.dataset = new Proxy<Record<string, string>>(
      {},
      {
        get: (_target, prop: string) => {
          const attr = `data-${prop.replace(/[A-Z]/g, (m) => `-${m.toLowerCase()}`)}`
          return this.attrs.get(attr)
        },
        set: (_target, prop: string, value: string) => {
          const attr = `data-${prop.replace(/[A-Z]/g, (m) => `-${m.toLowerCase()}`)}`
          this.attrs.set(attr, String(value))
          return true
        },
        deleteProperty: (_target, prop: string) => {
          const attr = `data-${prop.replace(/[A-Z]/g, (m) => `-${m.toLowerCase()}`)}`
          this.attrs.delete(attr)
          return true
        },
      },
    )
  }

  get offsetParent(): MockElement | null {
    return this.isConnected ? (currentDoc?.body ?? null) : null
  }

  get textContent(): string {
    return this.childNodes
      .map((child) => (child instanceof MockText ? child.data : (child as MockElement).textContent))
      .join('')
  }

  set textContent(value: string) {
    this.childNodes = value ? [new MockText(value)] : []
    if (this.childNodes[0]) this.childNodes[0].parentNode = this
  }

  get id(): string {
    return this.attrs.get('id') || ''
  }

  set id(value: string) {
    this.attrs.set('id', String(value))
  }

  setAttribute(name: string, value: string) {
    this.attrs.set(name, String(value))
  }

  getAttribute(name: string): string | null {
    return this.attrs.has(name) ? this.attrs.get(name)! : null
  }

  removeAttribute(name: string) {
    this.attrs.delete(name)
  }

  append(...nodes: MockNode[]) {
    for (const node of nodes) {
      if (node.parentNode) {
        node.parentNode.childNodes = node.parentNode.childNodes.filter((item) => item !== node)
      }
      node.parentNode = this
      this.childNodes.push(node)
    }
  }

  remove() {
    if (!this.parentNode) return
    this.parentNode.childNodes = this.parentNode.childNodes.filter((item) => item !== this)
    this.parentNode = null
  }

  matches(selector: string): boolean {
    return splitTopLevelSelectors(selector).some((part) => elementMatchesSimple(this, part))
  }

  closest(selector: string): MockElement | null {
    let cur: MockElement | null = this
    while (cur) {
      if (cur.matches(selector)) return cur
      cur = cur.parentElement
    }
    return null
  }

  querySelectorAll(selector: string): MockElement[] {
    const results: MockElement[] = []
    const walk = (node: MockNode) => {
      for (const child of node.childNodes) {
        if (child instanceof MockElement) {
          if (child.matches(selector)) results.push(child)
          walk(child)
        }
      }
    }
    walk(this)
    return results
  }

  querySelector(selector: string): MockElement | null {
    return this.querySelectorAll(selector)[0] ?? null
  }

  getBoundingClientRect(): DOMRect {
    return this.rect
  }

  getClientRects(): DOMRect[] {
    return [this.rect]
  }

  focus() {
    this.focusedCount += 1
    if (currentDoc) currentDoc.activeElement = this
  }

  blur() {
    this.blurredCount += 1
    if (currentDoc && currentDoc.activeElement === this) {
      currentDoc.activeElement = currentDoc.body
    }
  }

  select() {
    this.selectedCount += 1
  }

  setSelectionRange() {}

  scrollIntoView() {}
  scrollTo({ top }: { top?: number }) {
    if (typeof top === 'number') this.scrollTop = top
  }
  scrollBy({ top }: { top?: number }) {
    if (typeof top === 'number') this.scrollTop += top
  }
}

class MockRange {
  startContainer: MockNode = new MockText('')
  startOffset = 0
  endContainer: MockNode = new MockText('')
  endOffset = 0

  setStart(node: MockNode, offset: number) {
    this.startContainer = node
    this.startOffset = offset
  }

  setEnd(node: MockNode, offset: number) {
    this.endContainer = node
    this.endOffset = offset
  }

  get collapsed(): boolean {
    return this.startContainer === this.endContainer && this.startOffset === this.endOffset
  }

  getBoundingClientRect(): DOMRect {
    const owner = this.startContainer.parentElement
    const base = owner ? owner.rect : makeRect(20, 20, 120, 20)
    const left = base.left + this.startOffset * 8
    const width = Math.max(8, Math.max(1, this.endOffset - this.startOffset) * 8)
    return makeRect(left, base.top, width, Math.min(20, base.height))
  }

  getClientRects(): DOMRect[] {
    return [this.getBoundingClientRect()]
  }
}

class MockDocument extends MockEventTarget {
  documentElement: MockElement
  head: MockElement
  body: MockElement
  activeElement: MockElement | null = null

  constructor() {
    super()
    this.documentElement = new MockElement('html')
    this.head = new MockElement('head')
    this.body = new MockElement('body')
    this.documentElement.append(this.head, this.body)
    this.activeElement = this.body
  }

  createElement(tag: string): MockElement {
    return new MockElement(tag)
  }

  createTextNode(text: string): MockText {
    return new MockText(text)
  }

  createRange(): MockRange {
    return new MockRange()
  }

  createTreeWalker(root: MockNode) {
    const texts: MockText[] = []
    const walk = (node: MockNode) => {
      for (const child of node.childNodes) {
        if (child instanceof MockText) texts.push(child)
        else walk(child)
      }
    }
    walk(root)
    let index = -1
    return {
      nextNode() {
        index += 1
        return texts[index] ?? null
      },
    }
  }

  querySelectorAll(selector: string): MockElement[] {
    return this.documentElement.querySelectorAll(selector)
  }

  querySelector(selector: string): MockElement | null {
    return this.documentElement.querySelector(selector)
  }

  getElementById(id: string): MockElement | null {
    return this.querySelector(`[id="${id}"]`)
  }

  caretRangeFromPoint(x: number, y: number): MockRange | null {
    const parts = this.querySelectorAll('[data-transcript-node="part"]')
    for (const part of parts) {
      if (y >= part.rect.top && y <= part.rect.bottom) {
        const walker = this.createTreeWalker(part)
        const firstText = walker.nextNode()
        if (firstText) {
          const offset = Math.max(0, Math.min(firstText.data.length - 1, Math.floor((x - part.rect.left) / 8)))
          const range = new MockRange()
          range.setStart(firstText, offset)
          range.setEnd(firstText, offset)
          return range
        }
      }
    }
    return null
  }
}

class MockWindow extends MockEventTarget {
  private rafId = 0

  getComputedStyle(el: MockElement) {
    return {
      display: el.style.display || 'block',
      visibility: el.style.visibility || 'visible',
      contentVisibility: el.style.contentVisibility || 'visible',
      opacity: el.style.opacity || '1',
      overflowX: el.style.overflowX || 'visible',
      overflowY: el.style.overflowY || 'visible',
    }
  }

  getSelection() {
    return {
      rangeCount: 0,
      removeAllRanges() {},
      addRange() {},
    }
  }

  requestAnimationFrame(cb: FrameRequestCallback): number {
    this.rafId += 1
    cb(0)
    return this.rafId
  }

  cancelAnimationFrame() {}
}

let currentDoc: MockDocument | null = null
let currentWin: MockWindow | null = null
let mutationObserverCount = 0
let resizeObserverCount = 0

const savedGlobals = new Map<string, PropertyDescriptor | undefined>()

function setGlobal(name: string, value: unknown) {
  if (!savedGlobals.has(name)) {
    savedGlobals.set(name, Object.getOwnPropertyDescriptor(globalThis, name))
  }
  Object.defineProperty(globalThis, name, {
    configurable: true,
    writable: true,
    value,
  })
}

function restoreGlobals() {
  for (const [name, desc] of savedGlobals.entries()) {
    if (desc) Object.defineProperty(globalThis, name, desc)
    else delete (globalThis as Record<string, unknown>)[name]
  }
  savedGlobals.clear()
  currentDoc = null
  currentWin = null
}

function setupMockDom() {
  mutationObserverCount = 0
  resizeObserverCount = 0
  currentDoc = new MockDocument()
  currentWin = new MockWindow()

  class MockMutationObserver {
    constructor(_cb: MutationCallback) {}
    observe() {
      mutationObserverCount += 1
    }
    disconnect() {
      mutationObserverCount = Math.max(0, mutationObserverCount - 1)
    }
  }

  class MockResizeObserver {
    constructor(_cb: ResizeObserverCallback) {}
    observe() {
      resizeObserverCount += 1
    }
    disconnect() {
      resizeObserverCount = Math.max(0, resizeObserverCount - 1)
    }
  }

  setGlobal('document', currentDoc)
  setGlobal('window', currentWin)
  setGlobal('Node', MockNode)
  setGlobal('Element', MockElement)
  setGlobal('HTMLElement', MockElement)
  setGlobal('HTMLInputElement', class extends MockElement {})
  setGlobal('HTMLTextAreaElement', class extends MockElement {})
  setGlobal('Text', MockText)
  setGlobal('NodeFilter', { SHOW_TEXT: 4 })
  setGlobal('MutationObserver', MockMutationObserver)
  setGlobal('ResizeObserver', MockResizeObserver)
  setGlobal('CSS', { escape: (value: string) => value, highlights: new Map() })
  setGlobal(
    'Highlight',
    class MockHighlight {
      ranges: unknown[]
      constructor(...ranges: unknown[]) {
        this.ranges = ranges
      }
    },
  )
  setGlobal('getComputedStyle', (el: MockElement) => currentWin!.getComputedStyle(el))
  return { doc: currentDoc, win: currentWin }
}

const noopRenderer = createRenderer<Record<string, unknown>, Record<string, unknown>>({
  patchProp() {},
  insert() {},
  remove() {},
  createElement: () => ({}),
  createText: () => ({}),
  createComment: () => ({}),
  setText() {},
  setElementText() {},
  parentNode: () => null,
  nextSibling: () => null,
})

function buildTranscriptDom(doc: MockDocument) {
  const pane = doc.createElement('section')
  pane.setAttribute('data-workspace-pane-window', 'win-1')
  pane.setAttribute('data-keyboard-region', '')
  pane.rect = makeRect(0, 0, 800, 600)

  const page = doc.createElement('section')
  page.rect = makeRect(0, 0, 800, 600)

  const surface = doc.createElement('div')
  surface.setAttribute('data-vim-chat-surface', 'true')
  surface.rect = makeRect(0, 0, 800, 500)

  const scroll = doc.createElement('div')
  scroll.rect = makeRect(0, 40, 800, 460)
  scroll.clientWidth = 800
  scroll.clientHeight = 460
  scroll.scrollHeight = 460
  scroll.style.overflowY = 'auto'

  const transcriptRoot = doc.createElement('div')
  transcriptRoot.setAttribute('data-transcript-root', 'true')
  transcriptRoot.rect = makeRect(10, 40, 760, 200)

  const msg = doc.createElement('article')
  msg.setAttribute('data-transcript-node', 'message')
  msg.setAttribute('data-transcript-key', 'msg-1')
  msg.setAttribute('data-message-id', 'm1')
  msg.rect = makeRect(10, 50, 760, 80)

  const part1 = doc.createElement('div')
  part1.setAttribute('data-transcript-node', 'part')
  part1.setAttribute('data-transcript-key', 'part-1')
  part1.setAttribute('data-message-id', 'm1')
  part1.rect = makeRect(10, 50, 760, 24)
  part1.append(doc.createTextNode('hello world'))

  const part2 = doc.createElement('div')
  part2.setAttribute('data-transcript-node', 'part')
  part2.setAttribute('data-transcript-key', 'part-2')
  part2.setAttribute('data-message-id', 'm1')
  part2.rect = makeRect(10, 80, 760, 24)
  part2.append(doc.createTextNode('second line'))

  msg.append(part1, part2)
  transcriptRoot.append(msg)
  scroll.append(transcriptRoot)
  surface.append(scroll)

  const composerEl = doc.createElement('div')
  composerEl.isContentEditable = true
  composerEl.setAttribute('data-chat-input', 'true')
  composerEl.rect = makeRect(10, 510, 760, 60)
  const composerChild = doc.createElement('span')
  composerChild.isContentEditable = true
  composerChild.append(doc.createTextNode('draft'))
  composerEl.append(composerChild)

  page.append(surface, composerEl)
  pane.append(page)
  doc.body.append(pane)

  const composerExpose: ComposerExpose = {
    textareaEl: {
      element: composerEl as unknown as HTMLDivElement,
      value: 'draft',
      selectionStart: 0,
      selectionEnd: 0,
      focus: () => composerEl.focus(),
      blur: () => composerEl.blur(),
      contains: (node) => composerEl.contains(node),
      setSelectionRange() {},
      setRangeText() {},
    },
  }

  return { pane, page, surface, scroll, part1, part2, composerEl, composerChild, composerExpose }
}

function makeKeyEvent(key: string, target: MockNode, extra?: Partial<KeyboardEvent>) {
  let defaultPrevented = false
  let stopped = false
  return {
    key,
    target,
    ctrlKey: false,
    metaKey: false,
    altKey: false,
    shiftKey: false,
    isComposing: false,
    ...extra,
    get defaultPrevented() {
      return defaultPrevented
    },
    get stopped() {
      return stopped
    },
    preventDefault() {
      defaultPrevented = true
    },
    stopPropagation() {
      stopped = true
    },
  }
}

describe('useChatTranscriptVim regression fixes', () => {
  afterEach(() => {
    restoreGlobals()
  })

  it('attaches DOM listeners and paints cursor when pageRef/scrollEl mount after onMounted (ACP/Bot lifecycle)', async () => {
    const { doc } = setupMockDom()
    const dom = buildTranscriptDom(doc)

    const enabled = ref(true)
    const pageRef = ref<HTMLElement | null>(null)
    const scrollEl = ref<HTMLElement | null>(null)
    const composerRef = ref<ComposerExpose | null>(null)
    const searchInputRef = ref<HTMLInputElement | null>(null)
    const selectedSessionId = computed(() => 'acp:1')
    const renderBlocks = computed<RenderBlock[]>(() => [])
    const draft = ref('')

    let vim!: ReturnType<typeof useChatTranscriptVim>
    const app = noopRenderer.createApp(
      defineComponent({
        setup() {
          vim = useChatTranscriptVim({
            enabled,
            pageRef,
            scrollEl,
            composerRef,
            searchInputRef,
            selectedSessionId,
            renderBlocks,
            draft,
            clearComposer: () => {},
            canAbort: computed(() => false),
            abortRun: () => {},
            toggleHelp: () => {},
            openPlan: () => {},
            togglePart: () => {},
            isPartExpanded: () => false,
            toasts: { push() {} },
          })
          return () => null
        },
      }),
    )

    app.mount({})
    await nextTick()
    expect(mutationObserverCount).toBe(0)
    expect(resizeObserverCount).toBe(0)
    expect(doc.querySelector('[data-agena-vim-cursor="true"]')).toBeNull()

    // Simulate ChatPageView mounting after AcpWelcome / Bot loading finishes.
    pageRef.value = dom.page as unknown as HTMLElement
    scrollEl.value = dom.scroll as unknown as HTMLElement
    composerRef.value = dom.composerExpose
    await nextTick()
    await nextTick()

    expect(mutationObserverCount).toBe(1)
    expect(resizeObserverCount).toBe(1)
    expect(dom.page.listenerCount('pointerdown')).toBe(1)
    expect(dom.scroll.listenerCount('scroll')).toBe(1)
    expect(dom.scroll.listenerCount('wheel')).toBe(1)
    expect(vim.activeNodeKey.value).toBe('part-2')
    expect(doc.querySelector('[data-agena-vim-cursor="true"]')).not.toBeNull()

    app.unmount()
    expect(mutationObserverCount).toBe(0)
    expect(resizeObserverCount).toBe(0)
    expect(dom.page.listenerCount('pointerdown')).toBe(0)
    expect(dom.scroll.listenerCount('scroll')).toBe(0)
    expect(doc.querySelector('[data-agena-vim-cursor="true"]')).toBeNull()
  })

  it('restores active node and cursor overlay when enabled toggles false -> true', async () => {
    const { doc } = setupMockDom()
    const dom = buildTranscriptDom(doc)

    const enabled = ref(true)
    const pageRef = ref<HTMLElement | null>(dom.page as unknown as HTMLElement)
    const scrollEl = ref<HTMLElement | null>(dom.scroll as unknown as HTMLElement)
    const composerRef = ref<ComposerExpose | null>(dom.composerExpose)
    const searchInputRef = ref<HTMLInputElement | null>(null)

    let vim!: ReturnType<typeof useChatTranscriptVim>
    const app = noopRenderer.createApp(
      defineComponent({
        setup() {
          vim = useChatTranscriptVim({
            enabled,
            pageRef,
            scrollEl,
            composerRef,
            searchInputRef,
            selectedSessionId: computed(() => 's1'),
            renderBlocks: computed<RenderBlock[]>(() => []),
            draft: ref(''),
            clearComposer: () => {},
            canAbort: computed(() => false),
            abortRun: () => {},
            toggleHelp: () => {},
            openPlan: () => {},
            togglePart: () => {},
            isPartExpanded: () => false,
            toasts: { push() {} },
          })
          return () => null
        },
      }),
    )

    app.mount({})
    await nextTick()
    await nextTick()
    expect(doc.querySelector('[data-agena-vim-cursor="true"]')).not.toBeNull()

    enabled.value = false
    await nextTick()
    expect(vim.activeNodeKey.value).toBe('')
    expect(doc.querySelector('[data-agena-vim-cursor="true"]')).toBeNull()

    enabled.value = true
    await nextTick()
    await nextTick()
    expect(vim.activeNodeKey.value).toBe('part-2')
    expect(doc.querySelector('[data-agena-vim-cursor="true"]')).not.toBeNull()

    app.unmount()
  })

  it('handles Vim keys when focus sits on enclosing workspace pane or surface, and respects open dialogs', async () => {
    const { doc, win } = setupMockDom()
    const dom = buildTranscriptDom(doc)

    const enabled = ref(true)
    const pageRef = ref<HTMLElement | null>(dom.page as unknown as HTMLElement)
    const scrollEl = ref<HTMLElement | null>(dom.scroll as unknown as HTMLElement)
    const composerRef = ref<ComposerExpose | null>(dom.composerExpose)
    const searchInputRef = ref<HTMLInputElement | null>(null)

    let vim!: ReturnType<typeof useChatTranscriptVim>
    const app = noopRenderer.createApp(
      defineComponent({
        setup() {
          vim = useChatTranscriptVim({
            enabled,
            pageRef,
            scrollEl,
            composerRef,
            searchInputRef,
            selectedSessionId: computed(() => 's1'),
            renderBlocks: computed<RenderBlock[]>(() => []),
            draft: ref(''),
            clearComposer: () => {},
            canAbort: computed(() => false),
            abortRun: () => {},
            toggleHelp: () => {},
            openPlan: () => {},
            togglePart: () => {},
            isPartExpanded: () => false,
            toasts: { push() {} },
          })
          return () => null
        },
      }),
    )

    app.mount({})
    await nextTick()
    await nextTick()

    // Focus sits on enclosing <section data-workspace-pane-window tabindex="-1">.
    const enterVisual = makeKeyEvent('v', dom.pane)
    win.dispatch('keydown', enterVisual, false)
    expect(enterVisual.defaultPrevented).toBe(true)
    expect(vim.mode.value).toBe('VISUAL')

    const cancelVisual = makeKeyEvent('Escape', dom.surface)
    win.dispatch('keydown', cancelVisual, false)
    expect(cancelVisual.defaultPrevented).toBe(true)
    expect(vim.mode.value).toBe('NAVIGATE')

    // Entering insert mode via `i` from workspace pane focuses composer.
    const enterInsert = makeKeyEvent('i', dom.pane)
    win.dispatch('keydown', enterInsert, false)
    await nextTick()
    expect(vim.mode.value).toBe('INSERT')
    expect(dom.composerEl.focusedCount).toBe(1)

    // Pressing Escape on a nested child span inside the contenteditable composer still returns to NAVIGATE.
    const exitInsert = makeKeyEvent('Escape', dom.composerChild)
    win.dispatch('keydown', exitInsert, false)
    expect(exitInsert.defaultPrevented).toBe(true)
    expect(vim.mode.value).toBe('NAVIGATE')

    // Clicking transcript text while composer is focused moves focus to the clicked node and exits INSERT mode.
    dom.composerEl.focus()
    dom.page.dispatch('focusin', { target: dom.composerEl }, true)
    expect(vim.mode.value).toBe('INSERT')
    let pointerPrevented = false
    dom.page.dispatch(
      'pointerdown',
      {
        button: 0,
        target: dom.part1,
        clientX: 18,
        clientY: 60,
        preventDefault() {
          pointerPrevented = true
        },
      },
      true,
    )
    expect(pointerPrevented).toBe(true)
    expect(vim.mode.value).toBe('NAVIGATE')
    expect(vim.activeNodeKey.value).toBe('part-1')
    expect(doc.activeElement).toBe(dom.part1)

    // Open modal dialog blocks passive-surface Vim keys.
    const dialog = doc.createElement('div')
    dialog.setAttribute('role', 'dialog')
    dialog.setAttribute('data-state', 'open')
    dialog.rect = makeRect(100, 100, 300, 200)
    doc.body.append(dialog)

    const blockedKey = makeKeyEvent('v', dom.pane)
    win.dispatch('keydown', blockedKey, false)
    expect(blockedKey.defaultPrevented).toBe(false)
    expect(vim.mode.value).toBe('NAVIGATE')

    app.unmount()
  })

  it('focuses and selects the search input on / and ? and supports searching with Enter', async () => {
    const { doc, win } = setupMockDom()
    const dom = buildTranscriptDom(doc)

    const searchInput = doc.createElement('input')
    searchInput.rect = makeRect(10, 4, 300, 28)
    dom.page.append(searchInput)

    const enabled = ref(true)
    const pageRef = ref<HTMLElement | null>(dom.page as unknown as HTMLElement)
    const scrollEl = ref<HTMLElement | null>(dom.scroll as unknown as HTMLElement)
    const composerRef = ref<ComposerExpose | null>(dom.composerExpose)
    const searchInputRef = ref<HTMLInputElement | null>(null)

    let vim!: ReturnType<typeof useChatTranscriptVim>
    const app = noopRenderer.createApp(
      defineComponent({
        setup() {
          vim = useChatTranscriptVim({
            enabled,
            pageRef,
            scrollEl,
            composerRef,
            searchInputRef,
            selectedSessionId: computed(() => 's1'),
            renderBlocks: computed<RenderBlock[]>(() => []),
            draft: ref(''),
            clearComposer: () => {},
            canAbort: computed(() => false),
            abortRun: () => {},
            toggleHelp: () => {},
            openPlan: () => {},
            togglePart: () => {},
            isPartExpanded: () => false,
            toasts: { push() {} },
          })
          return () => null
        },
      }),
    )

    app.mount({})
    await nextTick()
    await nextTick()

    const openForward = makeKeyEvent('/', dom.pane)
    win.dispatch('keydown', openForward, false)
    expect(openForward.defaultPrevented).toBe(true)
    expect(vim.searchOpen.value).toBe(true)
    expect(vim.mode.value).toBe('SEARCH')
    expect(vim.searchForward.value).toBe(true)

    // Simulate Vue mounting <input ref="transcriptSearchInputRef" /> in the same render flush.
    searchInputRef.value = searchInput as unknown as HTMLInputElement
    await nextTick()
    expect(searchInput.focusedCount).toBe(1)
    expect(searchInput.selectedCount).toBe(1)
    expect(doc.activeElement).toBe(searchInput)

    // Type query and submit with Enter.
    vim.setSearchQuery('hello')
    const submit = makeKeyEvent('Enter', searchInput)
    vim.handleSearchKeydown(submit as unknown as KeyboardEvent)
    expect(submit.defaultPrevented).toBe(true)
    expect(vim.searchOpen.value).toBe(false)
    expect(vim.mode.value).toBe('NAVIGATE')
    expect(vim.searchMatches.value.length).toBe(1)
    expect(vim.activeNodeKey.value).toBe('part-1')
    await nextTick()
    expect(searchInput.focusedCount).toBe(1)
    expect(doc.activeElement).toBe(dom.part1)

    // Backward search via ? also focuses and selects the search input.
    const openBackward = makeKeyEvent('?', dom.pane)
    win.dispatch('keydown', openBackward, false)
    expect(openBackward.defaultPrevented).toBe(true)
    expect(vim.searchOpen.value).toBe(true)
    expect(vim.searchForward.value).toBe(false)
    await nextTick()
    expect(searchInput.focusedCount).toBe(2)
    expect(searchInput.selectedCount).toBe(2)

    app.unmount()
  })

  it('does not jump back to historical messages when continuing to wheel at the bottom or top edge', async () => {
    const { doc } = setupMockDom()
    const dom = buildTranscriptDom(doc)

    // Simulate a tall scrollable transcript where part-1 is far up in history
    // and part-2 is visible at the bottom.
    dom.scroll.scrollHeight = 5000
    dom.scroll.clientHeight = 460
    dom.scroll.scrollTop = 4540
    dom.part1.rect = makeRect(10, -4000, 760, 24)
    dom.part2.rect = makeRect(10, 440, 760, 24)

    const enabled = ref(true)
    const pageRef = ref<HTMLElement | null>(dom.page as unknown as HTMLElement)
    const scrollEl = ref<HTMLElement | null>(dom.scroll as unknown as HTMLElement)
    const composerRef = ref<ComposerExpose | null>(dom.composerExpose)
    const searchInputRef = ref<HTMLInputElement | null>(null)

    let vim!: ReturnType<typeof useChatTranscriptVim>
    const app = noopRenderer.createApp(
      defineComponent({
        setup() {
          vim = useChatTranscriptVim({
            enabled,
            pageRef,
            scrollEl,
            composerRef,
            searchInputRef,
            selectedSessionId: computed(() => 's1'),
            renderBlocks: computed<RenderBlock[]>(() => []),
            draft: ref(''),
            clearComposer: () => {},
            canAbort: computed(() => false),
            abortRun: () => {},
            toggleHelp: () => {},
            openPlan: () => {},
            togglePart: () => {},
            isPartExpanded: () => false,
            toasts: { push() {} },
          })
          return () => null
        },
      }),
    )

    app.mount({})
    await nextTick()
    await nextTick()

    // Leave the logical cursor on an offscreen historical message (e.g. after
    // continuous scrolling before scroll-follow rAF flushes, or after INSERT-mode scrolling).
    vim.selectNode('part-1')
    expect(vim.activeNodeKey.value).toBe('part-1')

    // Queue a scroll event without flushing rAF, then continue wheeling down at the bottom edge.
    dom.scroll.dispatch('scroll', {}, false)
    let downPrevented = false
    dom.scroll.dispatch(
      'wheel',
      {
        deltaY: 120,
        preventDefault() {
          downPrevented = true
        },
      },
      false,
    )

    expect(downPrevented).toBe(true)
    expect(dom.scroll.scrollTop).toBe(4540)
    expect(vim.activeNodeKey.value).toBe('part-2')

    // Mirror case: at the top edge with cursor stuck far below, wheeling up must
    // stay at the top and snap the cursor to the first visible entry instead of jumping down.
    dom.scroll.scrollTop = 0
    dom.part1.rect = makeRect(10, 50, 760, 24)
    dom.part2.rect = makeRect(10, 4500, 760, 24)
    vim.selectNode('part-2')
    expect(vim.activeNodeKey.value).toBe('part-2')

    dom.scroll.dispatch('scroll', {}, false)
    let upPrevented = false
    dom.scroll.dispatch(
      'wheel',
      {
        deltaY: -120,
        preventDefault() {
          upPrevented = true
        },
      },
      false,
    )

    expect(upPrevented).toBe(true)
    expect(dom.scroll.scrollTop).toBe(0)
    expect(vim.activeNodeKey.value).toBe('part-1')

    app.unmount()
  })
})
