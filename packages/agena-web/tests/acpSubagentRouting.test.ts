import { afterEach, describe, expect, test } from 'bun:test'

const originalFetch = globalThis.fetch

afterEach(() => {
  globalThis.fetch = originalFetch
})

describe('ACP subagent session API routing', () => {
  test('listSessions routes parentId queries for ACP sessions to /api/v1/acp/sessions', async () => {
    const urls: string[] = []
    globalThis.fetch = (async (input: RequestInfo | URL) => {
      urls.push(String(input))
      return new Response(
        JSON.stringify({
          sessions: [],
          page: { has_more: false, returned: 0 },
          total: 0,
        }),
        { status: 200, headers: { 'content-type': 'application/json' } },
      )
    }) as typeof fetch

    const { listSessions, listAcpSessions } = await import('../src/stores/chat/api')
    const acpParentId = '4503599627370500'
    await listSessions({ parentId: acpParentId, excludeSubagents: false, limit: 25 })
    await listAcpSessions()

    expect(urls).toHaveLength(2)
    expect(urls[0]).toContain('/api/v1/acp/sessions?')
    expect(urls[0]).toContain(`parent_id=${acpParentId}`)
    expect(urls[0]).toContain('exclude_subagents=false')
    expect(urls[1]).toContain('/api/v1/acp/sessions?')
    expect(urls[1]).toContain('exclude_subagents=true')
  })
})
