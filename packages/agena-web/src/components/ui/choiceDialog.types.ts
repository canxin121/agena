/** One outcome a multi-way choice dialog offers. */
export type ChoiceDialogOption = {
  id: string
  label: string
  description?: string
  badge?: string
  recommended?: boolean
  disabled?: boolean
}
