// Fallback Service Worker for browsers that do not handle Declarative Web Push natively
// (Safari/iOS 18.4+ displays `web_push: 8030` payloads directly without waking this worker).

self.addEventListener("install", () => {
  self.skipWaiting();
});

self.addEventListener("activate", (event) => {
  event.waitUntil(self.clients.claim());
});

self.addEventListener("push", (event) => {
  let payload;
  try {
    payload = event.data ? event.data.json() : null;
  } catch {
    return;
  }
  const n = payload && payload.notification;
  if (!n || !n.title) return;

  const badge = typeof payload.app_badge === "number" ? payload.app_badge : null;
  const tasks = [
    self.registration.showNotification(n.title, {
      body: n.body || "",
      tag: n.tag || undefined,
      silent: Boolean(n.silent),
      icon: "./icon-192.png",
      data: { navigate: n.navigate || self.registration.scope },
    }),
  ];
  if (badge !== null && self.navigator) {
    if (badge > 0 && typeof self.navigator.setAppBadge === "function") {
      tasks.push(self.navigator.setAppBadge(badge).catch(() => {}));
    } else if (badge === 0 && typeof self.navigator.clearAppBadge === "function") {
      tasks.push(self.navigator.clearAppBadge().catch(() => {}));
    }
  }
  event.waitUntil(Promise.all(tasks));
});

self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  const target = (event.notification.data && event.notification.data.navigate) || self.registration.scope;
  let session = null;
  try {
    session = new URL(target, self.location.origin).searchParams.get("session");
  } catch {}

  event.waitUntil(
    self.clients.matchAll({ type: "window", includeUncontrolled: true }).then((list) => {
      for (const client of list) {
        if ("focus" in client) {
          if (session) {
            client.postMessage({ type: "open_session", session });
          }
          return client.focus();
        }
      }
      if (self.clients.openWindow) {
        return self.clients.openWindow(target);
      }
    })
  );
});
