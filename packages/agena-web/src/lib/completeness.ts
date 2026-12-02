export type CompletenessFlags = {
  truncated?: boolean
  has_more?: boolean
  page?: { truncated?: boolean; has_more?: boolean } | null
}

export function isContentPartial(...sources: (CompletenessFlags | null | undefined)[]): boolean {
  return sources.some(
    (source) =>
      source?.truncated === true ||
      source?.has_more === true ||
      source?.page?.truncated === true ||
      source?.page?.has_more === true,
  )
}

export type TruncatedNoticeProps = {
  message: string
  variant?: 'banner' | 'pill'
  action?: {
    label: string
    onClick: () => void | Promise<void>
    disabled?: boolean
  }
}
