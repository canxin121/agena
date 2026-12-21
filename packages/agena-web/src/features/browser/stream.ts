import { apiUrl } from '@/lib/api'
import { readActiveServerAuthToken } from '@/lib/serverAuthToken'
import type { BrowserFrame, BrowserInput } from './api'

export type BrowserStreamSubscribeOptions = {
  pageId: string
  controlId?: string
  maxWidth?: number
  maxHeight?: number
  quality?: number
  everyNthFrame?: number
}

export type BrowserStreamTabOpenedEvent = {
  pageId: string
  openerPageId: string
  contextId: string
}

export type BrowserStreamCallbacks = {
  onFrame: (frame: BrowserFrame) => void
  onTabOpened?: (event: BrowserStreamTabOpenedEvent) => void
  onError?: (message: string) => void
  onStatusChange?: (connected: boolean) => void
}

const FRAME_MAGIC = [0x41, 0x47, 0x46, 0x52] // "AGFR"

function buildWebSocketUrl(path: string): string {
  const httpUrl = apiUrl(path)
  if (httpUrl.startsWith('https://')) return 'wss://' + httpUrl.slice('https://'.length)
  if (httpUrl.startsWith('http://')) return 'ws://' + httpUrl.slice('http://'.length)
  const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:'
  return `${proto}//${window.location.host}${httpUrl.startsWith('/') ? httpUrl : '/' + httpUrl}`
}

export class BrowserStreamClient {
  private ws: WebSocket | null = null
  private closed = false
  private reconnectTimer: ReturnType<typeof setTimeout> | undefined
  private heartbeatTimer: ReturnType<typeof setInterval> | undefined
  private lastActivityAt = 0
  private reconnectDelay = 300
  private currentSub: BrowserStreamSubscribeOptions | null = null
  private currentObjectUrl = ''
  private lastOrigin = ''
  private lastDialog: { kind: string; message: string } | null = null
  private lastWidth = 1280
  private lastHeight = 720
  private readonly path: string
  private readonly callbacks: BrowserStreamCallbacks

  constructor(path: string, callbacks: BrowserStreamCallbacks) {
    this.path = path
    this.callbacks = callbacks
    this.connect()
  }

  get isOpen(): boolean {
    return this.ws?.readyState === WebSocket.OPEN
  }

  private connect() {
    if (this.closed) return
    const url = buildWebSocketUrl(this.path)
    const token = readActiveServerAuthToken()
    const protocols = token ? ['agena-browser-v1', `agena-auth.${token}`] : ['agena-browser-v1']

    let ws: WebSocket
    try {
      ws = new WebSocket(url, protocols)
    } catch {
      this.scheduleReconnect()
      return
    }
    ws.binaryType = 'arraybuffer'
    this.ws = ws

    ws.onopen = () => {
      if (this.ws !== ws) return
      this.reconnectDelay = 300
      this.lastActivityAt = Date.now()
      this.startHeartbeat(ws)
      this.callbacks.onStatusChange?.(true)
      if (this.currentSub) {
        this.sendSubscribe(this.currentSub)
      }
    }

    ws.onmessage = (event) => {
      if (this.ws !== ws || this.closed) return
      this.lastActivityAt = Date.now()
      if (event.data instanceof ArrayBuffer) {
        this.handleBinaryFrame(event.data)
      } else if (typeof event.data === 'string') {
        this.handleTextMessage(event.data)
      }
    }

    ws.onerror = () => {
      // onclose will handle reconnect
    }

    ws.onclose = () => {
      if (this.ws !== ws) return
      this.stopHeartbeat()
      this.ws = null
      this.callbacks.onStatusChange?.(false)
      this.scheduleReconnect()
    }
  }

  private startHeartbeat(ws: WebSocket) {
    this.stopHeartbeat()
    this.heartbeatTimer = setInterval(() => {
      if (this.closed || this.ws !== ws || ws.readyState !== WebSocket.OPEN) {
        this.stopHeartbeat()
        return
      }
      if (Date.now() - this.lastActivityAt > 60_000) {
        // Half-open TCP connection; force close so onclose triggers reconnect.
        try {
          ws.close()
        } catch {
          // ignore
        }
        return
      }
      this.sendJson({ kind: 'ping' })
    }, 25_000)
  }

  private stopHeartbeat() {
    if (this.heartbeatTimer !== undefined) {
      clearInterval(this.heartbeatTimer)
      this.heartbeatTimer = undefined
    }
  }

  private scheduleReconnect() {
    if (this.closed || this.reconnectTimer !== undefined) return
    const delay = this.reconnectDelay
    this.reconnectDelay = Math.min(this.reconnectDelay * 2, 3000)
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = undefined
      this.connect()
    }, delay)
  }

  private handleBinaryFrame(buffer: ArrayBuffer) {
    if (buffer.byteLength <= 12) return
    const header = new Uint8Array(buffer, 0, 12)
    if (
      header[0] !== FRAME_MAGIC[0] ||
      header[1] !== FRAME_MAGIC[1] ||
      header[2] !== FRAME_MAGIC[2] ||
      header[3] !== FRAME_MAGIC[3]
    ) {
      return
    }
    const view = new DataView(buffer, 0, 12)
    const width = view.getUint16(4, false) || this.lastWidth
    const height = view.getUint16(6, false) || this.lastHeight
    this.lastWidth = width
    this.lastHeight = height

    const jpegSlice = new Uint8Array(buffer, 12)
    const blob = new Blob([jpegSlice], { type: 'image/jpeg' })
    const nextUrl = URL.createObjectURL(blob)
    const prevUrl = this.currentObjectUrl
    this.currentObjectUrl = nextUrl

    this.callbacks.onFrame({
      kind: 'frame',
      objectUrl: nextUrl,
      origin: this.lastOrigin,
      width,
      height,
      dialog: this.lastDialog,
    })

    if (prevUrl) {
      // Revoke via timer (or immediately when hidden) so background tabs never leak Blob URLs.
      if (typeof document !== 'undefined' && document.hidden) {
        URL.revokeObjectURL(prevUrl)
      } else {
        setTimeout(() => URL.revokeObjectURL(prevUrl), 500)
      }
    }
  }

  private handleTextMessage(raw: string) {
    try {
      const msg = JSON.parse(raw)
      if (msg.kind === 'meta') {
        this.lastOrigin = typeof msg.origin === 'string' ? msg.origin : ''
        this.lastDialog = msg.dialog ?? null
        if (typeof msg.width === 'number' && msg.width > 0) this.lastWidth = msg.width
        if (typeof msg.height === 'number' && msg.height > 0) this.lastHeight = msg.height
        if (this.currentObjectUrl || this.lastDialog) {
          this.callbacks.onFrame({
            kind: 'frame',
            objectUrl: this.currentObjectUrl || undefined,
            origin: this.lastOrigin,
            width: this.lastWidth,
            height: this.lastHeight,
            dialog: this.lastDialog,
          })
        }
      } else if (
        msg.kind === 'tab_opened' &&
        typeof msg.page_id === 'string' &&
        typeof msg.opener_page_id === 'string'
      ) {
        this.callbacks.onTabOpened?.({
          pageId: msg.page_id,
          openerPageId: msg.opener_page_id,
          contextId: typeof msg.context_id === 'string' ? msg.context_id : '',
        })
      } else if (msg.kind === 'error' && typeof msg.message === 'string') {
        this.callbacks.onError?.(msg.message)
      }
    } catch {
      // ignore malformed text frames
    }
  }

  private sendJson(payload: unknown): boolean {
    if (this.ws?.readyState !== WebSocket.OPEN) return false
    try {
      this.ws.send(JSON.stringify(payload))
      return true
    } catch {
      return false
    }
  }

  private sendSubscribe(opts: BrowserStreamSubscribeOptions) {
    this.sendJson({
      kind: 'subscribe',
      page_id: opts.pageId,
      control_id: opts.controlId || undefined,
      max_width: opts.maxWidth,
      max_height: opts.maxHeight,
      quality: opts.quality,
      every_nth_frame: opts.everyNthFrame,
    })
  }

  subscribe(opts: BrowserStreamSubscribeOptions) {
    const pageChanged = this.currentSub?.pageId !== opts.pageId
    this.currentSub = opts
    this.lastDialog = null
    if (pageChanged && this.currentObjectUrl) {
      const old = this.currentObjectUrl
      this.currentObjectUrl = ''
      setTimeout(() => URL.revokeObjectURL(old), 500)
    }
    this.sendSubscribe(opts)
  }

  resize(pageId: string, width: number, height: number) {
    if (this.currentSub && this.currentSub.pageId === pageId) {
      this.currentSub = { ...this.currentSub, maxWidth: width, maxHeight: height }
    }
    this.sendJson({
      kind: 'resize',
      page_id: pageId,
      width: Math.round(width),
      height: Math.round(height),
    })
  }

  sendInput(pageId: string, controlId: string, events: BrowserInput[]): boolean {
    return this.sendJson({
      kind: 'input',
      page_id: pageId,
      control_id: controlId,
      events,
    })
  }

  close() {
    this.closed = true
    this.stopHeartbeat()
    if (this.reconnectTimer !== undefined) {
      clearTimeout(this.reconnectTimer)
      this.reconnectTimer = undefined
    }
    if (this.ws) {
      try {
        this.ws.close()
      } catch {
        // ignore
      }
      this.ws = null
    }
    if (this.currentObjectUrl) {
      URL.revokeObjectURL(this.currentObjectUrl)
      this.currentObjectUrl = ''
    }
  }
}
