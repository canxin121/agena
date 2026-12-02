import { describe, expect, it } from 'bun:test'
import { effectScope, ref } from 'vue'

import { localStorageKeys } from '../src/lib/persistence/storageKeys'
import {
  DEFAULT_COMPOSER_HEIGHT,
  MIN_DESKTOP_COMPOSER_HEIGHT,
  useChatComposerLayout,
} from '../src/pages/chat/useChatComposerLayout'

function withMockBrowser<T>(fn: (storage: Map<string, string>) => T): T {
  const storage = new Map<string, string>()
  const prevWindow = globalThis.window
  const prevLocalStorage = globalThis.localStorage
  const prevDocument = globalThis.document

  const fakeStorage = {
    getItem: (key: string) => (storage.has(key) ? storage.get(key)! : null),
    setItem: (key: string, value: string) => {
      storage.set(key, String(value))
    },
    removeItem: (key: string) => {
      storage.delete(key)
    },
    clear: () => {
      storage.clear()
    },
    key: (index: number) => [...storage.keys()][index] ?? null,
    get length() {
      return storage.size
    },
  }

  Object.defineProperty(globalThis, 'window', {
    configurable: true,
    value: {
      innerHeight: 900,
      addEventListener: () => {},
      removeEventListener: () => {},
      requestAnimationFrame: (cb: FrameRequestCallback) => {
        cb(0)
        return 1
      },
      cancelAnimationFrame: () => {},
    },
  })
  Object.defineProperty(globalThis, 'localStorage', {
    configurable: true,
    value: fakeStorage,
  })
  Object.defineProperty(globalThis, 'document', {
    configurable: true,
    value: {
      documentElement: {
        setAttribute: () => {},
        removeAttribute: () => {},
      },
    },
  })

  try {
    return fn(storage)
  } finally {
    if (prevWindow === undefined) Reflect.deleteProperty(globalThis, 'window')
    else Object.defineProperty(globalThis, 'window', { configurable: true, value: prevWindow })
    if (prevLocalStorage === undefined) Reflect.deleteProperty(globalThis, 'localStorage')
    else Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: prevLocalStorage })
    if (prevDocument === undefined) Reflect.deleteProperty(globalThis, 'document')
    else Object.defineProperty(globalThis, 'document', { configurable: true, value: prevDocument })
  }
}

describe('chat composer layout resize', () => {
  it('updates and persists composer height on desktop drag and ignores non-finite values', () => {
    withMockBrowser((storage) => {
      const scope = effectScope()
      try {
        const layout = scope.run(() =>
          useChatComposerLayout({
            ui: { isCompactLayout: false, isCompactTouch: false, isTouchPointer: false },
            editorFullscreen: ref(false),
            editorClosing: ref(false),
            composerFullscreenActive: ref(false),
            composerShellHeight: ref(0),
            pageRef: ref({
              getBoundingClientRect: () => ({ height: 900 }),
            } as unknown as HTMLElement),
            composerBarRef: ref(null),
            scrollEl: ref(null),
            composerRef: ref(null),
            commandOpen: ref(false),
            composerPickerOpen: ref(null),
            modelPickerQuery: ref(''),
            scrollToBottom: () => {},
          }),
        )!

        expect(layout.composerTargetHeight.value).toBe(DEFAULT_COMPOSER_HEIGHT)

        layout.handleComposerResize(280)
        expect(layout.composerTargetHeight.value).toBe(280)
        expect(layout.composerUserHeight.value).toBe(280)
        expect(storage.get(localStorageKeys.chat.composerUserHeight)).toBe('280')

        // Non-finite heights (e.g. from broken arithmetic) must never overwrite state or storage.
        layout.handleComposerResize(Number.NaN)
        layout.handleComposerResize(Number.POSITIVE_INFINITY)
        expect(layout.composerTargetHeight.value).toBe(280)
        expect(layout.composerUserHeight.value).toBe(280)
        expect(storage.get(localStorageKeys.chat.composerUserHeight)).toBe('280')

        // Clamps between minimum desktop height and pageHeight - transcript reserve.
        layout.handleComposerResize(40)
        expect(layout.composerTargetHeight.value).toBe(MIN_DESKTOP_COMPOSER_HEIGHT)
        layout.handleComposerResize(2000)
        expect(layout.composerTargetHeight.value).toBe(740)
      } finally {
        scope.stop()
      }
    })
  })

  it('clamps legacy persisted heights smaller than the minimum desktop composer height', () => {
    withMockBrowser((storage) => {
      storage.set(localStorageKeys.chat.composerUserHeight, '112')
      const scope = effectScope()
      try {
        const layout = scope.run(() =>
          useChatComposerLayout({
            ui: { isCompactLayout: false, isCompactTouch: false, isTouchPointer: false },
            editorFullscreen: ref(false),
            editorClosing: ref(false),
            composerFullscreenActive: ref(false),
            composerShellHeight: ref(0),
            pageRef: ref({
              getBoundingClientRect: () => ({ height: 900 }),
            } as unknown as HTMLElement),
            composerBarRef: ref(null),
            scrollEl: ref(null),
            composerRef: ref(null),
            commandOpen: ref(false),
            composerPickerOpen: ref(null),
            modelPickerQuery: ref(''),
            scrollToBottom: () => {},
          }),
        )!

        expect(layout.composerTargetHeight.value).toBe(MIN_DESKTOP_COMPOSER_HEIGHT)
      } finally {
        scope.stop()
      }
    })
  })
})
