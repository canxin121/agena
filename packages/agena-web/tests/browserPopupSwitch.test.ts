import { expect, test } from 'bun:test'
import { findNewlyOpenedPopup } from '../src/features/browser/popupSwitch'

test('ignores pre-existing popups on initial load when knownTabIds is empty', () => {
  const tabs = [
    { page_id: 'tab-1', opener_page_id: null },
    { page_id: 'tab-2', opener_page_id: 'tab-1' },
  ]
  expect(findNewlyOpenedPopup(tabs, 'tab-1', new Set())).toBeNull()
})

test('selects a newly opened popup from the active tab', () => {
  const known = new Set(['tab-1'])
  const tabs = [
    { page_id: 'tab-1', opener_page_id: null },
    { page_id: 'tab-2', opener_page_id: 'tab-1' },
  ]
  expect(findNewlyOpenedPopup(tabs, 'tab-1', known)).toBe('tab-2')
})

test('picks the newest popup when multiple popups open from the active tab', () => {
  const known = new Set(['tab-1'])
  const tabs = [
    { page_id: 'tab-1', opener_page_id: null },
    { page_id: 'tab-2', opener_page_id: 'tab-1' },
    { page_id: 'tab-3', opener_page_id: 'tab-1' },
  ]
  expect(findNewlyOpenedPopup(tabs, 'tab-1', known)).toBe('tab-3')
})

test('ignores new tabs opened by other tabs or without an opener', () => {
  const known = new Set(['tab-1', 'tab-2'])
  const tabs = [
    { page_id: 'tab-1', opener_page_id: null },
    { page_id: 'tab-2', opener_page_id: null },
    { page_id: 'tab-3', opener_page_id: 'tab-2' },
    { page_id: 'tab-4', opener_page_id: null },
  ]
  expect(findNewlyOpenedPopup(tabs, 'tab-1', known)).toBeNull()
})

test('does not bounce back to an already-known popup after returning to opener', () => {
  const known = new Set(['tab-1', 'tab-2'])
  const tabs = [
    { page_id: 'tab-1', opener_page_id: null },
    { page_id: 'tab-2', opener_page_id: 'tab-1' },
  ]
  expect(findNewlyOpenedPopup(tabs, 'tab-1', known)).toBeNull()
})
