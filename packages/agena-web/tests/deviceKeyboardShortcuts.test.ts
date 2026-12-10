import { describe, expect, test } from 'bun:test'

import { detectOsPlatform } from '../src/lib/device'
import { displayShortcutBindings, formatShortcut } from '../src/app/runtime/keyboardShortcutActions'
import { buildSettingsNavigationCategories } from '../src/components/settings/settingsInformationArchitecture'

function mockNavigator(opts: {
  userAgent?: string
  platform?: string
  maxTouchPoints?: number
  uaDataPlatform?: string
}): Navigator {
  return {
    userAgent: opts.userAgent ?? '',
    platform: opts.platform ?? '',
    maxTouchPoints: opts.maxTouchPoints ?? 0,
    ...(opts.uaDataPlatform !== undefined ? { userAgentData: { platform: opts.uaDataPlatform } } : {}),
  } as unknown as Navigator
}

describe('detectOsPlatform', () => {
  test('distinguishes macOS, Windows, Linux, iOS, iPadOS, and Android', () => {
    expect(
      detectOsPlatform(
        mockNavigator({
          uaDataPlatform: 'macOS',
          platform: 'MacIntel',
          userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)',
          maxTouchPoints: 0,
        }),
      ),
    ).toBe('mac')

    expect(
      detectOsPlatform(
        mockNavigator({
          platform: 'MacIntel',
          userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)',
          maxTouchPoints: 5,
        }),
      ),
    ).toBe('ios')

    expect(
      detectOsPlatform(
        mockNavigator({
          uaDataPlatform: 'Windows',
          platform: 'Win32',
          userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64)',
        }),
      ),
    ).toBe('windows')

    expect(
      detectOsPlatform(
        mockNavigator({
          uaDataPlatform: 'Linux',
          platform: 'Linux x86_64',
          userAgent: 'Mozilla/5.0 (X11; Linux x86_64)',
        }),
      ),
    ).toBe('linux')

    expect(
      detectOsPlatform(
        mockNavigator({
          uaDataPlatform: 'Android',
          platform: 'Linux armv8l',
          userAgent: 'Mozilla/5.0 (Linux; Android 14; Pixel 8)',
        }),
      ),
    ).toBe('android')
  })
})

describe('formatShortcut and displayShortcutBindings', () => {
  test('formats modifiers and key codes accurately per OS', () => {
    expect(formatShortcut('Mod+Enter', 'mac')).toBe('Cmd+Enter')
    expect(formatShortcut('Alt+Shift+KeyN', 'mac')).toBe('Opt+Shift+N')
    expect(formatShortcut('Alt+Shift+ArrowUp', 'mac')).toBe('Opt+Shift+↑')
    expect(formatShortcut('Meta+KeyI', 'mac')).toBe('Cmd+I')

    expect(formatShortcut('Mod+Enter', 'windows')).toBe('Ctrl+Enter')
    expect(formatShortcut('Alt+Shift+KeyN', 'windows')).toBe('Alt+Shift+N')
    expect(formatShortcut('Meta+KeyI', 'windows')).toBe('Win+I')

    expect(formatShortcut('Mod+BracketLeft', 'linux')).toBe('Ctrl+[')
    expect(formatShortcut('Meta+KeyI', 'linux')).toBe('Super+I')
  })

  test('omits macOS-only Meta defaults on Windows/Linux while preserving user overrides', () => {
    expect(displayShortcutBindings('composer', {}, 'mac')).toEqual(['Meta+KeyI', 'Alt+Shift+KeyI'])
    expect(displayShortcutBindings('composer', {}, 'windows')).toEqual(['Alt+Shift+KeyI'])
    expect(displayShortcutBindings('composer', {}, 'linux')).toEqual(['Alt+Shift+KeyI'])
    expect(displayShortcutBindings('composer', { composer: ['Meta+KeyI'] }, 'windows')).toEqual(['Meta+KeyI'])
  })
})

describe('settings navigation on touch-only devices', () => {
  test('omits #settings-shortcuts search target when hardware keyboard is absent', () => {
    const withKb = buildSettingsNavigationCategories({ includeKeyboardShortcuts: true })
    const withoutKb = buildSettingsNavigationCategories({ includeKeyboardShortcuts: false })
    const hasShortcutHash = (categories: typeof withKb) =>
      categories.some((cat) =>
        cat.children.some((child) => (child.searchTargets || []).some((t) => t.hash === '#settings-shortcuts')),
      )
    expect(hasShortcutHash(withKb)).toBe(true)
    expect(hasShortcutHash(withoutKb)).toBe(false)
  })
})
