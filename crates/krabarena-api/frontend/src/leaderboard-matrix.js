/** Enhance the server-rendered Battle leaderboard matrix. */

function pct(el, attr) {
  const n = Number.parseFloat(el.getAttribute(attr) || "");
  return Number.isFinite(n) ? Math.max(0, Math.min(100, n)) : 0;
}

function paintBars(root) {
  root.querySelectorAll("[data-bar-pct]").forEach((el) => {
    el.style.width = `${pct(el, "data-bar-pct")}%`;
  });
  root.querySelectorAll(".lb-rbp-ci").forEach((el) => {
    const low = pct(el, "data-ci-low");
    const high = pct(el, "data-ci-high");
    el.style.left = `${low}%`;
    el.style.width = `${Math.max(2, high - low)}%`;
  });
}

function sortByClaim(table, colIdx) {
  const tbody = table.tBodies[0];
  if (!tbody) return;
  const rows = Array.from(tbody.rows);
  const dir =
    table.dataset.sortDir === "asc" && table.dataset.sortCol === String(colIdx) ? "desc" : "asc";
  rows.sort((a, b) => {
    const ac = a.querySelectorAll(".lb-cell")[colIdx];
    const bc = b.querySelectorAll(".lb-cell")[colIdx];
    const ar = Number.parseInt(ac?.getAttribute("data-sort-rank") || "9999", 10);
    const br = Number.parseInt(bc?.getAttribute("data-sort-rank") || "9999", 10);
    return dir === "asc" ? ar - br : br - ar;
  });
  rows.forEach((row) => tbody.appendChild(row));
  table.dataset.sortCol = String(colIdx);
  table.dataset.sortDir = dir;
}

function bindTips(root) {
  let tip = document.querySelector(".lb-tip");
  if (!tip) {
    tip = document.createElement("div");
    tip.className = "lb-tip";
    tip.hidden = true;
    document.body.appendChild(tip);
  }
  const show = (cell, x, y) => {
    const text = cell.getAttribute("title");
    if (!text) return;
    tip.hidden = false;
    tip.textContent = text;
    tip.style.left = `${Math.min(window.innerWidth - 300, x + 12)}px`;
    tip.style.top = `${y + 12}px`;
  };
  const hide = () => {
    tip.hidden = true;
  };
  root.querySelectorAll(".lb-cell[title]").forEach((cell) => {
    cell.addEventListener("mouseenter", (ev) => show(cell, ev.clientX, ev.clientY));
    cell.addEventListener("mousemove", (ev) => show(cell, ev.clientX, ev.clientY));
    cell.addEventListener("mouseleave", hide);
    cell.addEventListener("click", (ev) => {
      show(cell, ev.clientX, ev.clientY);
    });
  });
}

function bindCompare(root) {
  const form = root.querySelector("[data-compare-picker]");
  if (!form) return;
  form.addEventListener("submit", (ev) => {
    ev.preventDefault();
    const a = form.querySelector("[data-compare-a]")?.value;
    const b = form.querySelector("[data-compare-b]")?.value;
    if (!a || !b || a === b) return;
    const slug = /^[a-z0-9]+(?:-[a-z0-9]+)*$/;
    if (!slug.test(a) || !slug.test(b)) return;
    const [left, right] = a < b ? [a, b] : [b, a];
    window.location.assign(`/compare/${left}-vs-${right}`);
  });
}

export function initLeaderboardMatrix() {
  const root = document.querySelector("[data-ranked-leaderboard]");
  if (!root) return;
  paintBars(root);
  bindTips(root);
  bindCompare(root);
  const table = root.querySelector(".lb-matrix");
  if (!table) return;
  root.querySelectorAll("[data-sort-col]").forEach((btn) => {
    btn.addEventListener("click", (ev) => {
      if (ev.target.closest("a")) return;
      const idx = Number.parseInt(btn.getAttribute("data-sort-col") || "", 10);
      if (Number.isFinite(idx)) sortByClaim(table, idx);
    });
  });
}
