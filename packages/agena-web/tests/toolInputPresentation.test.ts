import { describe, expect, test } from 'bun:test'
import { normalizeAgenaPart } from '../src/stores/chat/api'
import { projectLocalPart } from '../src/pages/chat/transcriptProjection'
import {
  operationCommandMarkdown,
  operationInput,
  operationPresentationBlocks,
  structuredValueMarkdown,
} from '../src/pages/chat/transcriptPartPresentation'
import type { TranscriptDisplayPart } from '../src/components/chat/messageList.types'
import { renderMarkdown } from '../src/lib/markdown'
import type { JsonObject, JsonValue } from '../src/types/json'

const input = {
  command: "printf '%s\\n' 'hello'\npwd",
  workdir: '/workspace',
  description: '{"literal":"keep this JSON text"}',
  reads: ['.'],
  writes: [],
  network: [],
}
const commandMarkdown = `\`\`\`sh\n${input.command}\n\`\`\`\n`

function renderedCodeBlocks(markdown: string): string[] {
  const entities: Record<string, string> = { amp: '&', lt: '<', gt: '>', quot: '"' }
  return [...renderMarkdown(markdown).matchAll(/<pre\b[^>]*>\s*<code\b[^>]*>([\s\S]*?)<\/code>\s*<\/pre>/g)].map(
    (match) =>
      match[1]!.replace(/<[^>]*>/g, '').replace(/&(amp|lt|gt|quot|#(?:x[0-9a-f]+|\d+));/gi, (entity, name: string) => {
        if (!name.startsWith('#')) return entities[name.toLowerCase()] ?? entity
        const hex = name[1]?.toLowerCase() === 'x'
        return String.fromCodePoint(Number.parseInt(name.slice(hex ? 2 : 1), hex ? 16 : 10))
      }),
  )
}

function providerCall(wireInput: string): JsonObject {
  return {
    function: 'tools_call',
    arguments: {
      fields: [
        { name: 'tool', value: { kind: 'text', value: 'shell.exec' } },
        { name: 'input', value: { kind: 'text', value: wireInput } },
      ],
    },
  }
}

function projectTool(content: JsonObject, state = 'running') {
  const normalized = normalizeAgenaPart('42', '7', '11', {
    part_id: 42,
    run_id: 11,
    kind: 'tool_call',
    role: 'assistant',
    state,
    content: { name: 'shell.exec', call_id: 42, ...content },
    sections: [],
    presentation: { title: 'shell.exec', summary: '', blocks: [] },
  })
  if (!normalized) throw new Error('tool_call normalization returned no part')
  return { normalized, display: projectLocalPart(normalized, 'assistant') }
}

function inputPresentation(display: TranscriptDisplayPart, value = display.source.agenaContent?.input) {
  const input = operationInput(value)
  return {
    input,
    inputMarkdown: input === null ? '' : structuredValueMarkdown(input),
    commandMarkdown: operationCommandMarkdown(input, operationPresentationBlocks(display.source.agenaPresentation)),
  }
}

describe('tool input wire forms reach the transcript', () => {
  for (const [form, wireInput] of [
    ['object', input],
    ['JSON string', JSON.stringify(input)],
  ] as const) {
    test(`${form} input survives normalization, display and copy`, () => {
      const { normalized, display } = projectTool({ input: wireInput })
      expect(normalized.state).toMatchObject({ input })
      expect(display.kind).toBe('operation')

      const operation = inputPresentation(display)
      expect(operation.input).toEqual(input)
      expect(operation.commandMarkdown).toBe(commandMarkdown)
      expect(renderedCodeBlocks(operation.inputMarkdown)).toContain(`${input.command}\n`)
      expect(operation.inputMarkdown).toContain(input.description)
      expect(display.copyText).toContain(`Input\n${JSON.stringify(input, null, 2)}`)

      // Decoding input must not parse literal JSON text in an argument or
      // rewrite the source envelope while deriving a display value.
      expect(normalized.agenaContent).toMatchObject({ input: wireInput })
    })
  }

  test('omitted input stays lazy even when the provider envelope contains arguments', () => {
    const toolApiCall = providerCall(JSON.stringify(input))
    const { normalized, display } = projectTool({ tool_api_call: toolApiCall })

    expect(normalized.agenaContent).not.toHaveProperty('input')
    expect(inputPresentation(display).input).toBeNull()
    expect(inputPresentation(display).commandMarkdown).toBe('')
    expect(display.copyText).not.toContain('Input\n')

    for (const wireInput of [input, JSON.stringify(input)]) {
      const operation = inputPresentation(display, wireInput)
      expect(operation.input).toEqual(input)
      expect(operation.commandMarkdown).toBe(commandMarkdown)
      expect(renderedCodeBlocks(operation.inputMarkdown)).toContain(`${input.command}\n`)
    }

    // A loaded child section is local presentation state, not a mutation of
    // the omitted transcript snapshot or its provider envelope.
    expect(normalized.agenaContent).not.toHaveProperty('input')
    expect(normalized.agenaContent).toMatchObject({ tool_api_call: toolApiCall })
    expect(display.copyText).not.toContain('Input\n')
  })

  test('the fetched input section replaces a stale snapshot for either wire form', () => {
    const staleInput = { command: 'echo stale snapshot' }
    const { display } = projectTool({ input: staleInput }, 'completed')

    for (const wireInput of [input, JSON.stringify(input)]) {
      const operation = inputPresentation(display, wireInput)
      expect(operation.input).toEqual(input)
      expect(operation.commandMarkdown).toBe(commandMarkdown)
      expect(operation.inputMarkdown).not.toContain(staleInput.command)
    }

    for (const emptyInput of [{}, '{}', null] satisfies JsonValue[]) {
      const operation = inputPresentation(display, emptyInput)
      expect(operation.input).toBeNull()
      expect(operation.commandMarkdown).toBe('')
      expect(operation.inputMarkdown).toBe('')
    }
  })

  test('canonical input takes precedence over raw provider arguments, including an empty object', () => {
    const toolApiCall = providerCall('{"command":"echo raw provider arguments"}')
    for (const wireInput of [input, JSON.stringify(input)]) {
      const { normalized, display } = projectTool({ input: wireInput, tool_api_call: toolApiCall })
      expect(normalized.state).toMatchObject({ input })
      expect(inputPresentation(display).commandMarkdown).toBe(commandMarkdown)
      expect(display.copyText).not.toContain('echo raw provider arguments')
    }
    for (const emptyInput of [{}, '{}']) {
      const { normalized, display } = projectTool({ input: emptyInput, tool_api_call: toolApiCall })
      expect(normalized.state).toMatchObject({ input: {} })
      expect(inputPresentation(display).input).toBeNull()
      expect(inputPresentation(display).commandMarkdown).toBe('')
      expect(display.copyText).not.toContain('Input\n')
    }
  })

  test('real Markdown rendering preserves multiline commands and nested code fences verbatim', () => {
    const command = "printf '%s\\n' '中文 🌱'\ncat <<'EOF'\n``` & <tag> \"quoted\" `literal` \\path\nEOF"
    const markdown = structuredValueMarkdown({ command, nested: { scripts: [command] } })
    expect(renderedCodeBlocks(markdown)).toEqual([`${command}\n`, `${command}\n`])
  })

  test('ordinary input and legacy JSON strings preserve objects shaped like structured envelopes', () => {
    const literal = {
      kind: 'text',
      value: '`|value| `',
      fields: [{ name: 'example', value: { kind: 'text', value: 'ok' } }],
      elapsed_ms: 15,
      'key `|*': 'line one\nline two',
    }
    for (const wire of [literal, JSON.stringify(literal)]) {
      const { normalized, display } = projectTool({ input: wire })
      const operation = inputPresentation(display)
      expect(operation.input).toEqual(literal)
      expect(normalized.state).toMatchObject({ input: literal })
      expect(display.copyText).toContain(JSON.stringify(literal, null, 2))
      const html = renderMarkdown(operation.inputMarkdown)
      expect(html).toContain('<code>key `|*</code>')
      expect(html).toContain('<code>`|value| `</code>')
      expect(html).toContain('<code>elapsed_ms</code>')
      expect(renderedCodeBlocks(operation.inputMarkdown)).toContain('line one\nline two\n')
    }
  })

  test('only the typed invocation input decodes structured values, keeping decoded keys literal afterward', () => {
    const invocation = {
      name: 'shell.exec',
      input: {
        fields: [
          { name: 'kind', value: { kind: 'text', value: 'text' } },
          { name: 'value', value: { kind: 'text', value: 'ok' } },
          { name: 'fields', value: { kind: 'array', items: [{ kind: 'integer', value: 15 }, { kind: 'null' }] } },
          { name: '  key  ', value: { kind: 'number', value: '0.000000001234567890123456789' } },
        ],
      },
    }
    const literal = { kind: 'text', value: 'ok', fields: [15, null], '  key  ': '0.000000001234567890123456789' }
    const { normalized, display } = projectTool({ invocation })
    expect(normalized.state).toMatchObject({ input: literal })
    const operation = inputPresentation(display)
    expect(operation.input).toEqual(literal)
    expect(renderMarkdown(operation.inputMarkdown)).toContain('<code>fields</code>')
    expect(inputPresentation(projectTool({ invocation, input: {} }).display).input).toBeNull()

    const malformed = {
      ...invocation,
      input: { fields: [{ name: 'x', value: { kind: 'text', value: 'x', extra: 1 } }] },
    }
    expect(inputPresentation(projectTool({ invocation: malformed }).display).input).toBeNull()
  })

  test('external ACP raw_input.CommandLine renders a live shell command block when running', () => {
    const acpInput = {
      agent: 'antigravity',
      name: 'run_command',
      kind: 'execute',
      raw_input: {
        CommandLine: 'echo acp_live_cmd',
        toolSummary: 'Run live echo',
      },
    }
    const { display } = projectTool({ name: 'Antigravity · echo acp_live_cmd', input: acpInput }, 'running')
    const operation = inputPresentation(display)
    expect(operation.commandMarkdown).toBe('```sh\necho acp_live_cmd\n```\n')
  })
})
