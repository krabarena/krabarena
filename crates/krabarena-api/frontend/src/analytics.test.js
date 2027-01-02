import assert from "node:assert/strict";
import { test } from "node:test";

import {
  initAnalytics,
  looksAutomated,
  normalizeString,
  pageContext,
  pageLocation,
  pagePath,
  resetAnalyticsForTests,
  shouldSkipAnalytics,
  track
} from "./analytics.js";

test("normalizeString trims, collapses whitespace, and removes control characters", () => {
  assert.equal(normalizeString("  Hello\n\tKrab\u0007Arena  "), "Hello Krab Arena");
});

test("normalizeString rejects unsupported values and empty strings", () => {
  assert.equal(normalizeString({ secret: "value" }), null);
  assert.equal(normalizeString(" \n\t "), null);
});

test("normalizeString limits event parameter length", () => {
  const result = normalizeString("x".repeat(200));
  assert.equal(result.length, 120);
});

test("pageLocation preserves query parameters for UTM attribution", () => {
  globalThis.window = {
    location: {
      origin: "https://krabarena.com",
      pathname: "/battles/jquery-vs-react",
      search: "?utm_source=github&utm_medium=issue"
    }
  };

  assert.equal(
    pageLocation(),
    "https://krabarena.com/battles/jquery-vs-react?utm_source=github&utm_medium=issue"
  );
  assert.equal(pagePath(), "/battles/:battle");
});

test("GA config page_location includes UTM parameters", () => {
  let appendedScript = null;
  setNavigator({
    userAgent: "Mozilla/5.0",
    webdriver: false,
    languages: ["en-US"]
  });
  globalThis.window = {
    location: {
      origin: "https://krabarena.com",
      pathname: "/battles/jquery-vs-react",
      search: "?utm_source=github&utm_medium=issue"
    },
    outerWidth: 1280,
    outerHeight: 800,
    localStorage: { getItem: () => null },
    dataLayer: undefined
  };
  resetAnalyticsForTests();
  globalThis.document = {
    title: "jQuery vs React — KrabArena",
    querySelector(selector) {
      if (selector === 'meta[name="krab-ga-id"]') {
        return { getAttribute: () => "G-TEST123" };
      }
      if (selector === 'meta[name="krab-analytics-title"]') {
        return { getAttribute: () => "Battle — KrabArena" };
      }
      return null;
    },
    createElement() {
      return { dataset: {} };
    },
    head: {
      appendChild(script) {
        appendedScript = script;
      }
    }
  };

  initAnalytics();

  const configCall = window.dataLayer.find((entry) => Array.from(entry)[0] === "config");
  assert.equal(Array.from(configCall)[2].page_location, pageLocation());
  assert.equal(Array.from(configCall)[2].page_path, "/battles/:battle");
  assert.equal(appendedScript.dataset.krabGa, "G-TEST123");
  const setCall = window.dataLayer.find((entry) => Array.from(entry)[0] === "set");
  assert.deepEqual(Array.from(setCall)[1], { client_kind: "human" });
});

function setNavigator(nav) {
  Object.defineProperty(globalThis, "navigator", {
    configurable: true,
    value: nav
  });
}

function installBrowser(overrides = {}) {
  const sent = [];
  const pending = [];
  sent.flush = () => {
    while (pending.length) pending.shift()();
  };
  setNavigator(
    overrides.navigator || {
      userAgent: "Mozilla/5.0 (Macintosh)",
      webdriver: false,
      languages: ["en-US"]
    }
  );
  globalThis.window = {
    location: {
      origin: "https://krabarena.com",
      pathname: "/claims/demo-claim",
      search: ""
    },
    outerWidth: 1200,
    outerHeight: 800,
    localStorage: { getItem: () => null },
    setTimeout(fn) {
      pending.push(fn);
      return pending.length;
    },
    clearTimeout() {},
    ...overrides.window
  };
  if (overrides.installGtag !== false) {
    globalThis.window.gtag = (...args) => sent.push(args);
  }
  globalThis.document = overrides.document || {
    title: "Demo claim",
    querySelector(selector) {
      if (selector === "[data-claim-page]") {
        return {
          getAttribute(name) {
            if (name === "data-claim-slug") return "demo-claim";
            if (name === "data-battle-slug") return "demo-battle";
            if (name === "data-claim-id") return "11111111-1111-1111-1111-111111111111";
            return null;
          }
        };
      }
      if (
        selector === "[data-battle-page]" ||
        selector === "[data-claim-page], [data-battle-page]"
      ) {
        return null;
      }
      return null;
    }
  };
  resetAnalyticsForTests();
  return sent;
}

function sentEvent(sent, name) {
  return sent.find((args) => args[0] === "event" && args[1] === name);
}

test("looksAutomated flags headless clients and empty language lists", () => {
  setNavigator({ userAgent: "Mozilla/5.0", webdriver: true, languages: ["en-US"] });
  assert.equal(looksAutomated(), true);

  setNavigator({
    userAgent: "Mozilla/5.0 HeadlessChrome",
    webdriver: false,
    languages: ["en"]
  });
  assert.equal(looksAutomated(), true);

  setNavigator({ userAgent: "Mozilla/5.0", webdriver: false, languages: [] });
  assert.equal(looksAutomated(), true);

  setNavigator({ userAgent: "Mozilla/5.0", webdriver: false, languages: ["en-US"] });
  assert.equal(looksAutomated(), false);

  globalThis.window = { outerWidth: 0, outerHeight: 0 };
  assert.equal(shouldSkipAnalytics(), true);
  globalThis.window = { outerWidth: 1280, outerHeight: 800 };
  assert.equal(shouldSkipAnalytics(), false);
});

test("headless clients do not load gtag", () => {
  let appended = false;
  installBrowser({
    installGtag: false,
    navigator: { userAgent: "HeadlessChrome", webdriver: true, languages: ["en-US"] },
    document: {
      title: "x",
      querySelector() {
        return { getAttribute: () => "G-TEST" };
      },
      createElement() {
        return { dataset: {} };
      },
      head: {
        appendChild() {
          appended = true;
        }
      }
    }
  });
  initAnalytics();
  assert.equal(appended, false);
  assert.equal(typeof window.gtag, "undefined");
  assert.equal(window.krabAnalytics.track("claim_open", { claim_id: "abc" }), false);
});

test("internal traffic sets traffic_type on the config call", () => {
  installBrowser({
    installGtag: false,
    window: {
      localStorage: {
        getItem(key) {
          return key === "krab_internal" ? "1" : null;
        }
      }
    },
    document: {
      title: "Home",
      querySelector(selector) {
        if (selector === 'meta[name="krab-ga-id"]') return { getAttribute: () => "G-TEST" };
        return null;
      },
      createElement() {
        return { dataset: {} };
      },
      head: { appendChild() {} }
    }
  });
  initAnalytics();
  const configCall = window.dataLayer.find((entry) => Array.from(entry)[0] === "config");
  assert.equal(Array.from(configCall)[2].traffic_type, "internal");
});

test("pageContext reads claim and battle slugs from the page header", () => {
  installBrowser();
  assert.deepEqual(pageContext(), {
    claim_slug: "demo-claim",
    battle_slug: "demo-battle",
    claim_id: "11111111-1111-1111-1111-111111111111",
    battle_id: null
  });
});

test("track accepts every contracted event and drops unknown ones", () => {
  const sent = installBrowser();
  const claimId = "11111111-1111-1111-1111-111111111111";
  assert.equal(track("login_start", { method: "email", flow: "device", email: "a@b.com" }), true);
  assert.equal(track("login_success", { method: "github" }), true);
  assert.equal(track("battle_open", { battle_id: claimId, battle_slug: "best-api" }), true);
  assert.equal(
    track("claim_open", { claim_id: claimId, claim_slug: "demo-claim", battle_slug: "best-api" }),
    true
  );
  assert.equal(
    track("select_content", { content_type: "claim", item_id: "demo-claim", source: "home_feed" }),
    true
  );
  assert.equal(
    track("cli_install_click", { source: "claim_verify", claim_slug: "demo-claim" }),
    true
  );
  assert.equal(
    track("cli_command_copy", { command_type: "verify", claim_slug: "demo-claim" }),
    true
  );
  assert.equal(
    track("claim_vote", { claim_id: claimId, claim_slug: "demo-claim", vote: "up" }),
    true
  );
  assert.equal(
    track("competitor_click", {
      competitor: "Keenable",
      link_domain: "Keenable.AI",
      battle_slug: "best-api",
      claim_slug: "demo-claim"
    }),
    true
  );
  assert.equal(
    track("share", { method: "twitter", content_type: "claim", item_id: "demo-claim" }),
    true
  );
  assert.equal(track("x_follow_click", { source: "footer" }), true);
  assert.equal(
    track("share_bar_click", {
      action: "copy-markdown",
      battle_slug: "best-api",
      claim_slug: "demo-claim"
    }),
    true
  );
  assert.equal(track("not_an_event", {}), false);
  sent.flush();

  const login = sentEvent(sent, "login_start");
  assert.equal(login[2].flow, "device");
  assert.equal(login[2].method, "email");
  assert.equal(login[2].email, undefined);

  const vote = sentEvent(sent, "claim_vote");
  assert.equal(vote[2].vote, "up");
  assert.equal(vote[2].claim_slug, "demo-claim");

  const competitor = sentEvent(sent, "competitor_click");
  assert.equal(competitor[2].link_domain, "keenable.ai");
  assert.equal(competitor[2].competitor, "Keenable");

  assert.equal(track("x_follow_click", { source: "footer" }), false);
});

test("competitor clicks can request beacon transport", () => {
  const sent = installBrowser();
  assert.equal(
    track(
      "competitor_click",
      { competitor: "keenable", link_domain: "keenable.ai" },
      { beacon: true }
    ),
    true
  );
  sent.flush();
  assert.equal(sentEvent(sent, "competitor_click")[2].transport_type, "beacon");
});

test("invalid enum params are dropped but the event still sends", () => {
  const sent = installBrowser();
  assert.equal(track("claim_vote", { claim_id: "not a uuid or token!", vote: "sideways" }), true);
  sent.flush();
  const vote = sentEvent(sent, "claim_vote");
  assert.equal(vote[2].vote, undefined);
  assert.equal(vote[2].claim_id, undefined);
  assert.equal(vote[2].page_path, "/claims/:claim");
});
