import { describe, expect, test } from 'bun:test'
import { isPlainSubmitShortcut, isSteerShortcut, isStopRunShortcut } from '../src/pages/chat/chatShortcuts'
import { CLIENT_COMMAND_ACTIONS } from '../src/pages/chat/chatCommandsCatalog'

describe('chat keyboard shortcuts', () => {
  test('Ctrl+. stops the run without matching copy shortcuts', () => {
    expect(isStopRunShortcut({ key: '.', ctrlKey: true })).toBe(true)
    expect(isStopRunShortcut({ code: 'Period', ctrlKey: true })).toBe(true)
    expect(isStopRunShortcut({ key: '.', ctrlKey: true, shiftKey: true })).toBe(false)
    expect(isStopRunShortcut({ key: '.', ctrlKey: true, metaKey: true })).toBe(false)
    expect(isStopRunShortcut({ key: '.', metaKey: true })).toBe(false)
    expect(isStopRunShortcut({ key: '.', ctrlKey: true, altKey: true })).toBe(false)
    expect(isStopRunShortcut({ key: 'x', ctrlKey: true })).toBe(false)
  })

  test('Enter sends and queues; Alt+Enter steers', () => {
    expect(isPlainSubmitShortcut({ key: 'Enter' })).toBe(true)
    expect(isPlainSubmitShortcut({ key: 'Enter', shiftKey: true })).toBe(false)
    expect(isPlainSubmitShortcut({ key: 'Enter', ctrlKey: true })).toBe(false)
    expect(isPlainSubmitShortcut({ key: 'Enter', altKey: true })).toBe(false)
    expect(isSteerShortcut({ key: 'Enter', altKey: true })).toBe(true)
    expect(isSteerShortcut({ key: 'Enter', altKey: true, shiftKey: true })).toBe(false)
    expect(isSteerShortcut({ key: 'Enter' })).toBe(false)
  })

  test('the web catalog implements the published stop action', () => {
    expect(CLIENT_COMMAND_ACTIONS).toContain('stop')
  })
})
