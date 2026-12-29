import { afterEach, beforeEach, describe, expect, mock, test } from 'bun:test'
import { createPinia, disposePinia, setActivePinia, type Pinia } from 'pinia'
import { createI18n } from 'vue-i18n'
import {
  mergeRecalledComposerState,
  queuedEditorDocument,
  queuedEditorState,
  syncResourceComposerNode,
} from '../src/pages/chat/queuedEditor'
import type { AttachedFile } from '../src/pages/chat/useChatAttachments'
import { useChatStore } from '../src/stores/chat'
import type { AgenaExecutionState } from '../src/stores/chat/api'
import type { JsonValue } from '../src/types/json'
import enUS from '../src/i18n/messages/en-US'
import zhCN from '../src/i18n/messages/zh-CN'
import arSA from '../src/i18n/messages/ar-SA'
import esES from '../src/i18n/messages/es-ES'
import frFR from '../src/i18n/messages/fr-FR'
import hiIN from '../src/i18n/messages/hi-IN'
import ptBR from '../src/i18n/messages/pt-BR'

function artifactActivityNode(id: string, name: string, delivery: 'reference' | 'model_input' = 'reference'): JsonValue {
  return {
    type: 'activity',
    activity: {
      id,
      provenance: { content_hash: `sha256-${id}` },
      payload: {
        activity_type: 'resource',
        kind: 'image',
        name,
        media_type: 'image/png',
        size_bytes: 2048,
        delivery,
        reference: { reference_type: 'artifact', artifact_id: `art-${id}` },
      },
    },
  }
}

function localFile(overrides: Partial<AttachedFile> = {}): AttachedFile {
  return {
    id: 'att-1',
    filename: 'existing.txt',
    size: 128,
    mime: 'text/plain',
    delivery: 'reference',
    state: 'ready',
    ...overrides,
  }
}

describe('queued recall and composerNode preservation', () => {
  test('recalls a queued document into an empty composer preserving artifact composerNode and segments', () => {
    const artifact = artifactActivityNode('att-artifact', 'diagram.png', 'model_input')
    const recalled = queuedEditorState([
      { type: 'text', text: 'Check ' },
      artifact,
      { type: 'text', text: ' carefully' },
    ])

    const merged = mergeRecalledComposerState({ text: '   ', segments: [], files: [] }, recalled)

    expect(merged.text).toBe('Check  carefully')
    expect(merged.segments).toEqual([
      { type: 'text', text: 'Check ' },
      { type: 'attachment', id: 'att-artifact' },
      { type: 'text', text: ' carefully' },
    ])
    expect(merged.files).toHaveLength(1)
    expect(merged.files[0]).toMatchObject({
      id: 'att-artifact',
      filename: 'diagram.png',
      delivery: 'model_input',
      composerNode: artifact,
    })
  })

  test('appends recalled content below existing composer content and remaps colliding attachment IDs', () => {
    const existingFile1 = localFile({ id: 'shared-id', filename: 'first.txt' })
    const existingFile2 = localFile({ id: 'shared-id-2', filename: 'second.txt' })
    const recalledArtifact = artifactActivityNode('shared-id', 'recalled-image.png', 'reference')
    const recalled = queuedEditorState([
      { type: 'text', text: 'Follow up with ' },
      recalledArtifact,
    ])

    const merged = mergeRecalledComposerState(
      {
        text: 'Unsent draft',
        segments: [
          { type: 'text', text: 'Unsent draft' },
          { type: 'attachment', id: 'shared-id' },
          { type: 'attachment', id: 'shared-id-2' },
        ],
        files: [existingFile1, existingFile2],
      },
      recalled,
    )

    expect(merged.text).toBe('Unsent draft\nFollow up with ')
    expect(merged.files.map((file) => ({ id: file.id, filename: file.filename }))).toEqual([
      { id: 'shared-id', filename: 'first.txt' },
      { id: 'shared-id-2', filename: 'second.txt' },
      { id: 'shared-id-3', filename: 'recalled-image.png' },
    ])
    expect(merged.files[2]?.composerNode).toEqual(recalledArtifact)
    expect(merged.segments).toEqual([
      { type: 'text', text: 'Unsent draft' },
      { type: 'attachment', id: 'shared-id' },
      { type: 'attachment', id: 'shared-id-2' },
      { type: 'text', text: '\nFollow up with ' },
      { type: 'attachment', id: 'shared-id-3' },
    ])
  })

  test('falls back to current text and files when current segments are unavailable', () => {
    const existing = localFile({ id: 'draft-file', filename: 'notes.md' })
    const recalled = queuedEditorState([{ type: 'text', text: 'Queued note' }])

    const merged = mergeRecalledComposerState(
      { text: 'Draft line', segments: [], files: [existing] },
      recalled,
    )

    expect(merged.text).toBe('Draft line\nQueued note')
    expect(merged.files).toEqual([existing])
    expect(merged.segments).toEqual([
      { type: 'text', text: 'Draft line' },
      { type: 'attachment', id: 'draft-file' },
      { type: 'text', text: '\nQueued note' },
    ])
  })

  test('syncResourceComposerNode updates resource name and delivery while preserving artifact reference', async () => {
    const artifact = artifactActivityNode('art-1', 'original.png', 'reference')
    const state = queuedEditorState([{ type: 'text', text: 'Inspect' }, artifact])
    const file = state.files[0]!
    file.filename = 'renamed.png'
    file.delivery = 'model_input'

    const synced = syncResourceComposerNode(file, file.composerNode!)
    expect(synced).toEqual({
      type: 'activity',
      activity: {
        id: 'art-1',
        provenance: { content_hash: 'sha256-art-1' },
        payload: {
          activity_type: 'resource',
          kind: 'image',
          name: 'renamed.png',
          media_type: 'image/png',
          size_bytes: 2048,
          delivery: 'model_input',
          reference: { reference_type: 'artifact', artifact_id: 'art-art-1' },
        },
      },
    })

    let prepareCalled = false
    const doc = await queuedEditorDocument(state.segments, state.files, async () => {
      prepareCalled = true
      throw new Error('should not re-upload recalled artifact')
    })
    expect(prepareCalled).toBe(false)
    expect(doc).toEqual([{ type: 'text', text: 'Inspect' }, synced])
  })

  test('syncResourceComposerNode leaves non-resource activity nodes unchanged', () => {
    const skillNode: JsonValue = {
      type: 'activity',
      activity: {
        id: 'skill-1',
        payload: {
          activity_type: 'skill_reference',
          name: 'code-review',
          skill_id: 'ws-skill-1',
        },
      },
    }
    const synced = syncResourceComposerNode({ filename: 'Skill: code-review', delivery: 'reference' }, skillNode)
    expect(synced).toEqual(skillNode)
  })
})

describe('chat.steerMessage with multimodal ComposerDocument parts', () => {
  const browserGlobals = ['window', 'document', 'localStorage', 'sessionStorage'] as const
  const originalGlobals = new Map(browserGlobals.map((name) => [name, Object.getOwnPropertyDescriptor(globalThis, name)]))
  const originalFetch = globalThis.fetch
  let pinia: Pinia

  function memoryStorage() {
    const values = new Map<string, string>()
    return {
      getItem: (key: string) => values.get(key) ?? null,
      setItem: (key: string, value: string) => values.set(key, value),
      removeItem: (key: string) => values.delete(key),
    }
  }

  beforeEach(() => {
    const values = {
      window: Object.assign(new EventTarget(), {
        location: {
          origin: 'https://agena.test',
          href: 'https://agena.test/chat',
          pathname: '/chat',
          search: '',
          hash: '',
        },
        setTimeout,
        clearTimeout,
      }),
      document: undefined,
      localStorage: memoryStorage(),
      sessionStorage: memoryStorage(),
    }
    for (const name of browserGlobals) {
      Object.defineProperty(globalThis, name, { configurable: true, value: values[name] })
    }
    pinia = createPinia()
    setActivePinia(pinia)
  })

  afterEach(() => {
    disposePinia(pinia)
    setActivePinia(undefined)
    mock.restore()
    globalThis.fetch = originalFetch
    for (const name of browserGlobals) {
      const descriptor = originalGlobals.get(name)
      if (descriptor) Object.defineProperty(globalThis, name, descriptor)
      else Reflect.deleteProperty(globalThis, name)
    }
  })

  test('posts multimodal text and recalled artifact parts to /steer without re-uploading', async () => {
    const requests: Array<{ url: string; method: string; body: unknown }> = []
    const executionState: AgenaExecutionState = {
      session: {
        id: 42,
        version: 3,
        workspace_id: 1,
        state: { kind: 'running', data: { execution: { execution_id: 'exec-1', phase: 'running' } } },
      },
      control_version: 5,
      queued_messages: [],
      pending_interactions: [],
    }

    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input)
      const method = init?.method || 'GET'
      const body = typeof init?.body === 'string' ? JSON.parse(init.body) : undefined
      requests.push({ url, method, body })
      if (url.endsWith('/api/v1/sessions/42/steer') && method === 'POST') {
        return new Response(JSON.stringify(executionState), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        })
      }
      return new Response(JSON.stringify(executionState), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      })
    }) as typeof fetch

    const chat = useChatStore()
    const recalledArtifact = artifactActivityNode('art-steer-1', 'screenshot.png', 'model_input')
    const parts: JsonValue[] = [{ type: 'text', text: 'Focus on this error' }, recalledArtifact]

    const result = await chat.steerMessage('42', parts)

    expect(result?.control_version).toBe(5)
    const steerCall = requests.find((req) => req.url.endsWith('/api/v1/sessions/42/steer'))
    expect(steerCall).toBeDefined()
    expect(steerCall?.method).toBe('POST')
    expect(steerCall?.body).toEqual({ document: parts })
  })

  test('wraps plain string steer input and skips empty input', async () => {
    const requests: Array<{ url: string; body: unknown }> = []
    const executionState: AgenaExecutionState = {
      session: { id: 7, version: 1, workspace_id: 1, state: { kind: 'running', data: {} } },
      control_version: 2,
      queued_messages: [],
      pending_interactions: [],
    }

    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      requests.push({
        url: String(input),
        body: typeof init?.body === 'string' ? JSON.parse(init.body) : undefined,
      })
      return new Response(JSON.stringify(executionState), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      })
    }) as typeof fetch

    const chat = useChatStore()
    expect(await chat.steerMessage('7', '   ')).toBeNull()
    expect(await chat.steerMessage('7', [])).toBeNull()
    expect(requests).toHaveLength(0)

    await chat.steerMessage('7', '  change direction  ')
    expect(requests[0]?.url.endsWith('/api/v1/sessions/7/steer')).toBe(true)
    expect(requests[0]?.body).toEqual({ document: [{ type: 'text', text: 'change direction' }] })
  })

  test('steers the first queued message immediately for both native and ACP sessions', async () => {
    const requests: Array<{ url: string; method: string; body: Record<string, unknown> }> = []
    const acpSessionId = String(2 ** 52 + 19)

    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input)
      if (url.includes('/queue/') && url.endsWith('/steer')) {
        requests.push({
          url,
          method: init?.method ?? 'GET',
          body: typeof init?.body === 'string' ? JSON.parse(init.body) : {},
        })
      }
      const isAcp = url.includes('/api/v1/acp/')
      const executionState: AgenaExecutionState = {
        session: {
          id: isAcp ? Number(acpSessionId) : 42,
          version: 2,
          workspace_id: 1,
          state: { kind: 'running', data: {} },
        },
        control_version: 9,
        queued_messages: [],
        pending_interactions: [],
      }
      return new Response(JSON.stringify(executionState), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      })
    }) as typeof fetch

    const chat = useChatStore()
    await chat.steerQueuedMessage('42', 'exec-native-1')
    await chat.steerQueuedMessage(acpSessionId, 'exec-acp-1')

    expect(requests).toHaveLength(2)
    expect(requests[0]?.url.endsWith('/api/v1/sessions/42/queue/exec-native-1/steer')).toBe(true)
    expect(requests[0]?.method).toBe('POST')
    expect(typeof requests[0]?.body.request_id).toBe('string')
    expect(requests[1]?.url.endsWith(`/api/v1/acp/sessions/${acpSessionId}/queue/exec-acp-1/steer`)).toBe(true)
    expect(requests[1]?.method).toBe('POST')
    expect(typeof requests[1]?.body.request_id).toBe('string')
  })
})

describe('queue chip i18n coverage', () => {
  test('all 7 locales define and compile queue chip and recall strings cleanly', () => {
    const locales = {
      'en-US': enUS,
      'zh-CN': zhCN,
      'ar-SA': arSA,
      'es-ES': esES,
      'fr-FR': frFR,
      'hi-IN': hiIN,
      'pt-BR': ptBR,
    }
    const i18n = createI18n({
      legacy: false,
      locale: 'en-US',
      messages: locales,
      missingWarn: false,
      fallbackWarn: false,
    })

    for (const locale of Object.keys(locales) as Array<keyof typeof locales>) {
      i18n.global.locale.value = locale
      expect(i18n.global.t('chat.page.queue.chipLabel', { count: 2 })).toContain('2')
      expect(i18n.global.t('chat.page.queue.chipLabelPaused', { count: 3 })).toContain('3')
      expect(i18n.global.t('chat.page.queue.pausedStatus')).not.toBe('chat.page.queue.pausedStatus')
      expect(i18n.global.t('chat.page.queue.recall')).not.toBe('chat.page.queue.recall')
      expect(i18n.global.t('chat.page.queue.steerNow')).not.toBe('chat.page.queue.steerNow')
    }
  })
})
