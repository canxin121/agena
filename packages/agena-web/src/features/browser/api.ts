import type { InjectionKey } from 'vue'
import { apiJson } from '@/lib/api'

export const browserTakeoverKind = 'browser_takeover'
export const openBrowserKey: InjectionKey<(sessionId: string, pageId?: string) => void> = Symbol('openBrowser')

export type BrowserState = {
  kind: 'state'
  tabs: Array<{ page_id: string; opener_page_id: string | null; title: string }>
  human_control: boolean
  help: { page_id: string; reason: string; ready_to_resume: boolean } | null
}

export type BrowserFrame = {
  kind: 'frame'
  jpeg?: string
  objectUrl?: string
  origin: string
  width: number
  height: number
  dialog: { kind: string; message: string } | null
}

type Point = { x: number; y: number; modifiers: number }
export type BrowserInput =
  | (Point & {
      kind: 'pointer'
      action: 'down' | 'up' | 'move'
      button: 'none' | 'left' | 'middle' | 'right'
      buttons: number
      clicks: number
    })
  | (Point & { kind: 'wheel'; delta_x: number; delta_y: number })
  | { kind: 'key'; down: boolean; key: string; code: string; key_code: number; modifiers: number; repeat: boolean }
  | { kind: 'text'; text: string }
  | { kind: 'dialog'; accept: boolean; text?: string }

export type BrowserContextTab = {
  page_id: string
  opener_page_id: string | null
  title: string
  url: string
  owner_session_id: number | null
  keep_alive?: boolean
  help: { page_id: string; reason: string; ready_to_resume: boolean } | null
}

export type BrowserContextSummary = {
  context_id: string
  name: string | null
  scope: 'session' | 'workspace' | 'bot' | 'global' | string
  default: boolean
  persistent: boolean
  running: boolean
  keep_alive: boolean
  human_control: boolean
  owner_session_id: number | null
  tabs: BrowserContextTab[]
}

export type BrowserOverview = {
  kind: 'overview'
  browser_running: boolean
  contexts: BrowserContextSummary[]
  human_control: boolean
}

type BrowserCommand =
  | { kind: 'frame'; page_id: string; control_id?: string; thumbnail?: boolean }
  | { kind: 'take_control'; page_id?: string }
  | { kind: 'input'; page_id: string; control_id: string; events: BrowserInput[] }
  | { kind: 'return_control'; control_id: string; page_id?: string }
  | { kind: 'close'; control_id: string }
  | { kind: 'create_context'; name: string; persistent?: boolean; keep_alive?: boolean }
  | { kind: 'rename_context'; context_id: string; name: string }
  | { kind: 'close_context'; context_id: string }
  | { kind: 'open_tab'; context_id: string; url?: string }
  | { kind: 'close_tab'; page_id: string }
  | { kind: 'navigate'; page_id: string; url: string; control_id?: string }
  | { kind: 'back'; page_id: string; control_id?: string }
  | { kind: 'forward'; page_id: string; control_id?: string }
  | { kind: 'reload'; page_id: string; control_id?: string }
  | { kind: 'set_tab_keep_alive'; page_id: string; keep_alive: boolean }
  | { kind: 'set_context_keep_alive'; context_id: string; keep_alive: boolean }

type CommandResult =
  | BrowserFrame
  | { kind: 'control'; control_id: string }
  | { kind: 'tab_opened'; page_id: string; context_id: string }
  | { kind: 'done' }

const browserUrl = (sessionId: string) => `/api/v1/sessions/${encodeURIComponent(sessionId)}/browser`
const globalBrowserUrl = '/api/v1/browser'

export function readBrowserState(sessionId: string, signal: AbortSignal) {
  return apiJson<BrowserState>(browserUrl(sessionId), { signal, cache: 'no-store' })
}

export function browserCommand(sessionId: string, command: BrowserCommand, signal?: AbortSignal) {
  return apiJson<CommandResult>(browserUrl(sessionId), {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(command),
    signal,
    cache: 'no-store',
  })
}

export function readAllBrowsers(signal?: AbortSignal) {
  return apiJson<BrowserOverview>(globalBrowserUrl, { signal, cache: 'no-store' })
}

export function globalBrowserCommand(command: BrowserCommand, signal?: AbortSignal) {
  return apiJson<CommandResult>(globalBrowserUrl, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(command),
    signal,
    cache: 'no-store',
  })
}
