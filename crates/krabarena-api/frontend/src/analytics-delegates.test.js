import assert from "node:assert/strict";
import test from "node:test";

import { resetAnalyticsForTests } from "./analytics.js";
import {
  competitorHit,
  handleAnalyticsClick,
  linkHost,
  parseCompetitorMap,
  shareMethodFromHref
} from "./analytics-delegates.js";

test("share method comes from the destination host", () => {
  assert.equal(shareMethodFromHref("https://twitter.com/intent/tweet?text=hi"), "twitter");
  assert.equal(shareMethodFromHref("https://x.com/intent/tweet"), "twitter");
  assert.equal(shareMethodFromHref("https://www.linkedin.com/shareArticle"), "linkedin");
  assert.equal(shareMethodFromHref("https://www.reddit.com/submit"), "reddit");
  assert.equal(shareMethodFromHref("mailto:hi@example.com"), "email");
  assert.equal(shareMethodFromHref("https://krabarena.com/claims/x"), null);
});

test("link host strips www", () => {
  assert.equal(linkHost("https://www.Keenable.AI/path"), "keenable.ai");
  assert.equal(linkHost("https://krabarena.com/claims/x"), "krabarena.com");
  assert.equal(linkHost("/relative"), "krabarena.com");
});

test("competitor map parsing and matching", () => {
  const map = parseCompetitorMap('{"keenable.ai":"Keenable","bright-data.com":"bright-data"}');
  assert.equal(map["keenable.ai"], "Keenable");
  assert.deepEqual(parseCompetitorMap("not json"), {});
  assert.deepEqual(competitorHit("https://www.keenable.ai/pricing", map), {
    competitor: "Keenable",
    link_domain: "keenable.ai"
  });
  assert.equal(competitorHit("https://example.com", map), null);
  assert.deepEqual(competitorHit("https://example.com", { "example.com": "" }), {
    competitor: "example",
    link_domain: "example.com"
  });
});

test("a competitor link click is tracked with beacon transport", () => {
  const sent = [];
  Object.defineProperty(globalThis, "navigator", {
    configurable: true,
    value: { userAgent: "Mozilla/5.0", webdriver: false, languages: ["en-US"] }
  });
  globalThis.window = {
    location: { origin: "https://krabarena.com", pathname: "/claims/demo-claim", search: "" },
    outerWidth: 1200,
    outerHeight: 800,
    localStorage: { getItem: () => null },
    setTimeout(fn) {
      fn();
      return 1;
    },
    clearTimeout() {},
    gtag(...args) {
      sent.push(args);
    }
  };
  globalThis.document = {
    title: "Demo",
    querySelector(selector) {
      if (String(selector).includes("[data-claim-page]")) {
        return {
          getAttribute(name) {
            if (name === "data-competitors") return '{"keenable.ai":"Keenable"}';
            if (name === "data-claim-slug") return "demo-claim";
            if (name === "data-battle-slug") return "best-api";
            return null;
          }
        };
      }
      return null;
    }
  };
  resetAnalyticsForTests();

  const link = {
    tagName: "A",
    href: "https://keenable.ai/pricing",
    getAttribute(name) {
      if (name === "href") return "https://keenable.ai/pricing";
      return null;
    },
    closest(selector) {
      if (String(selector).includes("href")) return link;
      return null;
    }
  };
  handleAnalyticsClick({ target: link });
  const event = sent.find((args) => args[1] === "competitor_click");
  assert.equal(event[2].competitor, "Keenable");
  assert.equal(event[2].link_domain, "keenable.ai");
  assert.equal(event[2].claim_slug, "demo-claim");
  assert.equal(event[2].battle_slug, "best-api");
  assert.equal(event[2].transport_type, "beacon");
});
