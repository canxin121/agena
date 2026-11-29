import { afterEach, describe, expect, it } from 'bun:test'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'

import { installMobileOverscrollGuard } from '../src/lib/mobileOverscrollGuard'

type ListenerEntry = {
  handler: EventListenerOrEventListenerObject
  capture: boolean
}

class MockElement {
  parentElement: MockElement | null = null
  scrollTop = 0
  scrollHeight = 0
  clientHeight = 0
  overflowY = 'visible'
  ignored = false

  closest(selector: string): Element | null {
    let cur: MockElement | null = this
    while (cur) {
      if (cur.ignored && selector.length > 0) return cur as unknown as Element
      cur = cur.parentElement
    }
    return null
  }
}

class MockDocument {
  documentElement: { classList: Set<string>; parentElement: null }
  body: MockElement
  private listeners = new Map<string, ListenerEntry[]>()

  constructor(rootClasses: string[]) {
    this.documentElement = {
      classList: new Set(rootClasses),
      parentElement: null,
    }
    this.body = new MockElement()
    this.body.parentElement = this.documentElement as unknown as MockElement
  }

  addEventListener(
    type: string,
    handler: EventListenerOrEventListenerObject,
    options?: boolean | AddEventListenerOptions,
  ) {
    const capture = typeof options === 'boolean' ? options : Boolean(options?.capture)
    const list = this.listeners.get(type) ?? []
    list.push({ handler, capture })
    this.listeners.set(type, list)
  }

  removeEventListener(
    type: string,
    handler: EventListenerOrEventListenerObject,
    options?: boolean | EventListenerOptions,
  ) {
    const capture = typeof options === 'boolean' ? options : Boolean(options?.capture)
    const list = this.listeners.get(type) ?? []
    this.listeners.set(
      type,
      list.filter((entry) => !(entry.handler === handler && entry.capture === capture)),
    )
  }

  dispatch(type: string, event: Record<string, unknown>) {
    const list = this.listeners.get(type) ?? []
    for (const entry of list) {
      if (typeof entry.handler === 'function') entry.handler(event as unknown as Event)
      else entry.handler.handleEvent(event as unknown as Event)
    }
  }
}

function makeTouchEvent(opts: {
  target: MockElement
  touches: Array<{ clientX: number; clientY: number }>
  cancelable?: boolean
  defaultPrevented?: boolean
}) {
  let prevented = Boolean(opts.defaultPrevented)
  return {
    target: opts.target,
    touches: opts.touches,
    cancelable: opts.cancelable ?? true,
    get defaultPrevented() {
      return prevented
    },
    preventDefault() {
      if (opts.cancelable !== false) prevented = true
    },
  }
}

const originalWindow = Object.getOwnPropertyDescriptor(globalThis, 'window')
const originalDocument = Object.getOwnPropertyDescriptor(globalThis, 'document')
let cleanupGuard: (() => void) | null = null

function setupEnv(rootClasses: string[] = ['device-mobile', 'mobile-pointer', 'touch-pointer']) {
  const doc = new MockDocument(rootClasses)
  const rootEl = {
    classList: {
      contains: (name: string) => doc.documentElement.classList.has(name),
    },
    parentElement: null,
  }
  doc.body.parentElement = rootEl as unknown as MockElement
  Object.defineProperty(globalThis, 'document', {
    configurable: true,
    writable: true,
    value: {
      documentElement: rootEl,
      body: doc.body,
      addEventListener: doc.addEventListener.bind(doc),
      removeEventListener: doc.removeEventListener.bind(doc),
    },
  })
  Object.defineProperty(globalThis, 'window', {
    configurable: true,
    writable: true,
    value: {
      getComputedStyle: (el: MockElement) => ({ overflowY: el.overflowY }),
    },
  })
  cleanupGuard = installMobileOverscrollGuard({ enabled: true })
  return doc
}

afterEach(() => {
  cleanupGuard?.()
  cleanupGuard = null
  if (originalWindow) Object.defineProperty(globalThis, 'window', originalWindow)
  else Reflect.deleteProperty(globalThis, 'window')
  if (originalDocument) Object.defineProperty(globalThis, 'document', originalDocument)
  else Reflect.deleteProperty(globalThis, 'document')
})

describe('mobile overscroll guard', () => {
  it('blocks downward overscroll at scrollTop === 0 to prevent mobile pull-to-refresh', () => {
    const doc = setupEnv()
    const scroller = new MockElement()
    scroller.parentElement = doc.body
    scroller.overflowY = 'auto'
    scroller.clientHeight = 600
    scroller.scrollHeight = 1400
    scroller.scrollTop = 0

    const child = new MockElement()
    child.parentElement = scroller

    doc.dispatch('touchstart', makeTouchEvent({ target: child, touches: [{ clientX: 120, clientY: 200 }] }))
    const moveDown = makeTouchEvent({ target: child, touches: [{ clientX: 122, clientY: 230 }] })
    doc.dispatch('touchmove', moveDown)
    expect(moveDown.defaultPrevented).toBe(true)
  })

  it('blocks pull-to-refresh on short non-overflowing views even after an up-then-down wiggle', () => {
    const doc = setupEnv()
    const shortScroller = new MockElement()
    shortScroller.parentElement = doc.body
    shortScroller.overflowY = 'auto'
    shortScroller.clientHeight = 600
    shortScroller.scrollHeight = 420
    shortScroller.scrollTop = 0

    doc.dispatch('touchstart', makeTouchEvent({ target: shortScroller, touches: [{ clientX: 100, clientY: 300 }] }))
    const wiggleUp = makeTouchEvent({ target: shortScroller, touches: [{ clientX: 100, clientY: 270 }] })
    doc.dispatch('touchmove', wiggleUp)
    expect(wiggleUp.defaultPrevented).toBe(false)

    const reverseDown = makeTouchEvent({ target: shortScroller, touches: [{ clientX: 100, clientY: 285 }] })
    doc.dispatch('touchmove', reverseDown)
    expect(reverseDown.defaultPrevented).toBe(true)
  })

  it('allows normal scrolling down from top and normal scrolling up when scrollTop > 0', () => {
    const doc = setupEnv()
    const scroller = new MockElement()
    scroller.parentElement = doc.body
    scroller.overflowY = 'auto'
    scroller.clientHeight = 600
    scroller.scrollHeight = 1800
    scroller.scrollTop = 0

    // Dragging finger upward at scrollTop === 0 scrolls content downward.
    doc.dispatch('touchstart', makeTouchEvent({ target: scroller, touches: [{ clientX: 120, clientY: 400 }] }))
    const scrollDown = makeTouchEvent({ target: scroller, touches: [{ clientX: 120, clientY: 350 }] })
    doc.dispatch('touchmove', scrollDown)
    expect(scrollDown.defaultPrevented).toBe(false)
    doc.dispatch('touchend', makeTouchEvent({ target: scroller, touches: [] }))

    // Dragging finger downward when scrollTop > 0 scrolls content upward normally.
    scroller.scrollTop = 320
    doc.dispatch('touchstart', makeTouchEvent({ target: scroller, touches: [{ clientX: 120, clientY: 200 }] }))
    const scrollUp = makeTouchEvent({ target: scroller, touches: [{ clientX: 120, clientY: 260 }] })
    doc.dispatch('touchmove', scrollUp)
    expect(scrollUp.defaultPrevented).toBe(false)
  })

  it('does not interfere with horizontal swipes, multi-touch gestures, ignored surfaces, or desktop', () => {
    const doc = setupEnv()
    const box = new MockElement()
    box.parentElement = doc.body

    // Horizontal swipe
    doc.dispatch('touchstart', makeTouchEvent({ target: box, touches: [{ clientX: 100, clientY: 200 }] }))
    const swipeX = makeTouchEvent({ target: box, touches: [{ clientX: 150, clientY: 210 }] })
    doc.dispatch('touchmove', swipeX)
    expect(swipeX.defaultPrevented).toBe(false)
    doc.dispatch('touchend', makeTouchEvent({ target: box, touches: [] }))

    // Multi-touch pinch
    doc.dispatch(
      'touchstart',
      makeTouchEvent({
        target: box,
        touches: [
          { clientX: 80, clientY: 200 },
          { clientX: 200, clientY: 200 },
        ],
      }),
    )
    const pinchMove = makeTouchEvent({
      target: box,
      touches: [
        { clientX: 70, clientY: 240 },
        { clientX: 210, clientY: 240 },
      ],
    })
    doc.dispatch('touchmove', pinchMove)
    expect(pinchMove.defaultPrevented).toBe(false)
    doc.dispatch('touchend', makeTouchEvent({ target: box, touches: [] }))

    // Ignored target (e.g. Monaco, xterm, image viewer, range slider)
    const ignored = new MockElement()
    ignored.parentElement = doc.body
    ignored.ignored = true
    doc.dispatch('touchstart', makeTouchEvent({ target: ignored, touches: [{ clientX: 100, clientY: 200 }] }))
    const ignoredMove = makeTouchEvent({ target: ignored, touches: [{ clientX: 100, clientY: 260 }] })
    doc.dispatch('touchmove', ignoredMove)
    expect(ignoredMove.defaultPrevented).toBe(false)

    // Desktop environment (no mobile/touch root classes)
    cleanupGuard?.()
    const desktopDoc = setupEnv(['device-desktop', 'layout-wide'])
    const desktopEl = new MockElement()
    desktopEl.parentElement = desktopDoc.body
    desktopDoc.dispatch('touchstart', makeTouchEvent({ target: desktopEl, touches: [{ clientX: 100, clientY: 200 }] }))
    const desktopMove = makeTouchEvent({ target: desktopEl, touches: [{ clientX: 100, clientY: 260 }] })
    desktopDoc.dispatch('touchmove', desktopMove)
    expect(desktopMove.defaultPrevented).toBe(false)
  })

  it('enforces viewport overscroll containment in base/mobile CSS and chat transcript scroller', () => {
    const styleCss = readFileSync(resolve(import.meta.dir, '../src/style.css'), 'utf8')
    const mobileCss = readFileSync(resolve(import.meta.dir, '../src/styles/mobile.css'), 'utf8')
    const chatPageView = readFileSync(resolve(import.meta.dir, '../src/pages/chat/ChatPageView.vue'), 'utf8')
    const appRuntime = readFileSync(resolve(import.meta.dir, '../src/app/runtime/useAppRuntime.ts'), 'utf8')

    expect(styleCss).toContain('overscroll-behavior-y: none;')
    expect(mobileCss).toContain(':root.device-mobile')
    expect(mobileCss).toContain('overscroll-behavior: none;')
    expect(chatPageView).toContain('overscroll-behavior-y: contain;')
    expect(appRuntime).toContain('installMobileOverscrollGuard')
  })
})
