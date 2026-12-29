import { afterEach, describe, expect, test } from 'bun:test'
import {
  fetchSessionWorkingDirectories,
  registerSessionWorkingDirectory,
  removeSessionWorkingDirectory,
} from '../src/lib/workingDirectoriesApi'
import {
  confirmSessionStorage,
  previewSessionStorage,
  readSessionStorage,
  readStorageOperation,
} from '../src/features/sessionStorage/api'
import { callMcpApp, openMcpAppView, readMcpApp } from '../src/features/mcpApps/api'
import { sessionRoutePath } from '../src/lib/acpSession'

const originalFetch = globalThis.fetch
const NATIVE_SESSION_ID = '42'
const ACP_SESSION_ID = '8918736555737089'

function recordFetch(payload: unknown = {}) {
  const requests: Array<{ url: string; method: string }> = []
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    requests.push({
      url: String(input),
      method: init?.method ?? 'GET',
    })
    return new Response(JSON.stringify(payload), {
      status: 200,
      headers: { 'content-type': 'application/json' },
    })
  }) as typeof fetch
  return requests
}

afterEach(() => {
  globalThis.fetch = originalFetch
})

describe('ACP session API routing', () => {
  test('workingDirectoriesApi routes native session IDs to /api/v1/sessions/.../working-directories', async () => {
    const requests = recordFetch({ primary: null, directories: [], entries: [] })

    await fetchSessionWorkingDirectories(NATIVE_SESSION_ID)
    await registerSessionWorkingDirectory(NATIVE_SESSION_ID, '/tmp/example', 'readonly')
    await removeSessionWorkingDirectory(NATIVE_SESSION_ID, '/tmp/example')

    expect(requests.map((r) => [r.method, new URL(r.url, 'http://localhost').pathname])).toEqual([
      ['GET', '/api/v1/sessions/42/working-directories'],
      ['POST', '/api/v1/sessions/42/working-directories'],
      ['DELETE', '/api/v1/sessions/42/working-directories'],
    ])
    expect(new URL(requests[0]!.url, 'http://localhost').search).toBe('?detailed=true')
  })

  test('workingDirectoriesApi routes ACP session IDs to /api/v1/acp/sessions/.../working-directories', async () => {
    const requests = recordFetch({ primary: null, directories: [], entries: [] })

    await fetchSessionWorkingDirectories(ACP_SESSION_ID)
    await registerSessionWorkingDirectory(ACP_SESSION_ID, '/tmp/example', 'readwrite')
    await removeSessionWorkingDirectory(ACP_SESSION_ID, '/tmp/example')

    expect(requests.map((r) => [r.method, new URL(r.url, 'http://localhost').pathname])).toEqual([
      ['GET', `/api/v1/acp/sessions/${ACP_SESSION_ID}/working-directories`],
      ['POST', `/api/v1/acp/sessions/${ACP_SESSION_ID}/working-directories`],
      ['DELETE', `/api/v1/acp/sessions/${ACP_SESSION_ID}/working-directories`],
    ])
    expect(new URL(requests[0]!.url, 'http://localhost').search).toBe('?detailed=true')
  })

  test('sessionStorage api routes native session IDs to /api/v1/sessions/.../storage', async () => {
    const requests = recordFetch({})

    await readSessionStorage(NATIVE_SESSION_ID, 0, 20)
    await readStorageOperation(NATIVE_SESSION_ID)
    await previewSessionStorage(NATIVE_SESSION_ID, { cache: true })
    await confirmSessionStorage(NATIVE_SESSION_ID, { cache: true }, 'tok')

    expect(requests.map((r) => [r.method, new URL(r.url, 'http://localhost').pathname])).toEqual([
      ['GET', '/api/v1/sessions/42/storage'],
      ['GET', '/api/v1/sessions/42/storage/operation'],
      ['POST', '/api/v1/sessions/42/storage/preview'],
      ['POST', '/api/v1/sessions/42/storage/cleanup'],
    ])
  })

  test('sessionStorage api routes ACP session IDs to /api/v1/acp/sessions/.../storage', async () => {
    const requests = recordFetch({})

    await readSessionStorage(ACP_SESSION_ID, 0, 20)
    await readStorageOperation(ACP_SESSION_ID)
    await previewSessionStorage(ACP_SESSION_ID, { cache: true })
    await confirmSessionStorage(ACP_SESSION_ID, { cache: true }, 'tok')

    expect(requests.map((r) => [r.method, new URL(r.url, 'http://localhost').pathname])).toEqual([
      ['GET', `/api/v1/acp/sessions/${ACP_SESSION_ID}/storage`],
      ['GET', `/api/v1/acp/sessions/${ACP_SESSION_ID}/storage/operation`],
      ['POST', `/api/v1/acp/sessions/${ACP_SESSION_ID}/storage/preview`],
      ['POST', `/api/v1/acp/sessions/${ACP_SESSION_ID}/storage/cleanup`],
    ])
  })

  test('sessionRoutePath maps native/invalid IDs to /chat and ACP IDs to /acp', () => {
    expect(sessionRoutePath(NATIVE_SESSION_ID)).toBe('/chat')
    expect(sessionRoutePath(42)).toBe('/chat')
    expect(sessionRoutePath(null)).toBe('/chat')
    expect(sessionRoutePath(undefined)).toBe('/chat')
    expect(sessionRoutePath('not-a-number')).toBe('/chat')
    expect(sessionRoutePath(ACP_SESSION_ID)).toBe('/acp')
    expect(sessionRoutePath(Number(ACP_SESSION_ID))).toBe('/acp')
  })

  test('mcpApps api routes native session IDs to /api/v1/sessions/.../parts/.../mcp-app', async () => {
    const requests = recordFetch({ view: 'v1' })
    const controller = new AbortController()

    await readMcpApp(NATIVE_SESSION_ID, 'part-1', controller.signal)
    await callMcpApp(
      NATIVE_SESSION_ID,
      'part-1',
      'rev-1',
      { method: 'tools/list', params: {} },
      controller.signal,
    )
    await openMcpAppView(
      { sessionId: NATIVE_SESSION_ID, partId: 'part-1', revision: 'rev-1' },
      [],
      false,
      controller.signal,
    )

    expect(requests.map((r) => [r.method, new URL(r.url, 'http://localhost').pathname])).toEqual([
      ['GET', '/api/v1/sessions/42/parts/part-1/mcp-app'],
      ['POST', '/api/v1/sessions/42/parts/part-1/mcp-app'],
      ['POST', '/api/v1/sessions/42/parts/part-1/mcp-app/views'],
    ])
  })

  test('mcpApps api routes ACP session IDs to /api/v1/acp/sessions/.../parts/.../mcp-app', async () => {
    const requests = recordFetch({ view: 'v1' })
    const controller = new AbortController()

    await readMcpApp(ACP_SESSION_ID, 'part-1', controller.signal)
    await callMcpApp(
      ACP_SESSION_ID,
      'part-1',
      'rev-1',
      { method: 'tools/list', params: {} },
      controller.signal,
    )
    await openMcpAppView(
      { sessionId: ACP_SESSION_ID, partId: 'part-1', revision: 'rev-1' },
      [],
      false,
      controller.signal,
    )

    expect(requests.map((r) => [r.method, new URL(r.url, 'http://localhost').pathname])).toEqual([
      ['GET', `/api/v1/acp/sessions/${ACP_SESSION_ID}/parts/part-1/mcp-app`],
      ['POST', `/api/v1/acp/sessions/${ACP_SESSION_ID}/parts/part-1/mcp-app`],
      ['POST', `/api/v1/acp/sessions/${ACP_SESSION_ID}/parts/part-1/mcp-app/views`],
    ])
  })
})
