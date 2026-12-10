export type OsPlatform = 'mac' | 'windows' | 'linux' | 'ios' | 'android' | 'other'

export type DeviceInfo = {
  isCompactTouch: boolean

  // Explicit signals (used for finer-grained decisions).
  isNarrow: boolean
  isCoarsePointer: boolean
  isCompactLayout: boolean
  isMobileDevice: boolean
  isTouchPointer: boolean
  osPlatform: OsPlatform
  isApplePlatform: boolean
  isMacDesktop: boolean
  hasHardwareKeyboard: boolean
}

function safeMatchMedia(query: string): boolean {
  try {
    return Boolean(window.matchMedia && window.matchMedia(query).matches)
  } catch {
    return false
  }
}

export function detectOsPlatform(nav: Navigator | undefined = typeof navigator !== 'undefined' ? navigator : undefined): OsPlatform {
  if (!nav) return 'other'

  const maxTouchPoints = Number(nav.maxTouchPoints || 0)
  const platform = String(nav.platform || '')
  const ua = String(nav.userAgent || '')

  // iPadOS Safari reports a desktop-like MacIntel platform and Macintosh UA,
  // distinguishable by multi-touch support.
  const isIPadDesktopUa = (platform === 'MacIntel' || /Macintosh|Mac OS X/i.test(ua)) && maxTouchPoints > 1
  if (isIPadDesktopUa) return 'ios'

  try {
    const uaDataPlatform = String(
      (nav as Navigator & { userAgentData?: { platform?: string } }).userAgentData?.platform || '',
    ).toLowerCase()
    if (uaDataPlatform === 'macos' || uaDataPlatform === 'mac os x') return 'mac'
    if (uaDataPlatform === 'windows') return 'windows'
    if (uaDataPlatform === 'android') return 'android'
    if (uaDataPlatform === 'ios') return 'ios'
    if (uaDataPlatform === 'linux' || uaDataPlatform === 'chrome os' || uaDataPlatform === 'chromeos') return 'linux'
  } catch {
    // ignore and fallback to UA / platform sniffing
  }

  if (/iPhone|iPad|iPod/i.test(ua) || /iPhone|iPad|iPod/i.test(platform)) return 'ios'
  if (/Android/i.test(ua)) return 'android'
  if (/Macintosh|Mac OS X|MacIntel|MacPPC|Mac68K/i.test(ua) || /^Mac/i.test(platform)) return 'mac'
  if (/Windows|Win32|Win64|WOW64/i.test(ua) || /^Win/i.test(platform)) return 'windows'
  if (/Linux|X11|CrOS/i.test(ua) || /Linux/i.test(platform)) return 'linux'
  return 'other'
}

function isLikelyMobileUserAgent(): boolean {
  if (typeof navigator === 'undefined') return false

  try {
    const uaData = (navigator as Navigator & { userAgentData?: { mobile?: boolean } }).userAgentData
    if (typeof uaData?.mobile === 'boolean') {
      if (uaData.mobile) return true
    }
  } catch {
    // ignore and fallback to UA sniffing
  }

  const ua = String(navigator.userAgent || '').toLowerCase()
  const mobileUa = /android|webos|iphone|ipod|blackberry|iemobile|opera mini|windows phone|mobile/i.test(ua)
  if (mobileUa) return true

  // iPadOS can report a desktop-like UA; treat touch-capable MacIntel as handheld.
  const isIPadDesktopUa = navigator.platform === 'MacIntel' && Number(navigator.maxTouchPoints || 0) > 1
  return isIPadDesktopUa
}

function isDesktopContainerRuntime(): boolean {
  if (typeof window === 'undefined') return false
  try {
    const invoke = (window as Window & { __TAURI_INTERNALS__?: { invoke?: unknown } }).__TAURI_INTERNALS__?.invoke
    return typeof invoke === 'function'
  } catch {
    return false
  }
}

export function getDeviceInfo(): DeviceInfo {
  if (typeof window === 'undefined') {
    return {
      isCompactTouch: false,
      isNarrow: false,
      isCoarsePointer: false,
      isCompactLayout: false,
      isMobileDevice: false,
      isTouchPointer: false,
      osPlatform: 'other',
      isApplePlatform: false,
      isMacDesktop: false,
      hasHardwareKeyboard: true,
    }
  }

  // Split signals by semantics:
  // - layout: width breakpoints
  // - input: pointer capabilities
  // - device: handheld intent (UA + touch-first heuristics)
  // - platform: OS modifier conventions (macOS/iOS Cmd+Opt vs Windows/Linux Ctrl+Alt)
  const isCompactLayout = safeMatchMedia('(max-width: 900px)')
  const isNarrowTouch = safeMatchMedia('(max-width: 1024px)')
  const isTouchPointer = safeMatchMedia('(pointer: coarse)')
  const hasAnyFinePointer = safeMatchMedia('(any-pointer: fine)')
  const hasHover = safeMatchMedia('(hover: hover)')
  const hasMobileUserAgent = isLikelyMobileUserAgent()
  const isDesktopContainer = isDesktopContainerRuntime()
  const isMobileDevice = !isDesktopContainer && (hasMobileUserAgent || (isTouchPointer && !hasHover))
  const osPlatform = detectOsPlatform()
  const isApplePlatform = osPlatform === 'mac' || osPlatform === 'ios'
  const isMacDesktop = osPlatform === 'mac'
  // Touch-only handhelds (phones / tablets without an external pointer/keyboard)
  // should not advertise desktop-only keyboard chords as primary affordances.
  const hasHardwareKeyboard = !isMobileDevice || hasAnyFinePointer

  const isCompactTouch = isNarrowTouch && isTouchPointer

  return {
    isCompactTouch,
    isNarrow: isCompactLayout,
    isCoarsePointer: isTouchPointer,
    isCompactLayout,
    isMobileDevice,
    isTouchPointer,
    osPlatform,
    isApplePlatform,
    isMacDesktop,
    hasHardwareKeyboard,
  }
}

export function applyDeviceClasses(info: DeviceInfo) {
  if (typeof document === 'undefined') return
  const root = document.documentElement
  root.classList.toggle('mobile-pointer', info.isCompactTouch)
  root.classList.toggle('touch-pointer', info.isTouchPointer)
  root.classList.toggle('device-mobile', info.isMobileDevice)
  root.classList.toggle('device-desktop', !info.isMobileDevice)
  root.classList.toggle('layout-compact', info.isCompactLayout)
  root.classList.toggle('layout-wide', !info.isCompactLayout)
  root.classList.toggle('platform-apple', info.isApplePlatform)
  root.classList.toggle('has-hardware-keyboard', info.hasHardwareKeyboard)
  root.classList.toggle('touch-only-input', !info.hasHardwareKeyboard)
}
