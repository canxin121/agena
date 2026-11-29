import { computed, inject, provide, ref, shallowRef, watch, type InjectionKey, type Ref, type ShallowRef } from 'vue'

export type MobileHeaderHost = {
  titleEl: ShallowRef<HTMLElement | null>
  actionsEl: ShallowRef<HTMLElement | null>
  customTitleCount: Ref<number>
  registerCustomTitle: () => () => void
}

const mobileHeaderHostKey: InjectionKey<MobileHeaderHost> = Symbol('mobile-header-host')

export function provideMobileHeaderHost(): MobileHeaderHost {
  const customTitleCount = ref(0)
  const host: MobileHeaderHost = {
    titleEl: shallowRef<HTMLElement | null>(null),
    actionsEl: shallowRef<HTMLElement | null>(null),
    customTitleCount,
    registerCustomTitle() {
      customTitleCount.value += 1
      let released = false
      return () => {
        if (released) return
        released = true
        customTitleCount.value = Math.max(0, customTitleCount.value - 1)
      }
    },
  }
  provide(mobileHeaderHostKey, host)
  return host
}

export function useMobileHeaderHost(): MobileHeaderHost | null {
  return inject(mobileHeaderHostKey, null)
}

export function useMobileHeaderSlot(isActive: () => boolean) {
  const host = useMobileHeaderHost()
  const active = computed(() => Boolean(host && host.titleEl.value && isActive()))
  const titleTarget = computed(() => (active.value ? (host?.titleEl.value ?? null) : null))
  const actionsTarget = computed(() => (active.value ? (host?.actionsEl.value ?? null) : null))

  watch(
    active,
    (registered, _previous, onCleanup) => {
      if (!registered || !host) return
      onCleanup(host.registerCustomTitle())
    },
    { immediate: true, flush: 'sync' },
  )

  return {
    active,
    titleTarget,
    actionsTarget,
    hasHost: Boolean(host),
  }
}

export function compactPathLabel(rawPath: string | null | undefined): string {
  const normalized = String(rawPath || '')
    .trim()
    .replace(/\\/g, '/')
    .replace(/\/+/g, '/')
    .replace(/\/+$/, '')
  if (!normalized) return ''
  const segments = normalized.split('/').filter(Boolean)
  return segments[segments.length - 1] || normalized
}
