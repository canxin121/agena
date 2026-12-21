export type PopupTabCandidate = {
  page_id: string
  opener_page_id: string | null
}

/**
 * Returns the newest tab opened from `currentPageId` that has not been seen yet.
 * Returns `null` when `knownTabIds` is empty (initial load) so pre-existing tabs
 * are not treated as newly opened popups.
 */
export function findNewlyOpenedPopup(
  tabs: ReadonlyArray<PopupTabCandidate>,
  currentPageId: string,
  knownTabIds: ReadonlySet<string>,
): string | null {
  if (!currentPageId || knownTabIds.size === 0) return null
  let match: string | null = null
  for (const tab of tabs) {
    if (tab.opener_page_id === currentPageId && !knownTabIds.has(tab.page_id)) {
      match = tab.page_id
    }
  }
  return match
}
