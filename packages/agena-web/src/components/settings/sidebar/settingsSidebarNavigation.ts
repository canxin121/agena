/** Legacy route sections stay stable; the sidebar groups them into flat task sections. */

export const SETTINGS_TAB_IDS = [
  'models-providers',
  'permissions',
  'plugins-tools',
  'skills',
  'mcp-connections',
  'mcp-server',
  'runtime-session',
  'interface',
  'diagnostics',
] as const

export type SettingsTab = (typeof SETTINGS_TAB_IDS)[number]
export const SETTINGS_CATEGORY_IDS = [
  'ai-session',
  'extensions',
  'security',
  'appearance',
  'records',
  'operations',
] as const
export type SettingsCategoryId = (typeof SETTINGS_CATEGORY_IDS)[number]
export type SettingsSidebarGroupId = 'all' | 'core' | 'application' | 'system'
export type SettingsSidebarIconKey =
  | 'models-providers'
  | 'model-catalog'
  | 'agents'
  | 'acp-agents'
  | 'prompts'
  | 'prompt-library'
  | 'session-behavior'
  | 'permissions'
  | 'permission-templates'
  | 'channel-bindings'
  | 'plugins-tools'
  | 'skills'
  | 'mcp-connections'
  | 'mcp-server'
  | 'runtime-session'
  | 'interface'
  | 'conversation'
  | 'usage'
  | 'memories'
  | 'storage'
  | 'diagnostics'
  | 'advanced'

export type SettingsSidebarNavigationNode = {
  id: string
  label: string
  description?: string
  icon?: SettingsSidebarIconKey
  keywords?: string[]
  // The displayed task may live in any legacy route section.
  section?: SettingsTab
  view?: string
  hash?: string
  // One task may contain several legacy subpages shown via in-page actions.
  relatedViews?: string[]
  // Search can open a matching internal page or anchor section directly.
  searchTargets?: Array<{ view: string; scope?: string; hash?: string; label: string; keywords: string[] }>
  // A scope row selects one configuration layer of its parent page: it carries
  // both the page view and the scope id, so the row is its own destination.
  scope?: string
  children?: SettingsSidebarNavigationNode[]
}

export type SettingsSidebarTab = {
  id: SettingsTab | SettingsCategoryId
  label: string
  icon: SettingsSidebarIconKey
  group: SettingsSidebarGroupId
  keywords?: string[]
  children?: SettingsSidebarNavigationNode[]
}

export type SettingsSidebarDestination = {
  section: SettingsTab
  view: string
  scope?: string
  hash?: string
}

export type SettingsSidebarTabRow = {
  kind: 'item'
  key: string
  section: SettingsTab
  view?: string
  scope?: string
  hash?: string
  label: string
  icon?: SettingsSidebarIconKey
  depth: number
  active: boolean
  branchActive: boolean
  hasChildren: boolean
  expanded: boolean
}

export type SettingsSidebarRenderGroup = {
  id: SettingsSidebarGroupId | SettingsCategoryId
  labelKey: string
  label?: string
  items: SettingsSidebarTabRow[]
}

const SETTINGS_TAB_CONFIG: Array<{
  id: SettingsTab
  labelKey: string
  icon: SettingsSidebarIconKey
  group: SettingsSidebarGroupId
  keywords?: string[]
}> = [
  {
    id: 'models-providers',
    labelKey: 'settings.tabs.modelsProviders',
    icon: 'models-providers',
    group: 'core',
    keywords: ['model', 'models', 'provider', 'providers', 'adapter', 'llm', 'catalog', 'auth'],
  },
  {
    id: 'permissions',
    labelKey: 'settings.tabs.permissions',
    icon: 'permissions',
    group: 'core',
    keywords: ['permission', 'rules', 'allow', 'auto', 'ask', 'deny', 'filesystem', 'network', 'tool'],
  },
  {
    id: 'plugins-tools',
    labelKey: 'settings.tabs.pluginsTools',
    icon: 'plugins-tools',
    group: 'core',
    keywords: ['plugin', 'plugins', 'tools', 'commands'],
  },
  {
    id: 'skills',
    labelKey: 'settings.tabs.skills',
    icon: 'skills',
    group: 'core',
    keywords: ['skills', 'instructions', 'SKILL.md', 'github', 'install', 'archive'],
  },
  {
    id: 'mcp-connections',
    labelKey: 'settings.tabs.mcpConnections',
    icon: 'mcp-connections',
    group: 'core',
    keywords: ['mcp', 'connections', 'client', 'external', 'stdio', 'http', 'tools', 'resources', 'prompts'],
  },
  {
    id: 'mcp-server',
    labelKey: 'settings.tabs.mcpServer',
    icon: 'mcp-server',
    group: 'core',
    keywords: ['mcp', 'server', 'oauth', 'connection', 'url', 'chatgpt'],
  },
  {
    id: 'runtime-session',
    labelKey: 'settings.tabs.runtimeSession',
    icon: 'runtime-session',
    group: 'application',
    keywords: ['runtime', 'session', 'compaction', 'context', 'client', 'version'],
  },
  {
    id: 'interface',
    labelKey: 'settings.tabs.interface',
    icon: 'interface',
    group: 'application',
    keywords: ['appearance', 'interface', 'language', 'theme', 'graphics', 'transcript', 'activity'],
  },
  {
    id: 'diagnostics',
    labelKey: 'settings.tabs.diagnostics',
    icon: 'diagnostics',
    group: 'system',
    keywords: ['diagnostics', 'debug', 'tracing', 'config', 'runtime status', 'logs', 'usage', 'memory', 'activity'],
  },
]

const GROUP_LABEL_KEYS: Record<SettingsSidebarGroupId, string> = {
  all: '',
  core: 'settings.groups.core',
  application: 'settings.groups.application',
  system: 'settings.groups.system',
}

export function isSettingsTab(input: string): input is SettingsTab {
  return SETTINGS_TAB_IDS.includes(input as SettingsTab)
}

export function settingsPathForTab(tab: SettingsTab): string {
  return `/settings/${tab}`
}

export function settingsTabFromRouteValue(value: unknown): SettingsTab | null {
  const raw = String(value || '')
    .trim()
    .toLowerCase()
  if (!raw) return null
  if (isSettingsTab(raw)) return raw

  const path = raw.split(/[?#]/, 1)[0] || ''
  const parts = path.split('/').filter(Boolean)
  if (parts[0] !== 'settings') return null
  const section = parts[1] || ''
  return isSettingsTab(section) ? section : null
}

export function normalizeRememberedSettingsRoute(value: unknown, fallback: SettingsTab = 'models-providers'): string {
  const parsed = settingsTabFromRouteValue(value)
  return settingsPathForTab(parsed || fallback)
}

function navigationNodeWithDefaultView(node: SettingsSidebarNavigationNode): SettingsSidebarNavigationNode {
  const children = (node.children || []).map(navigationNodeWithDefaultView)
  return {
    ...node,
    view: node.view || (children.length === 0 ? node.id : undefined),
    children: children.length > 0 ? children : undefined,
  }
}

export function buildSettingsSidebarTabs(
  resolveLabel: (id: SettingsTab, labelKey: string) => string,
  resolveChildren: (id: SettingsTab) => readonly SettingsSidebarNavigationNode[] = () => [],
): SettingsSidebarTab[] {
  return SETTINGS_TAB_CONFIG.map((item) => ({
    id: item.id,
    label: resolveLabel(item.id, item.labelKey),
    icon: item.icon,
    group: item.group,
    keywords: item.keywords,
    children: resolveChildren(item.id).map(navigationNodeWithDefaultView),
  }))
}

export function normalizeSettingsSidebarQuery(raw: string): string {
  return String(raw || '')
    .trim()
    .toLowerCase()
}

function matchesSidebarQuery(query: string, parts: Array<string | undefined>): boolean {
  if (!query) return true
  return parts.some((part) => normalizeSettingsSidebarQuery(part || '').includes(query))
}

function filterNavigationNode(
  node: SettingsSidebarNavigationNode,
  query: string,
): SettingsSidebarNavigationNode | null {
  if (!query) return node

  const selfMatches = matchesSidebarQuery(query, [node.label, node.id, node.description, ...(node.keywords || [])])
  const matchingChildren = (node.children || [])
    .map((child) => filterNavigationNode(child, query))
    .filter((child): child is SettingsSidebarNavigationNode => Boolean(child))

  if (!selfMatches && matchingChildren.length === 0) return null
  const matchingTargets = node.searchTargets?.filter((target) =>
    matchesSidebarQuery(query, [target.label, ...target.keywords]),
  )
  const matchedTarget =
    matchingTargets?.length === 1
      ? matchingTargets[0]
      : matchingTargets?.find((target) => target.view === node.view && !target.hash)
  return {
    ...node,
    view: matchedTarget?.view || node.view,
    scope: matchedTarget?.scope || node.scope,
    hash: matchedTarget?.hash || node.hash,
    children: selfMatches ? node.children : matchingChildren,
  }
}

// A row is the current destination only when both its page and its scope match,
// so a permission layer row never lights up for another layer of the same page.
function nodeContainsDestination(
  node: SettingsSidebarNavigationNode,
  activeSection: SettingsTab,
  activeView: string,
  activeScope: string,
  inheritedSection: SettingsTab,
): boolean {
  const section = node.section || inheritedSection
  if (
    section === activeSection &&
    node.view &&
    (normalizeSettingsSidebarQuery(node.view) === activeView || node.relatedViews?.includes(activeView)) &&
    (!node.scope || normalizeSettingsSidebarQuery(node.scope) === activeScope)
  )
    return true
  return (node.children || []).some((child) =>
    nodeContainsDestination(child, activeSection, activeView, activeScope, section),
  )
}

function flattenNavigationNode(args: {
  node: SettingsSidebarNavigationNode
  section: SettingsTab
  activeTab: SettingsTab
  activeView: string
  activeScope: string
  expandedNodeKeys: ReadonlySet<string>
  forceExpanded: boolean
  key: string
  depth: number
  icon?: SettingsSidebarIconKey
}): SettingsSidebarTabRow[] {
  const children = args.node.children || []
  const hasChildren = children.length > 0
  const section = args.node.section || args.section
  const scopeMatches = !args.node.scope || normalizeSettingsSidebarQuery(args.node.scope) === args.activeScope
  const branchActive = args.node.view
    ? section === args.activeTab &&
      (normalizeSettingsSidebarQuery(args.node.view) === args.activeView ||
        args.node.relatedViews?.includes(args.activeView) === true) &&
      scopeMatches
    : nodeContainsDestination(args.node, args.activeTab, args.activeView, args.activeScope, section)
  // A branch row is highlighted as an ancestor while its own scope child owns
  // the active state.
  const active = Boolean(args.node.view) && branchActive && !hasChildren
  const expanded = hasChildren && (args.forceExpanded || args.expandedNodeKeys.has(args.key))
  const row: SettingsSidebarTabRow = {
    kind: 'item',
    key: args.key,
    section,
    view: args.node.view,
    scope: args.node.scope,
    hash: args.node.hash,
    label: args.node.label,
    icon: args.node.icon ?? args.icon,
    depth: args.depth,
    active,
    branchActive,
    hasChildren,
    expanded,
  }

  if (!expanded) return [row]
  return [
    row,
    ...children.flatMap((child) =>
      flattenNavigationNode({
        ...args,
        node: child,
        key: `${args.key}/${child.id}`,
        depth: args.depth + 1,
        icon: undefined,
      }),
    ),
  ]
}

export function buildSettingsSidebarGroups(args: {
  query: string
  tabs: SettingsSidebarTab[]
  activeTab: SettingsTab
  activeView?: string
  activeScope?: string
  expandedNodeKeys?: ReadonlySet<string>
}): SettingsSidebarRenderGroup[] {
  const query = normalizeSettingsSidebarQuery(args.query)
  const activeView = normalizeSettingsSidebarQuery(args.activeView || '')
  const activeScope = normalizeSettingsSidebarQuery(args.activeScope || '')
  const expandedNodeKeys = args.expandedNodeKeys || new Set<string>()

  // Category-based navigation renders each category as a permanently visible
  // section heading with flat depth-0 task rows underneath.
  const isCategoryLayout =
    args.tabs.length > 0 && args.tabs.every((tab) => tab.group === 'all' && !isSettingsTab(tab.id))
  if (isCategoryLayout) {
    const rendered: SettingsSidebarRenderGroup[] = []
    for (const category of args.tabs) {
      const categoryMatches =
        Boolean(query) && matchesSidebarQuery(query, [category.label, category.id, ...(category.keywords || [])])
      const children = category.children || []
      const visibleChildren = children
        .map((child) => {
          if (!query) return child
          const matched = filterNavigationNode(child, query)
          return matched || (categoryMatches ? child : null)
        })
        .filter((child): child is SettingsSidebarNavigationNode => Boolean(child))
      if (!visibleChildren.length) continue
      const items = visibleChildren.flatMap((child) =>
        flattenNavigationNode({
          node: child,
          section: child.section || 'models-providers',
          activeTab: args.activeTab,
          activeView,
          activeScope,
          expandedNodeKeys,
          forceExpanded: Boolean(query),
          key: `${category.id}/${child.id}`,
          depth: 0,
          icon: child.icon || category.icon,
        }),
      )
      rendered.push({
        id: category.id as SettingsCategoryId,
        labelKey: '',
        label: category.label,
        items,
      })
    }
    return rendered
  }

  const groups = new Map<SettingsSidebarGroupId, SettingsSidebarTabRow[]>([
    ['all', []],
    ['core', []],
    ['application', []],
    ['system', []],
  ])

  for (const tab of args.tabs) {
    const onlyChild = tab.children?.length === 1 ? tab.children[0] : undefined
    const directPage =
      onlyChild && onlyChild.label === tab.label && !onlyChild.scope && !onlyChild.children?.length
        ? onlyChild
        : undefined
    const filteredRoot = filterNavigationNode(
      {
        id: tab.id,
        label: tab.label,
        description: directPage?.description,
        keywords: [...(tab.keywords || []), ...(directPage?.keywords || [])],
        section: directPage?.section,
        view: directPage?.view,
        relatedViews: directPage?.relatedViews,
        children: directPage ? undefined : tab.children,
      },
      query,
    )
    if (!filteredRoot) continue

    groups.get(tab.group)?.push(
      ...flattenNavigationNode({
        node: filteredRoot,
        section: isSettingsTab(tab.id) ? tab.id : tab.children?.[0]?.section || 'models-providers',
        activeTab: args.activeTab,
        activeView,
        activeScope,
        expandedNodeKeys,
        forceExpanded: Boolean(query),
        key: tab.id,
        depth: 0,
        icon: tab.icon,
      }),
    )
  }

  return Array.from(groups.entries())
    .map(([id, items]) => ({ id, labelKey: GROUP_LABEL_KEYS[id], items }))
    .filter((group) => group.items.length > 0)
}
