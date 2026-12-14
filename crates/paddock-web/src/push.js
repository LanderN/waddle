// Web Push browser bridge for paddock-web: prefers Declarative Web Push (`window.pushManager`
// on iOS/Safari 18.4+) and falls back to Service Worker PushManager (`./sw.js`).

let cachedBaseUrl = "";
let cachedKey = null;
let cachedManager = null;
let cachedSub = null;
let subscribed = false;
let notifyState = () => {};
let notifyError = () => {};

function urlBase64ToUint8Array(b64) {
  const pad = "=".repeat((4 - (b64.length % 4)) % 4);
  const raw = atob((b64 + pad).replace(/-/g, "+").replace(/_/g, "/"));
  const out = new Uint8Array(raw.length);
  for (let i = 0; i < raw.length; i++) out[i] = raw.charCodeAt(i);
  return out;
}

function bytesToBase64Url(buf) {
  const bytes = new Uint8Array(buf);
  let bin = "";
  for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
  return btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

function keysEqual(a, b) {
  if (!a || !b) return false;
  const ua = new Uint8Array(a);
  const ub = new Uint8Array(b);
  if (ua.length !== ub.length) return false;
  for (let i = 0; i < ua.length; i++) {
    if (ua[i] !== ub[i]) return false;
  }
  return true;
}

function extractSubscription(sub, baseUrl) {
  const p256dhBuf = typeof sub.getKey === "function" ? sub.getKey("p256dh") : null;
  const authBuf = typeof sub.getKey === "function" ? sub.getKey("auth") : null;
  const json = typeof sub.toJSON === "function" ? sub.toJSON() : null;
  const p256dh = p256dhBuf ? bytesToBase64Url(p256dhBuf) : json?.keys?.p256dh || "";
  const auth = authBuf ? bytesToBase64Url(authBuf) : json?.keys?.auth || "";
  return {
    endpoint: sub.endpoint,
    p256dh,
    auth,
    base_url: baseUrl,
  };
}

function postJson(url, body) {
  return fetch(url, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
}

export async function init_push(baseUrl, onState, onError, onOpenSession) {
  cachedBaseUrl = baseUrl.replace(/\/+$/, "");
  notifyState = onState;
  notifyError = onError;

  if (navigator.serviceWorker && typeof navigator.serviceWorker.addEventListener === "function") {
    navigator.serviceWorker.addEventListener("message", (ev) => {
      if (ev.data && ev.data.type === "open_session" && typeof ev.data.session === "string") {
        onOpenSession(ev.data.session);
      }
    });
  }

  try {
    const res = await fetch(`${cachedBaseUrl}/api/push/key`);
    if (res.ok) {
      const data = await res.json();
      if (data && typeof data.public_key === "string" && data.public_key.length > 0) {
        cachedKey = urlBase64ToUint8Array(data.public_key);
      }
    }
  } catch (err) {
    console.warn("paddock push: failed to fetch VAPID key:", err);
  }

  try {
    if (typeof window.pushManager !== "undefined" && window.pushManager) {
      cachedManager = window.pushManager;
    } else if (window.isSecureContext && "serviceWorker" in navigator) {
      await navigator.serviceWorker.register("./sw.js");
      const reg = await navigator.serviceWorker.ready;
      if (reg && reg.pushManager) {
        cachedManager = reg.pushManager;
      }
    }
  } catch (err) {
    console.warn("paddock push: pushManager unavailable:", err);
  }

  if (!cachedManager) {
    subscribed = false;
    notifyState(false);
    return;
  }

  try {
    const existing = await cachedManager.getSubscription();
    if (existing) {
      const existingKey = existing.options && existing.options.applicationServerKey;
      if (cachedKey && existingKey && !keysEqual(existingKey, cachedKey)) {
        await existing.unsubscribe().catch(() => {});
        cachedSub = null;
        subscribed = false;
        notifyState(false);
      } else {
        cachedSub = existing;
        subscribed = true;
        notifyState(true);
        // Re-sync with server in case server state was cleared.
        postJson(`${cachedBaseUrl}/api/push/subscribe`, extractSubscription(existing, cachedBaseUrl)).catch(() => {});
      }
    } else {
      cachedSub = null;
      subscribed = false;
      notifyState(false);
    }
  } catch (err) {
    console.warn("paddock push: getSubscription failed:", err);
    subscribed = false;
    notifyState(false);
  }
}

export function is_push_subscribed() {
  return subscribed;
}

// Called synchronously inside a click handler so Safari preserves the transient user gesture
// required by `pushManager.subscribe()` (no `await` before calling `subscribe`).
export function toggle_push() {
  if (!window.isSecureContext) {
    notifyError("Push notifications require HTTPS");
    return;
  }
  if (!cachedManager) {
    const touchApple = navigator.maxTouchPoints > 0 && /iPhone|iPad|iPod|Macintosh/i.test(navigator.userAgent);
    const standalone =
      (window.matchMedia && window.matchMedia("(display-mode: standalone)").matches) ||
      window.navigator.standalone === true;
    if (touchApple && !standalone) {
      notifyError("Add to Home Screen for push notifications");
    } else {
      notifyError("Push notifications are not supported in this browser");
    }
    return;
  }
  if (!cachedKey) {
    notifyError("Push key unavailable from server");
    return;
  }

  if (subscribed && cachedSub) {
    const sub = cachedSub;
    const endpoint = sub.endpoint;
    sub
      .unsubscribe()
      .then(() => postJson(`${cachedBaseUrl}/api/push/unsubscribe`, { endpoint }))
      .then(() => {
        cachedSub = null;
        subscribed = false;
        notifyState(false);
      })
      .catch((err) => notifyError(`Push unsubscribe failed: ${err?.message || err}`));
    return;
  }

  if (typeof Notification !== "undefined" && Notification.permission === "denied") {
    notifyError("Notifications blocked in browser settings");
    return;
  }

  let subPromise;
  try {
    subPromise = cachedManager.subscribe({
      userVisibleOnly: true,
      applicationServerKey: cachedKey,
    });
  } catch (err) {
    notifyError(`Push subscribe failed: ${err?.message || err}`);
    return;
  }

  subPromise
    .then(async (sub) => {
      const res = await postJson(`${cachedBaseUrl}/api/push/subscribe`, extractSubscription(sub, cachedBaseUrl));
      if (!res.ok) {
        const text = await res.text().catch(() => "");
        await sub.unsubscribe().catch(() => {});
        throw new Error(text || `HTTP ${res.status}`);
      }
      cachedSub = sub;
      subscribed = true;
      notifyState(true);
    })
    .catch((err) => {
      if (err && err.name === "NotAllowedError") {
        notifyError("Notifications permission denied");
      } else {
        notifyError(`Push subscribe failed: ${err?.message || err}`);
      }
    });
}

export function set_app_badge(count) {
  if (!navigator) return;
  if (count > 0 && typeof navigator.setAppBadge === "function") {
    navigator.setAppBadge(count).catch(() => {});
  } else if (count === 0 && typeof navigator.clearAppBadge === "function") {
    navigator.clearAppBadge().catch(() => {});
  }
}

export function take_initial_session() {
  try {
    const url = new URL(window.location.href);
    const session = url.searchParams.get("session");
    if (!session) return null;
    url.searchParams.delete("session");
    window.history.replaceState(null, "", url.pathname + url.search + url.hash);
    return session;
  } catch {
    return null;
  }
}
