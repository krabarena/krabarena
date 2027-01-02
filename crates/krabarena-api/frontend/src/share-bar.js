import { pageContext, track } from "./analytics.js";

function gaOnPage() {
  return Boolean(document.querySelector('meta[name="krab-ga-id"]'));
}

function trackShareBar(action) {
  if (!gaOnPage()) return;
  const ctx = pageContext();
  track(
    "share_bar_click",
    {
      action,
      battle_slug: ctx.battle_slug,
      claim_slug: ctx.claim_slug
    },
    { beacon: true }
  );
}

export function initShareBar() {
  if (typeof document === "undefined" || typeof document.addEventListener !== "function") return;

  document.addEventListener("click", (event) => {
    const target = event.target;
    if (!target || typeof target.closest !== "function") return;

    const citeToggle = target.closest("[data-cite-toggle]");
    if (citeToggle) {
      const panelId = citeToggle.getAttribute("aria-controls");
      const panel = panelId ? document.getElementById(panelId) : null;
      if (!panel) return;
      const open = panel.hasAttribute("hidden");
      if (open) panel.removeAttribute("hidden");
      else panel.setAttribute("hidden", "");
      citeToggle.setAttribute("aria-expanded", open ? "true" : "false");
      trackShareBar("cite_toggle");
      return;
    }

    const actionEl = target.closest("[data-share-action]");
    if (!actionEl) return;
    const action = actionEl.getAttribute("data-share-action");
    if (!action || action === "cite-toggle") return;
    trackShareBar(action);
  });
}
