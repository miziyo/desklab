// labdesk service worker: push notifications only. No fetch handler and no cache, so the page
// itself is always loaded fresh from the server.

self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', (e) => e.waitUntil(self.clients.claim()));

/** Ask an open page which session it shows. Pages that do not answer in time count as not showing it. */
function viewing(client) {
  return new Promise((resolve) => {
    const ch = new MessageChannel();
    const timer = setTimeout(() => resolve(null), 500);
    ch.port1.onmessage = (m) => { clearTimeout(timer); resolve(m.data); };
    client.postMessage({ type: 'which-session' }, [ch.port2]);
  });
}

self.addEventListener('push', (e) => {
  let data = {};
  try { data = e.data ? e.data.json() : {}; } catch { data = {}; }
  e.waitUntil((async () => {
    // Skip the notification when this session is already on screen.
    if (data.session) {
      const wins = await self.clients.matchAll({ type: 'window' });
      const views = await Promise.all(wins.map(viewing));
      if (views.some((v) => v && v.visible && v.session === data.session)) return;
    }
    await self.registration.showNotification(data.title || 'labdesk', {
      body: data.body || '',
      tag: data.tag || 'labdesk',
      renotify: true,
      data: { session: data.session || '' },
    });
  })());
});

self.addEventListener('notificationclick', (e) => {
  e.notification.close();
  const session = (e.notification.data && e.notification.data.session) || '';
  const url = new URL('/' + (session ? '#' + encodeURIComponent(session) : ''), self.location.origin).href;
  e.waitUntil((async () => {
    const wins = await self.clients.matchAll({ type: 'window', includeUncontrolled: true });
    for (const c of wins) {
      if (new URL(c.url).origin !== self.location.origin) continue;
      await c.focus();
      if ('navigate' in c) await c.navigate(url);
      return;
    }
    await self.clients.openWindow(url);
  })());
});
