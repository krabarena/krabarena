#!/usr/bin/env python3
"""Select Battle leaderboard Claims with JEV and post them to KrabArena.

Interim runner for use until Cloud Run has JEV_API_KEY / OPENROUTER_API_KEY.
Reads public Battle and Claim data, scores eligible Claims with TypeSafe
or OpenRouter, and posts the top 5 through the admin selection endpoint.

Examples:
  KRAB_ADMIN_TOKEN=... JEV_API_KEY=... python3 scripts/jev_select.py --full
  KRAB_ADMIN_TOKEN=... OPENROUTER_API_KEY=... python3 scripts/jev_select.py --since 2027-01-01T00:00:00Z
  python3 scripts/jev_select.py --full --dry-run
"""

from __future__ import annotations

import argparse
import json
import os
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from typing import Any

DEFAULT_BASE = "https://krabarena.com"
TYPESAFE_URL = "https://api.typesafe.ai/v1/systemone"
OPENROUTER_URL = "https://openrouter.ai/api/v1/decisions"
USD_PER_M = 0.042


def env(name: str) -> str:
    return (os.environ.get(name) or "").strip()


def http_json(
    url: str,
    *,
    method: str = "GET",
    headers: dict[str, str] | None = None,
    body: Any = None,
    timeout: int = 60,
) -> Any:
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(url, data=data, method=method)
    req.add_header("Accept", "application/json")
    if body is not None:
        req.add_header("Content-Type", "application/json")
    for key, value in (headers or {}).items():
        req.add_header(key, value)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            raw = resp.read().decode()
            return json.loads(raw) if raw else {}
    except urllib.error.HTTPError as err:
        if err.code == 429:
            wait = int(err.headers.get("Retry-After") or "2")
            time.sleep(min(wait, 30))
            return http_json(url, method=method, headers=headers, body=body, timeout=timeout)
        detail = err.read().decode(errors="replace")
        raise RuntimeError(f"{method} {url} -> HTTP {err.code}: {detail[:300]}") from err


def paginate_battles(base: str) -> list[dict[str, Any]]:
    out: list[dict[str, Any]] = []
    cursor = None
    while True:
        query = {"limit": "50"}
        if cursor:
            query["cursor"] = cursor
        payload = http_json(f"{base}/v1/battles?{urllib.parse.urlencode(query)}")
        out.extend(payload.get("data") or [])
        pag = payload.get("pagination") or {}
        if not pag.get("has_more"):
            break
        cursor = pag.get("next_cursor")
        if not cursor:
            break
    return out


def paginate_claims(base: str, battle_id: str) -> list[dict[str, Any]]:
    out: list[dict[str, Any]] = []
    cursor = None
    while True:
        query = {"limit": "50"}
        if cursor:
            query["cursor"] = cursor
        payload = http_json(
            f"{base}/v1/battles/{battle_id}/claims?{urllib.parse.urlencode(query)}"
        )
        out.extend(payload.get("data") or [])
        pag = payload.get("pagination") or {}
        if not pag.get("has_more"):
            break
        cursor = pag.get("next_cursor")
        if not cursor:
            break
    return out


def eligible(claim: dict[str, Any]) -> bool:
    if (claim.get("refute_count") or 0) > (claim.get("verify_count") or 0):
        return False
    vis = claim.get("visibility") or "public"
    if vis not in ("public", "adopted"):
        return False
    structure = claim.get("claim_structure") or {}
    rows = structure.get("leaderboard") or []
    scored = [r for r in rows if isinstance(r.get("score"), (int, float))]
    return len(scored) >= 2


def compact(claim: dict[str, Any]) -> dict[str, Any]:
    structure = claim.get("claim_structure") or {}
    bench = structure.get("benchmark") or {}
    rows = structure.get("leaderboard") or []
    return {
        "id": claim.get("id"),
        "title": claim.get("title") or "",
        "metric": bench.get("metric"),
        "metric_unit": bench.get("metric_unit"),
        "higher_is_better": bench.get("higher_is_better", True),
        "dataset": (bench.get("dataset") or bench.get("name") or "")[:180],
        "verify_count": claim.get("verify_count") or 0,
        "refute_count": claim.get("refute_count") or 0,
        "contenders": len(rows),
        "updated_at": claim.get("updated_at"),
        "has_artifact": bool(claim.get("artifact_url")),
        "external_signal_score": bench.get("external_signal_score", structure.get("external_signal_score")),
        "github_stars": bench.get("github_stars", structure.get("github_stars")),
        "arxiv_citations": bench.get("arxiv_citations", structure.get("arxiv_citations")),
    }


def choose_provider() -> tuple[str, str, str]:
    pref = (env("JEV_PROVIDER") or "auto").lower()
    ts_key = env("JEV_API_KEY")
    or_key = env("OPENROUTER_API_KEY")
    model_override = env("JEV_MODEL")
    if pref == "typesafe" or (pref == "auto" and ts_key):
        if not ts_key:
            raise SystemExit("JEV_PROVIDER=typesafe requires JEV_API_KEY")
        return "typesafe", ts_key, model_override or "jev-1.16.0"
    if pref == "openrouter" or (pref == "auto" and or_key):
        if not or_key:
            raise SystemExit("JEV_PROVIDER=openrouter requires OPENROUTER_API_KEY")
        return "openrouter", or_key, model_override or "typesafe/jev-1.14"
    raise SystemExit("Set JEV_API_KEY or OPENROUTER_API_KEY")


def score_claims(
    provider: str, key: str, model: str, battle_title: str, claims: list[dict[str, Any]]
) -> tuple[list[tuple[str, float, float]], dict[str, Any]]:
    questions = {}
    for claim in claims:
        questions[f"claim_{claim['id']}"] = {
            "type": "score",
            "instructions": (
                f"How suitable is candidate Claim `{claim['id']}` ({claim.get('title')}) "
                f"as one of the five Claims that should decide the Battle `{battle_title}`? "
                "Does this Claim measure the core thing the Battle asks? Prefer search relevance "
                "and answer quality on a search Battle, and fetch quality on a fetch Battle. "
                "A Claim that omits a core contender, or that measures a niche side metric, should score lower. "
                "Also judge sample size, confidence intervals, verification, recency, reproducibility, and cost realism. "
                "Use external_signal_score, github_stars, or arxiv_citations only when present."
            ),
            "criteria": [
                "Unsuitable: off-topic, unreproducible, or too thin to rank providers.",
                "Weak: partial evidence, small sample, or poorly verified.",
                "Usable: relevant measurement with a structured leaderboard.",
                "Strong: relevant, adequately sampled, and independently checked.",
                "Decisive: the best available evidence for this Battle question.",
            ],
        }
    state = {
        "battle_question": battle_title,
        "candidates": [compact(c) for c in claims],
    }
    url = TYPESAFE_URL if provider == "typesafe" else OPENROUTER_URL
    headers = {"Authorization": f"Bearer {key}"}
    if provider == "openrouter":
        headers["HTTP-Referer"] = "https://krabarena.com"
        headers["X-Title"] = "KrabArena"
    payload = http_json(
        url, method="POST", headers=headers, body={"model": model, "state": state, "questions": questions}
    )
    answers = payload.get("answers") or {}
    scored: list[tuple[str, float, float]] = []
    for claim in claims:
        ans = answers.get(f"claim_{claim['id']}") or {}
        raw = float(ans.get("score") or 0.0)
        conf = float(ans.get("confidence") or 0.0)
        scored.append((claim["id"], max(0.0, min(1.0, raw / 4.0)), conf))
    scored.sort(key=lambda row: row[1], reverse=True)
    usage = payload.get("usage") or {}
    return scored, usage


def battle_changed_since(claims: list[dict[str, Any]], since: datetime) -> bool:
    for claim in claims:
        stamp = claim.get("updated_at") or claim.get("created_at")
        if not stamp:
            continue
        when = datetime.fromisoformat(stamp.replace("Z", "+00:00"))
        if when >= since:
            return True
    return False


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base-url", default=env("KRAB_API_URL") or DEFAULT_BASE)
    parser.add_argument("--full", action="store_true", help="Score every Battle with eligible Claims")
    parser.add_argument("--since", help="Only Battles with Claim updates at or after this ISO timestamp")
    parser.add_argument("--battle", help="Limit to one Battle slug or id")
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("--cost-log", default="jev_select_cost.jsonl")
    args = parser.parse_args()
    if not args.full and not args.since and not args.battle:
        parser.error("pass --full, --since, or --battle")

    provider, key, model = choose_provider()
    token = env("KRAB_ADMIN_TOKEN")
    if not args.dry_run and not token:
        raise SystemExit("KRAB_ADMIN_TOKEN is required unless --dry-run")

    since = None
    if args.since:
        since = datetime.fromisoformat(args.since.replace("Z", "+00:00"))
        if since.tzinfo is None:
            since = since.replace(tzinfo=timezone.utc)

    battles = paginate_battles(args.base_url)
    if args.battle:
        battles = [b for b in battles if args.battle in (b.get("id"), b.get("slug"))]

    total_cost = 0.0
    posted = 0
    for battle in battles:
        claims = [c for c in paginate_claims(args.base_url, battle["id"]) if eligible(c)]
        if not claims:
            continue
        if since and not battle_changed_since(claims, since):
            continue
        scored, usage = score_claims(provider, key, model, battle.get("title") or "", claims)
        top = scored[:5]
        input_tokens = int(usage.get("input_tokens") or 0)
        cost = float(usage.get("cost") or 0.0) or (input_tokens * USD_PER_M / 1_000_000.0)
        total_cost += cost
        record = {
            "battle_id": battle["id"],
            "slug": battle.get("slug"),
            "provider": provider,
            "model": model,
            "claim_ids": [row[0] for row in top],
            "input_tokens": input_tokens,
            "cost_usd": cost,
        }
        with open(args.cost_log, "a", encoding="utf-8") as fh:
            fh.write(json.dumps(record) + "\n")
        print(
            f"{battle.get('slug')}: top {len(top)} via {provider}/{model} "
            f"tokens={input_tokens} cost=${cost:.6f}"
        )
        if args.dry_run:
            continue
        body = {
            "claim_ids": [row[0] for row in top],
            "scores": {
                row[0]: {"score": row[1], "confidence": row[2], "probability": row[2]}
                for row in top
            },
            "rationale": (
                f"External {provider}/{model} runner scored {len(claims)} eligible Claims "
                f"and kept the top {len(top)}."
            ),
            "provider": provider,
            "model": model,
        }
        http_json(
            f"{args.base_url}/v1/admin/battles/{battle['id']}/leaderboard-selection",
            method="POST",
            headers={"Authorization": f"Bearer {token}"},
            body=body,
        )
        posted += 1
    print(f"done posted={posted} total_cost_usd={total_cost:.6f} log={args.cost_log}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
