import { afterEach, describe, expect, it } from 'bun:test'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'

import { installKeyboardInsets } from '../src/lib/keyboardInsets'

const originalWindow = globalThis.window
const originalDocument = globalThis.document
const originalNavigator = globalThis.navigator
const originalResizeObserver = globalThis.ResizeObserver

function restoreGlobals() {
  Object.defineProperty(globalThis, 'window', { value: originalWindow, configurable: true, writable: true })
  Object.defineProperty(globalThis, 'document', { value: originalDocument, configurable: true, writable: true })
  Object.defineProperty(globalThis, 'navigator', { value: originalNavigator, configurable: true, writable: true })
  Object.defineProperty(globalThis, 'ResizeObserver', {
    value: originalResizeObserver,
    configurable: true,
    writable: true,
  })
}

describe('mobile keyboard insets & touch action visibility', () => {
  afterEach(() => {
    restoreGlobals()
  })

  it('clears transient keyboard avoid offset once 100dvh layout settles and keeps home indicator 0px', () => {
    const rootStyle = new Map<string, string>()
    const rootAttrs = new Map<string, string>()
    const targetStyle = new Map<string, string>()
    const targetAttrs = new Map<string, string>()

    let composerNaturalBottom = 780
    let appliedShift = 0

    const avoidTarget = {
      style: {
        setProperty(k: string, v: string) {
          targetStyle.set(k, v)
          if (k === '--oc-keyboard-avoid-offset') appliedShift = Number.parseFloat(v) || 0
        },
      },
      setAttribute(k: string, v: string) {
        targetAttrs.set(k, v)
      },
      removeAttribute(k: string) {
        targetAttrs.delete(k)
        if (k === 'data-keyboard-avoid-active') appliedShift = 0
      },
      getBoundingClientRect() {
        const bottom = composerNaturalBottom - appliedShift
        return { top: bottom - 140, bottom, left: 0, right: 390, width: 390, height: 140 }
      },
    }

    const activeInput = {
      tagName: 'DIV',
      isContentEditable: true,
      closest(selector: string) {
        return selector === '[data-keyboard-avoid]' ? avoidTarget : null
      },
    }

    const vvListeners = new Map<string, Set<() => void>>()
    const visualViewport = {
      height: 840,
      offsetTop: 0,
      addEventListener(type: string, fn: () => void) {
        const set = vvListeners.get(type) ?? new Set()
        set.add(fn)
        vvListeners.set(type, set)
      },
      removeEventListener(type: string, fn: () => void) {
        vvListeners.get(type)?.delete(fn)
      },
    }

    const rafQueue: Array<() => void> = []
    let nextRafId = 1
    const mockWindow = {
      innerWidth: 390,
      innerHeight: 840,
      visualViewport,
      matchMedia: () => ({ matches: true }),
      addEventListener() {},
      removeEventListener() {},
      requestAnimationFrame(cb: () => void) {
        rafQueue.push(cb)
        return nextRafId++
      },
      cancelAnimationFrame() {},
    }

    const mockDocument = {
      documentElement: {
        classList: {
          contains: (cls: string) => cls === 'device-mobile',
        },
        style: {
          setProperty(k: string, v: string) {
            rootStyle.set(k, v)
          },
        },
        setAttribute(k: string, v: string) {
          rootAttrs.set(k, v)
        },
        removeAttribute(k: string) {
          rootAttrs.delete(k)
        },
      },
      body: {},
      activeElement: null as unknown,
      addEventListener() {},
      removeEventListener() {},
    }

    Object.defineProperty(globalThis, 'window', { value: mockWindow, configurable: true, writable: true })
    Object.defineProperty(globalThis, 'document', { value: mockDocument, configurable: true, writable: true })
    Object.defineProperty(globalThis, 'navigator', {
      value: { userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)' },
      configurable: true,
      writable: true,
    })
    Object.defineProperty(globalThis, 'ResizeObserver', { value: undefined, configurable: true, writable: true })

    const cleanup = installKeyboardInsets({ enabled: true })

    // User focuses composer and keyboard shrinks visualViewport to 520px,
    // while 100dvh layout still transiently reports bottom=600px (80px overlap).
    mockDocument.activeElement = activeInput
    visualViewport.height = 520
    composerNaturalBottom = 600
    for (const fn of vvListeners.get('resize') ?? []) fn()

    expect(rootStyle.get('--oc-keyboard-inset')).toBe('320px')
    expect(rootAttrs.get('data-oc-keyboard-open')).toBe('true')
    expect(rootStyle.get('--oc-keyboard-home-indicator')).toBe('0px')
    expect(targetStyle.get('--oc-keyboard-avoid-offset')).toBe('80px')
    expect(targetAttrs.get('data-keyboard-avoid-active')).toBe('true')
    expect(rafQueue.length).toBe(1)

    // On the next frame, 100dvh finishes shrinking so composer natural bottom is 520px.
    composerNaturalBottom = 520
    const firstRaf = rafQueue.shift()!
    firstRaf()

    expect(targetStyle.get('--oc-keyboard-avoid-offset')).toBe('0px')
    expect(targetAttrs.has('data-keyboard-avoid-active')).toBe(false)

    // A final verification frame runs and then terminates without looping.
    const secondRaf = rafQueue.shift()
    secondRaf?.()
    expect(rafQueue.length).toBe(0)

    cleanup()
  })

  it('keeps touch action visibility overrides unlayered so Tailwind v4 utilities cannot hide them', () => {
    const srcRoot = resolve(import.meta.dir, '../src')
    const styleCss = readFileSync(resolve(srcRoot, 'style.css'), 'utf-8')
    const mobileCss = readFileSync(resolve(srcRoot, 'styles/mobile.css'), 'utf-8')
    const messageItem = readFileSync(resolve(srcRoot, 'components/chat/MessageItem.vue'), 'utf-8')
    const workspacePane = readFileSync(resolve(srcRoot, 'layout/WorkspaceEditorGroupPane.vue'), 'utf-8')
    const markdown = readFileSync(resolve(srcRoot, 'components/Markdown.vue'), 'utf-8')

    // Unlayered block must appear after @layer components closes so it beats Tailwind v4 @layer utilities.
    const unlayeredIdx = styleCss.indexOf('Unlayered touch/mobile action visibility overrides.')
    const layerComponentsIdx = styleCss.indexOf('@layer components {')
    expect(unlayeredIdx).toBeGreaterThan(layerComponentsIdx)
    const unlayeredSection = styleCss.slice(unlayeredIdx)
    expect(unlayeredSection).toContain('[data-oc-list-item-frame] .oc-list-item-actions')
    expect(unlayeredSection).toContain('.oc-vscode-row-actions')
    expect(unlayeredSection).toContain('.oc-hover-actions')
    expect(unlayeredSection).toContain('.oc-git-branch-actions > *')
    expect(unlayeredSection).toContain('@media (hover: none), (pointer: coarse)')

    // Keyboard open on mobile must zero out bottom padding on main and ios-keyboard-safe-area.
    expect(mobileCss).toContain(":root.device-mobile[data-oc-keyboard-open='true'] main")
    expect(mobileCss).toContain(":root.device-mobile[data-oc-keyboard-open='true'] .ios-keyboard-safe-area")

    // Hover-revealed action containers carry oc-hover-actions.
    expect(messageItem).toContain('oc-hover-actions')
    expect(workspacePane).toContain('oc-hover-actions')
    expect(markdown).toContain('oc-hover-actions')
  })
})
