import { i18n } from '@/i18n'
import { sessionApiPath } from '../../lib/acpSession'
import { apiJson, apiResponse } from '../../lib/api'

export type BtwAnswer = { question?: string | null; text: string; done: boolean; error?: string | null }

export type BtwSessionResource = {
  session_id: number
  parent_session_id: number
  fork_head_part_id?: number | null
}

/** Forks a temporary, hidden read-only `/btw` child session from `parentSessionId` (native or ACP). */
export async function createBtwSession(parentSessionId: string, title?: string): Promise<BtwSessionResource> {
  const cleanTitle = title?.trim()
  return apiJson<BtwSessionResource>(`${sessionApiPath(parentSessionId)}/btw/session`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(cleanTitle ? { title: cleanTitle } : {}),
  })
}

/** Cancels any active run, closes any linked ACP session, and deletes a temporary `/btw` child session. */
export async function disposeBtwSession(childSessionId: string): Promise<void> {
  await apiResponse(`${sessionApiPath(childSessionId)}/btw/session`, {
    method: 'DELETE',
  })
}

export function parseBtwFrame(frame: string): BtwAnswer | null {
  let event = ''
  const data: string[] = []
  for (const line of frame.split(/\r?\n/)) {
    if (line.startsWith('event:')) event = line.slice(6).trim()
    if (line.startsWith('data:')) data.push(line.slice(5).replace(/^ /, ''))
  }
  if (!data.length) return null
  if (event !== 'btw') throw new Error(i18n.global.t('chat.errors.btwUnexpectedEvent'))
  const answer: unknown = JSON.parse(data.join('\n'))
  if (
    !answer ||
    typeof answer !== 'object' ||
    !('text' in answer) ||
    typeof answer.text !== 'string' ||
    !('done' in answer) ||
    typeof answer.done !== 'boolean' ||
    ('question' in answer && answer.question !== null && typeof answer.question !== 'string') ||
    ('error' in answer && answer.error !== null && typeof answer.error !== 'string')
  ) {
    throw new Error(i18n.global.t('chat.errors.btwInvalidAnswer'))
  }
  return answer as BtwAnswer
}

/** Legacy single-turn SSE `/btw` request kept for compatibility. */
export async function askBtw(
  sessionId: string,
  question: string,
  signal: AbortSignal,
  onAnswer: (answer: BtwAnswer) => void,
) {
  const response = await apiResponse(`${sessionApiPath(sessionId)}/btw`, {
    method: 'POST',
    headers: { 'content-type': 'application/json', accept: 'text/event-stream' },
    body: JSON.stringify({ question }),
    signal,
  })
  if (!response.body) throw new Error(i18n.global.t('chat.errors.btwNoStream'))
  const reader = response.body.getReader()
  const decoder = new TextDecoder()
  let pending = ''
  try {
    while (true) {
      let timer: ReturnType<typeof setTimeout> | undefined
      const chunk = await Promise.race([
        reader.read(),
        new Promise<never>((_, reject) => {
          timer = setTimeout(() => reject(new Error(i18n.global.t('chat.errors.btwStreamStalled'))), 60_000)
        }),
      ]).finally(() => clearTimeout(timer))
      if (chunk.done) throw new Error(i18n.global.t('chat.errors.btwStreamEndedEarly'))
      pending += decoder.decode(chunk.value, { stream: true })
      if (pending.length > 4 * 1024 * 1024) throw new Error(i18n.global.t('chat.errors.btwStreamTooLarge'))
      let boundary: RegExpExecArray | null
      while ((boundary = /\r?\n\r?\n/.exec(pending))) {
        const frame = pending.slice(0, boundary.index)
        pending = pending.slice(boundary.index + boundary[0].length)
        const answer = parseBtwFrame(frame)
        if (!answer) continue
        onAnswer(answer)
        if (answer.done) return
      }
    }
  } finally {
    await reader.cancel().catch(() => {})
    reader.releaseLock()
  }
}
