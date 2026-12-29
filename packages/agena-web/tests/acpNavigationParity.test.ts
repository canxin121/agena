import { describe, expect, test } from 'bun:test'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'

const srcRoot = resolve(import.meta.dir, '../src')

function readSrc(rel: string): string {
  return readFileSync(resolve(srcRoot, rel), 'utf8')
}

describe('ACP navigation parity', () => {
  test('useChatMessageActions preserves /acp route and uses sessionRoutePath', () => {
    const source = readSrc('pages/chat/useChatMessageActions.ts')
    expect(source).toContain("const isAcpBranch = isAcpSessionId(newId) || route.path === '/acp'")
    expect(source).toContain('const fallbackPath = sessionRoutePath(newId)')
    expect(source).not.toContain("path: '/chat'")
  })

  test('installKeyboardShortcuts routes compact and desktop navigation dynamically for ACP sessions', () => {
    const source = readSrc('app/runtime/installKeyboardShortcuts.ts')
    expect(source).toContain('const path = sessionRoutePath(sessionId)')
    expect(source).toContain("const tab = isAcpSessionId(sessionId) ? 'acp' : 'chat'")
    expect(source).toContain('if (ui.isCompactLayout) await router.push({ path, query: { sessionId } })')
    expect(source).not.toContain("path: '/chat', query: { sessionId }")
  })

  test('secondary pages and panels use sessionRoutePath instead of hardcoded /chat session links', () => {
    const integrations = readSrc('pages/IntegrationsPage.vue')
    expect(integrations).toContain('path: sessionRoutePath(id), query: { sessionId: String(id) }')
    expect(integrations).toContain('path: sessionRoutePath(event.session_id), query: { sessionId: String(event.session_id) }')
    expect(integrations).not.toContain("path: '/chat', query: { sessionId:")

    const assistant = readSrc('pages/AssistantPage.vue')
    expect(assistant).toContain('path: sessionRoutePath(id), query: { sessionId: String(id) }')
    expect(assistant).not.toContain("path: '/chat', query: { sessionId:")

    const pluginApp = readSrc('pages/PluginAppPage.vue')
    expect(pluginApp).toContain('sessionApiPath(id)')
    expect(pluginApp).toContain('path: sessionRoutePath(id),')
    expect(pluginApp).not.toContain("'/api/v1/sessions/' + id")

    const platformInventory = readSrc('features/integrations/PlatformInventoryPanel.vue')
    expect(platformInventory).toContain('${sessionRoutePath(conversation.session_id)}?sessionId=${conversation.session_id}')
    expect(platformInventory).not.toContain('`/chat?sessionId=')
  })
})
