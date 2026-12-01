import type { LocationQuery, LocationQueryRaw } from 'vue-router'
import type { SettingsSidebarDestination, SettingsTab } from './sidebar/settingsSidebarNavigation'
import { pluginTabForSettingsView } from './pluginSettingsNavigation'
import { normalizeSettingsSubpageId } from './workbench/settingsSectionNavigation'

export const AGENT_PROFILE_DEFAULTS_HASH = '#settings-default-agent-profiles'
export const PROMPT_LIBRARY_HASH = '#settings-prompt-library'
export const APPROVAL_MODEL_HASH = '#settings-approval-model'
export const SHORTCUTS_SETTINGS_HASH = '#settings-shortcuts'
export const MCP_SERVER_HASH = '#settings-mcp-server'

export function isAgentProfileDefaultsHash(hash: string): boolean {
  return hash === AGENT_PROFILE_DEFAULTS_HASH || hash === '#default-agent-profiles'
}

export function movedSettingsPage(
  section: SettingsTab,
  view: unknown,
  hash = '',
): SettingsSidebarDestination | undefined {
  const id = normalizeSettingsSubpageId(view)
  if (section === 'mcp-server') {
    return { section: 'diagnostics', view: 'runtime' }
  }
  if (section === 'runtime-session' && hash === PROMPT_LIBRARY_HASH) {
    return { section: 'runtime-session', view: 'prompt-library' }
  }
  if (section === 'runtime-session' && id === 'client-versions') {
    return { section: 'models-providers', view: 'default-models' }
  }
  if (section === 'runtime-session' && id === 'session-behavior' && isAgentProfileDefaultsHash(hash)) {
    return { section: 'runtime-session', view: 'agent-profiles' }
  }
  if (
    section === 'models-providers' &&
    ['model-settings', 'defaults', 'approval-model', 'provider-studio', 'client-versions'].includes(id)
  ) {
    return { section: 'models-providers', view: 'default-models' }
  }
  return undefined
}

export function acpAgentsSettingsDestination(query: LocationQuery = {}, agentId?: string) {
  const nextQuery = settingsQueryForDestination(
    { section: 'runtime-session', view: 'acp-agents', scope: 'global' },
    'runtime-session',
    query,
  )
  const trimmed = agentId?.trim()
  if (trimmed) {
    nextQuery.acpAgent = trimmed
  }
  return {
    path: '/settings/runtime-session',
    query: nextQuery,
  }
}

export function sessionPermissionsSettingsDestination(
  sessionId: string,
  query: LocationQuery = {},
  workspaceId?: number | string | null,
) {
  const nextQuery = settingsQueryForDestination(
    { section: 'permissions', view: 'access', scope: 'session' },
    'permissions',
    query,
  )
  const trimmed = sessionId.trim()
  if (trimmed) {
    nextQuery.targetSessionId = trimmed
  }
  const normalizedWorkspace = Number(String(workspaceId ?? '').trim())
  if (Number.isSafeInteger(normalizedWorkspace) && normalizedWorkspace > 0) {
    nextQuery.targetWorkspaceId = String(normalizedWorkspace)
  }
  return {
    path: '/settings/permissions',
    query: nextQuery,
  }
}

export function agentProfileDefaultsDestination(scope: 'global' | 'workspace', query: LocationQuery) {
  return {
    path: '/settings/runtime-session',
    query: settingsQueryForDestination(
      { section: 'runtime-session', view: 'agent-profiles', scope },
      'runtime-session',
      query,
    ),
    hash: AGENT_PROFILE_DEFAULTS_HASH,
  }
}

export function approvalModelSettingsDestination(scope: string = 'global', query: LocationQuery = {}) {
  const resolvedScope = scope === 'workspace' ? 'workspace' : 'global'
  return {
    path: '/settings/models-providers',
    query: settingsQueryForDestination(
      { section: 'models-providers', view: 'default-models', scope: resolvedScope },
      'models-providers',
      query,
    ),
    hash: APPROVAL_MODEL_HASH,
  }
}

export function shortcutsSettingsDestination(query: LocationQuery = {}) {
  return {
    path: '/settings/interface',
    query: settingsQueryForDestination({ section: 'interface', view: 'conversation' }, 'interface', query),
    hash: SHORTCUTS_SETTINGS_HASH,
  }
}

export function settingsQueryForDestination(
  destination: SettingsSidebarDestination,
  currentSection: SettingsTab,
  currentQuery: LocationQuery,
): LocationQueryRaw {
  // The retired chat `sessionId` is not a settings parameter. An explicitly
  // selected `targetSessionId` stays in restQuery across settings destinations.
  const {
    view: _view,
    scope: _scope,
    sessionId: _sessionId,
    acpAgent: _acpAgent,
    plugin,
    pluginTab: _pluginTab,
    ...restQuery
  } = currentQuery
  const query: LocationQueryRaw = { ...restQuery, view: destination.view }
  // A scope row names the configuration layer to open; every other destination
  // drops the scope so a page without a layer choice cannot inherit a stale one.
  if (destination.scope) query.scope = destination.scope
  if (
    destination.section === 'plugins-tools' &&
    pluginTabForSettingsView(destination.view) &&
    currentSection === 'plugins-tools' &&
    pluginTabForSettingsView(currentQuery.view)
  ) {
    if (plugin !== undefined) query.plugin = plugin
    const tab = pluginTabForSettingsView(currentQuery.view, currentQuery.pluginTab)
    if (tab && tab !== 'overview') query.pluginTab = tab
  }
  return query
}
