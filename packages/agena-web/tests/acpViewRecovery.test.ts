import { afterEach, describe, expect, test } from 'bun:test'

import {
  hasAcpViewBinding,
  recoverAcpView,
  rememberAcpViewBinding,
  resetAcpViewRecoveryForTests,
} from '../src/lib/acpViewRecovery'

const acpSid = (offset: number) => String(2 ** 52 + offset)

describe('acpViewRecovery', () => {
  afterEach(() => {
    resetAcpViewRecoveryForTests()
  })

  test('retries transient 503 persistence-busy failures up to 3 attempts and recovers', async () => {
    const expiredSid = acpSid(9001)
    const nextSid = acpSid(9002)
    rememberAcpViewBinding({
      sessionId: expiredSid,
      workspaceId: 7,
      agent: 'antigravity',
      nativeId: 'native-agy-1',
      title: 'Fix ACP loading',
    })

    let calls = 0
    const result = await recoverAcpView(expiredSid, {
      retryDelayMs: 1,
      openSession: async () => {
        calls += 1
        if (calls < 3) {
          const err = new Error('persistence busy') as Error & { status?: number }
          err.status = 503
          throw err
        }
        return nextSid
      },
    })

    expect(calls).toBe(3)
    expect(result).toEqual({ sessionId: nextSid, title: 'Fix ACP loading' })
    expect(hasAcpViewBinding(nextSid)).toBe(true)
  })

  test('fails fast and forgets binding on permanent 404', async () => {
    const expiredSid = acpSid(9010)
    rememberAcpViewBinding({
      sessionId: expiredSid,
      workspaceId: 7,
      agent: 'antigravity',
      nativeId: 'native-missing',
    })

    let calls = 0
    const result = await recoverAcpView(expiredSid, {
      retryDelayMs: 1,
      openSession: async () => {
        calls += 1
        const err = new Error('not found') as Error & { status?: number }
        err.status = 404
        throw err
      },
    })

    expect(calls).toBe(1)
    expect(result).toBeNull()
    expect(hasAcpViewBinding(expiredSid)).toBe(false)
  })

  test('preserves binding when recovery reuses the same ephemeral session ID', async () => {
    const sid = acpSid(9020)
    rememberAcpViewBinding({
      sessionId: sid,
      workspaceId: 7,
      agent: 'antigravity',
      nativeId: 'native-active',
      title: 'Active Turn',
    })

    const result = await recoverAcpView(sid, {
      retryDelayMs: 1,
      openSession: async () => sid,
    })

    expect(result).toEqual({ sessionId: sid, title: 'Active Turn' })
    expect(hasAcpViewBinding(sid)).toBe(true)
  })

  test('aborts cleanly without retrying when signal is aborted', async () => {
    const sid = acpSid(9030)
    rememberAcpViewBinding({
      sessionId: sid,
      workspaceId: 7,
      agent: 'antigravity',
      nativeId: 'native-abort',
    })

    const controller = new AbortController()
    let calls = 0
    const result = await recoverAcpView(sid, {
      retryDelayMs: 50,
      signal: controller.signal,
      openSession: async () => {
        calls += 1
        controller.abort()
        const err = new Error('transient') as Error & { status?: number }
        err.status = 503
        throw err
      },
    })

    expect(calls).toBe(1)
    expect(result).toBeNull()
    expect(hasAcpViewBinding(sid)).toBe(true)
  })
})
