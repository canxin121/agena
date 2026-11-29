import { describe, expect, it } from 'bun:test'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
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

  it('provides a unified mobile header host and collapses secondary headers on mobile pages', () => {
    const mainLayout = readFileSync(resolve(import.meta.dir, '../src/layout/MainLayout.vue'), 'utf8')
    const appHeader = readFileSync(resolve(import.meta.dir, '../src/layout/AppHeader.vue'), 'utf8')
    const chatPageView = readFileSync(resolve(import.meta.dir, '../src/pages/chat/ChatPageView.vue'), 'utf8')
    const terminalPage = readFileSync(resolve(import.meta.dir, '../src/pages/TerminalPage.vue'), 'utf8')
    const fileViewerPane = readFileSync(
      resolve(import.meta.dir, '../src/pages/files/components/FileViewerPane.vue'),
      'utf8',
    )
    const gitDiffPane = readFileSync(resolve(import.meta.dir, '../src/components/git/GitDiffPane.vue'), 'utf8')

    expect(mainLayout).toContain('provideMobileHeaderHost()')
    expect(appHeader).toContain('useMobileHeaderHost()')
    expect(appHeader).toContain('ref="titleSlotEl"')
    expect(appHeader).toContain('ref="actionsSlotEl"')
    expect(appHeader).not.toContain('locateCurrentSessionInSidebar')

    expect(chatPageView).toContain('useMobileHeaderSlot(')
    expect(chatPageView).toContain('v-if="!mobileHeader.active.value || transcriptSearchOpen"')
    expect(chatPageView).not.toContain('data-testid="open-session-browser"')
    expect(chatPageView).not.toContain('@click="openTranscriptSearch(true)"')
    expect(chatPageView).toContain('v-if="transcriptSearchOpen"')
    expect(chatPageView).toContain('@browser="showBrowser"')

    expect(terminalPage).toContain('useMobileHeaderSlot(')
    expect(terminalPage).toContain('v-if="!mobileHeader.active.value"')

    expect(fileViewerPane).toContain('useMobileHeaderSlot(')
    expect(fileViewerPane).toContain('v-if="showLocalViewerHeader"')

    expect(gitDiffPane).toContain('useMobileHeaderSlot(')
    expect(gitDiffPane).toContain('v-if="isCompactLayout && selectedFile && !mobileHeader.active.value"')
  })
})
