import { shallowReactive, shallowRef } from 'vue'

export const TERMINAL_OUTPUT_MAX_BYTES = 256 * 1024
const encoder = new TextEncoder()

type OutputChunk = { text: string; bytes: number; next?: OutputChunk }

export class TerminalOutputBuffer {
  #first?: OutputChunk
  #last?: OutputChunk
  #bytes = 0
  #evicted = shallowRef(false)
  #maxBytes: number

  constructor(maxBytes = TERMINAL_OUTPUT_MAX_BYTES) {
    this.#maxBytes = maxBytes
  }

  get byteLength(): number {
    return this.#bytes
  }

  get evicted(): boolean {
    return this.#evicted.value
  }

  append(text: string): void {
    if (!text) return
    const chunk: OutputChunk = { text, bytes: encoder.encode(text).byteLength }
    if (this.#last) this.#last.next = chunk
    else this.#first = chunk
    this.#last = chunk
    this.#bytes += chunk.bytes

    // Keep at least the newest chunk intact, including any terminal escape sequences.
    while (this.#first?.next && this.#bytes > this.#maxBytes) {
      this.#bytes -= this.#first.bytes
      this.#first = this.#first.next
      this.#evicted.value = true
    }
  }

  text(): string {
    const chunks: string[] = []
    for (let chunk = this.#first; chunk; chunk = chunk.next) chunks.push(chunk.text)
    return chunks.join('')
  }
}

export function createTerminalOutputBuffers() {
  const buffers = shallowReactive(new Map<string, TerminalOutputBuffer>())
  return {
    append(sessionId: string, text: string) {
      if (!text) return
      let buffer = buffers.get(sessionId)
      if (!buffer) {
        buffer = new TerminalOutputBuffer()
        buffers.set(sessionId, buffer)
      }
      buffer.append(text)
    },
    get: (sessionId: string) => buffers.get(sessionId),
    delete: (sessionId: string) => buffers.delete(sessionId),
    clear: () => buffers.clear(),
  }
}
