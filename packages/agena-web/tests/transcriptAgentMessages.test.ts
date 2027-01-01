import { expect, test } from 'bun:test'
import { normalizeAgenaPart } from '../src/stores/chat/api'
import { projectTranscriptBlocks } from '../src/pages/chat/transcriptProjection'

test('a message delivered by a child remains a collapsible notice beside the parent answer', () => {
  const detail = 'Found the files.\n\nThe full report follows.'
  const agentMessage = normalizeAgenaPart('13', '7', '5', {
    kind: 'system_notification',
    role: 'assistant',
    state: 'completed',
    content: {
      operation_kind: 'agent_message',
      operation_id: '91',
      sender_name: 'worker',
      summary: 'Found the files.',
      detail,
      body: `Message from worker (91):\n${detail}`,
    },
  })!
  const [message] = projectTranscriptBlocks(
    [
      {
        info: { id: '5', role: 'assistant' },
        parts: [{ id: '12', agenaKind: 'text', text: 'Done.' }, agentMessage],
      },
    ],
    { showReasoning: true, labels: { agentMessage: '子会话消息' } },
  )

  expect(message?.displayParts.map((part) => part.kind)).toEqual(['answer', 'notice'])
  expect(message?.displayParts[1]).toMatchObject({
    title: '子会话消息 · worker',
    summary: 'Found the files.',
    toggleable: true,
    defaultExpanded: false,
    copyText: `子会话消息 · worker\n${detail}`,
  })
})

test('projects <task_notification> wakeup user message as collapsed system_notification notice part', () => {
  const blocks = projectTranscriptBlocks([
    {
      info: { id: 'u-wakeup', role: 'user' },
      parts: [
        {
          id: 'p-wakeup',
          type: 'text',
          agenaKind: 'text',
          agenaRole: 'user',
          text:
            '<task_notification>\n' +
            '[shell proc_acp_6930276051582977_1166 | status: completed]\n' +
            'Command "echo hi" completed (exit code 0)\n\n' +
            'Output tail:\nhi\n' +
            '</task_notification>\n' +
            'Continue the task if follow-up action is needed based on this background event, or concisely report the outcome. Do not treat this as a new user chat message.',
        },
      ],
    },
  ])
  expect(blocks).toHaveLength(1)
  const block = blocks[0]!
  expect(block.kind).toBe('message')
  if (block.kind !== 'message') return
  expect(block.displayParts).toHaveLength(1)
  expect(block.displayParts[0]).toMatchObject({
    kind: 'notice',
    title: 'shell:proc_acp_6930276051582977_1166',
    summary: 'Command "echo hi" completed (exit code 0)',
    defaultExpanded: false,
  })
})
