/**
 * Keyboard shortcuts shared by the chat composer and page-level handlers.
 *
 * Match the TUI: Ctrl+. stops the current session run; Alt+Enter steers an
 * active run instead of queueing behind it.
 */
export type ShortcutEventLike = {
  key?: string
  code?: string
  ctrlKey?: boolean
  metaKey?: boolean
  altKey?: boolean
  shiftKey?: boolean
}

export function isStopRunShortcut(event: ShortcutEventLike): boolean {
  if (!event.ctrlKey || event.altKey || event.metaKey || event.shiftKey) return false
  return event.key === '.' || event.code === 'Period'
}

export function isSteerShortcut(event: ShortcutEventLike): boolean {
  return (
    event.key === 'Enter' &&
    Boolean(event.altKey) &&
    !event.ctrlKey &&
    !event.metaKey &&
    !event.shiftKey
  )
}

export function isPlainSubmitShortcut(event: ShortcutEventLike): boolean {
  return (
    event.key === 'Enter' &&
    !event.altKey &&
    !event.ctrlKey &&
    !event.metaKey &&
    !event.shiftKey
  )
}
