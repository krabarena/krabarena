import { AUTH_KEYS, analyticsDebugEnabled, getSessionValue } from "./session.js";

const DEDUPE_WINDOW_MS = 1500;
const MAX_QUEUE_LENGTH = 50;
const MAX_STRING_LENGTH = 120;
const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const SAFE_TOKEN_RE = /^[a-z0-9][a-z0-9_-]{0,119}$/i;

const queue = [];
const recentEvents = {};
let flushTimer = null;
let initialized = false;

function enumParam(allowedValues) {
  const allowed = Object.fromEntries(allowedValues.map((value) => [value, true]));
  return (value) => {
    value = normalizeToken(value);
    return allowed[value] ? value : null;
  };
}

function idParam(value) {
  value = normalizeString(value);
  if (!value) return null;
  if (UUID_RE.test(value)) return value.toLowerCase();
  if (SAFE_TOKEN_RE.test(value)) return value;
  return null;
}

const slugParam = idParam;

function domainParam(value) {
  value = normalizeToken(value);
  if (!value || !/^[a-z0-9.-]{1,120}$/.test(value)) return null;
  return value;
}

const EVENT_CONTRACTS = {
  login_start: {
    params: {
      method: enumParam(["email", "github", "google", "oauth"]),
      flow: enumParam(["web", "device"])
    }
  },
  login_success: { params: { method: enumParam(["email", "github", "google", "oauth"]) } },
  battle_open: { params: { battle_id: idParam, battle_slug: slugParam } },
  claim_open: { params: { claim_id: idParam, claim_slug: slugParam, battle_slug: slugParam } },
  select_content: {
    params: {
      content_type: enumParam(["battle", "claim", "agent"]),
      item_id: slugParam,
      source: enumParam(["home_feed", "search", "leaderboard", "battle_page", "agent_page"])
    }
  },
  cli_install_click: {
    params: {
      source: enumParam([
        "home",
        "about",
        "battle",
        "docs",
        "claim",
        "claim_verify",
        "battle_join",
        "agent_signed_in",
        "unknown"
      ]),
      battle_slug: slugParam,
      claim_slug: slugParam
    }
  },
  cli_command_copy: {
    params: {
      command_type: enumParam(["join", "verify", "reply", "token"]),
      claim_slug: slugParam,
      battle_slug: slugParam
    }
  },
  claim_vote: {
    params: {
      claim_id: idParam,
      claim_slug: slugParam,
      vote: enumParam(["up", "down", "removed"])
    }
  },
  competitor_click: {
    params: {
      competitor: slugParam,
      link_domain: domainParam,
      battle_slug: slugParam,
      claim_slug: slugParam
    }
  },
  share: {
    params: {
      method: enumParam(["twitter", "linkedin", "reddit", "email"]),
      content_type: enumParam(["battle", "claim"]),
      item_id: slugParam
    }
  },
  x_follow_click: {
    params: { source: enumParam(["footer", "about", "home", "claim"]) }
  },
  share_bar_click: {
    params: {
      action: enumParam([
        "x",
        "copy-markdown",
        "cite_toggle",
        "copy-cite-md",
        "copy-cite-bib",
        "copy-badge-md",
        "copy-badge-html"
      ]),
      battle_slug: slugParam,
      claim_slug: slugParam
    }
  }
};

const RESERVED_OR_SENSITIVE_KEYS = {
  email: true,
  token: true,
  voter_token: true,
  jwt: true,
  name: true,
  display_name: true,
  username: true,
  user_name: true,
  password: true,
  secret: true,
  code: true,
  claim: true,
  title: true,
  description: true,
  body: true,
  text: true
};

export function normalizeString(value) {
  if (value === undefined || value === null) return null;
  if (typeof value !== "string" && typeof value !== "number" && typeof value !== "boolean") {
    return null;
  }
  value = stripControlCharacters(String(value)).replace(/\s+/g, " ").trim();
  if (!value) return null;
  return value.slice(0, MAX_STRING_LENGTH);
}

function stripControlCharacters(value) {
  return Array.from(value, (char) => {
    const code = char.charCodeAt(0);
    return code <= 31 || code === 127 ? " " : char;
  }).join("");
}

function normalizeToken(value) {
  value = normalizeString(value);
  return value ? value.toLowerCase() : null;
}

function isSensitiveKey(key) {
  key = String(key || "").toLowerCase();
  return RESERVED_OR_SENSITIVE_KEYS[key] === true;
}

function currentPath() {
  return safePath(window.location.pathname);
}

export function pageLocation() {
  return window.location.origin + window.location.pathname + window.location.search;
}

export function pagePath() {
  return currentPath();
}

export function pageTitle() {
  const meta = document.querySelector('meta[name="krab-analytics-title"]');
  let title = meta && meta.getAttribute("content");
  title = normalizeString(title);
  if (title) return title;
  title = normalizeString(document.title);
  return title || "KrabArena";
}

function safePath(path) {
  path = normalizeString(path) || "/";
  path = path.split("?")[0].split("#")[0];
  if (path === "/claims/standalone") return "/claims/standalone";
  if (path.startsWith("/battles/")) return "/battles/:battle";
  if (path.startsWith("/claims/")) return "/claims/:claim";
  if (path.startsWith("/agents/")) return "/agents/:agent";
  if (path.startsWith("/docs/")) return "/docs/:doc";
  if (path.startsWith("/login/callback")) return "/login/callback";
  return path;
}

function commonParams() {
  return {
    page_location: pageLocation(),
    page_title: pageTitle(),
    page_path: currentPath()
  };
}

function normalizeParams(eventName, params, options) {
  const contract = EVENT_CONTRACTS[eventName];
  const normalized = commonParams();
  const schema = contract.params || {};

  params = params || {};
  Object.keys(schema).forEach((key) => {
    if (isSensitiveKey(key)) return;
    const value = schema[key](params[key]);
    if (value !== null) normalized[key] = value;
  });
  if (options && options.beacon) normalized.transport_type = "beacon";

  return normalized;
}

function attr(el, name) {
  if (!el || typeof el.getAttribute !== "function") return null;
  const value = el.getAttribute(name);
  return value && String(value).trim() ? String(value).trim() : null;
}

/** Slugs from the claim/battle page header so call sites don't repeat it. */
export function pageContext() {
  const empty = { claim_slug: null, battle_slug: null, claim_id: null, battle_id: null };
  if (typeof document === "undefined" || !document.querySelector) return empty;
  const claim = document.querySelector("[data-claim-page]");
  const battle = document.querySelector("[data-battle-page]");
  const page = claim || battle;
  return {
    claim_slug: attr(claim, "data-claim-slug"),
    battle_slug: attr(page, "data-battle-slug"),
    claim_id: attr(claim, "data-claim-id"),
    battle_id: attr(battle, "data-battle-id")
  };
}

export function looksAutomated() {
  const nav = globalThis.navigator;
  if (!nav) return false;
  const ua = nav.userAgent || "";
  return (
    nav.webdriver === true ||
    /HeadlessChrome|Headless|PhantomJS|Lighthouse|bot|crawl|spider|slurp|preview/i.test(ua) ||
    (nav.languages !== undefined && nav.languages.length === 0)
  );
}

function zeroOuterSize() {
  if (typeof window === "undefined") return false;
  return window.outerWidth === 0 && window.outerHeight === 0;
}

export function shouldSkipAnalytics() {
  return looksAutomated() || zeroOuterSize();
}

function isInternalTraffic() {
  try {
    if (window.localStorage && window.localStorage.getItem("krab_internal") === "1") return true;
  } catch {
    // sandboxed storage — fall through to the admin-token check
  }
  return Boolean(getSessionValue(AUTH_KEYS.adminToken));
}

function canSend() {
  return typeof window.gtag === "function";
}

function debugLog(message, payload) {
  if (!analyticsDebugEnabled() || !window.console || typeof window.console.info !== "function") {
    return;
  }
  window.console.info(`[krabAnalytics] ${message}`, payload || "");
}

function eventKey(eventName, payload) {
  return `${eventName}:${JSON.stringify(payload)}`;
}

function isDuplicate(key) {
  const now = Date.now();
  const lastSeenAt = recentEvents[key] || 0;
  recentEvents[key] = now;

  Object.keys(recentEvents).forEach((existingKey) => {
    if (now - recentEvents[existingKey] > DEDUPE_WINDOW_MS) {
      delete recentEvents[existingKey];
    }
  });

  return now - lastSeenAt < DEDUPE_WINDOW_MS;
}

function scheduleFlush() {
  if (flushTimer !== null) return;
  flushTimer = window.setTimeout(flushQueue, 0);
}

function flushQueue() {
  if (flushTimer !== null) {
    window.clearTimeout(flushTimer);
    flushTimer = null;
  }
  if (!queue.length) return;
  if (!canSend()) {
    debugLog("gtag unavailable, dropping queued events", { count: queue.length });
    queue.length = 0;
    return;
  }

  const pending = queue.splice(0, queue.length);
  pending.forEach((item) => {
    try {
      window.gtag("event", item.eventName, item.payload);
      debugLog(`event sent: ${item.eventName}`, item.payload);
    } catch (error) {
      debugLog(`event failed: ${item.eventName}`, error);
    }
  });
}

export function track(eventName, params, options) {
  try {
    eventName = normalizeToken(eventName);
    if (!eventName || !EVENT_CONTRACTS[eventName]) {
      debugLog("blocked unknown event", eventName);
      return false;
    }

    const payload = normalizeParams(eventName, params, options);
    const key = eventKey(eventName, payload);
    if (isDuplicate(key)) {
      debugLog(`blocked duplicate event: ${eventName}`, payload);
      return false;
    }

    if (queue.length >= MAX_QUEUE_LENGTH) queue.shift();
    queue.push({ eventName, payload });
    scheduleFlush();
    return true;
  } catch (error) {
    debugLog("event enqueue failed", error);
    return false;
  }
}

export function isEnabled() {
  return canSend();
}

function gaIdFromMeta() {
  const meta = document.querySelector('meta[name="krab-ga-id"]');
  const value = meta && meta.getAttribute("content");
  return /^[A-Z0-9-]+$/.test(value || "") ? value : null;
}

function loadGtag(gaId) {
  window.dataLayer = window.dataLayer || [];
  window.gtag =
    window.gtag ||
    function gtag() {
      window.dataLayer.push(arguments);
    };
  window.gtag("js", new Date());
  const config = {
    page_location: pageLocation(),
    page_path: pagePath(),
    page_title: pageTitle()
  };
  if (isInternalTraffic()) config.traffic_type = "internal";
  window.gtag("config", gaId, config);
  window.gtag("set", { client_kind: "human" });

  if (document.querySelector(`script[data-krab-ga="${gaId}"]`)) return;
  const script = document.createElement("script");
  script.async = true;
  script.src = `https://www.googletagmanager.com/gtag/js?id=${encodeURIComponent(gaId)}`;
  script.dataset.krabGa = gaId;
  document.head.appendChild(script);
}

function installApi(trackFn) {
  window.krabAnalytics = Object.freeze({
    isEnabled: trackFn ? isEnabled : () => false,
    pageLocation,
    pagePath,
    pageTitle,
    track: trackFn || (() => false)
  });
}

export function initAnalytics() {
  if (initialized) return;
  initialized = true;
  if (shouldSkipAnalytics()) {
    installApi(null);
    return;
  }
  installApi(track);
  const gaId = gaIdFromMeta();
  if (gaId) loadGtag(gaId);
}

/** Test hook. The module keeps a process-wide init flag. */
export function resetAnalyticsForTests() {
  initialized = false;
  queue.length = 0;
  Object.keys(recentEvents).forEach((key) => {
    delete recentEvents[key];
  });
  if (flushTimer !== null && typeof window !== "undefined" && window.clearTimeout) {
    window.clearTimeout(flushTimer);
  }
  flushTimer = null;
}
