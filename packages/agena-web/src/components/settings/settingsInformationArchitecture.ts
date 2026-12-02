/**
 * User-facing navigation follows mental domains with permanently visible group
 * headers and flat direct-click task rows (no secondary topbar tab strips).
 * The nine legacy route sections stay intact so bookmarks, persisted subpages,
 * scope selectors, and API writes remain valid.
 */
import { settingsText as st } from '../../i18n/settingsText'
import { buildSettingsSubpages } from './settingsNavigationCatalog'
import type {
  SettingsCategoryId,
  SettingsSidebarIconKey,
  SettingsSidebarTab,
  SettingsTab,
} from './sidebar/settingsSidebarNavigation'

type SettingsSearchTarget = {
  view: string
  scope?: string
  hash?: string
  label: string
  keywords: string[]
}

type SettingsTask = {
  id: string
  section: SettingsTab
  view: string
  relatedViews?: readonly string[]
  icon: SettingsSidebarIconKey
  label: () => string
  keywords?: readonly string[]
  searchTargets?: () => SettingsSearchTarget[]
}

type SettingsCategory = {
  id: SettingsCategoryId
  label: () => string
  icon: SettingsSidebarIconKey
  keywords?: readonly string[]
  tasks: readonly SettingsTask[]
}

const SETTINGS_CATEGORIES: readonly SettingsCategory[] = [
  {
    id: 'ai-session',
    label: () => st('Models & agents'),
    icon: 'models-providers',
    keywords: ['AI', 'model', 'provider', 'agent', 'prompt', 'session', '模型', '智能体', '提示词', '会话'],
    tasks: [
      {
        id: 'models-providers',
        section: 'models-providers',
        view: 'default-models',
        icon: 'models-providers',
        label: () => st('Models & providers'),
        keywords: [
          'default model',
          'approval model',
          'auxiliary model',
          'thinking',
          'speed',
          'verbosity',
          'provider',
          'api key',
          'oauth',
          'client versions',
          '默认模型',
          '审批模型',
          '辅助模型',
          '服务商',
          '兼容版本',
        ],
        searchTargets: () => [
          {
            view: 'default-models',
            label: st('Default models'),
            keywords: [
              'default model',
              'approval model',
              'auxiliary model',
              'thinking',
              'speed',
              'verbosity',
              '默认模型',
              '审批模型',
              '辅助模型',
            ],
          },
          {
            view: 'default-models',
            hash: '#settings-providers',
            label: st('Provider configuration'),
            keywords: [
              'provider',
              'api key',
              'oauth',
              'adapter',
              'authentication',
              'User-Agent',
              '服务商',
              '认证',
              '适配器',
            ],
          },
          {
            view: 'default-models',
            hash: '#settings-client-versions',
            label: st('Third-party CLI compatibility'),
            keywords: [
              'client identity',
              'client versions',
              'client version',
              'compatibility versions',
              'third-party CLI compatibility',
              'runtime.providers.client_versions',
              'npm',
              '兼容性',
              '兼容版本',
              '客户端版本',
              '客户端身份',
              '第三方 CLI 兼容版本',
            ],
          },
        ],
      },
      {
        id: 'model-catalog',
        section: 'models-providers',
        view: 'model-catalog',
        icon: 'model-catalog',
        label: () => st('Model Catalog'),
        keywords: ['catalog', 'pricing', 'capabilities', 'context window', '模型目录', '定价', '价格', '能力'],
      },
      {
        id: 'agent-profiles',
        section: 'runtime-session',
        view: 'agent-profiles',
        icon: 'agents',
        label: () => st('Agent profiles'),
        keywords: [
          'agent',
          'profile',
          'subagent',
          'default profile',
          'default_profile',
          'default_subagent_profile',
          'instructions',
          '指令',
          '智能体',
          '默认档案',
          '默认Profile',
          '子 Agent',
        ],
      },
      {
        id: 'system-prompt',
        section: 'runtime-session',
        view: 'system-prompt',
        icon: 'prompts',
        label: () => st('System prompt'),
        keywords: ['system prompt', 'prompt order', '系统提示词', '顺序'],
      },
      {
        id: 'prompt-library',
        section: 'runtime-session',
        view: 'prompt-library',
        icon: 'prompt-library',
        label: () => st('Prompt library'),
        keywords: ['prompt library', 'fragments', 'compositions', '提示词库', '片段', '组合'],
      },
      {
        id: 'session-behavior',
        section: 'runtime-session',
        view: 'session-behavior',
        icon: 'session-behavior',
        label: () => st('Session behavior'),
        keywords: [
          'auto title',
          'compaction',
          'context',
          'max turns',
          'max_turns',
          '会话行为',
          '自动命名',
          '上下文压缩',
          '最大轮次',
        ],
      },
      {
        id: 'acp-agents',
        section: 'runtime-session',
        view: 'acp-agents',
        icon: 'acp-agents',
        label: () => st('External agents'),
        keywords: ['acp', 'external agent', 'claude-code', 'codex', 'antigravity', 'stdio', '外部智能体'],
      },
    ],
  },
  {
    id: 'extensions',
    label: () => st('Extensions & tools'),
    icon: 'plugins-tools',
    keywords: ['plugin', 'skill', 'MCP', '扩展', '工具'],
    tasks: [
      {
        id: 'plugins',
        section: 'plugins-tools',
        view: 'plugin-workbench',
        relatedViews: ['plugin-workbench', 'marketplace'],
        icon: 'plugins-tools',
        label: () => st('Plugins'),
        keywords: ['plugin marketplace', 'install', 'commands', 'hooks', 'hook', '插件', '市场', '钩子'],
      },
      {
        id: 'skills',
        section: 'skills',
        view: 'library',
        relatedViews: ['library', 'install'],
        icon: 'skills',
        label: () => st('Skills'),
        keywords: ['SKILL.md', 'install skills', '技能', '安装'],
      },
      {
        id: 'mcp-client',
        section: 'mcp-connections',
        view: 'connections',
        icon: 'mcp-connections',
        label: () => st('MCP connections'),
        keywords: ['external MCP', 'client', 'connect', '外部', '接入'],
      },
    ],
  },
  {
    id: 'security',
    label: () => st('Security & permissions'),
    icon: 'permissions',
    keywords: ['security', 'permission', 'sandbox', 'allow', 'deny', '权限', '安全', '沙盒'],
    tasks: [
      {
        id: 'access',
        section: 'permissions',
        view: 'access',
        icon: 'permissions',
        label: () => st('Access & safeguards'),
        keywords: [
          'read',
          'write',
          'path',
          'network',
          'tools',
          'plugin access',
          'sandbox',
          'mxc',
          'resource preflight',
          'saved approvals',
          'remembered',
          'revoke',
          'allow',
          'auto',
          'ask',
          'deny',
          '文件',
          '网络',
          '工具',
          '插件访问',
          '沙盒',
          '资源预检',
          '审批记录',
          '已保存审批',
        ],
        searchTargets: () => [
          {
            view: 'access',
            label: st('Permission policy'),
            keywords: ['filesystem', 'file', 'path', 'network', 'tools', 'plugin access', '文件', '网络', '工具'],
          },
          {
            view: 'access',
            hash: '#permission-sandbox',
            label: st('Sandbox & safeguards'),
            keywords: ['sandbox', 'mxc', 'resource guard', 'resource preflight', '沙盒', '资源预检'],
          },
          {
            view: 'access',
            hash: '#permission-saved-rules',
            label: st('Saved approvals'),
            keywords: ['saved approvals', 'remembered', 'revoke', '审批记录', '已保存的审批规则', '撤销'],
          },
        ],
      },
      {
        id: 'profiles',
        section: 'permissions',
        view: 'profiles',
        icon: 'permission-templates',
        label: () => st('Permission templates'),
        keywords: ['profile', 'template', 'policy', '权限模板', '权限配置'],
      },
      {
        id: 'assignments',
        section: 'permissions',
        view: 'assignments',
        icon: 'channel-bindings',
        label: () => st('Channel bindings'),
        keywords: ['channel', 'telegram', 'bot', 'groups', 'users', '渠道绑定', '群聊', '成员'],
      },
    ],
  },
  {
    id: 'appearance',
    label: () => st('Interface & experience'),
    icon: 'interface',
    keywords: ['appearance', 'theme', 'chat', 'notifications', 'shortcuts', 'tui', '界面', '体验'],
    tasks: [
      {
        id: 'conversation',
        section: 'interface',
        view: 'conversation',
        icon: 'conversation',
        label: () => st('Chat & interaction'),
        keywords: [
          'conversation',
          'reasoning',
          'timestamps',
          'vim',
          'activity',
          'cache',
          'push',
          'notifications',
          'keyboard',
          'shortcuts',
          'hotkey',
          '对话',
          '交互',
          '展示',
          '展开',
          '缓存保护',
          '通知',
          '快捷键',
        ],
        searchTargets: () => [
          {
            view: 'conversation',
            label: st('Chat & interaction'),
            keywords: [
              'conversation',
              'reasoning',
              'timestamps',
              'vim',
              'activity',
              'cache',
              '对话',
              '展开',
              '缓存保护',
            ],
          },
          {
            view: 'conversation',
            hash: '#settings-notifications',
            label: st('Browser notifications'),
            keywords: ['push', 'notifications', '通知', '推送'],
          },
          {
            view: 'conversation',
            hash: '#settings-shortcuts',
            label: st('Keyboard shortcuts'),
            keywords: ['keyboard', 'shortcuts', 'hotkey', '快捷键'],
          },
        ],
      },
      {
        id: 'appearance',
        section: 'interface',
        view: 'web-appearance',
        icon: 'interface',
        label: () => st('Appearance & terminal'),
        keywords: [
          'font',
          'theme',
          'size',
          'language',
          'tui',
          'terminal',
          'graphics',
          '外观',
          '字体',
          '主题',
          '语言',
          '终端',
        ],
        searchTargets: () => [
          {
            view: 'web-appearance',
            label: st('Web interface'),
            keywords: ['font', 'theme', 'size', 'language', 'radius', 'padding', '外观', '字体', '主题', '语言'],
          },
          {
            view: 'web-appearance',
            hash: '#settings-tui',
            label: st('Terminal TUI'),
            keywords: ['tui', 'terminal', 'graphics', '终端'],
          },
        ],
      },
    ],
  },
  {
    id: 'records',
    label: () => st('Data & storage'),
    icon: 'storage',
    keywords: ['history', 'usage', 'memory', 'storage', 'disk', '数据', '存储', '记录'],
    tasks: [
      {
        id: 'usage',
        section: 'diagnostics',
        view: 'usage',
        icon: 'usage',
        label: () => st('Usage & costs'),
        keywords: ['token', 'cost', 'billing', 'performance', '用量', '费用', '成本'],
      },
      {
        id: 'memory',
        section: 'diagnostics',
        view: 'memories',
        icon: 'memories',
        label: () => st('Memory management'),
        keywords: ['memory', 'index', 'documents', 'retrieval', 'agena.memory', '记忆', '记忆库', '记忆设置'],
        searchTargets: () => [
          {
            view: 'memories',
            label: st('Memory library'),
            keywords: ['memory', 'index', 'documents', '记忆库'],
          },
          {
            view: 'memories',
            hash: '#settings-memory-settings',
            label: st('Memory settings'),
            keywords: [
              'memory settings',
              'retrieval',
              'project instructions',
              'agena.memory',
              '记忆设置',
              '记忆检索',
              '项目指令',
            ],
          },
        ],
      },
      {
        id: 'storage',
        section: 'runtime-session',
        view: 'storage',
        icon: 'storage',
        label: () => st('Storage management'),
        keywords: ['storage', 'disk', 'cleanup', 'attachments', 'database', '存储', '磁盘', '清理'],
      },
    ],
  },
  {
    id: 'operations',
    label: () => st('System & operations'),
    icon: 'diagnostics',
    keywords: ['runtime', 'server', 'advanced', 'system', 'mcp server', '运行', '系统', '维护'],
    tasks: [
      {
        id: 'tracing',
        section: 'diagnostics',
        view: 'runtime',
        icon: 'diagnostics',
        label: () => st('Runtime & services'),
        keywords: [
          'tracing',
          'logs',
          'reload',
          'validate',
          'MCP server',
          'OAuth',
          'ChatGPT',
          'expose',
          '运行时',
          '日志',
          '重载',
          '对外服务',
          'MCP 服务器',
        ],
        searchTargets: () => [
          {
            view: 'runtime',
            label: st('Runtime & logs'),
            keywords: ['tracing', 'logs', 'reload', 'validate', '运行时', '日志', '重载'],
          },
          {
            view: 'runtime',
            hash: '#settings-mcp-server',
            label: st('External MCP service'),
            keywords: ['mcp server', 'oauth', 'chatgpt', 'expose', '对外服务', 'MCP 服务器'],
          },
        ],
      },
      {
        id: 'advanced',
        section: 'diagnostics',
        view: 'advanced-settings',
        icon: 'advanced',
        label: () => st('Advanced settings'),
        keywords: ['JSON', 'global', 'workspace', '高级配置'],
      },
    ],
  },
]

/** One task row per intent, including search terms from every contained legacy page. */
export function buildSettingsNavigationCategories(): SettingsSidebarTab[] {
  const pages = new Map(
    SETTINGS_CATEGORIES.flatMap((category) => category.tasks.map((task) => task.section)).map((section) => [
      section,
      buildSettingsSubpages(section),
    ]),
  )
  return SETTINGS_CATEGORIES.map((category) => ({
    id: category.id,
    label: category.label(),
    icon: category.icon,
    group: 'all',
    keywords: [...(category.keywords || [])],
    children: category.tasks.map((task) => {
      const relatedViews = [...(task.relatedViews || [task.view])]
      const related = (pages.get(task.section) || []).filter((page) => relatedViews.includes(page.id))
      const customTargets = task.searchTargets ? task.searchTargets() : []
      return {
        id: task.id,
        section: task.section,
        view: task.view,
        relatedViews,
        icon: task.icon,
        searchTargets:
          customTargets.length > 0
            ? customTargets
            : related.map((page) => ({
                view: page.id,
                label: page.label,
                keywords: [page.description, ...(page.keywords || []), ...(page.aliases || [])],
              })),
        label: task.label(),
        description: related.map((page) => page.description).join(' '),
        keywords: [
          ...(task.keywords || []),
          ...related.flatMap((page) => [
            page.label,
            page.description,
            ...(page.aliases || []),
            ...(page.keywords || []),
          ]),
        ],
      }
    }),
  }))
}
