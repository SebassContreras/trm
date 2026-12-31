// Installable PWA service worker for trm with lock-screen Web Push handlers (MOB-S5).
self.addEventListener("install", () => {
  self.skipWaiting();
});

self.addEventListener("activate", (event) => {
  event.waitUntil(self.clients.claim());
});

// Never intercept or cache /api/* streams; pass requests directly to the network.
self.addEventListener("fetch", () => {});

function validSessionId(val) {
  return typeof val === "number" && Number.isSafeInteger(val) && val > 0 ? val : null;
}

self.addEventListener("push", (event) => {
  let data = null;
  try {
    data = event.data ? event.data.json() : null;
  } catch {
    data = null;
  }

  const kind = data && typeof data.kind === "string" ? data.kind : "done";
  const session = data ? validSessionId(data.session) : null;
  const daemonId =
    data && typeof data.daemon_id === "string" && data.daemon_id ? data.daemon_id : "";
  const pane = data && typeof data.pane === "string" && data.pane ? data.pane : "Agent";
  const project = data && typeof data.project === "string" ? data.project : "";
  const agent = data && typeof data.agent === "string" ? data.agent : "";

  const title =
    kind === "waiting_approval" ? `Approval needed: ${pane}` : `Done: ${pane}`;
  const bodyParts = [];
  if (project) bodyParts.push(project);
  if (agent) bodyParts.push(agent);
  const body =
    bodyParts.length > 0
      ? bodyParts.join(" · ")
      : kind === "waiting_approval"
        ? "Tap to review request"
        : "Agent finished its turn";

  const params = new URLSearchParams();
  if (session !== null) params.set("pane", String(session));
  if (daemonId) params.set("daemon", daemonId);
  const qs = params.toString();
  const targetUrl = qs ? `/?${qs}` : "/";
  const tag = session !== null ? `trm-${daemonId || "local"}-${session}-${kind}` : `trm-${kind}`;

  event.waitUntil(
    self.registration.showNotification(title, {
      body,
      tag,
      icon: "/icon-192.png",
      badge: "/icon-192.png",
      renotify: kind === "waiting_approval",
      data: { url: targetUrl, session, daemonId },
    })
  );
});

self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  const notifData = event.notification.data || {};
  const session = validSessionId(notifData.session);
  const daemonId = typeof notifData.daemonId === "string" ? notifData.daemonId : "";
  const targetUrl = typeof notifData.url === "string" ? notifData.url : "/";

  event.waitUntil(
    self.clients.matchAll({ type: "window", includeUncontrolled: true }).then((windowClients) => {
      for (const client of windowClients) {
        if ("focus" in client) {
          if (session !== null) {
            client.postMessage({ type: "trm_open_pane", session, daemonId });
          }
          return client.focus();
        }
      }
      if (self.clients.openWindow) {
        return self.clients.openWindow(targetUrl);
      }
      return undefined;
    })
  );
});
