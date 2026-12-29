/* This worker only handles notifications. No app-shell or API caching. */
self.addEventListener('install', (event) => event.waitUntil(self.skipWaiting()))
self.addEventListener('activate', (event) => event.waitUntil(self.clients.claim()))

const ACP_SESSION_ID_START = 2 ** 52

function sessionNotificationUrl(sessionId) {
  if (!Number.isSafeInteger(sessionId) || sessionId <= 0) {
    return '/settings/interface?view=web-appearance'
  }
  const route = sessionId >= ACP_SESSION_ID_START ? '/acp' : '/chat'
  return `${route}?sessionId=${sessionId}`
}

function isSameNavigationTarget(clientUrl, targetUrl) {
  return (
    clientUrl.origin === targetUrl.origin &&
    clientUrl.pathname === targetUrl.pathname &&
    clientUrl.search === targetUrl.search &&
    (!targetUrl.hash || clientUrl.hash === targetUrl.hash)
  )
}

function isAppWindowClient(client, origin) {
  try {
    const clientUrl = new URL(client.url)
    return clientUrl.origin === origin && !clientUrl.pathname.startsWith('/_preview/')
  } catch {
    return false
  }
}

function requestClientNavigation(client, relativeUrl, timeoutMs = 400) {
  return new Promise((resolve) => {
    if (typeof MessageChannel !== 'function') {
      try {
        client.postMessage({ type: 'agena:notification-navigate', url: relativeUrl })
        resolve(true)
      } catch {
        resolve(false)
      }
      return
    }
    const channel = new MessageChannel()
    let settled = false
    const timer = setTimeout(() => {
      if (settled) return
      settled = true
      try {
        channel.port1.close()
      } catch {
        // Ignore port close failures.
      }
      resolve(false)
    }, timeoutMs)
    channel.port1.onmessage = (event) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      try {
        channel.port1.close()
      } catch {
        // Ignore port close failures.
      }
      resolve(Boolean(event.data?.ok))
    }
    try {
      client.postMessage({ type: 'agena:notification-navigate', url: relativeUrl }, [channel.port2])
    } catch {
      if (!settled) {
        settled = true
        clearTimeout(timer)
        resolve(false)
      }
    }
  })
}

self.addEventListener('push', (event) => {
  event.waitUntil(
    (async () => {
      const payload = event.data?.json() || {}
      if (typeof payload.id !== 'string' || typeof payload.body !== 'string') return
      const url = sessionNotificationUrl(payload.session_id)
      try {
        await self.registration.showNotification(payload.title || 'Agena', {
          body: payload.body,
          icon: '/android-chrome-192x192.png?v=shift',
          // Retries replace the same event silently; a new reply/request gets
          // its own identity and can alert even if an older notice is visible.
          tag: `agena:push:${payload.id}`,
          requireInteraction: true,
          data: { url, eventId: payload.id },
        })
        await report({ type: 'agena:notification-shown', id: payload.id })
      } catch (error) {
        await report({
          type: 'agena:notification-error',
          id: payload.id,
          error: String(error?.message || error || 'Browser rejected the notification'),
        })
        throw new Error('Browser could not display the push notification')
      }
    })(),
  )
})

async function report(message) {
  try {
    const clients = await self.clients.matchAll({ type: 'window', includeUncontrolled: true })
    for (const client of clients) {
      try {
        client.postMessage(message)
      } catch {
        // The page can close or be discarded between matching and reporting.
      }
    }
  } catch {
    // A diagnostic receipt must not invalidate a displayed notification.
  }
}

self.addEventListener('notificationclick', (event) => {
  event.notification.close()
  event.waitUntil(
    (async () => {
      const url = new URL(event.notification.data?.url || '/', self.location.origin)
      if (url.origin !== self.location.origin) return
      const relativeTarget = `${url.pathname}${url.search}${url.hash}`
      const allClients = await self.clients.matchAll({ type: 'window', includeUncontrolled: true })
      const appClients = allClients.filter((client) => isAppWindowClient(client, url.origin))
      // Prefer a window already showing the exact target session/route, then focused/visible windows.
      appClients.sort((a, b) => {
        const aExact = isSameNavigationTarget(new URL(a.url), url) ? 1 : 0
        const bExact = isSameNavigationTarget(new URL(b.url), url) ? 1 : 0
        if (aExact !== bExact) return bExact - aExact
        const aFocused = a.focused ? 1 : 0
        const bFocused = b.focused ? 1 : 0
        if (aFocused !== bFocused) return bFocused - aFocused
        const aVisible = a.visibilityState === 'visible' ? 1 : 0
        const bVisible = b.visibilityState === 'visible' ? 1 : 0
        return bVisible - aVisible
      })
      for (const client of appClients) {
        try {
          const focused = (await client.focus()) || client
          const currentUrl = new URL(focused.url || client.url)
          if (isSameNavigationTarget(currentUrl, url)) {
            // Already viewing this exact session/route: focus without reloading the page.
            void requestClientNavigation(focused, relativeTarget, 150)
            return
          }
          // Ask the live SPA to switch routes via Vue Router without a full page reload.
          if (await requestClientNavigation(focused, relativeTarget, 400)) return
          // Fallback only if the existing window did not acknowledge SPA navigation.
          if (typeof focused.navigate === 'function' && (await focused.navigate(url.href))) return
        } catch {
          // A discarded or closing window may disappear during the click.
        }
      }
      await self.clients.openWindow(url.href)
    })(),
  )
})
