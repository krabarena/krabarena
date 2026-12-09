import { pageContext, track } from "./analytics.js";

const SELECT_SELECTOR = "a[data-select-type][data-select-id]";
const FOLLOW_SELECTOR = "a[data-x-follow]";
const SHARE_SELECTOR = ".share-btn, a.vstrip-share";
const EXTERNAL_SELECTOR = "a[href^='http']";

export function linkHost(href) {
  try {
    const url = new URL(href, "https://krabarena.com");
    if (url.protocol !== "http:" && url.protocol !== "https:") return null;
    return url.hostname.toLowerCase().replace(/^www\./, "");
  } catch {
    return null;
  }
}

export function parseCompetitorMap(raw) {
  if (!raw) return {};
  try {
    const parsed = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    const out = {};
    Object.keys(parsed).forEach((host) => {
      const key = String(host)
        .toLowerCase()
        .replace(/^www\./, "");
      if (!key) return;
      out[key] = String(parsed[host] ?? "");
    });
    return out;
  } catch {
    return {};
  }
}

export function shareMethodFromHref(href) {
  const value = String(href || "");
  if (value.toLowerCase().startsWith("mailto:")) return "email";
  const host = linkHost(value);
  if (!host) return null;
  if (
    host === "twitter.com" ||
    host === "x.com" ||
    host.endsWith(".twitter.com") ||
    host.endsWith(".x.com")
  ) {
    return "twitter";
  }
  if (host === "linkedin.com" || host.endsWith(".linkedin.com")) return "linkedin";
  if (host === "reddit.com" || host.endsWith(".reddit.com")) return "reddit";
  return null;
}

export function competitorHit(href, map, pageHost = "krabarena.com") {
  const host = linkHost(href);
  if (!host || host === pageHost || host === "krabarena.com") return null;
  if (!Object.prototype.hasOwnProperty.call(map, host)) return null;
  const name = map[host];
  const fallback = host.split(".")[0];
  return { competitor: name || fallback, link_domain: host };
}

function pageHost() {
  try {
    return (window.location.hostname || "").toLowerCase().replace(/^www\./, "");
  } catch {
    return "krabarena.com";
  }
}

function contentFromPage() {
  if (typeof document === "undefined" || !document.querySelector) return null;
  const claim = document.querySelector("[data-claim-page]");
  if (claim) {
    return {
      content_type: "claim",
      item_id: claim.getAttribute("data-claim-slug")
    };
  }
  const battle = document.querySelector("[data-battle-page]");
  if (battle) {
    return {
      content_type: "battle",
      item_id: battle.getAttribute("data-battle-slug")
    };
  }
  return null;
}

function competitorMapFromPage() {
  if (typeof document === "undefined" || !document.querySelector) return null;
  const page = document.querySelector("[data-claim-page], [data-battle-page]");
  if (!page) return null;
  return parseCompetitorMap(page.getAttribute("data-competitors"));
}

export function handleAnalyticsClick(event) {
  const target = event && event.target;
  if (!target || typeof target.closest !== "function") return;

  const select = target.closest(SELECT_SELECTOR);
  if (select) {
    track(
      "select_content",
      {
        content_type: select.getAttribute("data-select-type"),
        item_id: select.getAttribute("data-select-id"),
        source: select.getAttribute("data-select-source")
      },
      { beacon: true }
    );
    return;
  }

  const follow = target.closest(FOLLOW_SELECTOR);
  if (follow) {
    track("x_follow_click", { source: follow.getAttribute("data-x-source") }, { beacon: true });
    return;
  }

  const share = target.closest(SHARE_SELECTOR);
  if (share) {
    const content = contentFromPage();
    if (!content) return;
    track(
      "share",
      {
        method: shareMethodFromHref(share.getAttribute("href") || share.href),
        content_type: content.content_type,
        item_id: content.item_id
      },
      { beacon: true }
    );
    return;
  }

  const link = target.closest(EXTERNAL_SELECTOR);
  if (!link) return;
  const map = competitorMapFromPage();
  if (!map) return;
  const ctx = pageContext();
  const hit = competitorHit(link.getAttribute("href") || link.href, map, pageHost());
  if (!hit) return;
  track(
    "competitor_click",
    {
      competitor: hit.competitor,
      link_domain: hit.link_domain,
      battle_slug: ctx.battle_slug,
      claim_slug: ctx.claim_slug
    },
    { beacon: true }
  );
}

export function initAnalyticsDelegates() {
  if (typeof document === "undefined" || typeof document.addEventListener !== "function") return;
  document.addEventListener("click", handleAnalyticsClick);
}
