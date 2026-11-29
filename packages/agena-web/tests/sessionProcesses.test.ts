import { describe, expect, test } from 'bun:test'
import { composerProcesses, isComposerProcessRunning, type SessionProcess } from '../src/pages/chat/sessionProcesses'
import type { MessageEntry, MessagePart } from '../src/types/chat'

const process: SessionProcess = {
  process_id: 'proc-42',
  command: 'bun run build',
  description: 'Compile',
  status: 'running',
  ready: false,
  started_at_ms: 10,
  output_resource: { resource_id: 'build', kind: 'log' },
}
function part(fields: Partial<MessagePart> = {}): MessagePart {
  return {
    id: '10',
    sessionID: '7',
    messageID: '5',
    agenaKind: 'tool_call',
    type: 'tool',
    tool: 'agena.shell.spawn',
    partState: 'completed',
    agenaContent: { resources: [process.output_resource!] },
    agenaPresentation: { blocks: [{ type: 'shell_process', process_id: process.process_id }] },
    ...fields,
  }
}
const message = (...parts: MessagePart[]): MessageEntry => ({
  info: { id: '5', sessionID: '7', role: 'assistant' },
  parts,
})

describe('composer process discovery', () => {
  test('tracks an active foreground command through streaming and hides it once finished', () => {
    const initial = part({
      tool: 'shell.exec',
      partState: 'in_progress',
      agenaContent: { input: { command: 'bun test' } },
      agenaPresentation: {},
    })
    const rows = (p: MessagePart) => composerProcesses('7', [message(p)], [])
    const initialRow = rows(initial)[0]!
    expect(initialRow.label).toBe('bun test')
    expect(isComposerProcessRunning(initialRow)).toBe(true)

    const streaming = { ...initial, agenaContent: { resources: [process.output_resource!] } }
    const streamingRow = rows(streaming)[0]!
    expect(streamingRow.key).toBe(initialRow.key)

    const finished = {
      ...streaming,
      partState: 'completed',
      agenaPresentation: { blocks: [{ type: 'command', command: 'bun test', exit_code: 0 }] },
    }
    expect(rows(finished)).toEqual([])

    const exitedEarly = {
      ...initial,
      partState: 'running',
      agenaPresentation: { blocks: [{ type: 'command', command: 'bun test', exit_code: 0 }] },
    }
    expect(rows(exitedEarly)).toEqual([])
  })

  test('deduplicates a live managed command and excludes exited or retained historical processes', () => {
    const pending = part({ partState: 'running', agenaPresentation: { blocks: [] } })
    const rows = composerProcesses('7', [message(pending, part())], [process])
    expect(rows).toHaveLength(1)
    expect(rows[0]?.process).toBe(process)
    expect(composerProcesses('7', [message(pending)], [])[0]?.key).toBe(rows[0]?.key)

    // Once the background process is no longer in live shells (retained output only), hide it.
    expect(composerProcesses('7', [message(part())], [])).toEqual([])

    // Live exited/stopped/failed/timed_out status overrides even a stale running part.
    for (const status of ['exited', 'stopped', 'failed', 'timed_out'] as const) {
      const doneProcess: SessionProcess = { ...process, status, exit_code: status === 'exited' ? 0 : 1 }
      expect(composerProcesses('7', [message(pending, part())], [doneProcess])).toEqual([])
    }
  })

  test('shows only running session-owned processes and excludes completed foreground commands', () => {
    const service = {
      ...process,
      process_id: 'service',
      command: 'bun run dev',
      output_resource: null,
    }
    const olderService = {
      ...process,
      process_id: 'watcher',
      command: 'bun run watch',
      started_at_ms: 5,
      output_resource: null,
    }
    const finishedForeground = part({
      id: '20',
      tool: 'agena_shell_exec',
      partState: 'completed',
      createdAt: 100,
      agenaContent: {},
      agenaPresentation: { blocks: [{ type: 'command', command: 'bun test', exit_code: 17 }] },
    })
    const rows = composerProcesses('7', [message(finishedForeground)], [olderService, service])
    expect(rows.map((row) => row.label)).toEqual(['bun run dev', 'bun run watch'])
  })

  test('ignores inherited or foreign parts, unrelated tools and watch updates with no stream', () => {
    const entries = message(
      part({ originSessionId: 9, partState: 'running' }),
      part({ sessionID: '9', partState: 'running' }),
      part({ tool: 'other.exec', partState: 'running' }),
      part({ tool: 'agena.monitor.start', partState: 'running' }),
      part({ tool: 'shell.watch', partState: 'running', agenaContent: {}, agenaPresentation: {} }),
    )
    expect(composerProcesses('7', [entries], [])).toEqual([])
  })
})
