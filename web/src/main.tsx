import { render } from "preact";
import { App } from "./App";
import "./styles/theme.css";

const root = document.getElementById("app");
if (root) {
  render(<App />, root);
}

if ("serviceWorker" in navigator) {
  window.addEventListener("load", () => {
    navigator.serviceWorker.register("/sw.js").catch(() => {
      // Service worker registration is best-effort on non-HTTPS dev origins.
    });
  });
}
