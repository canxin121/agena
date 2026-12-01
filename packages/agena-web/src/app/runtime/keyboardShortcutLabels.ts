import type { ShortcutActionId } from './keyboardShortcutActions'

export const SHORTCUT_ACTION_LABEL_KEYS: Record<ShortcutActionId, string> = {
  help: 'showKeyboardShortcuts',
  settings: 'openSettings',
  sidebar: 'toggleSessionSidebar',
  composer: 'focusChatInput',
  'new-session': 'createNewSession',
  theme: 'cycleTheme',
  'tab-chat': 'openChat',
  'tab-files': 'openFiles',
  'tab-preview': 'openPreview',
  'tab-terminal': 'openTerminal',
  'tab-git': 'openGitPanel',
}

export function buildShortcutActionLabels(t: (key: string) => unknown): Record<ShortcutActionId, string> {
  return Object.fromEntries(
    Object.entries(SHORTCUT_ACTION_LABEL_KEYS).map(([id, key]) => [id, String(t(`help.dialog.shortcuts.${key}`))]),
  ) as Record<ShortcutActionId, string>
}
