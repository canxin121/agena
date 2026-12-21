const STORAGE_NAMESPACE = 'studio'

function namespacedKey(path: string): string {
  return `${STORAGE_NAMESPACE}.${path}`
}

export const localStorageKeys = {
  ui: {
    sidebarOpen: namespacedKey('ui.sidebar.open'),
    sidebarWidth: namespacedKey('ui.sidebar.width'),
    sidebarTab: namespacedKey('ui.sidebar.tab'),
    gitHistorySearchExpanded: namespacedKey('ui.git-history.search.expanded'),
    activeMainTab: namespacedKey('ui.active-main-tab'),
    workspaceGroups: namespacedKey('ui.workspace-editor-groups'),
    activeWorkspaceGroupId: namespacedKey('ui.workspace-editor-group.active-id'),
    workspaceGroupPaneRatios: namespacedKey('ui.workspace-editor-group.ratios'),
    workspaceWindows: namespacedKey('ui.workspace-windows'),
    activeWorkspaceWindowId: namespacedKey('ui.workspace-window.active-id'),
    workspaceDockOpen: namespacedKey('ui.workspace-dock.open'),
    workspaceDockPanel: namespacedKey('ui.workspace-dock.panel'),
    workspaceDockPlacement: namespacedKey('ui.workspace-dock.placement'),
    workspaceDockWidth: namespacedKey('ui.workspace-dock.width'),
    workspaceDockHeight: namespacedKey('ui.workspace-dock.height'),
    workspacePreviewActiveSessionId: namespacedKey('ui.workspace-preview.active-session-id'),
    workspacePreviewSidebarQuery: namespacedKey('ui.workspace-preview.sidebar.query'),
    workspacePreviewSidebarPage: namespacedKey('ui.workspace-preview.sidebar.page'),
    workspacePreviewViewport: namespacedKey('ui.workspace-preview.viewport'),
    workspacePreviewViewportDesktopWidth: namespacedKey('ui.workspace-preview.viewport.desktop.width'),
    workspacePreviewViewportDesktopHeight: namespacedKey('ui.workspace-preview.viewport.desktop.height'),
    workspacePreviewViewportMobileWidth: namespacedKey('ui.workspace-preview.viewport.mobile.width'),
    workspacePreviewViewportMobileHeight: namespacedKey('ui.workspace-preview.viewport.mobile.height'),
    workspacePreviewViewportScale: namespacedKey('ui.workspace-preview.viewport.scale'),
    workspacePreviewTouchSimulation: namespacedKey('ui.workspace-preview.touch-simulation'),
    locale: namespacedKey('ui.locale'),
    botSidebarPage: namespacedKey('ui.bot-sidebar.page'),
    botSidebarTree: namespacedKey('ui.bot-sidebar.tree'),
    acpSidebarAgent: namespacedKey('ui.acp-sidebar.agent'),
    acpSidebarExpandedDirs: namespacedKey('ui.acp-sidebar.expanded-dirs'),
  },
  directory: {
    currentDirectoryByWindow: namespacedKey('directory.current-directory-by-window'),
  },
  chat: {
    sessionRunConfig: namespacedKey('chat.session-run-config'),
    lastSessionId: namespacedKey('chat.last-session-id'),
    acpViewBindings: namespacedKey('chat.acp-view-bindings'),
    composerUserHeight: namespacedKey('chat.composer.user-height'),
    promptHistory: namespacedKey('chat.prompt-history'),
    transcriptPartPageSize: namespacedKey('chat.transcript-part-page-size'),
    modelThinkingModeByKey: namespacedKey('chat.model.thinking-mode-by-key'),
    modelSpeedModeByKey: namespacedKey('chat.model.speed-mode-by-key'),
    sessionManualModelBySession: namespacedKey('chat.model.manual-by-session'),
    sidebarUiPrefs: namespacedKey('chat.sidebar-ui-prefs'),
    cacheBustGuardPrefs: namespacedKey('chat.cache-bust-guard'),
  },
  git: {
    selectedRepoByProject: namespacedKey('git.selected-repo-by-project'),
    closedReposByProject: namespacedKey('git.closed-repos-by-project'),
    gitmoji: namespacedKey('git.gitmoji'),
  },
  terminal: {
    gitHandoffSessionName: namespacedKey('terminal.git-handoff-session-name'),
  },
  files: {
    showHidden: namespacedKey('files.show-hidden'),
    respectGitignore: namespacedKey('files.respect-gitignore'),
    autosave: namespacedKey('files.autosave'),
    viewerBlameVisible: namespacedKey('files.viewer.blame-visible'),
    viewerTimelineVisible: namespacedKey('files.viewer.timeline-visible'),
    sidebarMode: namespacedKey('files.sidebar-mode'),
    searchMode: namespacedKey('files.search-mode'),
    contentScopeMode: namespacedKey('files.content-scope-mode'),
    explorerUiPrefix: namespacedKey('files.explorer.ui:'),
    explorerCachePrefix: namespacedKey('files.explorer.cache:'),
  },
  settings: {
    lastRoute: namespacedKey('settings.last-route'),
  },
  notifications: {
    delivered: namespacedKey('notifications.delivered'),
  },
  auth: {
    serverTokenByBaseUrl: namespacedKey('auth.ui-token-by-base-url'),
  },
  broadcast: {
    channelFallbackEvent: namespacedKey('broadcast.event'),
  },
} as const

export const sessionStorageKeys = {
  app: {
    pageLoadToken: namespacedKey('app.page-load-token'),
    initialSessionQuery: namespacedKey('app.initial-session-query'),
    chunkRecoveryReloaded: namespacedKey('app.chunk-recovery-reloaded'),
  },
  auth: {
    authRequired: namespacedKey('auth.required'),
  },
  broadcast: {
    senderId: namespacedKey('broadcast.sender-id'),
  },
  acp: {
    sidebarListCache: namespacedKey('acp.sidebar-list-cache'),
  },
  terminal: {
    handoffKeyPrefix: namespacedKey('terminal.handoff:'),
  },
  browser: {
    control: namespacedKey('browser.control'),
  },
  sessions: {
    bootCollapseAppliedToken: namespacedKey('sessions.boot-collapse.applied-token'),
    autoLoadExpandedAppliedToken: namespacedKey('sessions.auto-load-expanded.applied-token'),
  },
} as const

export function gitRepoScopedStorageKey(scope: string, repoRoot: string | null | undefined): string {
  const suffix = String(scope || '').trim()
  const root = String(repoRoot || '').trim()
  return `${namespacedKey(`git.repo.${suffix}`)}:${root || 'none'}`
}
