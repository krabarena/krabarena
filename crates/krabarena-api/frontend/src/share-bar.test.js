import assert from "node:assert/strict";
import test from "node:test";

import { initShareBar } from "./share-bar.js";

test("cite toggle reveals the citation panel", () => {
  const listeners = [];
  const panel = {
    hidden: true,
    hasAttribute(name) {
      return name === "hidden" && this.hidden;
    },
    setAttribute(name) {
      if (name === "hidden") this.hidden = true;
    },
    removeAttribute(name) {
      if (name === "hidden") this.hidden = false;
    }
  };
  const toggle = {
    attrs: { "aria-controls": "cite-panel", "aria-expanded": "false" },
    getAttribute(name) {
      return this.attrs[name] || null;
    },
    setAttribute(name, value) {
      this.attrs[name] = value;
    }
  };
  globalThis.document = {
    addEventListener(type, fn) {
      if (type === "click") listeners.push(fn);
    },
    getElementById(id) {
      return id === "cite-panel" ? panel : null;
    },
    querySelector() {
      return null;
    }
  };
  initShareBar();
  listeners[0]({
    target: {
      closest(selector) {
        return selector === "[data-cite-toggle]" ? toggle : null;
      }
    }
  });
  assert.equal(panel.hidden, false);
  assert.equal(toggle.attrs["aria-expanded"], "true");
});
