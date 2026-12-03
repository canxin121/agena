import { describe, expect, test } from 'bun:test'
import {
  interactionQuestionOptions,
  interactionPresentationFromAttention,
  permissionOutcomeLabel,
  permissionPresentationFromAttention,
  pendingInteractionPresentationFromAttention,
  operationPresentation,
  type InteractionQuestionPresentation,
} from '../src/pages/chat/transcriptPartPresentation'
import { i18n } from '../src/i18n'
import { foldTranscriptReply } from '../src/pages/chat/transcriptActivityFolding'
import { partHasPendingInteraction, projectLocalPart } from '../src/pages/chat/transcriptProjection'

const question: InteractionQuestionPresentation = {
  questionId: '0',
  header: 'Choice',
  question: 'Which option?',
  multiple: false,
  allowCustom: true,
  optional: false,
  options: [
    { label: 'Custom', description: 'A literal named choice' },
    { label: 'Type your own answer', description: 'Another literal choice' },
  ],
}

describe('current interaction contracts', () => {
  test('literal custom labels remain ordinary choices and the generated editor has a distinct identity', () => {
    const options = interactionQuestionOptions(question)
    expect(options.filter((option) => !option.synthetic).map((option) => option.custom)).toEqual([false, false])
    expect(options.filter((option) => option.custom)).toHaveLength(1)
    expect(new Set(options.map((option) => option.label)).size).toBe(options.length)
    expect(interactionQuestionOptions({ ...question, allowCustom: false }).some((option) => option.custom)).toBe(false)
    const explicit = interactionQuestionOptions({
      ...question,
      options: [{ label: 'Feedback', description: '', custom: true }],
    })
    expect(explicit).toEqual([{ label: 'Feedback', description: '', custom: true, synthetic: false }])
  })

  test('pending request envelopes preserve input kind and current custom flags', () => {
    const attention = {
      kind: 'question' as const,
      payload: {
        properties: {
          id: 'same-request',
          request: {
            request_id: 'same-request',
            kind: 'user_input',
            input_kind: 'review',
            questions: [
              {
                header: 'Review',
                question: 'Proceed?',
                options: [{ label: 'Feedback', description: '', custom: true }],
                allow_custom: true,
                optional: true,
              },
            ],
          },
        },
      },
    }
    const view = interactionPresentationFromAttention(attention)!
    expect(view.kind).toBe('review')
    expect(view.requestId).toBe('same-request')
    expect(view.questions[0]?.options[0]?.custom).toBe(true)
    expect(view.questions[0]?.optional).toBe(true)
    expect(pendingInteractionPresentationFromAttention(attention, new Set(['same-request']))).toBeNull()
    expect(pendingInteractionPresentationFromAttention(attention, new Set())?.interaction).toEqual(view)
    expect(
      permissionPresentationFromAttention({
        kind: 'permission',
        payload: {
          properties: {
            request: {
              request_id: 'permission-id',
              kind: 'permission',
              action: { kind: 'network_access', target: 'example.test' },
            },
          },
        },
      }),
    ).toMatchObject({
      requestId: 'permission-id',
      action: 'network example.test',
      outcome: { kind: 'awaiting_approval' },
    })
  })

  test('permission decisions use wire outcome keys in localized status labels', () => {
    const view = operationPresentation(
      projectLocalPart(
        {
          id: '12',
          agenaKind: 'tool_call',
          partState: 'policy_denied',
          agenaContent: {
            authorization: {
              permissions: [
                { request: { request_id: 'deny' }, reply: { kind: 'deny_always' } },
                { request: { request_id: 'future' }, reply: { kind: 'future_kind' } },
                { request: { request_id: 'no-reply' } },
              ],
            },
          },
        },
        'assistant',
      ),
    )
    expect(view.permissions.map(({ outcome }) => outcome)).toEqual([
      { kind: 'deny_always' },
      { kind: 'other_reply', replyKind: 'future_kind' },
      { kind: 'part_status', status: 'policy_denied' },
    ])
    expect(view.permissions.map(({ outcome }) => permissionOutcomeLabel(outcome))).toEqual([
      i18n.global.t('chat.attention.ui.permissionStatus.deniedPersistently'),
      i18n.global.t('chat.attention.ui.permissionStatus.replied', { kind: 'future_kind' }),
      i18n.global.t('chat.partStatus.policyDenied'),
    ])
  })

  test('pending rows stay visible outside the recent budget without revealing the rows between them', () => {
    const parts = Array.from({ length: 9 }, (_, index) => {
      const pending = index === 1 || index === 7
      return projectLocalPart(
        {
          id: String(index),
          agenaKind: 'tool_call',
          partState: pending ? 'running' : 'completed',
          agenaContent: pending
            ? {
                user_input: { requests: [{ request: { request_id: `request-${index}` } }] },
              }
            : {},
        },
        'assistant',
      )
    })
    const lifecycle = projectLocalPart({ id: 'last', agenaKind: 'assistant_reply_lifecycle' }, 'assistant')
    const folded = foldTranscriptReply([...parts, lifecycle], [], 3, (part) => partHasPendingInteraction(part.source))
    expect(folded.visibleParts.map((part) => part.id)).toEqual(['1', '5', '6', '7', '8', 'last'])
    expect(folded.hiddenCount).toBe(4)
  })

  test('retired unwrapped attention ids do not enable interactive controls', () => {
    for (const payload of [
      { id: 'old' },
      { request_id: 'old' },
      { properties: { id: 'old', questions: [{ question: 'Old' }] } },
      { request: { request_id: 'old' } },
    ]) {
      expect(pendingInteractionPresentationFromAttention({ kind: 'question', payload }, new Set())).toBeNull()
      expect(pendingInteractionPresentationFromAttention({ kind: 'permission', payload }, new Set())).toBeNull()
    }
  })
})
