/**
 * Scope-aware settings pages read or write one configuration layer at a time:
 * the global layer, the current workspace, the current session, or the
 * read-only effective (merged) view. Editable scopes always appear first so
 * opening a page lands directly on an actionable layer.
 */

import type { SettingsTab } from './sidebar/settingsSidebarNavigation'
import { settingsText as st } from '../../i18n/settingsText'
import { isPermissionAccessView, PERMISSION_ACCESS_VIEW } from './permissions/permissionNavigation'

export const SETTINGS_SCOPE_IDS = ['global', 'workspace', 'session', 'effective'] as const

export type SettingsScopeId = (typeof SETTINGS_SCOPE_IDS)[number]

export type SettingsScopeDefinition = {
  id: SettingsScopeId
  label: string
  description: string
}

type SettingsScopeSource = {
  id: SettingsScopeId
  label: () => string
  description: () => string
}

const PERMISSION_SCOPE_SOURCES: readonly SettingsScopeSource[] = [
  {
    id: 'global',
    label: () => st('Global Permission'),
    description: () => st('Baseline for all sessions.'),
  },
  {
    id: 'workspace',
    label: () => st('Workspace Permission'),
    description: () => st('Overrides for this workspace.'),
  },
  {
    id: 'session',
    label: () => st('Current Session Permission'),
    description: () => st('Applies only to the selected session.'),
  },
  {
    id: 'effective',
    label: () => st('Effective Permission'),
    description: () => st('Read-only merged policy.'),
  },
]

const MODEL_SETTINGS_SCOPE_SOURCES: readonly SettingsScopeSource[] = [
  {
    id: 'global',
    label: () => st('Global layer'),
    description: () => st('Baseline for every workspace.'),
  },
  {
    id: 'workspace',
    label: () => st('Workspace layer'),
    description: () => st('Overrides for this workspace.'),
  },
  {
    id: 'session',
    label: () => st('Current session'),
    description: () => st('Applies only to the selected conversation.'),
  },
  {
    id: 'effective',
    label: () => st('Effective settings'),
    description: () => st('Read-only merged settings.'),
  },
]

// Explicit file-backed layer editors; effective values remain a separate read-only comparison.
const LAYER_SCOPE_SOURCES: readonly SettingsScopeSource[] = [
  {
    id: 'global',
    label: () => st('Global layer'),
    description: () => st('Writes the server-wide Agena configuration file.'),
  },
  {
    id: 'workspace',
    label: () => st('Workspace layer'),
    description: () => st('Writes the current workspace configuration file.'),
  },
]

const SETTINGS_PAGE_SCOPE_SOURCES: Partial<Record<SettingsTab, Record<string, readonly SettingsScopeSource[]>>> = {
  'models-providers': {
    'default-models': MODEL_SETTINGS_SCOPE_SOURCES,
  },
  permissions: {
    profiles: LAYER_SCOPE_SOURCES.filter((scope) => scope.id === 'global'),
    assignments: LAYER_SCOPE_SOURCES.filter((scope) => scope.id === 'global'),
    [PERMISSION_ACCESS_VIEW]: PERMISSION_SCOPE_SOURCES,
  },
  'runtime-session': {
    'acp-agents': LAYER_SCOPE_SOURCES.filter((scope) => scope.id === 'global'),
    'agent-profiles': [
      ...LAYER_SCOPE_SOURCES,
      {
        id: 'session',
        label: () => st('Current session'),
        description: () => st('Choose the agent profile for the current session.'),
      },
    ],
    'prompt-library': LAYER_SCOPE_SOURCES,
    'system-prompt': [
      ...LAYER_SCOPE_SOURCES,
      {
        id: 'session',
        label: () => st('Current session'),
        description: () => st('Arrange the prompts selected for this session.'),
      },
    ],
    'session-behavior': LAYER_SCOPE_SOURCES,
  },
  diagnostics: {
    'advanced-settings': LAYER_SCOPE_SOURCES,
  },
}

export function normalizeSettingsScopeId(value: unknown): string {
  return String(value || '')
    .trim()
    .toLowerCase()
}

function settingsScopeSources(section: SettingsTab | string, page: unknown): readonly SettingsScopeSource[] {
  const sources = SETTINGS_PAGE_SCOPE_SOURCES[section as SettingsTab]
  if (!sources) return []
  let id = normalizeSettingsScopeId(page)
  if (section === 'permissions') {
    if (isPermissionAccessView(page)) id = PERMISSION_ACCESS_VIEW
  } else if (
    section === 'models-providers' &&
    ['provider-studio', 'model-settings', 'defaults', 'approval-model', 'client-versions'].includes(id)
  ) {
    id = 'default-models'
  } else if (section === 'runtime-session' && id === 'compaction') {
    id = 'session-behavior'
  }
  return sources[id] || []
}

export function buildSettingsScopes(section: SettingsTab | string, page: unknown): SettingsScopeDefinition[] {
  return settingsScopeSources(section, page).map((scope) => ({
    id: scope.id,
    label: scope.label(),
    description: scope.description(),
  }))
}

export function settingsScopeIdsForPage(section: SettingsTab | string, page: unknown): SettingsScopeId[] {
  return settingsScopeSources(section, page).map((scope) => scope.id)
}

export function findSettingsScope(
  section: SettingsTab | string,
  page: unknown,
  scope: unknown,
): SettingsScopeDefinition | null {
  const id = normalizeSettingsScopeId(scope)
  if (!id) return null
  return buildSettingsScopes(section, page).find((entry) => entry.id === id) || null
}

/** Scope memory is per section: a permission layer survives a page change inside the section. */
export function settingsScopeStorageKey(section: SettingsTab | string): string {
  const normalized = normalizeSettingsScopeId(section) || 'unknown'
  return `studio.settings.scope.${normalized}`
}

/**
 * A remembered scope is only reused while the active page still resolves it;
 * a page with fewer layers falls back to its own first scope instead of keeping
 * a layer it cannot show. Pages without a layer choice resolve to an empty scope.
 */
export function resolveSettingsScope(
  requested: unknown,
  remembered: unknown,
  scopes: readonly SettingsScopeDefinition[],
  fallback?: unknown,
): string {
  const ids = new Set<string>(scopes.map((scope) => scope.id))
  if (!ids.size) return ''
  for (const candidate of [requested, remembered, fallback, scopes[0]?.id]) {
    const normalized = normalizeSettingsScopeId(candidate)
    if (normalized && ids.has(normalized)) return normalized
  }
  return ''
}
