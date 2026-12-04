import { createRouter, createWebHistory, type RouteLocationNormalizedLoaded, type RouteRecordRaw } from 'vue-router'
import { sessionStorageKeys } from '@/lib/persistence/storageKeys'
import { botIdQuery, isBotId } from '@/lib/bots'
import { hasEmbeddedWorkspacePaneQuery } from '@/app/windowScope'
import { readSessionIdFromQuery } from '@/app/navigation/sessionQuery'
import { isAcpSessionId } from '@/lib/acpSession'

const CHUNK_RECOVERY_KEY = sessionStorageKeys.app.chunkRecoveryReloaded

function errMsg<T>(err: T): string {
  if (err instanceof Error) return err.message || String(err)
  return String(err)
}

function isProbablyLazyChunkError<T>(err: T): boolean {
  const msg = errMsg(err)
  // Browser/Vite (prod)
  if (msg.includes('Failed to fetch dynamically imported module')) return true
  if (msg.includes('Importing a module script failed')) return true
  // Webpack-style chunk loader (just in case)
  if (msg.includes('Loading chunk')) return true
  if (msg.includes('ChunkLoadError')) return true
  return false
}

const routes: RouteRecordRaw[] = [
  { path: '/bot', component: () => import('./pages/ChatPage.vue'), meta: { shellSidebar: 'chat', mobilePanel: 'bot' } },
  {
    path: '/integrations',
    component: () => import('./pages/IntegrationsPage.vue'),
    meta: { shellSidebar: 'none', mobilePanel: 'integrations' },
  },
  {
    path: '/assistant',
    component: () => import('./pages/AssistantPage.vue'),
    meta: { shellSidebar: 'none', mobilePanel: 'assistant' },
  },
  {
    path: '/',
    component: () => import('./pages/EmptyWorkspacePage.vue'),
    meta: { shellSidebar: 'chat', mobilePanel: 'sessions' },
  },
  {
    path: '/chat',
    component: () => import('./pages/ChatPage.vue'),
    meta: { shellSidebar: 'chat', mobilePanel: 'sessions' },
  },
  {
    path: '/acp',
    component: () => import('./pages/ChatPage.vue'),
    meta: { shellSidebar: 'acp', mobilePanel: 'acp' },
  },
  {
    path: '/terminal',
    component: () => import('./pages/TerminalPage.vue'),
    meta: { shellSidebar: 'none', mobilePanel: 'terminal' },
  },
  {
    path: '/files',
    component: () => import('./pages/FilesPage.vue'),
    meta: { shellSidebar: 'none', mobilePanel: 'files' },
  },
  {
    path: '/preview',
    component: () => import('./pages/PreviewPage.vue'),
    meta: { shellSidebar: 'none', mobilePanel: 'preview' },
  },
  {
    path: '/browser',
    component: () => import('./pages/BrowserPage.vue'),
    meta: { shellSidebar: 'none', mobilePanel: 'browser' },
  },
  {
    path: '/git',
    component: () => import('./pages/GitPage.vue'),
    meta: { shellSidebar: 'none', mobilePanel: 'git' },
  },
  {
    path: '/plugins',
    component: () => import('./pages/PluginSettingsEntry.vue'),
    meta: { shellSidebar: 'none', mobilePanel: 'plugins' },
  },
  {
    path: '/plugins/:pluginId/:pageId/:pathMatch(.*)*',
    component: () => import('./pages/PluginAppPage.vue'),
    meta: { shellSidebar: 'none', mobilePanel: 'plugins' },
  },
  {
    path: '/settings/:section?',
    component: () => import('./pages/SettingsPage.vue'),
    meta: { shellSidebar: 'none', mobilePanel: 'settings' },
  },
  {
    path: '/:pathMatch(.*)*',
    redirect: '/',
  },
]

export const router = createRouter({
  history: createWebHistory(),
  routes,
})

router.beforeEach((to, from) => {
  const sessionId = readSessionIdFromQuery(to.query)
  if (sessionId && (to.path === '/chat' || to.path === '/acp') && (to.path === '/acp') !== isAcpSessionId(sessionId)) {
    const { sessionId: _sessionId, ...query } = to.query
    return { path: to.path, query, hash: to.hash, replace: true }
  }
  if (to.path === '/assistant' && from.path === '/bot' && isBotId(botIdQuery(from.query))) {
    return { path: '/bot', query: { ...from.query, editPersona: '1' } }
  }
  if (!hasEmbeddedWorkspacePaneQuery(to.query)) return true

  const nextQuery: Record<string, string> = {}
  for (const [key, value] of Object.entries(to.query || {})) {
    const normalizedKey = String(key || '').trim()
    if (!normalizedKey || normalizedKey.toLowerCase() === 'ocembed') continue

    const normalizedValue = Array.isArray(value)
      ? String(value.find((item) => String(item || '').trim()) || '').trim()
      : String(value || '').trim()
    if (normalizedValue) nextQuery[normalizedKey] = normalizedValue
  }

  return {
    path: to.path,
    query: nextQuery,
    hash: to.hash,
    replace: true,
  }
})

// In production, a service-worker update / CDN cache / rolling deploy can briefly
// leave the app with an in-memory bundle that references a chunk that no longer
// exists on the server. Vue Router surfaces that as a lazy-load error.
//
// Recovery strategy: hard reload once per tab session to pick up a consistent
// asset graph.
router.onError((err, to?: RouteLocationNormalizedLoaded) => {
  if (!isProbablyLazyChunkError(err)) return

  let alreadyReloaded = false
  try {
    alreadyReloaded = sessionStorage.getItem(CHUNK_RECOVERY_KEY) === '1'
    if (!alreadyReloaded) sessionStorage.setItem(CHUNK_RECOVERY_KEY, '1')
  } catch {
    // ignore storage failures
  }

  try {
    console.warn('[router] lazy chunk load failed; reloading once', {
      to: to?.fullPath,
      message: errMsg(err),
    })
  } catch {
    // ignore
  }

  if (alreadyReloaded) return

  // Prefer the failed navigation target if available.
  const target = typeof to?.fullPath === 'string' && to.fullPath ? to.fullPath : window.location.href
  window.location.assign(target)
})
