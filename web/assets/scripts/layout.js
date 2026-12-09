(() => {
  "use strict";
  const chatSheet = document.getElementById("chat-styles").sheet;
  const layoutSheet = document.getElementById("layout-styles").sheet;
  const findRule = (sheet, selector) => Array.from(sheet.cssRules).find(rule => rule.selectorText === selector);

  if (!CSS.supports("color", "attr(data-name-color type(<color>))")) {
    const template = findRule(chatSheet, '[data-name-color=""]');
    const colors = new Set();
    customElements.define("participant-name", class extends HTMLElement {
      static observedAttributes = ["data-name-color"];
      attributeChangedCallback(_, previous, color) {
        if (!/^#[0-9a-f]{6}$/i.test(color) || colors.has(color)) return;
        const index = chatSheet.insertRule(template.cssText, chatSheet.cssRules.length);
        const rule = chatSheet.cssRules[index];
        rule.selectorText = template.selectorText.replace('""', JSON.stringify(color));
        rule.style.color = color;
        colors.add(color);
      }
    });
  }
  const workspaceRule = CSS.supports("width", "attr(data-chat-width px)") ? null : findRule(layoutSheet, ".workspace");
  const KEY = "rudelguck-chat-width-ratio-v1";
  const DEFAULT = 0.23;
  const MAX_DEFAULT_CHAT = 400;
  const MIN_CHAT = 270;
  const MIN_PLAYER = 420;
  const MIN_LAYOUT = 961;
  let fraction = null;
  try {
    const saved = Number(window.localStorage.getItem(KEY));
    if (Number.isFinite(saved) && saved >= 0.1 && saved <= 0.8) fraction = saved;
  } catch (_) { /* Private storage unavailable; default layout still works. */ }

  const clamp = (x, lo, hi) => Math.min(hi, Math.max(lo, x));

  function initialize() {
    const app = document.querySelector(".rudelguck-app");
    if (app?.classList.contains("player-popup")) return true;
    const workspace = app?.querySelector(".workspace");
    if (!workspace) return false;
    if (workspace.querySelector(".chat-video-resize-handle")) return true;
    if (!workspace.querySelector(".chat") || !workspace.querySelector(".player-column") || !workspace.querySelector(".playlist")) return false;

    const splitter = document.createElement("div");
    splitter.className = "chat-video-resize-handle";
    splitter.setAttribute("role", "separator");
    splitter.setAttribute("aria-label", "Resize chat and video");
    splitter.setAttribute("aria-orientation", "vertical");
    splitter.setAttribute("aria-valuemin", "0");
    splitter.setAttribute("aria-valuemax", "100");
    splitter.tabIndex = 0;
    workspace.appendChild(splitter);
    let dragging = false;

    function draw(bounds = workspace.getBoundingClientRect()) {
      if (bounds.width < MIN_LAYOUT || bounds.height <= 0 || app.classList.contains("player-popup")) return;
      const lo = MIN_CHAT;
      const hi = bounds.width - MIN_PLAYER;
      const chat = Math.round(clamp(fraction === null ? Math.min(bounds.width * DEFAULT, MAX_DEFAULT_CHAT) : bounds.width * fraction, lo, hi));
      if (workspace.dataset.chatWidth === String(chat)) return;
      workspace.dataset.chatWidth = String(chat);
      workspaceRule?.style.setProperty("--chat-column-width", `${chat}px`);
      splitter.setAttribute("aria-valuenow", String(Math.round(100 * chat / bounds.width)));
    }

    function updateFromPointer(clientX) {
      const bounds = workspace.getBoundingClientRect();
      if (bounds.width <= 0) return;
      const x = clamp(clientX - bounds.left, MIN_CHAT, bounds.width - MIN_PLAYER);
      fraction = x / bounds.width;
      draw(bounds);
    }

    function save() {
      try { if (fraction === null) window.localStorage.removeItem(KEY);
        else window.localStorage.setItem(KEY, fraction.toFixed(5)); } catch (_) {}
    }

    let dragFrame = null;
    let latestX = 0;
    function drawDrag() {
      dragFrame = null;
      updateFromPointer(latestX);
    }

    splitter.addEventListener("pointerdown", (event) => {
      if (event.button !== 0 || window.innerWidth < MIN_LAYOUT) return;
      event.preventDefault();
      dragging = true;
      splitter.classList.add("is-dragging");
      splitter.setPointerCapture(event.pointerId);
      updateFromPointer(event.clientX);
    });
    splitter.addEventListener("pointermove", (event) => {
      if (!dragging) return;
      latestX = event.clientX;
      if (dragFrame === null) dragFrame = requestAnimationFrame(drawDrag);
    });
    const endDrag = () => {
      if (!dragging) return;
      if (dragFrame !== null) {
        cancelAnimationFrame(dragFrame);
        drawDrag();
      }
      dragging = false;
      splitter.classList.remove("is-dragging");
      save();
    };
    splitter.addEventListener("pointerup", endDrag);
    splitter.addEventListener("pointercancel", endDrag);
    splitter.addEventListener("lostpointercapture", endDrag);
    splitter.addEventListener("keydown", (event) => {
      if (event.key !== "ArrowLeft" && event.key !== "ArrowRight" && event.key !== "Home") return;
      event.preventDefault();
      if (event.key === "Home") fraction = null;
      else fraction = clamp((fraction ?? Number(workspace.dataset.chatWidth) / workspace.clientWidth) + (event.key === "ArrowRight" ? 0.02 : -0.02), MIN_CHAT / Math.max(workspace.clientWidth, 1), 1 - MIN_PLAYER / Math.max(workspace.clientWidth, 1));
      draw();
      save();
    });

    const resizeObserver = new ResizeObserver(() => draw());
    resizeObserver.observe(workspace);
    draw();
    return true;
  }

  if (!initialize()) {
    const observer = new MutationObserver(() => {
      if (initialize()) observer.disconnect();
    });
    observer.observe(document.documentElement, {childList: true, subtree: true});
    window.addEventListener("DOMContentLoaded", () => {
      if (initialize()) observer.disconnect();
    }, {once: true});
  }
})();
