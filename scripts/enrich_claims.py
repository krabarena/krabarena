#!/usr/bin/env python3
"""Enrich KrabArena Claims with external benchmark signals.

Runs on an operator machine with KEENABLE_API_KEY. Research goes through
the Keenable agent (https://agents.keenable.ai), then exact counts come
from the GitHub, Semantic Scholar, and Hugging Face APIs. Results are
posted to the admin endpoint unless --dry-run is set.

Examples:
  python3 scripts/enrich_claims.py --claim <slug> --dry-run
  python3 scripts/enrich_claims.py --claims a,b,c --dry-run
  python3 scripts/enrich_claims.py --since 2026-12-01 --limit 20 --dry-run
  KRAB_ADMIN_TOKEN=... python3 scripts/enrich_claims.py --since 2026-12-01 --limit 20
"""

from __future__ import annotations

import argparse
import json
import math
import os
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PROMPT_PATH = ROOT / "prompts" / "claim_external_signal_v1.md"
KEENABLE_RUNS = "https://agents.keenable.ai/agent/runs"

WEIGHT_STARS = 0.35
WEIGHT_CITATIONS = 0.30
WEIGHT_HF_DOWNLOADS = 0.20
WEIGHT_HF_LIKES = 0.05
WEIGHT_MENTIONS = 0.10
ADHOC_CAP = 0.12
ADHOC_FLOOR = 0.04

GITHUB_CACHE: dict[str, int | None] = {}


def log_scale(value: int | None, cap: float) -> float:
    if not value or value <= 0:
        return 0.0
    return min(1.0, math.log(1.0 + value) / math.log(1.0 + cap))


def score_signals(kind: str, stars, cites, downloads, likes, mentions: int):
    kind = (kind or "unknown").strip().lower()
    if kind in ("", "unknown"):
        return None
    score = (
        WEIGHT_STARS * log_scale(stars, 100_000)
        + WEIGHT_CITATIONS * log_scale(cites, 5_000)
        + WEIGHT_HF_DOWNLOADS * log_scale(downloads, 1_000_000)
        + WEIGHT_HF_LIKES * log_scale(likes, 10_000)
        + WEIGHT_MENTIONS * (min(mentions, 5) / 5.0)
    )
    if kind == "author_adhoc":
        score = min(ADHOC_CAP, max(ADHOC_FLOOR, score))
    return max(0.0, min(1.0, score))


def http_json(url: str, *, method="GET", headers=None, body=None, timeout=60):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(url, data=data, method=method)
    req.add_header("Accept", "application/json")
    req.add_header("User-Agent", "krabarena-enrich-claims")
    if body is not None:
        req.add_header("Content-Type", "application/json")
    for key, value in (headers or {}).items():
        req.add_header(key, value)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            raw = resp.read().decode()
            return resp.status, json.loads(raw) if raw else {}
    except urllib.error.HTTPError as err:
        raw = err.read().decode(errors="replace")
        try:
            parsed = json.loads(raw) if raw else {}
        except json.JSONDecodeError:
            parsed = {"error": raw[:300]}
        return err.code, parsed


def known(value):
    if value is None:
        return None
    text = str(value).strip()
    if not text or text.lower() == "unknown":
        return None
    return text


def parsed_https_url(url: str) -> urllib.parse.ParseResult | None:
    parsed = urllib.parse.urlparse(url)
    if parsed.scheme not in ("http", "https") or not parsed.hostname:
        return None
    return parsed


def host_is(parsed: urllib.parse.ParseResult, *hosts: str) -> bool:
    host = (parsed.hostname or "").lower().rstrip(".")
    return host in hosts


def github_repo_from(finding: dict) -> str | None:
    repo = known(finding.get("github_repo"))
    if repo and "/" in repo:
        return repo.strip("/")
    url = known(finding.get("repo_url")) or ""
    parsed = parsed_https_url(url)
    if parsed is None or not host_is(parsed, "github.com", "www.github.com"):
        return None
    parts = [p for p in parsed.path.split("/") if p]
    if len(parts) >= 2:
        return f"{parts[0]}/{parts[1].removesuffix('.git')}"
    return None


def arxiv_from(finding: dict) -> str | None:
    raw = known(finding.get("arxiv_id"))
    if raw:
        return raw.split("v")[0] if raw[-2:-1] == "v" and raw[-1].isdigit() else raw
    url = known(finding.get("paper_url")) or ""
    parsed = parsed_https_url(url)
    if parsed is None or not host_is(
        parsed, "arxiv.org", "www.arxiv.org", "export.arxiv.org"
    ):
        return None
    path = parsed.path
    for prefix in ("/abs/", "/pdf/"):
        if path.startswith(prefix):
            ident = path[len(prefix) :].removesuffix(".pdf")
            if "v" in ident and ident.rsplit("v", 1)[-1].isdigit():
                ident = ident.rsplit("v", 1)[0]
            return ident or None
    return None


def hf_from(finding: dict) -> str | None:
    ident = known(finding.get("hf_dataset"))
    if ident:
        return ident
    url = known(finding.get("dataset_url")) or ""
    parsed = parsed_https_url(url)
    if parsed is None or not host_is(parsed, "huggingface.co", "www.huggingface.co"):
        return None
    prefix = "/datasets/"
    if parsed.path.startswith(prefix):
        ident = parsed.path[len(prefix) :].strip("/")
        return ident or None
    return None


def github_stars(repo: str) -> int | None:
    if repo in GITHUB_CACHE:
        return GITHUB_CACHE[repo]
    headers = {"Accept": "application/vnd.github+json"}
    token = os.environ.get("GITHUB_TOKEN", "").strip()
    if token:
        headers["Authorization"] = f"Bearer {token}"
    delay = 0.5
    for _ in range(4):
        status, body = http_json(f"https://api.github.com/repos/{repo}", headers=headers)
        if status == 200:
            stars = body.get("stargazers_count")
            GITHUB_CACHE[repo] = stars
            return stars
        if status == 404:
            GITHUB_CACHE[repo] = None
            return None
        time.sleep(delay)
        delay *= 2
    return None


def citation_count(arxiv_id: str | None, doi: str | None, title: str | None) -> int | None:
    key = None
    if arxiv_id:
        key = f"ARXIV:{arxiv_id}"
    elif doi:
        key = f"DOI:{doi}"
    if key:
        status, body = http_json(
            "https://api.semanticscholar.org/graph/v1/paper/"
            + urllib.parse.quote(key, safe=":/")
            + "?fields=citationCount"
        )
        if status == 200 and isinstance(body.get("citationCount"), int):
            return body["citationCount"]
    if title:
        query = urllib.parse.urlencode(
            {"query": title, "limit": 1, "fields": "citationCount,title"}
        )
        status, body = http_json(
            "https://api.semanticscholar.org/graph/v1/paper/search?" + query
        )
        if status == 200:
            data = body.get("data") or []
            if data and isinstance(data[0].get("citationCount"), int):
                return data[0]["citationCount"]
    return None


def hf_stats(dataset: str) -> tuple[int | None, int | None]:
    status, body = http_json(f"https://huggingface.co/api/datasets/{dataset}")
    if status != 200:
        return None, None
    downloads = body.get("downloads")
    likes = body.get("likes")
    return (
        downloads if isinstance(downloads, int) else None,
        likes if isinstance(likes, int) else None,
    )


def claim_summary(text: str) -> str:
    lines = text.splitlines()
    out = []
    grab = False
    for line in lines:
        if line.strip().lower() == "## summary":
            grab = True
            continue
        if grab and line.startswith("## "):
            break
        if grab:
            out.append(line.strip())
    summary = " ".join(x for x in out if x)
    return (summary or text)[:1200]


def fetch_claim(api: str, claim_id: str) -> dict:
    status, body = http_json(f"{api.rstrip('/')}/v1/claims/{urllib.parse.quote(claim_id)}")
    if status != 200:
        raise RuntimeError(f"claim {claim_id} HTTP {status}")
    return body.get("data") or body


def fetch_battle_title(api: str, battle_id: str | None) -> str:
    if not battle_id:
        return "standalone"
    status, body = http_json(f"{api.rstrip('/')}/v1/battles/{battle_id}")
    if status != 200:
        return "standalone"
    data = body.get("data") or body
    return data.get("title") or data.get("question") or "standalone"


def list_public_claims(api: str, limit: int) -> list[dict]:
    status, body = http_json(f"{api.rstrip('/')}/v1/claims?limit={limit}&sort=newest")
    if status != 200:
        raise RuntimeError(f"list claims HTTP {status}: {body}")
    data = body.get("data") or body
    if isinstance(data, dict):
        data = data.get("items") or data.get("claims") or []
    return data


def research(finding_query: str, api_key: str) -> tuple[dict, dict]:
    prompt = PROMPT_PATH.read_text()
    schema = {
        "type": "object",
        "required": [
            "benchmark_name",
            "benchmark_kind",
            "repo_url",
            "paper_url",
            "dataset_url",
            "mentions",
            "confidence",
            "source_urls",
            "rationale",
        ],
        "properties": {
            "benchmark_name": {"type": "string"},
            "benchmark_kind": {"type": "string"},
            "repo_url": {"type": "string"},
            "paper_url": {"type": "string"},
            "dataset_url": {"type": "string"},
            "arxiv_id": {"type": "string"},
            "doi": {"type": "string"},
            "github_repo": {"type": "string"},
            "hf_dataset": {"type": "string"},
            "mentions": {"type": "array"},
            "confidence": {"type": "object"},
            "source_urls": {"type": "array"},
            "rationale": {"type": "string"},
            "unknown_fields": {"type": "array"},
        },
    }
    headers = {"X-API-Key": api_key}
    status, started = http_json(
        KEENABLE_RUNS,
        method="POST",
        headers=headers,
        body={
            "query": prompt + "\n\n" + finding_query,
            "effort": "minimal",
            "outputSchema": schema,
            "systemPrompt": "Return only the JSON object described in the user prompt. Use the string unknown instead of guessing.",
        },
        timeout=60,
    )
    if status not in (200, 202):
        raise RuntimeError(f"keenable start HTTP {status}: {started}")
    run_id = started.get("id")
    run = started
    for _ in range(90):
        if run.get("status") in ("completed", "failed", "cancelled"):
            break
        time.sleep(2)
        status, run = http_json(f"{KEENABLE_RUNS}/{run_id}", headers=headers)
        if status != 200:
            raise RuntimeError(f"keenable poll HTTP {status}")
    if run.get("status") != "completed":
        raise RuntimeError(f"keenable run {run_id} ended {run.get('status')}")
    structured = (run.get("output") or {}).get("structured")
    if not isinstance(structured, dict):
        text = (run.get("output") or {}).get("text") or "{}"
        structured = json.loads(text)
    trajectory = {}
    t_status, trajectory_body = http_json(
        f"{KEENABLE_RUNS}/{run_id}/trajectory", headers=headers
    )
    if t_status == 200:
        trajectory = trajectory_body
    price = run.get("priceNanoUsd")
    meta = {
        "run_id": run_id,
        "model": f"keenable-agent:{(run.get('request') or {}).get('effort') or 'minimal'}",
        "cost_usd": (price / 1_000_000_000) if isinstance(price, int) else None,
        "trajectory": trajectory,
    }
    return structured, meta


def enrich_one(api: str, claim_ref: str, api_key: str) -> dict:
    claim = fetch_claim(api, claim_ref)
    battle_title = fetch_battle_title(api, claim.get("battle_id"))
    structure = claim.get("claim_structure") or {}
    benchmark = structure.get("benchmark") if isinstance(structure, dict) else None
    query = (
        "## Claim\n"
        f"Title: {claim.get('title') or ''}\n"
        f"Summary: {claim_summary(claim.get('claim') or '')}\n"
        f"Battle question: {battle_title}\n"
        "README excerpt: \n"
        f"Author benchmark field: {json.dumps(benchmark) if benchmark else 'none'}\n"
    )
    finding, meta = research(query, api_key)
    repo = github_repo_from(finding)
    stars = github_stars(repo) if repo else None
    arxiv_id = arxiv_from(finding)
    cites = citation_count(arxiv_id, known(finding.get("doi")), known(finding.get("benchmark_name")))
    hf_id = hf_from(finding)
    downloads, likes = hf_stats(hf_id) if hf_id else (None, None)
    mentions = []
    for item in finding.get("mentions") or []:
        if isinstance(item, dict) and known(item.get("url")):
            mentions.append(
                {
                    "url": item.get("url"),
                    "title": item.get("title") or "",
                    "source": item.get("source") or "",
                }
            )
    mentions = mentions[:5]
    kind = known(finding.get("benchmark_kind")) or "unknown"
    score = score_signals(kind, stars, cites, downloads, likes, len(mentions))
    urls = {
        "repo": known(finding.get("repo_url")),
        "paper": known(finding.get("paper_url")),
        "dataset": known(finding.get("dataset_url")),
    }
    return {
        "claim_id": claim.get("id"),
        "slug": claim.get("slug") or claim_ref,
        "benchmark_name": known(finding.get("benchmark_name")),
        "benchmark_kind": kind,
        "benchmark_urls": urls,
        "github_repo": repo,
        "github_stars": stars,
        "arxiv_id": arxiv_id,
        "citation_count": cites,
        "hf_downloads": downloads,
        "hf_likes": likes,
        "mentions": mentions,
        "external_signal_score": score,
        "rationale": finding.get("rationale"),
        "confidence": finding.get("confidence"),
        "provider": "keenable-agent",
        "model": meta["model"],
        "trajectory_pointer": meta["run_id"],
        "raw_trajectory": meta["trajectory"],
        "cost_usd": meta["cost_usd"],
        "status": "unknown" if score is None else "complete",
    }


def post_result(api: str, token: str, result: dict) -> None:
    claim_id = result["claim_id"]
    payload = dict(result)
    # The server recomputes the score from the API counts.
    status, body = http_json(
        f"{api.rstrip('/')}/v1/admin/claims/{claim_id}/external-signal",
        method="POST",
        headers={"Authorization": f"Bearer {token}"},
        body=payload,
    )
    if status != 200:
        raise RuntimeError(f"store HTTP {status}: {body}")


def parse_args():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--api-url", default=os.environ.get("KRAB_API_URL", "https://krabarena.com"))
    p.add_argument("--claim", help="One Claim slug or id")
    p.add_argument("--claims", help="Comma-separated Claim slugs or ids")
    p.add_argument("--since", help="Backfill Claims created on or after YYYY-MM-DD")
    p.add_argument("--limit", type=int, default=20)
    p.add_argument("--dry-run", action="store_true")
    p.add_argument("--json-out", help="Write the result table as JSON")
    return p.parse_args()


def main() -> int:
    args = parse_args()
    api_key = os.environ.get("KEENABLE_API_KEY", "").strip()
    if not api_key:
        print("KEENABLE_API_KEY is not set", file=sys.stderr)
        return 2
    refs: list[str] = []
    if args.claim:
        refs.append(args.claim)
    if args.claims:
        refs.extend([c.strip() for c in args.claims.split(",") if c.strip()])
    if not refs:
        claims = list_public_claims(args.api_url, max(args.limit * 3, args.limit))
        if args.since:
            since = datetime.fromisoformat(args.since).replace(tzinfo=timezone.utc)
            filtered = []
            for claim in claims:
                created = claim.get("created_at") or ""
                try:
                    ts = datetime.fromisoformat(created.replace("Z", "+00:00"))
                except ValueError:
                    continue
                if ts >= since:
                    filtered.append(claim)
            claims = filtered
        refs = [c.get("slug") or c.get("id") for c in claims[: args.limit]]
    refs = refs[: args.limit]
    token = os.environ.get("KRAB_ADMIN_TOKEN", "").strip()
    if not args.dry_run and not token:
        print("KRAB_ADMIN_TOKEN is required unless --dry-run", file=sys.stderr)
        return 2

    results = []
    for ref in refs:
        try:
            result = enrich_one(args.api_url, ref, api_key)
        except Exception as err:  # noqa: BLE001 — operator script reports and continues
            result = {"slug": ref, "status": "failed", "error": str(err)}
        results.append(result)
        print(
            json.dumps(
                {
                    "slug": result.get("slug"),
                    "benchmark": result.get("benchmark_name"),
                    "stars": result.get("github_stars"),
                    "citations": result.get("citation_count"),
                    "score": result.get("external_signal_score"),
                    "cost_usd": result.get("cost_usd"),
                    "status": result.get("status"),
                    "error": result.get("error"),
                }
            ),
            flush=True,
        )
        if not args.dry_run and result.get("status") in ("complete", "unknown"):
            post_result(args.api_url, token, result)
    if args.json_out:
        Path(args.json_out).write_text(json.dumps(results, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
