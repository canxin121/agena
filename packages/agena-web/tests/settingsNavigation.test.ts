import { describe, expect, test } from 'bun:test'
import { pluginTabForSettingsView } from '../src/components/settings/pluginSettingsNavigation'
import { movedSettingsPage, settingsQueryForDestination } from '../src/components/settings/settingsDestination'
import { buildSettingsSubpages, SETTINGS_DEFAULT_SUBPAGE } from '../src/components/settings/settingsNavigationCatalog'
import { buildSettingsScopes } from '../src/components/settings/settingsScopeCatalog'
import { resolveSettingsSubpage } from '../src/components/settings/workbench/settingsSectionNavigation'
import {
  legacyPermissionAccessScope,
  permissionAccessHash,
  permissionSectionFromHash,
} from '../src/components/settings/permissions/permissionNavigation'

describe('current plugin settings route contract', () => {
  test('workbench tabs have one route and retired sidebar views are not upgraded', () => {
    expect(pluginTabForSettingsView('plugin-workbench', 'settings')).toBe('settings')
    expect(pluginTabForSettingsView('plugin-workbench', 'unknown')).toBe('overview')
    for (const view of ['plugin-settings', 'plugin-commands', 'plugin-tools', 'plugin-logs', 'plugin-diagnostics']) {
      expect(pluginTabForSettingsView(view)).toBeNull()
    }
  })

  test('navigation retains the current plugin tab only inside its workbench', () => {
    const current = { view: 'plugin-workbench', plugin: 'fixture', pluginTab: 'settings', scope: 'session' }
    expect(
      settingsQueryForDestination({ section: 'plugins-tools', view: 'plugin-workbench' }, 'plugins-tools', current),
    ).toEqual({ view: 'plugin-workbench', plugin: 'fixture', pluginTab: 'settings' })
    expect(
      settingsQueryForDestination({ section: 'plugins-tools', view: 'marketplace' }, 'plugins-tools', current),
    ).toEqual({ view: 'marketplace' })
    expect(
      settingsQueryForDestination({ section: 'permissions', view: 'rules', scope: 'global' }, 'plugins-tools', current),
    ).toEqual({ view: 'rules', scope: 'global' })
  })
})

test('sandbox and saved approval links resolve inside unified access with editable scopes first', () => {
  const pages = buildSettingsSubpages('permissions')
  expect(legacyPermissionAccessScope('sandbox', undefined)).toBe('global')
  expect(legacyPermissionAccessScope('safeguards', undefined)).toBe('global')
  expect(legacyPermissionAccessScope('sandbox', 'workspace')).toBeUndefined()
  expect(legacyPermissionAccessScope('overview', 'global')).toBe('effective')
  expect(permissionAccessHash('sandbox')).toBe('#permission-sandbox')
  expect(permissionAccessHash('safeguards')).toBe('#permission-sandbox')
  expect(permissionAccessHash('saved-rules')).toBe('#permission-saved-rules')
  expect(permissionAccessHash('rules')).toBe('#permission-saved-rules')
  expect(resolveSettingsSubpage('sandbox', '', pages, 'access')).toBe('access')
  expect(resolveSettingsSubpage('safeguards', '', pages, 'access')).toBe('access')
  expect(resolveSettingsSubpage('saved-rules', '', pages, 'access')).toBe('access')
  expect(resolveSettingsSubpage('rules', '', pages, 'access')).toBe('access')
  expect(
    settingsQueryForDestination({ section: 'permissions', view: 'access', scope: 'workspace' }, 'permissions', {}),
  ).toEqual({ view: 'access', scope: 'workspace' })
})

test('access is the default editor and permission sections resolve with editable scopes first', () => {
  const pages = buildSettingsSubpages('permissions')
  const ids = pages.map((page) => page.id)
  expect(ids).toEqual(['access', 'profiles', 'assignments'])
  expect(SETTINGS_DEFAULT_SUBPAGE.permissions).toBe('access')
  for (const view of ['filesystem', 'network', 'tools', 'plugins', 'sandbox', 'saved-rules', 'overview']) {
    expect(resolveSettingsSubpage(view, '', pages, 'access')).toBe('access')
    expect(resolveSettingsSubpage('', view, pages, 'access')).toBe('access')
    expect(buildSettingsScopes('permissions', view).map((scope) => scope.id)).toEqual([
      'global',
      'workspace',
      'session',
      'effective',
    ])
    expect(permissionSectionFromHash(permissionAccessHash(view))).toBe(view === 'overview' ? undefined : view)
  }
  expect(permissionAccessHash('plugins')).toBe('#permission-plugins')
  expect(permissionSectionFromHash('#permission-plugins')).toBe('plugins')
  expect(
    settingsQueryForDestination({ section: 'permissions', view: 'access', scope: 'session' }, 'permissions', {
      sessionId: '999',
      view: 'tools',
    }),
  ).toEqual({ view: 'access', scope: 'session' })
  expect(permissionSectionFromHash('#unrelated')).toBeUndefined()
})

test('prompt library bookmarks open the dedicated editor with two editable scopes', () => {
  const pages = buildSettingsSubpages('runtime-session')
  expect(pages.map((page) => page.id)).toEqual([
    'agent-profiles',
    'system-prompt',
    'prompt-library',
    'session-behavior',
    'acp-agents',
    'storage',
  ])
  expect(buildSettingsScopes('runtime-session', 'acp-agents').map((scope) => scope.id)).toEqual(['global'])
  expect(resolveSettingsSubpage('prompt-library', '', pages, 'agent-profiles')).toBe('prompt-library')
  expect(resolveSettingsSubpage('', 'prompt-library', pages, 'agent-profiles')).toBe('prompt-library')
  expect(resolveSettingsSubpage('prompt-layers', '', pages, 'agent-profiles')).toBe('system-prompt')
  expect(buildSettingsScopes('runtime-session', 'system-prompt').map((scope) => scope.id)).toEqual([
    'global',
    'workspace',
    'session',
  ])
  expect(movedSettingsPage('runtime-session', 'agent-profiles', '#settings-prompt-library')).toEqual({
    section: 'runtime-session',
    view: 'prompt-library',
  })
  expect(buildSettingsScopes('runtime-session', 'prompt-library').map((scope) => scope.id)).toEqual([
    'global',
    'workspace',
  ])
})

test('consolidated pages absorb legacy subpages and redirect cleanly without secondary tabs', () => {
  const pages = buildSettingsSubpages('models-providers')
  expect(pages.map((page) => page.id)).toEqual(['default-models', 'model-catalog'])
  expect(SETTINGS_DEFAULT_SUBPAGE['models-providers']).toBe('default-models')
  for (const view of ['model-settings', 'defaults', 'approval-model', 'provider-studio']) {
    expect(movedSettingsPage('models-providers', view)).toEqual({
      section: 'models-providers',
      view: 'default-models',
    })
  }
  expect(movedSettingsPage('models-providers', 'model-catalog')).toBeUndefined()
  expect(movedSettingsPage('models-providers', 'default-models')).toBeUndefined()
  expect(movedSettingsPage('runtime-session', 'agent-profiles')).toBeUndefined()
  expect(movedSettingsPage('runtime-session', 'session-behavior')).toBeUndefined()
  expect(movedSettingsPage('runtime-session', 'acp-agents')).toBeUndefined()
  expect(movedSettingsPage('runtime-session', 'session-behavior', '#settings-default-agent-profiles')).toEqual({
    section: 'runtime-session',
    view: 'agent-profiles',
  })
  expect(movedSettingsPage('mcp-server', 'connection')).toEqual({
    section: 'diagnostics',
    view: 'mcp-server',
  })
  expect(buildSettingsScopes('models-providers', 'default-models').map((scope) => scope.id)).toEqual([
    'global',
    'workspace',
    'session',
    'effective',
  ])
  const runtime = buildSettingsSubpages('runtime-session')
  expect(resolveSettingsSubpage('compaction', '', runtime, 'agent-profiles')).toBe('session-behavior')
  expect(resolveSettingsSubpage('session-behavior', '', runtime, 'agent-profiles')).toBe('session-behavior')
  expect(resolveSettingsSubpage('acp-agents', '', runtime, 'agent-profiles')).toBe('acp-agents')
  expect(SETTINGS_DEFAULT_SUBPAGE['runtime-session']).toBe('agent-profiles')
  expect(buildSettingsScopes('runtime-session', 'session-behavior').map((scope) => scope.id)).toEqual([
    'global',
    'workspace',
  ])
  expect(buildSettingsScopes('runtime-session', 'agent-profiles').map((scope) => scope.id)).toEqual([
    'global',
    'workspace',
    'session',
  ])
})

test('retired client version links use ordinary settings page resolution', () => {
  expect(movedSettingsPage('runtime-session', 'client-versions')).toBeUndefined()
  expect(movedSettingsPage('models-providers', 'client-versions')).toBeUndefined()
  expect(buildSettingsScopes('models-providers', 'client-versions')).toEqual([])
  const pages = buildSettingsSubpages('models-providers')
  expect(resolveSettingsSubpage('client-versions', 'model-catalog', pages, 'default-models')).toBe('model-catalog')
})

test('Chat & interaction and Appearance & terminal absorb notification, shortcut, and TUI bookmarks', () => {
  const pages = buildSettingsSubpages('interface')
  expect(pages.map((page) => page.id)).toEqual(['conversation', 'web-appearance'])
  expect(SETTINGS_DEFAULT_SUBPAGE.interface).toBe('conversation')
  expect(resolveSettingsSubpage('conversation', '', pages, 'conversation')).toBe('conversation')
  expect(resolveSettingsSubpage('notifications', '', pages, 'conversation')).toBe('conversation')
  expect(resolveSettingsSubpage('shortcuts', '', pages, 'conversation')).toBe('conversation')
  expect(resolveSettingsSubpage('web-appearance', '', pages, 'conversation')).toBe('web-appearance')
  expect(resolveSettingsSubpage('tui', '', pages, 'conversation')).toBe('web-appearance')
})

test('settings destinations preserve the explicit target and pane without carrying the retired chat query', () => {
  const current = { view: 'access', scope: 'session', targetSessionId: '42', sessionId: '999', windowId: 'settings-2' }
  expect(
    settingsQueryForDestination(
      { section: 'permissions', view: 'overview', scope: 'effective' },
      'permissions',
      current,
    ),
  ).toEqual({ view: 'overview', scope: 'effective', targetSessionId: '42', windowId: 'settings-2' })
  expect(
    settingsQueryForDestination(
      { section: 'runtime-session', view: 'session-behavior', scope: 'session' },
      'permissions',
      current,
    ),
  ).toEqual({ view: 'session-behavior', scope: 'session', targetSessionId: '42', windowId: 'settings-2' })
})
