// Notification clicks only. This worker never intercepts requests or caches project data.
self.addEventListener('notificationclick', (event) => {
  event.notification.close()
  const project = event.notification.data?.project
  if (typeof project !== 'string') return
  event.waitUntil(
    (async () => {
      const windows = await self.clients.matchAll({ type: 'window', includeUncontrolled: true })
      const found = windows.find((client) => {
        const url = new URL(client.url)
        return url.pathname === '/' && (url.searchParams.get('project') || 'default') === project
      })
      if (found) {
        found.postMessage({ type: 'desk.openInbox', project })
        await found.focus()
      } else {
        await self.clients.openWindow('/?project=' + encodeURIComponent(project) + '#today/pending')
      }
    })(),
  )
})
