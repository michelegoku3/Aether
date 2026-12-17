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
  if (typeof window.__aetherStoreMount === "function") {
    window.__aetherStoreMount();
    return;
  }

  var BTN_ID = "aether-store-add-btn";
  var STYLE_ID = "aether-store-add-style";
  var currentAppId = 0;
  var currentState = "idle";
  var observer = null;

  function getAppId() {
    var match = /^\/app\/(\d+)/i.exec(window.location.pathname || "");
    if (!match) return 0;
    var id = parseInt(match[1], 10);
    return id && id > 0 ? id : 0;
  }

  function ensureStyles() {
    if (document.getElementById(STYLE_ID)) return;
    var style = document.createElement("style");
    style.id = STYLE_ID;
    style.textContent =
      "#" + BTN_ID + " {" +
      "  display: inline-flex; align-items: center; justify-content: center; gap: 6px;" +
      "  box-sizing: border-box; margin-right: 6px; padding: 0 15px; height: 32px;" +
      "  border-radius: 2px; border: 1px solid rgba(103, 193, 245, 0.45);" +
      "  background: linear-gradient(135deg, #1b2838 0%, #2a475e 100%);" +
      "  color: #67c1f5; font-family: inherit; font-size: 13px; font-weight: 600; line-height: 1;" +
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

  function syncButtonHeight(btn, anchor) {
    if (!btn || !anchor) return;
    var siblings = anchor.querySelectorAll("a, button");
    for (var i = 0; i < siblings.length; i++) {
      var el = siblings[i];
      if (el === btn) continue;
      var h = Math.round(el.getBoundingClientRect().height);
      if (h >= 24 && h <= 56) {
        btn.style.height = h + "px";
        return;
      }
    }
  }

  function sendToCore(payload) {
    if (typeof window.__aetherStoreBridge === "function") {
      try {
        window.__aetherStoreBridge(JSON.stringify(payload));
      } catch (_) {}
    }
  }

  function applySnapshot(ev) {
    var activeAppId = currentAppId || getAppId();
    if (!ev || !activeAppId || ev.appId !== activeAppId) return;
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
    var appId = getAppId();
    if (!appId) return false;
    currentAppId = appId;

    var anchor =
      document.querySelector(".apphub_OtherSiteInfo") ||
      document.querySelector(".apphub_HomeHeaderContent");
    if (!anchor) return false;

    var existing = document.getElementById(BTN_ID);
    if (existing) {
      syncButtonHeight(existing, anchor);
      if (existing.getAttribute("data-appid") !== String(appId)) {
        existing.setAttribute("data-appid", String(appId));
        currentState = "idle";
        applySnapshot({ appId: appId, state: "idle" });
      }
      sendToCore({ op: "status", appId: appId });
      return true;
    }

    ensureStyles();
    var btn = document.createElement("button");
    btn.id = BTN_ID;
    btn.type = "button";
    btn.setAttribute("data-appid", String(appId));
    btn.setAttribute("data-state", "idle");
    btn.textContent = "Add";
    btn.title = "Add via Aether";
    btn.addEventListener("click", function () {
      var id = currentAppId || getAppId();
      if (!id || currentState === "adding" || currentState === "added") return;
      applySnapshot({ appId: id, state: "adding", message: "Starting AetherDesk..." });
      sendToCore({ op: "add", appId: id });
    });

    anchor.insertBefore(btn, anchor.firstChild);
    syncButtonHeight(btn, anchor);
    sendToCore({ op: "status", appId: appId });
    return true;
  }

  function ensureMounted() {
    if (mountButton()) {
      if (observer) {
        observer.disconnect();
        observer = null;
      }
      return;
    }
    if (!observer && typeof MutationObserver === "function") {
      observer = new MutationObserver(function () {
        if (mountButton() && observer) {
          observer.disconnect();
          observer = null;
        }
      });
      observer.observe(document, { childList: true, subtree: true });
    }
  }

  window.__aetherStoreMount = ensureMounted;
  document.addEventListener("DOMContentLoaded", ensureMounted);
  window.addEventListener("load", function () {
    var btn = document.getElementById(BTN_ID);
    var anchor =
      document.querySelector(".apphub_OtherSiteInfo") ||
      document.querySelector(".apphub_HomeHeaderContent");
    if (btn && anchor) {
      syncButtonHeight(btn, anchor);
    } else {
      ensureMounted();
    }
  });
  window.addEventListener("pageshow", ensureMounted);

  ensureMounted();
})();
)AETHER_JS";

} // namespace ac::steamui::store
