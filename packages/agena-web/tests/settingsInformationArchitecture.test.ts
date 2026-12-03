import { describe, expect, test } from 'bun:test'
import { buildSettingsNavigationCategories } from '../src/components/settings/settingsInformationArchitecture'
import { buildSettingsSubpages } from '../src/components/settings/settingsNavigationCatalog'
import {
  SETTINGS_CATEGORY_IDS,
  SETTINGS_TAB_IDS,
  buildSettingsSidebarGroups,
  normalizeRememberedSettingsRoute,
  settingsTabFromRouteValue,
} from '../src/components/settings/sidebar/settingsSidebarNavigation'
import { resolveSettingsSubpage } from '../src/components/settings/workbench/settingsSectionNavigation'

const categories = buildSettingsNavigationCategories()

describe('task-based settings navigation', () => {
  test('presents six always-expanded groups with flat depth-0 task rows', () => {
    expect(categories.map((category) => category.id)).toEqual([...SETTINGS_CATEGORY_IDS])
    expect(categories.every((category) => category.group === 'all' && category.children?.length)).toBe(true)
    expect(categories.flatMap((category) => category.children || []).every((task) => !task.children?.length)).toBe(true)

    const groups = buildSettingsSidebarGroups({
      query: '',
      tabs: categories,
      activeTab: 'models-providers',
      activeView: 'provider-studio',
    })
    expect(groups.map((group) => group.id)).toEqual([...SETTINGS_CATEGORY_IDS])
    expect(groups.every((group) => Boolean(group.label) && group.items.length > 0)).toBe(true)
    const rows = groups.flatMap((group) => group.items)
    expect(rows.every((row) => row.depth === 0 && !row.hasChildren && Boolean(row.icon))).toBe(true)
  })

  test('every legacy settings subpage has exactly one user-facing task', () => {
    const expected = SETTINGS_TAB_IDS.flatMap((section) =>
      buildSettingsSubpages(section).map((page) => `${section}/${page.id}`),
    ).sort()
    const actual = categories
      .flatMap((category) =>
        (category.children || []).flatMap((task) =>
          (task.relatedViews || [task.view!]).map((view) => `${task.section}/${view}`),
        ),
      )
      .sort()
    expect(actual).toEqual(expected)
    expect(new Set(actual).size).toBe(actual.length)
  })

  test('Models & agents and Interface & experience list direct one-click pages by daily frequency', () => {
    const rows = buildSettingsSidebarGroups({
      query: '',
      tabs: categories,
      activeTab: 'models-providers',
      activeView: 'default-models',
    }).flatMap((group) => group.items)
    expect(rows.filter((row) => row.key.startsWith('ai-session/')).map((row) => row.view)).toEqual([
      'default-models',
      'model-catalog',
      'agent-profiles',
      'system-prompt',
      'prompt-library',
      'session-behavior',
      'acp-agents',
    ])
    expect(rows.filter((row) => row.key.startsWith('appearance/')).map((row) => row.view)).toEqual([
      'conversation',
      'web-appearance',
    ])
  })

  test.each([
    ['models-providers', 'default-models', 'ai-session', 'models-providers'],
    ['models-providers', 'model-catalog', 'ai-session', 'model-catalog'],
    ['runtime-session', 'agent-profiles', 'ai-session', 'agent-profiles'],
    ['runtime-session', 'system-prompt', 'ai-session', 'system-prompt'],
    ['runtime-session', 'prompt-library', 'ai-session', 'prompt-library'],
    ['runtime-session', 'session-behavior', 'ai-session', 'session-behavior'],
    ['runtime-session', 'acp-agents', 'ai-session', 'acp-agents'],
    ['plugins-tools', 'plugin-workbench', 'extensions', 'plugins'],
    ['plugins-tools', 'marketplace', 'extensions', 'plugins'],
    ['skills', 'library', 'extensions', 'skills'],
    ['skills', 'install', 'extensions', 'skills'],
    ['mcp-connections', 'connections', 'extensions', 'mcp-client'],
    ['permissions', 'access', 'security', 'access'],
    ['permissions', 'profiles', 'security', 'profiles'],
    ['permissions', 'assignments', 'security', 'assignments'],
    ['interface', 'conversation', 'appearance', 'conversation'],
    ['interface', 'web-appearance', 'appearance', 'appearance'],
    ['diagnostics', 'usage', 'records', 'usage'],
    ['diagnostics', 'memories', 'records', 'memory'],
    ['runtime-session', 'storage', 'records', 'storage'],
    ['diagnostics', 'runtime', 'operations', 'tracing'],
    ['diagnostics', 'mcp-server', 'operations', 'mcp-server'],
    ['diagnostics', 'advanced-settings', 'operations', 'advanced'],
  ] as const)('highlights %s/%s under %s/%s', (section, view, categoryId, taskId) => {
    const groups = buildSettingsSidebarGroups({
      query: '',
      tabs: categories,
      activeTab: section,
      activeView: view,
    })
    const rows = groups.flatMap((group) => group.items)
    expect(rows.filter((row) => row.active).map((row) => row.key)).toEqual([`${categoryId}/${taskId}`])
    expect(groups.find((group) => group.id === categoryId)?.items.some((row) => row.active)).toBe(true)
  })

  test.each([
    ['default model', 'models-providers', 'default-models', undefined],
    ['审批模型', 'models-providers', 'default-models', undefined],
    ['auxiliary model', 'models-providers', 'default-models', undefined],
    ['api key', 'models-providers', 'default-models', '#settings-providers'],
    ['User-Agent', 'models-providers', 'default-models', '#settings-providers'],
    ['pricing', 'model-catalog', 'model-catalog', undefined],
    ['指令', 'agent-profiles', 'agent-profiles', undefined],
    ['compaction', 'session-behavior', 'session-behavior', undefined],
    ['提示词库', 'prompt-library', 'prompt-library', undefined],
  ])('searching for %s opens its target page and anchor', (query, taskId, view, hash) => {
    const groups = buildSettingsSidebarGroups({
      query,
      tabs: categories,
      activeTab: 'interface',
      activeView: 'web-appearance',
    })
    const rows = groups.flatMap((group) => group.items)
    const aiRows = rows.filter((row) => row.key.startsWith('ai-session/') && row.view)
    expect(aiRows.map((row) => [row.key, row.view, row.hash])).toEqual([[`ai-session/${taskId}`, view, hash]])
  })

  test.each([
    'client versions',
    'compatibility versions',
    'client identity',
    '客户端身份',
    'third-party CLI compatibility',
    '第三方 CLI 兼容版本',
  ])('searching for %s no longer opens provider settings', (query) => {
    const groups = buildSettingsSidebarGroups({
      query,
      tabs: categories,
      activeTab: 'interface',
      activeView: 'web-appearance',
    })
    expect(groups.flatMap((group) => group.items).some((row) => row.section === 'models-providers')).toBe(false)
  })

  test('Hook searches find the plugin settings workbench', () => {
    for (const query of ['hook', 'hooks', '钩子']) {
      const groups = buildSettingsSidebarGroups({
        query,
        tabs: categories,
        activeTab: 'interface',
        activeView: 'web-appearance',
      })
      const rows = groups.flatMap((group) => group.items)
      expect(rows.some((row) => row.key === 'extensions/plugins')).toBe(true)
    }
  })

  test.each(['enabled plugins', 'plugin access', 'plugins', '插件启用', '插件访问', '插件权限'])(
    'searching for %s opens Enabled plugins',
    (query) => {
      const groups = buildSettingsSidebarGroups({
        query,
        tabs: categories,
        activeTab: 'interface',
        activeView: 'web-appearance',
      })
      const row = groups.flatMap((group) => group.items).find((item) => item.key === 'security/access')
      expect(row).toMatchObject({ section: 'permissions', view: 'access', hash: '#permission-plugins' })
    },
  )

  test('default profile searches lead to Agent profiles', () => {
    for (const query of ['default profile', 'default_subagent_profile', '默认Profile', '默认档案', '子 Agent']) {
      const rows = buildSettingsSidebarGroups({
        query,
        tabs: categories,
        activeTab: 'interface',
        activeView: 'web-appearance',
      }).flatMap((group) => group.items)
      expect(rows.find((row) => row.key === 'ai-session/agent-profiles')?.view).toBe('agent-profiles')
      expect(rows.some((row) => row.key === 'ai-session/session-behavior')).toBe(false)
    }
  })

  test('old section URLs, default landing route, and remembered context settings remain valid', () => {
    expect(normalizeRememberedSettingsRoute('')).toBe('/settings/models-providers')
    for (const section of SETTINGS_TAB_IDS) {
      expect(settingsTabFromRouteValue(`/settings/${section}?view=any`)).toBe(section)
    }
    const pages = buildSettingsSubpages('runtime-session')
    expect(resolveSettingsSubpage('', 'compaction', pages, 'agent-profiles')).toBe('session-behavior')
  })

  test('consolidated page searches resolve directly to target anchors', () => {
    const security = categories.find((category) => category.id === 'security')!
    const ids = security.children?.map((task) => task.id) || []
    expect(ids).toEqual(['access', 'profiles', 'assignments'])
    for (const query of ['filesystem', 'network', 'tools', '文件', '网络', '工具']) {
      const rows = buildSettingsSidebarGroups({
        query,
        tabs: categories,
        activeTab: 'interface',
        activeView: 'web-appearance',
      }).flatMap((group) => group.items)
      expect(rows.find((row) => row.key === 'security/access')?.view).toBe('access')
    }
    for (const query of ['sandbox', '资源预检']) {
      const rows = buildSettingsSidebarGroups({
        query,
        tabs: categories,
        activeTab: 'interface',
        activeView: 'web-appearance',
      }).flatMap((group) => group.items)
      const row = rows.find((item) => item.key === 'security/access')
      expect(row?.view).toBe('access')
      expect(row?.hash).toBe('#permission-sandbox')
    }
    for (const query of ['remembered', '审批记录']) {
      const rows = buildSettingsSidebarGroups({
        query,
        tabs: categories,
        activeTab: 'interface',
        activeView: 'web-appearance',
      }).flatMap((group) => group.items)
      const row = rows.find((item) => item.key === 'security/access')
      expect(row?.view).toBe('access')
      expect(row?.hash).toBe('#permission-saved-rules')
    }
    for (const query of ['shortcuts', '快捷键']) {
      const rows = buildSettingsSidebarGroups({
        query,
        tabs: categories,
        activeTab: 'models-providers',
        activeView: 'default-models',
      }).flatMap((group) => group.items)
      const row = rows.find((item) => item.key === 'appearance/conversation')
      expect(row?.view).toBe('conversation')
      expect(row?.hash).toBe('#settings-shortcuts')
    }
    for (const query of ['tui', '终端']) {
      const rows = buildSettingsSidebarGroups({
        query,
        tabs: categories,
        activeTab: 'models-providers',
        activeView: 'default-models',
      }).flatMap((group) => group.items)
      const row = rows.find((item) => item.key === 'appearance/appearance')
      expect(row?.view).toBe('web-appearance')
      expect(row?.hash).toBe('#settings-tui')
    }
    for (const query of ['agena.memory', '记忆设置']) {
      const rows = buildSettingsSidebarGroups({
        query,
        tabs: categories,
        activeTab: 'models-providers',
        activeView: 'default-models',
      }).flatMap((group) => group.items)
      const row = rows.find((item) => item.key === 'records/memory')
      expect(row?.view).toBe('memories')
      expect(row?.hash).toBe('#settings-memory-settings')
    }
    for (const query of ['MCP server', '对外服务']) {
      const rows = buildSettingsSidebarGroups({
        query,
        tabs: categories,
        activeTab: 'models-providers',
        activeView: 'default-models',
      }).flatMap((group) => group.items)
      const row = rows.find((item) => item.key === 'operations/mcp-server')
      expect(row?.view).toBe('mcp-server')
      expect(row?.hash).toBeUndefined()
    }
  })
})
