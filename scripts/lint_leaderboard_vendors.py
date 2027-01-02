#!/usr/bin/env python3
"""Fail if leaderboard selection or scoring code names a vendor.

The check is a denylist of provider names, domains, and ids. Test
modules are included: fixtures must not encode an expected winner.
"""

from __future__ import annotations

import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parents[1]
FILES = [
    ROOT / "crates/krabarena-api/src/services/battle_leaderboard.rs",
    ROOT / "crates/krabarena-api/src/services/battle_leaderboard_store.rs",
    ROOT / "crates/krabarena-api/src/services/jev_client.rs",
    ROOT / "crates/krabarena-api/src/services/leaderboard_notes.rs",
    ROOT / "crates/krabarena-api/src/services/kimi_client.rs",
    ROOT / "crates/krabarena-api/config/baselines.json",
    ROOT / "scripts/jev_select.py",
]
# The lint script is the only place vendor tokens are listed.
# Word-boundary vendor tokens. Keep this list free of ordinary metric words.
VENDORS = [
    r"keenable",
    r"\bexa\b",
    r"exa\.ai",
    r"tavily",
    r"you\.com",
    r"firecrawl",
    r"context\.dev",
    r"brightdata",
    r"bright data",
    r"\bjina\b",
    r"tinyfish",
    r"perplexity",
    r"serpapi",
    r"linkup",
    r"web iq",
    r"krabagent",
]
PATTERN = re.compile("|".join(VENDORS), re.IGNORECASE)


def main() -> int:
    failed = False
    for path in FILES:
        text = path.read_text()
        for i, line in enumerate(text.splitlines(), 1):
            if PATTERN.search(line):
                print(f"{path.relative_to(ROOT)}:{i}: vendor token in leaderboard code: {line.strip()}")
                failed = True
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
