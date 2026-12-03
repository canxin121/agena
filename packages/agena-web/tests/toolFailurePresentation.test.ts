import { describe, expect, test } from 'bun:test'
import { i18n } from '../src/i18n'
import { toolFailurePresentation } from '../src/lib/toolFailures'
import { projectLocalPart } from '../src/pages/chat/transcriptProjection'
import {
  errorPresentation,
  operationBodyBlocks,
  operationPresentation,
  operationPresentationBlocks,
} from '../src/pages/chat/transcriptPartPresentation'

const publicProblem = {
  id: '0f9ad8bb-c04c-4e99-a82c-9fabf4411b13',
  code: 'tool.invalid_input',
  category: 'invalid_input',
  responsibility: 'caller',
  retry: 'correct_input',
  recovery: 'none',
  impact: 'request_rejected',
  user: {
    key: 'tool.invalid_input',
    fallback: 'The required file_path argument is missing.',
    detail_key: 'tool.invalid_input.detail',
  },
}

function failedTool(name: string, error: unknown = null, state = 'failed') {
  return projectLocalPart(
    { id: '1145', agenaKind: 'tool_call', partState: state, agenaContent: { name, error, output: null } },
    'assistant',
  )
}

describe('public tool failure presentation', () => {
  test.each([
    ['agena.provider', 'The operation failed. Review the logs for details.'],
    ['shell.exec', "$: Additional properties are not allowed ('cwd', 'timeout_seconds' were unexpected)"],
    ['fs.read', '$: "file_path" is a required property'],
    ['fs.read', 'read target does not exist: artifacts/provider-tools/result.json'],
    ['fs.read_media', "$: Additional properties are not allowed ('file_path' was unexpected)"],
    ['fs.read_media', 'fs.read_media requires an active conversation model route'],
    ['chatgpt.image_understanding', '$: "inputs" is a required property'],
    [
      'chatgpt.image_understanding',
      'cloud media analysis returned HTTP 400 Bad Request; inspect status before retrying',
    ],
  ])('%s exposes the supplied public reason even when Output is null', (name, message) => {
    const problem = { ...publicProblem, user: { ...publicProblem.user, fallback: message } }
    const display = failedTool(name, { failure: problem })
    const original = structuredClone(display.source)
    const operation = operationPresentation(display)
    expect(operation.outcome).toEqual({
      reason: message,
      details: { ...problem, user: { key: problem.user.key, detail_key: problem.user.detail_key } },
    })
    expect(display.source.agenaContent.output).toBeNull()
    expect(display.source).toEqual(original)
  })

  test('the current OperationError exposes only public Failure fields', () => {
    const value = {
      ...publicProblem,
      model: { text: 'PRIVATE_MODEL_SENTINEL', policy: 'PRIVATE_POLICY_SENTINEL' },
      diagnostic: { source: 'PRIVATE_DIAGNOSTIC_SENTINEL' },
      cause: 'PRIVATE_CAUSE_SENTINEL',
      user: { ...publicProblem.user, diagnostic: 'PRIVATE_USER_EXTENSION_SENTINEL' },
    }
    const result = toolFailurePresentation({ failure: value })
    expect(result).toEqual({ message: publicProblem.user.fallback, details: publicProblem })
    expect(JSON.stringify(result)).not.toContain('PRIVATE_')
  })

  test('failed states with absent or malformed public reasons explain the missing information', () => {
    for (const error of [null, undefined, {}, { failure: null }, { failure: { model: { text: 'PRIVATE' } } }]) {
      for (const state of ['failed', 'error']) {
        const operation = operationPresentation(failedTool('fs.read', error, state))
        expect(operation.outcome?.reason).toBe(i18n.global.t('chat.toolDetails.errorUnavailable'))
        expect(JSON.stringify(operation.outcome?.details)).not.toContain('PRIVATE')
      }
    }
  })

  test('successful, running and cancelled tools do not invent failures', () => {
    for (const state of ['completed', 'running', 'in_progress', 'pending', 'cancelled']) {
      const operation = operationPresentation(failedTool('shell.exec', null, state))
      expect(operation.outcome).toBeNull()
    }
  })

  test.each(['policy_denied', 'user_declined', 'capability_unavailable', 'tool_unavailable'])(
    '%s has an outcome whether or not a public reason is recorded',
    (state) => {
      const reason = publicProblem.user.fallback
      const recorded = operationPresentation(failedTool('shell.exec', { failure: publicProblem }, state))
      expect(recorded.outcome?.reason).toBe(reason)
      expect(recorded.outcome?.details).toMatchObject({ code: publicProblem.code, recovery: publicProblem.recovery })
      expect(JSON.stringify(recorded.outcome?.details)).not.toContain(reason)
      expect(operationPresentation(failedTool('shell.exec', null, state)).outcome).toEqual({
        reason: i18n.global.t('chat.toolDetails.outcomeUnavailable'),
        details: null,
      })
    },
  )

  test('retired error envelopes do not become public reasons', () => {
    for (const error of [
      { message: 'PRIVATE_MESSAGE', diagnostic: 'PRIVATE_DIAGNOSTIC' },
      { detail: 'PRIVATE_DETAIL' },
      { failure: { message: 'PRIVATE_MESSAGE' } },
      { problem: publicProblem },
      publicProblem,
    ]) {
      expect(toolFailurePresentation(error)).toEqual({ message: '', details: null })
      const operation = operationPresentation(failedTool('shell.exec', error))
      expect(operation.outcome?.reason).toBe(i18n.global.t('chat.toolDetails.errorUnavailable'))
      expect(JSON.stringify(operation.outcome?.details)).not.toContain('PRIVATE_')
    }
  })

  test('standalone error parts use their public problem, without tool-envelope or message aliases', () => {
    const part = projectLocalPart(
      {
        id: 'failure',
        agenaKind: 'error',
        partState: 'failed',
        agenaContent: {
          problem: {
            ...publicProblem,
            correlation_id: 'RETIRED_ID',
            diagnostic: 'PRIVATE_DIAGNOSTIC',
            model: { text: 'PRIVATE_MODEL' },
          },
          message: 'PRIVATE_MESSAGE',
        },
      },
      'assistant',
    )
    const error = errorPresentation(part)
    expect(error.message).toBe(publicProblem.user.fallback)
    expect(error.correlationId).toBe(publicProblem.id)
    expect(error.details).toEqual(publicProblem)
    expect(JSON.stringify(error)).not.toContain('PRIVATE_')
    expect(part.copyText).toContain(publicProblem.id)
    expect(part.copyText).not.toContain('PRIVATE_')
    expect(part.copyText).not.toContain('RETIRED_ID')

    const unsupported = projectLocalPart(
      {
        id: 'old-failure',
        agenaKind: 'error',
        partState: 'failed',
        agenaContent: { message: 'PRIVATE_MESSAGE', problem: { message: 'PRIVATE_DETAIL' } },
      },
      'assistant',
    )
    expect(errorPresentation(unsupported).message).toBe(i18n.global.t('chat.partStatus.failed'))
    expect(errorPresentation(unsupported).details).toEqual({})
    expect(unsupported.copyText).not.toContain('PRIVATE_')
  })

  test('the main error is not repeated as a body block, but distinct stderr and partial media remain', () => {
    const display = failedTool('shell.exec', { failure: publicProblem })
    display.source.agenaPresentation = {
      blocks: [
        { type: 'text', id: 'failure', text: publicProblem.user.fallback },
        { type: 'log', id: 'stderr', stream: 'stderr', text: 'One input could not be processed.' },
        { type: 'media', id: 'partial', artifact: { uri: 'file:///generated/partial.png', mime: 'image/png' } },
      ],
    }
    const operation = operationPresentation(display)
    expect(operation.outcome?.reason).toBe(publicProblem.user.fallback)
    const blocks = operationBodyBlocks(
      operationPresentationBlocks(display.source.agenaPresentation),
      undefined,
      operation.outcome?.reason,
    )
    expect(blocks.map(({ block }) => block.id)).toEqual(['stderr', 'partial'])
  })
})
