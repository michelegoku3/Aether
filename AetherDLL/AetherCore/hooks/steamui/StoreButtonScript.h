#pragma once

#include <string_view>

namespace ac::steamui::store {

// Self-contained, idempotent script injected into Steam Store app pages
// (`https://store.steampowered.com/app/<appId>/*`) via CDP.
//
// Communicates with AetherCore exclusively through the CDP binding
// `window.__aetherStoreBridge(json)` (zero polling, zero mixed-content fetch)
// and receives state updates via `window.__aetherStoreEvent(ev)`.
inline constexpr std::string_view kStoreButtonJs = R"AETHER_JS(
(function () {
  if (window.__aetherStoreBtnInstalled === true) return;
  window.__aetherStoreBtnInstalled = true;

  var match = /^\/app\/(\d+)/i.exec(window.location.pathname || "");
  if (!match) return;
  var appId = parseInt(match[1], 10);
  if (!appId || appId <= 0) return;

  var BTN_ID = "aether-store-add-btn";
  var STYLE_ID = "aether-store-add-style";
  var currentState = "idle";

  function ensureStyles() {
    if (document.getElementById(STYLE_ID)) return;
    var style = document.createElement("style");
    style.id = STYLE_ID;
    style.textContent =
      "#" + BTN_ID + " {" +
      "  display: inline-flex; align-items: center; gap: 6px;" +
      "  margin-right: 6px; padding: 0 14px; height: 30px; line-height: 30px;" +
      "  border-radius: 2px; border: 1px solid rgba(103, 193, 245, 0.45);" +
      "  background: linear-gradient(135deg, #1b2838 0%, #2a475e 100%);" +
      "  color: #67c1f5; font-family: inherit; font-size: 13px; font-weight: 600;" +
      "  cursor: pointer; vertical-align: top; transition: background 0.15s ease, color 0.15s ease, border-color 0.15s ease;" +
      "}" +
      "#" + BTN_ID + ":hover:not(:disabled) {" +
      "  background: linear-gradient(135deg, #2a475e 0%, #3d6c8e 100%);" +
      "  color: #ffffff; border-color: #67c1f5;" +
      "}" +
      "#" + BTN_ID + "[data-state='adding'] {" +
      "  opacity: 0.8; cursor: wait;" +
      "}" +
      "#" + BTN_ID + "[data-state='added'] {" +
      "  background: linear-gradient(135deg, #2d4d25 0%, #4c6b22 100%);" +
      "  color: #d2efa9; border-color: rgba(164, 208, 7, 0.55); cursor: default;" +
      "}" +
      "#" + BTN_ID + "[data-state='failed'] {" +
      "  border-color: rgba(232, 92, 92, 0.75); color: #ffb3b3;" +
      "}";
    (document.head || document.documentElement).appendChild(style);
  }

  function sendToCore(payload) {
    if (typeof window.__aetherStoreBridge === "function") {
      try {
        window.__aetherStoreBridge(JSON.stringify(payload));
      } catch (_) {}
    }
  }

  function applySnapshot(ev) {
    if (!ev || ev.appId !== appId) return;
    currentState = ev.state || "idle";
    var btn = document.getElementById(BTN_ID);
    if (!btn) return;
    btn.setAttribute("data-state", currentState);
    if (currentState === "added") {
      btn.textContent = "Added";
      btn.disabled = true;
      btn.title = "Added to Aether library";
    } else if (currentState === "adding") {
      btn.textContent = "Adding...";
      btn.disabled = true;
      btn.title = ev.message ? ev.message : "Adding via AetherDesk...";
    } else if (currentState === "failed") {
      btn.textContent = "Add";
      btn.disabled = false;
      btn.title = ev.message ? ("Failed: " + ev.message + " (click to retry)") : "Add failed (click to retry)";
    } else {
      btn.textContent = "Add";
      btn.disabled = false;
      btn.title = "Add via Aether";
    }
  }

  window.__aetherStoreEvent = applySnapshot;

  function mountButton() {
    if (document.getElementById(BTN_ID)) return true;
    var anchor =
      document.querySelector(".apphub_OtherSiteInfo") ||
      document.querySelector(".apphub_HomeHeaderContent");
    if (!anchor) return false;

    ensureStyles();
    var btn = document.createElement("button");
    btn.id = BTN_ID;
    btn.type = "button";
    btn.setAttribute("data-state", "idle");
    btn.textContent = "Add";
    btn.title = "Add via Aether";
    btn.addEventListener("click", function () {
      if (currentState === "adding" || currentState === "added") return;
      applySnapshot({ appId: appId, state: "adding", message: "Starting AetherDesk..." });
      sendToCore({ op: "add", appId: appId });
    });

    anchor.insertBefore(btn, anchor.firstChild);
    sendToCore({ op: "status", appId: appId });
    return true;
  }

  if (!mountButton()) {
    var observer = new MutationObserver(function () {
      if (mountButton()) observer.disconnect();
    });
    if (document.documentElement) {
      observer.observe(document.documentElement, { childList: true, subtree: true });
    }
  }
})();
)AETHER_JS";

} // namespace ac::steamui::store
