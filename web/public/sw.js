// Minimal installable PWA service worker for trm (Web Push handler arrives in MOB-S5).
self.addEventListener("install", () => {
  self.skipWaiting();
});

self.addEventListener("activate", (event) => {
  event.waitUntil(self.clients.claim());
});

// Never intercept or cache /api/* streams; pass requests directly to the network.
self.addEventListener("fetch", () => {});
