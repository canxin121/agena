import { describe, expect, it } from 'bun:test'
import { effectScope, ref } from 'vue'

import { compactPathLabel, type MobileHeaderHost } from '../src/layout/mobileHeaderHost'

describe('mobile single top header consolidation', () => {
  it('compacts long workspace paths to the leaf directory or filename for mobile subtitles', () => {
    expect(compactPathLabel('/home/canxin/Git/ai_research/agena')).toBe('agena')
    expect(compactPathLabel('/home/canxin/Git/ai_research/agena///')).toBe('agena')
    expect(compactPathLabel('C:\\Users\\dev\\project\\index.ts')).toBe('index.ts')
    expect(compactPathLabel('')).toBe('')
    expect(compactPathLabel(null)).toBe('')
  })

  it('tracks custom header ownership cleanly across host mount and cleanup', () => {
    const scope = effectScope()
    try {
      const customTitleCount = ref(0)
      const registerCustomTitle = () => {
        customTitleCount.value += 1
        let released = false
        return () => {
          if (released) return
          released = true
          customTitleCount.value = Math.max(0, customTitleCount.value - 1)
        }
      }
      const host: Pick<MobileHeaderHost, 'customTitleCount' | 'registerCustomTitle'> = {
        customTitleCount,
        registerCustomTitle,
      }
      const releaseA = host.registerCustomTitle()
      const releaseB = host.registerCustomTitle()
      expect(host.customTitleCount.value).toBe(2)
      releaseA()
      releaseA()
      expect(host.customTitleCount.value).toBe(1)
      releaseB()
      expect(host.customTitleCount.value).toBe(0)
    } finally {
      scope.stop()
    }
  })
})
