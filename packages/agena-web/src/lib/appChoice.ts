import {
  clearAppDialogs,
  enqueueAppDialog,
  type AppChoiceDialogOptions,
  type AppChoiceDialogResult,
} from './appDialogQueue'

export type { AppChoiceDialogOptions, AppChoiceDialogResult }

export function chooseAction(options: AppChoiceDialogOptions): Promise<AppChoiceDialogResult | null> {
  return new Promise((resolve) => enqueueAppDialog({ kind: 'choice', options, resolve }))
}

export function clearAppChoiceQueue() {
  clearAppDialogs('choice')
}
