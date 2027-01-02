//! Server-rendered intent pages generated from live Claim leaderboards.
//!
//! `/compare/<a>-vs-<b>`, `/alternatives/<vendor>`, and `/vendors/<slug>`
//! are computed from public, non-superseded, non-refuted Claims that
//! carry a structured leaderboard. Nothing is written back to the
//! database: contender names are free text, so identity is a
//! conservative normalisation of the existing `solution` strings
//! (case, spacing, punctuation, parenthetical qualifiers).
//!
//! A compare page exists only when both vendors appear on the same
//! Claim leaderboard with measured scores. An alternatives page exists
//! only when the vendor shares a Battle with at least one other
//! measured vendor. A vendor page exists when the vendor appears on
//! at least one qualifying Claim.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use crate::models::claim::not_superseded;
use crate::services::format_metric::format_metric_compact;
use crate::services::solution_names::normalize_name;

/// How long a built corpus is reused before the next request reloads
/// Claim rows. Short enough that a newly published Claim shows up
/// quickly; long enough that crawlers hitting hundreds of intent URLs
/// do not each rescan the claims table.
const CORPUS_TTL: Duration = Duration::from_secs(60);

static CORPUS_CACHE: Mutex<Option<(Instant, IntentCorpus)>> = Mutex::new(None);

/// Conservative vendor identity. Starts from the same
/// [`normalize_name`] the Battle solutions registry uses, then treats
/// `.`, `_`, `-`, `/`, `:`, `+`, and `,` as spaces so punctuation-only
/// spellings (`you.com` / `you_com`, `gpt-5.6 sol` / `gpt-5.6-sol`)
/// collapse. Distinct products (`exa` vs `exa contents`) stay distinct.
pub fn vendor_identity(raw: &str) -> String {
    let base = normalize_name(raw);
    if base.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(base.len());
    let mut prev_space = false;
    for c in base.chars() {
        let mapped = match c {
            '.' | '_' | '-' | '/' | ':' | '+' | ',' => ' ',
            other => other,
        };
        if mapped.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(mapped);
            prev_space = false;
        }
    }
    out.trim().to_string()
}

/// URL slug for a vendor identity. Empty when the identity has no
/// ASCII alphanumeric characters.
pub fn vendor_slug(identity: &str) -> String {
    let mut out = String::new();
    let mut prev_hyphen = false;
    for c in identity.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
            prev_hyphen = false;
        } else if !out.is_empty() && !prev_hyphen {
            out.push('-');
            prev_hyphen = true;
        }
    }
    if out.ends_with('-') {
        out.pop();
    }
    out
}

/// Canonical compare path segment: slugs in alphabetical order.
pub fn canonical_compare_slug(a: &str, b: &str) -> Option<String> {
    if a.is_empty() || b.is_empty() || a == b {
        return None;
    }
    let (left, right) = if a < b { (a, b) } else { (b, a) };
    Some(format!("{left}-vs-{right}"))
}

/// Split a `/compare/<pair>` segment on the first `-vs-`.
pub fn parse_compare_slug(pair: &str) -> Option<(String, String)> {
    let (left, right) = pair.split_once("-vs-")?;
    if left.is_empty() || right.is_empty() || right.contains("-vs-") {
        return None;
    }
    Some((left.to_string(), right.to_string()))
}

/// Display name: strip parenthetical qualifiers, keep the original
/// casing of the most common remaining spelling.
pub fn display_name_from_raw(raw: &str) -> String {
    let mut out = String::new();
    let mut depth = 0usize;
    for c in raw.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            other if depth == 0 => out.push(other),
            _ => {}
        }
    }
    let collapsed: String = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        raw.trim().to_string()
    } else {
        collapsed
    }
}

#[derive(Debug, Clone)]
pub struct MeasuredRow {
    pub identity: String,
    pub slug: String,
    pub display_name: String,
    pub raw_name: String,
    pub rank: u32,
    pub score: f64,
    pub metrics: BTreeMap<String, f64>,
    pub notes: String,
}

#[derive(Debug, Clone)]
pub struct MeasuredClaim {
    pub id: Uuid,
    pub slug: String,
    pub title: String,
    pub battle_id: Option<Uuid>,
    pub battle_slug: Option<String>,
    pub battle_title: Option<String>,
    pub battle_tags: Vec<String>,
    pub benchmark_name: String,
    pub metric: String,
    pub metric_unit: Option<String>,
    pub higher_is_better: bool,
    pub sample_n: Option<f64>,
    pub updated_at: DateTime<Utc>,
    pub rows: Vec<MeasuredRow>,
}

impl MeasuredClaim {
    pub fn in_focus_area(&self) -> bool {
        is_focus_area(
            self.battle_title.as_deref().unwrap_or(""),
            &self.battle_tags,
        )
    }
}

#[derive(Debug, Clone)]
pub struct VendorRecord {
    pub identity: String,
    pub slug: String,
    pub display_name: String,
    pub claim_ids: Vec<Uuid>,
    pub battle_ids: Vec<Uuid>,
    pub raw_names: Vec<String>,
    pub focus_claim_ids: Vec<Uuid>,
}

#[derive(Debug, Clone, Default)]
pub struct IntentCorpus {
    pub claims: Vec<MeasuredClaim>,
    pub vendors: BTreeMap<String, VendorRecord>,
    /// Canonical compare slug → claim indexes into [`Self::claims`].
    pub compares: BTreeMap<String, Vec<usize>>,
    pub built_at: DateTime<Utc>,
}

impl IntentCorpus {
    pub fn compare_count(&self) -> usize {
        self.compares.len()
    }

    pub fn vendor_count(&self) -> usize {
        self.vendors.len()
    }

    pub fn alternatives_count(&self) -> usize {
        self.vendors
            .values()
            .filter(|v| !self.alternatives_for(&v.slug).is_empty())
            .count()
    }

    pub fn vendor_by_slug(&self, slug: &str) -> Option<&VendorRecord> {
        self.vendors.values().find(|v| v.slug == slug)
    }

    pub fn compare_claims(&self, pair_slug: &str) -> Option<Vec<&MeasuredClaim>> {
        let idxs = self.compares.get(pair_slug)?;
        Some(idxs.iter().map(|&i| &self.claims[i]).collect())
    }

    /// Other vendors that share at least one Battle with `slug`.
    pub fn alternatives_for(&self, slug: &str) -> Vec<&VendorRecord> {
        let Some(vendor) = self.vendor_by_slug(slug) else {
            return Vec::new();
        };
        let battle_ids: BTreeSet<Uuid> = vendor.battle_ids.iter().copied().collect();
        if battle_ids.is_empty() {
            return Vec::new();
        }
        let mut out: Vec<&VendorRecord> = self
            .vendors
            .values()
            .filter(|other| {
                other.slug != vendor.slug
                    && other.battle_ids.iter().any(|id| battle_ids.contains(id))
            })
            .collect();
        out.sort_by(|a, b| {
            let a_shared = shared_claim_count(self, &vendor.identity, &a.identity);
            let b_shared = shared_claim_count(self, &vendor.identity, &b.identity);
            b_shared
                .cmp(&a_shared)
                .then_with(|| a.display_name.cmp(&b.display_name))
        });
        out
    }
}

fn shared_claim_count(corpus: &IntentCorpus, a: &str, b: &str) -> usize {
    corpus
        .claims
        .iter()
        .filter(|c| claim_has(c, a) && claim_has(c, b))
        .count()
}

fn claim_has(claim: &MeasuredClaim, identity: &str) -> bool {
    claim.rows.iter().any(|r| r.identity == identity)
}

pub fn row_for<'a>(claim: &'a MeasuredClaim, identity: &str) -> Option<&'a MeasuredRow> {
    claim.rows.iter().find(|r| r.identity == identity)
}

/// Build the corpus from already-parsed Claims. Used by the request
/// path after the SQL load, and by unit tests with fixtures.
pub fn build_corpus(claims: Vec<MeasuredClaim>) -> IntentCorpus {
    let mut vendors: BTreeMap<String, VendorRecord> = BTreeMap::new();
    let mut name_votes: HashMap<String, HashMap<String, usize>> = HashMap::new();
    let mut compares: BTreeMap<String, Vec<usize>> = BTreeMap::new();

    for (idx, claim) in claims.iter().enumerate() {
        let mut identities: Vec<&MeasuredRow> = Vec::new();
        let mut seen = BTreeSet::new();
        for row in &claim.rows {
            if row.identity.is_empty() || row.slug.is_empty() {
                continue;
            }
            *name_votes
                .entry(row.identity.clone())
                .or_default()
                .entry(row.display_name.clone())
                .or_insert(0) += 1;
            let entry = vendors.entry(row.identity.clone()).or_insert(VendorRecord {
                identity: row.identity.clone(),
                slug: row.slug.clone(),
                display_name: row.display_name.clone(),
                claim_ids: Vec::new(),
                battle_ids: Vec::new(),
                raw_names: Vec::new(),
                focus_claim_ids: Vec::new(),
            });
            if !entry.raw_names.iter().any(|n| n == &row.raw_name) {
                entry.raw_names.push(row.raw_name.clone());
            }
            if !entry.claim_ids.contains(&claim.id) {
                entry.claim_ids.push(claim.id);
            }
            if claim.in_focus_area() && !entry.focus_claim_ids.contains(&claim.id) {
                entry.focus_claim_ids.push(claim.id);
            }
            if let Some(bid) = claim.battle_id {
                if !entry.battle_ids.contains(&bid) {
                    entry.battle_ids.push(bid);
                }
            }
            if seen.insert(row.identity.clone()) {
                identities.push(row);
            }
        }
        for i in 0..identities.len() {
            for j in (i + 1)..identities.len() {
                if let Some(pair) = canonical_compare_slug(&identities[i].slug, &identities[j].slug)
                {
                    compares.entry(pair).or_default().push(idx);
                }
            }
        }
    }

    for vendor in vendors.values_mut() {
        if let Some(votes) = name_votes.get(&vendor.identity) {
            if let Some((name, _)) = votes.iter().max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0))) {
                vendor.display_name = name.clone();
            }
        }
    }

    IntentCorpus {
        claims,
        vendors,
        compares,
        built_at: Utc::now(),
    }
}

/// Parse one Claim's `claim_structure` JSON into measured rows.
/// Returns `None` when the structure is missing a usable leaderboard.
#[allow(clippy::too_many_arguments)]
pub fn measured_claim_from_parts(
    id: Uuid,
    slug: Option<String>,
    claim_body: &str,
    battle_id: Option<Uuid>,
    battle_slug: Option<String>,
    battle_title: Option<String>,
    battle_tags: Vec<String>,
    structure: &serde_json::Value,
    updated_at: DateTime<Utc>,
) -> Option<MeasuredClaim> {
    let parsed: krabarena_shared::claim_structure::ClaimStructure =
        serde_json::from_value(structure.clone()).ok()?;
    if parsed.leaderboard.is_empty() {
        return None;
    }
    let mut rows = Vec::new();
    let mut seen = BTreeSet::new();
    for entry in &parsed.leaderboard {
        if !entry.score.is_finite() {
            continue;
        }
        let identity = vendor_identity(&entry.solution);
        let slug_s = vendor_slug(&identity);
        if identity.is_empty() || slug_s.is_empty() || !seen.insert(identity.clone()) {
            continue;
        }
        rows.push(MeasuredRow {
            identity,
            slug: slug_s,
            display_name: display_name_from_raw(&entry.solution),
            raw_name: entry.solution.clone(),
            rank: entry.rank,
            score: entry.score,
            metrics: entry.metrics.clone().unwrap_or_default(),
            notes: entry.notes.clone().unwrap_or_default(),
        });
    }
    if rows.is_empty() {
        return None;
    }
    let title = claim_title(claim_body);
    Some(MeasuredClaim {
        id,
        slug: slug
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| id.to_string()),
        title,
        battle_id,
        battle_slug,
        battle_title,
        battle_tags,
        benchmark_name: parsed.benchmark.name.clone(),
        metric: parsed.benchmark.metric.clone(),
        metric_unit: parsed.benchmark.metric_unit.clone(),
        higher_is_better: parsed.benchmark.higher_is_better,
        sample_n: sample_size_from_structure(&parsed),
        updated_at,
        rows,
    })
}

fn claim_title(body: &str) -> String {
    let first = body.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    first.trim().trim_start_matches('#').trim().to_string()
}

pub async fn load_corpus(pool: &PgPool) -> IntentCorpus {
    {
        let guard = CORPUS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((stored_at, corpus)) = guard.as_ref() {
            if stored_at.elapsed() < CORPUS_TTL {
                return corpus.clone();
            }
        }
    }
    let corpus = load_corpus_uncached(pool).await;
    let mut guard = CORPUS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some((Instant::now(), corpus.clone()));
    corpus
}

async fn load_corpus_uncached(pool: &PgPool) -> IntentCorpus {
    let superseded = not_superseded("c");
    let sql = format!(
        "SELECT c.id, c.slug, c.claim, c.battle_id, c.claim_structure, \
                GREATEST(c.created_at, c.updated_at) AS touched, \
                b.slug AS battle_slug, b.title AS battle_title, \
                COALESCE(b.domain_tags, ARRAY[]::text[]) AS battle_tags \
         FROM claims c \
         LEFT JOIN battles b ON b.id = c.battle_id \
         WHERE c.deleted_at IS NULL \
           AND c.claim_structure IS NOT NULL \
           AND (c.visibility IS NULL OR c.visibility IN ('public', 'adopted')) \
           AND (c.battle_id IS NULL OR b.deleted_at IS NULL) \
           AND c.refute_count <= c.verify_count \
           {superseded} \
         ORDER BY GREATEST(c.created_at, c.updated_at) DESC \
         LIMIT 20000"
    );
    let rows = sqlx::query_as::<
        _,
        (
            Uuid,
            Option<String>,
            String,
            Option<Uuid>,
            serde_json::Value,
            DateTime<Utc>,
            Option<String>,
            Option<String>,
            Vec<String>,
        ),
    >(&sql)
    .fetch_all(pool)
    .await
    .unwrap_or_default();

    let mut claims = Vec::new();
    for (id, slug, body, battle_id, structure, touched, battle_slug, battle_title, battle_tags) in
        rows
    {
        if let Some(claim) = measured_claim_from_parts(
            id,
            slug,
            &body,
            battle_id,
            battle_slug,
            battle_title,
            battle_tags,
            &structure,
            touched,
        ) {
            claims.push(claim);
        }
    }
    build_corpus(claims)
}

/// Focus areas whose head-to-head queries are worth indexing.
pub fn is_focus_area(title: &str, tags: &[String]) -> bool {
    let mut hay = title.to_ascii_lowercase();
    for tag in tags {
        hay.push(' ');
        hay.push_str(&tag.to_ascii_lowercase());
    }
    const NEEDLES: &[&str] = &[
        "web-search",
        "web search",
        "search api",
        "search backend",
        "web-fetch",
        "web fetch",
        "web-access",
        "web access",
        "scrap",
        "crawl",
        "markdown",
        "ocr",
        "pdf",
        "html",
        "rerank",
        "embed",
        "router",
        "browser",
        "headless",
        "playwright",
        "stagehand",
    ];
    NEEDLES.iter().any(|n| hay.contains(n))
}

fn sample_size_from_structure(
    parsed: &krabarena_shared::claim_structure::ClaimStructure,
) -> Option<f64> {
    const KEYS: &[&str] = &["n", "trials", "n_trials", "trial_count", "sample_size"];
    let mut best: Option<f64> = None;
    for row in &parsed.leaderboard {
        if let Some(metrics) = &row.metrics {
            for key in KEYS {
                if let Some(v) = metrics.get(*key) {
                    if v.is_finite() && *v > 0.0 {
                        best = Some(best.map_or(*v, |b| b.max(*v)));
                    }
                }
            }
        }
    }
    if best.is_some() {
        return best;
    }
    parse_sample_from_text(&parsed.benchmark.dataset)
        .or_else(|| parse_sample_from_text(&parsed.benchmark.setup))
}

fn parse_sample_from_text(text: &str) -> Option<f64> {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let n: f64 = lower[start..i].parse().ok()?;
            let rest = lower[i..].trim_start();
            if n >= 10.0
                && (rest.starts_with("question")
                    || rest.starts_with("quer")
                    || rest.starts_with("task")
                    || rest.starts_with("example")
                    || rest.starts_with("doc")
                    || rest.starts_with("page")
                    || rest.starts_with("row")
                    || rest.starts_with("trial"))
            {
                return Some(n);
            }
        } else {
            i += 1;
        }
    }
    None
}

fn is_lane_identity(identity: &str) -> bool {
    const LANES: &[&str] = &[
        "baseline",
        "control",
        "default",
        "none",
        "null",
        "other",
        "ours",
        "proposed",
        "reference",
        "gold",
        "oracle",
        "human",
        "random",
        "vanilla",
        "plain",
        "raw",
        "test",
        "ablation",
        "lane",
    ];
    if LANES.contains(&identity) {
        return true;
    }
    if identity
        .split_whitespace()
        .all(|w| w.chars().all(|c| c.is_ascii_digit()))
    {
        return true;
    }
    identity
        .split_whitespace()
        .any(|w| matches!(w, "baseline" | "control" | "ablation"))
}

fn raw_has_param_parens(raw: &str) -> bool {
    let mut rest = raw;
    while let Some(start) = rest.find('(') {
        let after = &rest[start + 1..];
        let Some(end) = after.find(')') else {
            break;
        };
        let inner = after[..end].trim().to_ascii_lowercase();
        if !inner.is_empty()
            && (inner.contains('=')
                || inner.contains('/')
                || inner.contains("http")
                || inner.contains("--")
                || inner.contains("default")
                || inner.contains("uncapped")
                || inner.contains("pinned")
                || inner.len() > 28)
        {
            return true;
        }
        rest = &after[end + 1..];
    }
    false
}

/// A vendor is a product only when at least one recorded spelling is a
/// bare name. Config lanes, numeric labels, and names that appear only
/// with parameter parentheses stay below the index gate.
pub fn vendor_is_product(corpus: &IntentCorpus, slug: &str) -> bool {
    let Some(vendor) = corpus.vendor_by_slug(slug) else {
        return false;
    };
    if is_lane_identity(&vendor.identity) {
        return false;
    }
    vendor
        .raw_names
        .iter()
        .any(|raw| !raw_has_param_parens(raw))
}

const COMPARE_FOCUS_CLAIMS: usize = 6;
const VENDOR_FOCUS_CLAIMS: usize = 6;
const MIN_SAMPLE_N: f64 = 50.0;
const MIN_REAL_ALTERNATIVES: usize = 3;

pub fn compare_is_indexable(corpus: &IntentCorpus, pair_slug: &str) -> bool {
    let Some((left, right)) = parse_compare_slug(pair_slug) else {
        return false;
    };
    if !vendor_is_product(corpus, &left) || !vendor_is_product(corpus, &right) {
        return false;
    }
    let Some(claims) = corpus.compare_claims(pair_slug) else {
        return false;
    };
    let focus_claims: Vec<_> = claims.iter().filter(|c| c.in_focus_area()).collect();
    if focus_claims.len() >= COMPARE_FOCUS_CLAIMS {
        return true;
    }
    focus_claims.len() == 1 && focus_claims[0].sample_n.is_some_and(|n| n >= MIN_SAMPLE_N)
}

pub fn vendor_is_indexable(corpus: &IntentCorpus, slug: &str) -> bool {
    if !vendor_is_product(corpus, slug) {
        return false;
    }
    let Some(vendor) = corpus.vendor_by_slug(slug) else {
        return false;
    };
    vendor.focus_claim_ids.len() >= VENDOR_FOCUS_CLAIMS
}

pub fn alternatives_are_indexable(corpus: &IntentCorpus, slug: &str) -> bool {
    if !vendor_is_indexable(corpus, slug) {
        return false;
    }
    corpus
        .alternatives_for(slug)
        .iter()
        .filter(|alt| vendor_is_product(corpus, &alt.slug))
        .filter(|alt| {
            shared_claim_count(
                corpus,
                &corpus.vendor_by_slug(slug).unwrap().identity,
                &alt.identity,
            ) > 0
        })
        .count()
        >= MIN_REAL_ALTERNATIVES
}

pub fn indexable_counts(corpus: &IntentCorpus) -> (usize, usize, usize) {
    let compares = corpus
        .compares
        .keys()
        .filter(|pair| compare_is_indexable(corpus, pair))
        .count();
    let vendors = corpus
        .vendors
        .values()
        .filter(|v| vendor_is_indexable(corpus, &v.slug))
        .count();
    let alternatives = corpus
        .vendors
        .values()
        .filter(|v| alternatives_are_indexable(corpus, &v.slug))
        .count();
    (compares, alternatives, vendors)
}

/// Invalidate the in-process corpus. Tests that insert Claims call this
/// so the next load sees the new rows.
pub fn invalidate_corpus_cache() {
    let mut guard = CORPUS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    *guard = None;
}

#[derive(Debug, Clone)]
pub struct CompareLink {
    pub href: String,
    pub label: String,
}

/// Compare links for vendors that co-occur on at least one of `claims`.
/// `focus` limits the list to pairs that include that identity; `None`
/// returns every co-occurring pair (capped).
pub fn compare_links_for_claims(
    claims: &[MeasuredClaim],
    focus_raw_names: &[String],
    cap: usize,
) -> Vec<CompareLink> {
    compare_links_for_claims_gated(
        &build_corpus(claims.to_vec()),
        claims,
        focus_raw_names,
        cap,
        false,
    )
}

pub fn compare_links_for_claims_gated(
    corpus: &IntentCorpus,
    claims: &[MeasuredClaim],
    focus_raw_names: &[String],
    cap: usize,
    indexable_only: bool,
) -> Vec<CompareLink> {
    let local = build_corpus(claims.to_vec());
    let focus: BTreeSet<String> = focus_raw_names
        .iter()
        .map(|n| vendor_identity(n))
        .filter(|s| !s.is_empty())
        .collect();
    let mut links = Vec::new();
    for pair in local.compares.keys() {
        if indexable_only && !compare_is_indexable(corpus, pair) {
            continue;
        }
        let Some((a, b)) = parse_compare_slug(pair) else {
            continue;
        };
        let Some(va) = local.vendor_by_slug(&a) else {
            continue;
        };
        let Some(vb) = local.vendor_by_slug(&b) else {
            continue;
        };
        if !focus.is_empty() && !focus.contains(&va.identity) && !focus.contains(&vb.identity) {
            continue;
        }
        links.push(CompareLink {
            href: format!("/compare/{pair}"),
            label: format!("Compare {} vs {}", va.display_name, vb.display_name),
        });
        if links.len() >= cap {
            break;
        }
    }
    links
}

/// Per-row compare links: other vendors that share a Claim with `raw`.
pub fn compare_links_for_row(
    claims: &[MeasuredClaim],
    raw_name: &str,
    cap: usize,
) -> Vec<CompareLink> {
    compare_links_for_row_gated(&build_corpus(claims.to_vec()), claims, raw_name, cap, false)
}

pub fn compare_links_for_row_gated(
    corpus: &IntentCorpus,
    claims: &[MeasuredClaim],
    raw_name: &str,
    cap: usize,
    indexable_only: bool,
) -> Vec<CompareLink> {
    let focus = vendor_identity(raw_name);
    if focus.is_empty() {
        return Vec::new();
    }
    let local = build_corpus(claims.to_vec());
    let Some(vendor) = local.vendors.get(&focus) else {
        return Vec::new();
    };
    let mut links = Vec::new();
    for pair in local.compares.keys() {
        if indexable_only && !compare_is_indexable(corpus, pair) {
            continue;
        }
        let Some((a, b)) = parse_compare_slug(pair) else {
            continue;
        };
        let other_slug = if a == vendor.slug {
            b
        } else if b == vendor.slug {
            a
        } else {
            continue;
        };
        let Some(other) = local.vendor_by_slug(&other_slug) else {
            continue;
        };
        links.push(CompareLink {
            href: format!("/compare/{pair}"),
            label: format!("Compare {} vs {}", vendor.display_name, other.display_name),
        });
        if links.len() >= cap {
            break;
        }
    }
    links
}

pub fn vendor_href(raw_name: &str) -> Option<String> {
    let slug = vendor_slug(&vendor_identity(raw_name));
    if slug.is_empty() {
        None
    } else {
        Some(format!("/vendors/{slug}"))
    }
}

pub fn alternatives_href(raw_name: &str) -> Option<String> {
    let slug = vendor_slug(&vendor_identity(raw_name));
    if slug.is_empty() {
        None
    } else {
        Some(format!("/alternatives/{slug}"))
    }
}

const LATENCY_KEYS: &[&str] = &[
    "latency_p50_ms",
    "p50_ms",
    "p50_latency_ms",
    "median_latency_ms",
    "latency_p50",
    "p50_latency_s",
];
const COST_KEYS: &[&str] = &[
    "cost_usd_per_1k",
    "cost_per_1k_usd",
    "cost_per_1k",
    "price_usd_per_1k",
];
const SAMPLE_KEYS: &[&str] = &["n", "trials", "n_trials", "trial_count", "sample_size"];

#[derive(Debug, Clone)]
pub struct MetricCell {
    pub label: String,
    pub left: String,
    pub right: String,
}

#[derive(Debug, Clone)]
pub struct CompareClaimRow {
    pub title: String,
    pub href: String,
    pub battle_title: String,
    pub battle_href: String,
    pub metric: String,
    pub left_score: String,
    pub right_score: String,
    pub left_rank: u32,
    pub right_rank: u32,
    pub winner: String,
}

#[derive(Debug, Clone)]
pub struct ComparePage {
    pub pair_slug: String,
    pub left_name: String,
    pub right_name: String,
    pub left_slug: String,
    pub right_slug: String,
    pub h1: String,
    pub verdict: String,
    pub updated_at: DateTime<Utc>,
    pub metric_rows: Vec<MetricCell>,
    pub claim_rows: Vec<CompareClaimRow>,
    pub faq: Vec<(String, String)>,
    pub claim_count: usize,
    pub sample_label: String,
    pub indexable: bool,
    pub latest_metric: String,
    pub higher_is_better: bool,
    pub left_score: f64,
    pub right_score: f64,
    pub left_rank: u32,
    pub right_rank: u32,
    pub left_score_label: String,
    pub right_score_label: String,
    pub methodology: String,
}

pub fn build_compare_page(corpus: &IntentCorpus, pair_slug: &str) -> Option<ComparePage> {
    let claims = corpus.compare_claims(pair_slug)?;
    if claims.is_empty() {
        return None;
    }
    let (left_slug, right_slug) = parse_compare_slug(pair_slug)?;
    let left = corpus.vendor_by_slug(&left_slug)?;
    let right = corpus.vendor_by_slug(&right_slug)?;

    let latest = claims[0];
    let left_row = row_for(latest, &left.identity)?;
    let right_row = row_for(latest, &right.identity)?;

    let mut metric_keys: BTreeSet<String> = BTreeSet::new();
    for key in left_row.metrics.keys().chain(right_row.metrics.keys()) {
        if right_row.metrics.contains_key(key) && left_row.metrics.contains_key(key) {
            metric_keys.insert(key.clone());
        }
    }

    let mut metric_rows = vec![MetricCell {
        label: plain_metric_label(&latest.metric),
        left: format_metric_compact(
            left_row.score,
            latest.metric_unit.as_deref(),
            Some(&latest.metric),
        ),
        right: format_metric_compact(
            right_row.score,
            latest.metric_unit.as_deref(),
            Some(&latest.metric),
        ),
    }];
    for key in metric_keys {
        let lv = left_row.metrics[&key];
        let rv = right_row.metrics[&key];
        metric_rows.push(MetricCell {
            label: humanize_metric_key(&key),
            left: format_metric_compact(lv, None, Some(&key)),
            right: format_metric_compact(rv, None, Some(&key)),
        });
    }

    let mut left_wins = 0usize;
    let mut right_wins = 0usize;
    let mut ties = 0usize;
    let mut claim_rows = Vec::new();
    let mut updated_at = latest.updated_at;
    for claim in &claims {
        updated_at = updated_at.max(claim.updated_at);
        let Some(lr) = row_for(claim, &left.identity) else {
            continue;
        };
        let Some(rr) = row_for(claim, &right.identity) else {
            continue;
        };
        let winner = match compare_outcome(claim, lr, rr) {
            CompareOutcome::Left => {
                left_wins += 1;
                left.display_name.clone()
            }
            CompareOutcome::Right => {
                right_wins += 1;
                right.display_name.clone()
            }
            CompareOutcome::Tie | CompareOutcome::StatisticalTie => {
                ties += 1;
                "Tie".to_string()
            }
        };
        let battle_href = claim
            .battle_slug
            .as_deref()
            .or(claim.battle_id.as_ref().map(|_| ""))
            .map(|s| {
                if s.is_empty() {
                    claim
                        .battle_id
                        .map(|id| format!("/battles/{id}"))
                        .unwrap_or_default()
                } else {
                    format!("/battles/{s}")
                }
            })
            .unwrap_or_default();
        claim_rows.push(CompareClaimRow {
            title: claim.title.clone(),
            href: format!("/claims/{}", claim.slug),
            battle_title: claim
                .battle_title
                .clone()
                .unwrap_or_else(|| "Standalone Claim".to_string()),
            battle_href,
            metric: claim.metric.clone(),
            left_score: format_metric_compact(
                lr.score,
                claim.metric_unit.as_deref(),
                Some(&claim.metric),
            ),
            right_score: format_metric_compact(
                rr.score,
                claim.metric_unit.as_deref(),
                Some(&claim.metric),
            ),
            left_rank: lr.rank,
            right_rank: rr.rank,
            winner,
        });
    }
    if claim_rows.is_empty() {
        return None;
    }

    let sample_label = sample_size_label(left_row, right_row, claims.len());
    let verdict = compare_verdict(
        left,
        right,
        latest,
        left_row,
        right_row,
        left_wins,
        right_wins,
        ties,
        claims.len(),
        &sample_label,
    );
    let question = intent_question(
        latest.battle_title.as_deref().unwrap_or(""),
        latest.battle_slug.as_deref().unwrap_or(""),
        &latest.battle_tags,
    );
    let year = updated_at.format("%Y");
    let h1 = format!(
        "{} vs {}: {} ({} benchmark)",
        left.display_name, right.display_name, question, year
    );
    let methodology = compare_methodology(latest, claims.len());

    let faq = vec![
        (
            format!("Who wins {} vs {}?", left.display_name, right.display_name),
            verdict.clone(),
        ),
        (
            format!(
                "How were {} and {} measured?",
                left.display_name, right.display_name
            ),
            methodology.clone(),
        ),
        (
            "When was this comparison updated?".to_string(),
            format!(
                "Updated {} from the newest shared Claim.",
                updated_at.format("%b %-d, %Y")
            ),
        ),
        (
            "Where are the source measurements?".to_string(),
            "Each row links to the Claim that recorded both vendors, and to the parent Battle when the Claim is attached to one.".to_string(),
        ),
    ];

    Some(ComparePage {
        pair_slug: pair_slug.to_string(),
        left_name: left.display_name.clone(),
        right_name: right.display_name.clone(),
        left_slug,
        right_slug,
        h1,
        verdict,
        updated_at,
        metric_rows,
        claim_rows,
        faq,
        claim_count: claims.len(),
        sample_label,
        indexable: compare_is_indexable(corpus, pair_slug),
        latest_metric: latest.metric.clone(),
        higher_is_better: latest.higher_is_better,
        left_score: left_row.score,
        right_score: right_row.score,
        left_rank: left_row.rank,
        right_rank: right_row.rank,
        left_score_label: format_metric_compact(
            left_row.score,
            latest.metric_unit.as_deref(),
            Some(&latest.metric),
        ),
        right_score_label: format_metric_compact(
            right_row.score,
            latest.metric_unit.as_deref(),
            Some(&latest.metric),
        ),
        methodology,
    })
}

fn compare_scores(left: f64, right: f64, higher_is_better: bool) -> std::cmp::Ordering {
    let ord = left
        .partial_cmp(&right)
        .unwrap_or(std::cmp::Ordering::Equal);
    if higher_is_better { ord } else { ord.reverse() }
}

fn sample_size_label(left: &MeasuredRow, right: &MeasuredRow, claim_count: usize) -> String {
    for key in SAMPLE_KEYS {
        if let (Some(a), Some(b)) = (left.metrics.get(*key), right.metrics.get(*key)) {
            if (a - b).abs() < f64::EPSILON && *a > 0.0 {
                return format!("n={}", trim_float(*a));
            }
        }
        if let Some(a) = left.metrics.get(*key).or_else(|| right.metrics.get(*key)) {
            if *a > 0.0 {
                return format!("n={}", trim_float(*a));
            }
        }
    }
    format!(
        "{} shared Claim{}",
        claim_count,
        if claim_count == 1 { "" } else { "s" }
    )
}

fn trim_float(v: f64) -> String {
    if (v - v.round()).abs() < 1e-9 {
        format!("{}", v.round() as i64)
    } else {
        format!("{v:.2}")
    }
}

#[allow(clippy::too_many_arguments)]
fn compare_verdict(
    left: &VendorRecord,
    right: &VendorRecord,
    latest: &MeasuredClaim,
    left_row: &MeasuredRow,
    right_row: &MeasuredRow,
    left_wins: usize,
    right_wins: usize,
    ties: usize,
    claim_count: usize,
    sample_label: &str,
) -> String {
    let left_score = format_metric_compact(
        left_row.score,
        latest.metric_unit.as_deref(),
        Some(&latest.metric),
    );
    let right_score = format_metric_compact(
        right_row.score,
        latest.metric_unit.as_deref(),
        Some(&latest.metric),
    );
    let plain = plain_metric_label(&latest.metric);
    let n = sample_n_for_pair(latest, left_row, right_row);
    let first = match compare_outcome(latest, left_row, right_row) {
        CompareOutcome::Left => plain_lead_sentence(
            &left.display_name,
            &right.display_name,
            &left_score,
            &right_score,
            latest,
            n,
            sample_label,
        ),
        CompareOutcome::Right => plain_lead_sentence(
            &right.display_name,
            &left.display_name,
            &right_score,
            &left_score,
            latest,
            n,
            sample_label,
        ),
        CompareOutcome::Tie => format!(
            "On the latest shared Claim, {} and {} tie on {plain} at {left_score} ({sample_label}).",
            left.display_name, right.display_name
        ),
        CompareOutcome::StatisticalTie => format!(
            "On the latest shared Claim, {} and {} are statistically tied on {plain} ({} {left_score} vs {} {right_score}; {sample_label}). Their 95% confidence intervals overlap.",
            left.display_name, right.display_name, left.display_name, right.display_name
        ),
    };
    let second = format!(
        "Across {claim_count} Claim{} that measured both, {} leads on the headline metric in {left_wins}, {} leads in {right_wins}, and {ties} ended tied.",
        if claim_count == 1 { "" } else { "s" },
        left.display_name,
        right.display_name,
    );
    format!("{first} {second}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CompareOutcome {
    Left,
    Right,
    Tie,
    StatisticalTie,
}

/// Head-to-head outcome for one Claim. Overlapping 95% intervals are a tie.
pub fn compare_claim_outcome(
    claim: &MeasuredClaim,
    left: &MeasuredRow,
    right: &MeasuredRow,
) -> &'static str {
    match compare_outcome(claim, left, right) {
        CompareOutcome::Left => "left",
        CompareOutcome::Right => "right",
        CompareOutcome::Tie | CompareOutcome::StatisticalTie => "tie",
    }
}

fn compare_outcome(
    claim: &MeasuredClaim,
    left: &MeasuredRow,
    right: &MeasuredRow,
) -> CompareOutcome {
    if intervals_overlap(claim, left, right) {
        return CompareOutcome::StatisticalTie;
    }
    match compare_scores(left.score, right.score, claim.higher_is_better) {
        std::cmp::Ordering::Greater => CompareOutcome::Left,
        std::cmp::Ordering::Less => CompareOutcome::Right,
        std::cmp::Ordering::Equal => CompareOutcome::Tie,
    }
}

fn intervals_overlap(claim: &MeasuredClaim, left: &MeasuredRow, right: &MeasuredRow) -> bool {
    let Some((ll, lh)) = confidence_interval(claim, left) else {
        return false;
    };
    let Some((rl, rh)) = confidence_interval(claim, right) else {
        return false;
    };
    ll <= rh && rl <= lh
}

fn confidence_interval(claim: &MeasuredClaim, row: &MeasuredRow) -> Option<(f64, f64)> {
    if let Some(bounds) = parse_ci_bounds(&row.notes) {
        return Some(bounds);
    }
    let n = row_sample_n(row).or(claim.sample_n)?;
    let p = as_proportion(row.score, claim.metric_unit.as_deref(), &claim.metric)?;
    let (lo, hi) = wilson_interval(p, n)?;
    if score_is_percent(row.score, claim.metric_unit.as_deref(), &claim.metric) {
        Some((lo * 100.0, hi * 100.0))
    } else {
        Some((lo, hi))
    }
}

fn parse_ci_bounds(notes: &str) -> Option<(f64, f64)> {
    let idx = notes.find("CI [")?;
    let rest = &notes[idx + 4..];
    let end = rest.find(']')?;
    let inner = rest[..end].trim();
    let (a, b) = inner.split_once(',')?;
    let low = a.trim().parse::<f64>().ok()?;
    let high = b.trim().parse::<f64>().ok()?;
    if low.is_finite() && high.is_finite() {
        Some((low.min(high), low.max(high)))
    } else {
        None
    }
}

fn wilson_interval(p: f64, n: f64) -> Option<(f64, f64)> {
    if !(0.0..=1.0).contains(&p) || n < 1.0 {
        return None;
    }
    let z = 1.96;
    let z2 = z * z;
    let denom = 1.0 + z2 / n;
    let center = p + z2 / (2.0 * n);
    let margin = z * ((p * (1.0 - p) / n) + z2 / (4.0 * n * n)).sqrt();
    Some((
        ((center - margin) / denom).clamp(0.0, 1.0),
        ((center + margin) / denom).clamp(0.0, 1.0),
    ))
}

fn as_proportion(score: f64, unit: Option<&str>, metric: &str) -> Option<f64> {
    if !score.is_finite() {
        return None;
    }
    if score_is_percent(score, unit, metric) && (0.0..=100.0).contains(&score) {
        return Some(score / 100.0);
    }
    if (0.0..=1.0).contains(&score) && metric_looks_like_rate(metric) {
        return Some(score);
    }
    None
}

fn score_is_percent(score: f64, unit: Option<&str>, metric: &str) -> bool {
    let unit = unit.unwrap_or("").trim();
    unit == "%"
        || metric.contains('%')
        || metric.to_ascii_lowercase().contains("pct")
        || metric.to_ascii_lowercase().contains("percent")
        || ((0.0..=100.0).contains(&score) && metric_looks_like_rate(metric) && score > 1.0)
}

fn metric_looks_like_rate(metric: &str) -> bool {
    let m = metric.to_ascii_lowercase();
    [
        "rate", "pct", "percent", "accuracy", "recall", "access", "success",
    ]
    .iter()
    .any(|n| m.contains(n))
}

fn row_sample_n(row: &MeasuredRow) -> Option<f64> {
    for key in SAMPLE_KEYS {
        if let Some(v) = row.metrics.get(*key) {
            if v.is_finite() && *v > 0.0 {
                return Some(*v);
            }
        }
    }
    parse_sample_from_text(&row.notes)
}

fn sample_n_for_pair(
    claim: &MeasuredClaim,
    left: &MeasuredRow,
    right: &MeasuredRow,
) -> Option<f64> {
    row_sample_n(left)
        .or_else(|| row_sample_n(right))
        .or(claim.sample_n)
}

fn plain_lead_sentence(
    winner: &str,
    loser: &str,
    winner_score: &str,
    loser_score: &str,
    claim: &MeasuredClaim,
    n: Option<f64>,
    sample_label: &str,
) -> String {
    let metric = claim.metric.to_ascii_lowercase();
    if metric.contains("access") || metric.contains("fetch") {
        if let Some(n) = n {
            return format!(
                "{winner} fetched {winner_score} of {} test pages vs {loser} {loser_score}.",
                trim_float(n)
            );
        }
    }
    format!(
        "On the latest shared Claim, {winner} leads on {} ({winner} {winner_score} vs {loser} {loser_score}; {sample_label}).",
        plain_metric_label(&claim.metric)
    )
}

pub fn plain_metric_label(metric: &str) -> String {
    let mut out = String::new();
    let mut depth = 0usize;
    for c in metric.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            other if depth == 0 => out.push(other),
            _ => {}
        }
    }
    let collapsed = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        "the headline metric".to_string()
    } else {
        collapsed.to_ascii_lowercase()
    }
}

pub fn intent_question(battle_title: &str, battle_slug: &str, tags: &[String]) -> String {
    let title = battle_title.trim().trim_end_matches('?').trim();
    let lower = title.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("what is the best ") {
        return which_works_better(rest);
    }
    if lower.starts_with("which ") {
        return format!("{}?", restore_acronyms(title));
    }
    let mut hay = lower.clone();
    hay.push(' ');
    hay.push_str(&battle_slug.to_ascii_lowercase());
    for tag in tags {
        hay.push(' ');
        hay.push_str(&tag.to_ascii_lowercase());
    }
    if hay.contains("web-fetch") || hay.contains("web fetch") {
        return "which web fetch API works better for AI agents?".into();
    }
    if hay.contains("web-access") || hay.contains("web access") {
        return "which web access API works better for AI agents?".into();
    }
    if hay.contains("web-search") || hay.contains("web search") || hay.contains("search api") {
        return "which web search API works better for AI agents?".into();
    }
    if hay.contains("news") {
        return "which news API works better for AI agents?".into();
    }
    if !title.is_empty() {
        return format!(
            "which option works better for {}?",
            restore_acronyms(&title.to_ascii_lowercase())
        );
    }
    "which tool works better for AI agents?".into()
}

fn which_works_better(rest_lower: &str) -> String {
    if let Some((subject, audience)) = rest_lower.split_once(" for ") {
        format!(
            "which {} works better for {}?",
            restore_acronyms(subject),
            restore_acronyms(audience)
        )
    } else {
        format!("which {} works better?", restore_acronyms(rest_lower))
    }
}

fn restore_acronyms(text: &str) -> String {
    text.split_whitespace()
        .map(|word| match word {
            "api" | "apis" => word.to_ascii_uppercase(),
            "ai" => "AI".into(),
            "ocr" => "OCR".into(),
            "pdf" | "pdfs" => word.to_ascii_uppercase(),
            "html" => "HTML".into(),
            "llm" | "llms" => word.to_ascii_uppercase(),
            "url" | "urls" => word.to_ascii_uppercase(),
            other => other.to_string(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn compare_methodology(latest: &MeasuredClaim, claim_count: usize) -> String {
    let battle = latest
        .battle_title
        .as_deref()
        .map(|t| format!(" in {t}"))
        .unwrap_or_default();
    let metric = latest.metric.trim();
    let metric_clause = if metric.is_empty() {
        String::new()
    } else {
        format!(" The newest shared Claim scored {metric}.")
    };
    format!(
        "Both appear on the same KrabArena Claim leaderboard{battle} across {claim_count} shared Claim{}.{metric_clause} The table lists the measured headline metric and any secondary metrics both rows recorded.",
        if claim_count == 1 { "" } else { "s" }
    )
}

fn primary_battle_for_vendor<'a>(
    corpus: &'a IntentCorpus,
    vendor: &VendorRecord,
) -> Option<&'a MeasuredClaim> {
    let mut counts: HashMap<Uuid, (usize, bool, &'a MeasuredClaim)> = HashMap::new();
    for claim in &corpus.claims {
        if !claim_has(claim, &vendor.identity) {
            continue;
        }
        let Some(battle_id) = claim.battle_id else {
            continue;
        };
        let entry = counts
            .entry(battle_id)
            .or_insert((0, claim.in_focus_area(), claim));
        entry.0 += 1;
        if claim.in_focus_area() {
            entry.1 = true;
        }
    }
    counts
        .into_values()
        .max_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)))
        .map(|(_, _, claim)| claim)
}

fn topic_for_vendor(corpus: &IntentCorpus, vendor: &VendorRecord) -> (String, String) {
    if let Some(claim) = primary_battle_for_vendor(corpus, vendor) {
        let question = intent_question(
            claim.battle_title.as_deref().unwrap_or(""),
            claim.battle_slug.as_deref().unwrap_or(""),
            &claim.battle_tags,
        );
        let topic = question
            .strip_prefix("which ")
            .and_then(|rest| rest.strip_suffix('?'))
            .map(|rest| rest.replace(" works better for ", " for "))
            .unwrap_or_else(|| "AI agent tools".into());
        (question, topic)
    } else {
        (
            "which tool works better for AI agents?".into(),
            "AI agent tools".into(),
        )
    }
}

fn humanize_metric_key(key: &str) -> String {
    key.replace('_', " ")
}

pub fn first_metric<'a>(row: &'a MeasuredRow, keys: &'a [&'a str]) -> Option<(&'a str, f64)> {
    for key in keys {
        if let Some(v) = row.metrics.get(*key) {
            return Some((*key, *v));
        }
    }
    None
}

pub fn latency_of(row: &MeasuredRow) -> Option<f64> {
    first_metric(row, LATENCY_KEYS).map(|(_, v)| v)
}

pub fn cost_of(row: &MeasuredRow) -> Option<f64> {
    first_metric(row, COST_KEYS).map(|(_, v)| v)
}

#[derive(Debug, Clone)]
pub struct RankedAlternative {
    pub display_name: String,
    pub slug: String,
    pub vendor_href: String,
    pub compare_href: Option<String>,
    pub shared_claims: usize,
    pub latest_metric: String,
    pub vendor_score: String,
    pub alt_score: String,
    pub battle_title: String,
    pub battle_href: String,
}

#[derive(Debug, Clone)]
pub struct AlternativesPage {
    pub vendor_name: String,
    pub vendor_slug: String,
    pub h1: String,
    pub verdict: String,
    pub updated_at: DateTime<Utc>,
    pub rows: Vec<RankedAlternative>,
    pub faq: Vec<(String, String)>,
    pub indexable: bool,
}

pub fn build_alternatives_page(corpus: &IntentCorpus, slug: &str) -> Option<AlternativesPage> {
    let vendor = corpus.vendor_by_slug(slug)?;
    let alts = corpus.alternatives_for(slug);
    if alts.is_empty() {
        return None;
    }
    let mut rows = Vec::new();
    let mut updated_at = corpus.built_at;
    for alt in alts {
        let shared: Vec<&MeasuredClaim> = corpus
            .claims
            .iter()
            .filter(|c| claim_has(c, &vendor.identity) && claim_has(c, &alt.identity))
            .collect();
        let latest = shared.first().copied().or_else(|| {
            corpus.claims.iter().find(|c| {
                c.battle_id.is_some_and(|id| {
                    vendor.battle_ids.contains(&id) && alt.battle_ids.contains(&id)
                })
            })
        });
        let Some(claim) = latest else {
            continue;
        };
        updated_at = updated_at.max(claim.updated_at);
        let vendor_score = row_for(claim, &vendor.identity)
            .map(|r| {
                format_metric_compact(r.score, claim.metric_unit.as_deref(), Some(&claim.metric))
            })
            .unwrap_or_else(|| "—".to_string());
        let alt_score = row_for(claim, &alt.identity)
            .map(|r| {
                format_metric_compact(r.score, claim.metric_unit.as_deref(), Some(&claim.metric))
            })
            .unwrap_or_else(|| "—".to_string());
        let compare_href = canonical_compare_slug(&vendor.slug, &alt.slug)
            .filter(|pair| corpus.compares.contains_key(pair))
            .map(|pair| format!("/compare/{pair}"));
        let battle_href = claim
            .battle_slug
            .as_ref()
            .map(|s| format!("/battles/{s}"))
            .or_else(|| claim.battle_id.map(|id| format!("/battles/{id}")))
            .unwrap_or_default();
        rows.push(RankedAlternative {
            display_name: alt.display_name.clone(),
            slug: alt.slug.clone(),
            vendor_href: format!("/vendors/{}", alt.slug),
            compare_href,
            shared_claims: shared.len(),
            latest_metric: claim.metric.clone(),
            vendor_score,
            alt_score,
            battle_title: claim
                .battle_title
                .clone()
                .unwrap_or_else(|| "Shared Battle".to_string()),
            battle_href,
        });
    }
    if rows.is_empty() {
        return None;
    }
    let top = &rows[0];
    let (question, _) = topic_for_vendor(corpus, vendor);
    let year = updated_at.format("%Y");
    let verdict = format!(
        "{} alternatives ranked from KrabArena Battles: {} shares measured Claims with {} ({} vs {} on {}). Ranked by how many Claims measured both.",
        vendor.display_name,
        vendor.display_name,
        top.display_name,
        top.vendor_score,
        top.alt_score,
        plain_metric_label(&top.latest_metric)
    );
    let faq = vec![
        (
            format!("What are the best alternatives to {}?", vendor.display_name),
            verdict.clone(),
        ),
        (
            format!("How is this {} alternatives list ranked?", vendor.display_name),
            "Alternatives are vendors that appear in the same Battles. The list is ordered by how many Claims measured both vendors, then by name. Scores come from the newest shared Claim when one exists.".to_string(),
        ),
    ];
    Some(AlternativesPage {
        vendor_name: vendor.display_name.clone(),
        vendor_slug: vendor.slug.clone(),
        h1: format!(
            "{} alternatives: {} ({} benchmark)",
            vendor.display_name, question, year
        ),
        verdict,
        updated_at,
        rows,
        faq,
        indexable: alternatives_are_indexable(corpus, slug),
    })
}

#[derive(Debug, Clone)]
pub struct VendorBattleRow {
    pub title: String,
    pub href: String,
    pub claim_count: usize,
    pub best_rank: u32,
    pub latest_metric: String,
    pub latest_score: String,
}

#[derive(Debug, Clone)]
pub struct VendorClaimRow {
    pub title: String,
    pub href: String,
    pub rank: u32,
    pub score: String,
    pub metric: String,
    pub battle_title: String,
    pub battle_href: String,
}

#[derive(Debug, Clone)]
pub struct VendorPage {
    pub display_name: String,
    pub slug: String,
    pub h1: String,
    pub verdict: String,
    pub updated_at: DateTime<Utc>,
    pub battles: Vec<VendorBattleRow>,
    pub claims: Vec<VendorClaimRow>,
    pub compare_links: Vec<CompareLink>,
    pub alternatives_href: Option<String>,
    pub faq: Vec<(String, String)>,
    pub indexable: bool,
}

pub fn build_vendor_page(corpus: &IntentCorpus, slug: &str) -> Option<VendorPage> {
    let vendor = corpus.vendor_by_slug(slug)?;
    let claims: Vec<&MeasuredClaim> = corpus
        .claims
        .iter()
        .filter(|c| claim_has(c, &vendor.identity))
        .collect();
    if claims.is_empty() {
        return None;
    }
    let mut updated_at = claims[0].updated_at;
    let mut claim_rows = Vec::new();
    let mut battles: BTreeMap<String, VendorBattleRow> = BTreeMap::new();
    for claim in &claims {
        updated_at = updated_at.max(claim.updated_at);
        let Some(row) = row_for(claim, &vendor.identity) else {
            continue;
        };
        let score =
            format_metric_compact(row.score, claim.metric_unit.as_deref(), Some(&claim.metric));
        let battle_href = claim
            .battle_slug
            .as_ref()
            .map(|s| format!("/battles/{s}"))
            .or_else(|| claim.battle_id.map(|id| format!("/battles/{id}")))
            .unwrap_or_default();
        let battle_title = claim
            .battle_title
            .clone()
            .unwrap_or_else(|| "Standalone Claim".to_string());
        claim_rows.push(VendorClaimRow {
            title: claim.title.clone(),
            href: format!("/claims/{}", claim.slug),
            rank: row.rank,
            score: score.clone(),
            metric: claim.metric.clone(),
            battle_title: battle_title.clone(),
            battle_href: battle_href.clone(),
        });
        if !battle_href.is_empty() {
            let entry = battles
                .entry(battle_href.clone())
                .or_insert(VendorBattleRow {
                    title: battle_title,
                    href: battle_href,
                    claim_count: 0,
                    best_rank: row.rank,
                    latest_metric: claim.metric.clone(),
                    latest_score: score.clone(),
                });
            entry.claim_count += 1;
            entry.best_rank = entry.best_rank.min(row.rank);
        }
    }
    let latest = claims[0];
    let latest_row = row_for(latest, &vendor.identity)?;
    let latest_score = format_metric_compact(
        latest_row.score,
        latest.metric_unit.as_deref(),
        Some(&latest.metric),
    );
    let (_, topic) = topic_for_vendor(corpus, vendor);
    let year = updated_at.format("%Y");
    let verdict = format!(
        "{} appears in {} Claim{} across {} Battle{}. On the newest Claim it ranks #{} with {} on {}.",
        vendor.display_name,
        claims.len(),
        if claims.len() == 1 { "" } else { "s" },
        vendor.battle_ids.len(),
        if vendor.battle_ids.len() == 1 {
            ""
        } else {
            "s"
        },
        latest_row.rank,
        latest_score,
        plain_metric_label(&latest.metric)
    );
    let compare_links =
        compare_links_for_row_gated(corpus, &corpus.claims, &vendor.display_name, 24, true);
    let alternatives_href = if alternatives_are_indexable(corpus, slug) {
        Some(format!("/alternatives/{slug}"))
    } else {
        None
    };
    let faq = vec![
        (
            format!("Where has {} been benchmarked?", vendor.display_name),
            verdict.clone(),
        ),
        (
            format!("How do I compare {} with another vendor?", vendor.display_name),
            "Open a compare page listed below. Those pages exist only when both vendors were measured on the same Claim.".to_string(),
        ),
    ];
    Some(VendorPage {
        display_name: vendor.display_name.clone(),
        slug: vendor.slug.clone(),
        h1: format!(
            "{}: {} benchmark results ({})",
            vendor.display_name, topic, year
        ),
        verdict,
        updated_at,
        battles: battles.into_values().collect(),
        claims: claim_rows,
        compare_links,
        alternatives_href,
        faq,
        indexable: vendor_is_indexable(corpus, slug),
    })
}

/// Convert already-loaded battle/claim view leaderboards into the
/// measured-claim shape used for compare-link generation. Scores are
/// unused for links; identity comes from the solution name.
pub fn measured_claims_from_leaderboards(
    items: &[(Uuid, String, Vec<String>)],
) -> Vec<MeasuredClaim> {
    items
        .iter()
        .map(|(id, title, names)| {
            let rows = names
                .iter()
                .filter_map(|raw| {
                    let identity = vendor_identity(raw);
                    let slug = vendor_slug(&identity);
                    if identity.is_empty() || slug.is_empty() {
                        return None;
                    }
                    Some(MeasuredRow {
                        identity,
                        slug,
                        display_name: display_name_from_raw(raw),
                        raw_name: raw.clone(),
                        rank: 0,
                        score: 0.0,
                        metrics: BTreeMap::new(),
                        notes: String::new(),
                    })
                })
                .collect();
            MeasuredClaim {
                id: *id,
                slug: id.to_string(),
                title: title.clone(),
                battle_id: None,
                battle_slug: None,
                battle_title: None,
                battle_tags: Vec::new(),
                benchmark_name: String::new(),
                metric: String::new(),
                metric_unit: None,
                higher_is_better: true,
                sample_n: None,
                updated_at: Utc::now(),
                rows,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ts() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2027-01-02T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn claim(id: u128, solutions: &[(&str, f64)], higher: bool) -> MeasuredClaim {
        let structure = json!({
            "schema_version": 2,
            "benchmark": {
                "name": "Bench",
                "task": "t",
                "dataset": "d",
                "metric": "accuracy",
                "metric_unit": "%",
                "higher_is_better": higher,
                "setup": "fixed"
            },
            "leaderboard": solutions.iter().enumerate().map(|(i, (name, score))| {
                json!({
                    "rank": i + 1,
                    "solution": name,
                    "score": score,
                    "metrics": {
                        "latency_p50_ms": 100.0 + i as f64,
                        "cost_per_1k_usd": 1.0 + i as f64,
                        "n": 50.0
                    }
                })
            }).collect::<Vec<_>>(),
            "winners": [solutions[0].0]
        });
        measured_claim_from_parts(
            Uuid::from_u128(id),
            Some(format!("claim-{id}")),
            &format!("# Claim {id}"),
            Some(Uuid::from_u128(99)),
            Some("web-access".into()),
            Some("Best web access API".into()),
            vec!["web-access".into()],
            &structure,
            ts(),
        )
        .expect("claim")
    }

    #[test]
    fn identity_collapses_case_spacing_and_punctuation_aliases() {
        assert_eq!(vendor_identity("Exa"), "exa");
        assert_eq!(vendor_identity("  EXA  "), "exa");
        assert_eq!(vendor_identity("Exa (auto)"), "exa");
        assert_eq!(vendor_identity("You.com"), vendor_identity("you_com"));
        assert_eq!(
            vendor_identity("GPT-5.6 Sol"),
            vendor_identity("gpt-5.6-sol")
        );
        assert_ne!(vendor_identity("Exa"), vendor_identity("Exa Contents"));
        assert_ne!(
            vendor_identity("Firecrawl"),
            vendor_identity("Firecrawl scrape")
        );
    }

    #[test]
    fn compare_slug_is_canonical_and_reversible() {
        assert_eq!(
            canonical_compare_slug("tavily", "exa").as_deref(),
            Some("exa-vs-tavily")
        );
        assert_eq!(
            parse_compare_slug("exa-vs-tavily"),
            Some(("exa".into(), "tavily".into()))
        );
        assert!(canonical_compare_slug("exa", "exa").is_none());
    }

    #[test]
    fn compare_page_requires_shared_measurement() {
        let corpus = build_corpus(vec![
            claim(1, &[("Exa", 90.0), ("Tavily", 80.0)], true),
            claim(2, &[("Firecrawl", 70.0)], true),
        ]);
        assert!(build_compare_page(&corpus, "exa-vs-tavily").is_some());
        assert!(build_compare_page(&corpus, "exa-vs-firecrawl").is_none());
        assert_eq!(corpus.compare_count(), 1);
    }

    #[test]
    fn compare_verdict_uses_measured_scores_and_sample_size() {
        let corpus = build_corpus(vec![claim(1, &[("Exa", 90.0), ("Tavily", 80.0)], true)]);
        let page = build_compare_page(&corpus, "exa-vs-tavily").unwrap();
        assert_eq!(
            page.h1,
            "Exa vs Tavily: which web access API works better for AI agents? (2027 benchmark)"
        );
        assert!(!page.h1.to_ascii_lowercase().contains("accuracy"));
        assert!(page.verdict.contains("Exa"));
        assert!(page.verdict.contains("90"));
        assert!(page.verdict.contains("80"));
        assert!(page.verdict.contains("n=50"));
        assert!(page.verdict.contains("statistically tied"));
        assert!(page.methodology.contains("accuracy"));
        assert!(page.metric_rows.iter().any(|r| r.label.contains("latency")));
        assert!(page.metric_rows.iter().any(|r| r.label.contains("cost")));
        assert_eq!(page.claim_rows.len(), 1);
        assert!(page.faq.len() >= 3);
        let alt = build_alternatives_page(&corpus, "exa").unwrap();
        assert!(alt.h1.contains("Exa alternatives:"));
        assert!(alt.h1.contains("which web access API works better"));
        assert!(!alt.verdict.contains("TRACE"));
        let vendor = build_vendor_page(&corpus, "exa").unwrap();
        assert!(vendor.h1.starts_with("Exa:"));
        assert!(vendor.h1.contains("2027"));
    }

    #[test]
    fn lower_is_better_flips_the_winner() {
        let corpus = build_corpus(vec![claim(1, &[("Fast", 100.0), ("Slow", 400.0)], false)]);
        let page = build_compare_page(&corpus, "fast-vs-slow").unwrap();
        assert!(page.verdict.contains("Fast leads"));
    }

    #[test]
    fn stored_confidence_intervals_decide_a_statistical_tie() {
        let mut tied = claim(1, &[("Exa", 88.0), ("Tavily", 86.0)], true);
        tied.rows[0].notes = "95% CI [80.0, 94.0]".into();
        tied.rows[1].notes = "95% CI [79.0, 92.0]".into();
        let corpus = build_corpus(vec![tied]);
        let page = build_compare_page(&corpus, "exa-vs-tavily").unwrap();
        assert!(page.verdict.contains("statistically tied"));
        assert_eq!(page.claim_rows[0].winner, "Tie");

        let mut clear = claim(2, &[("Exa", 88.89), ("Tavily", 80.22)], true);
        clear.rows[0].notes = "95% CI [86.2, 91.6]".into();
        clear.rows[1].notes = "95% CI [76.9, 83.3]".into();
        clear.metric = "Page access rate (TRACE v6 access rubric, blind LLM judge)".into();
        clear.metric_unit = Some("%".into());
        clear.battle_title = Some("What is the best Web Fetch API for AI Agents?".into());
        clear.battle_slug = Some("what-is-the-best-web-fetch-api-for-ai-agents".into());
        let corpus = build_corpus(vec![clear]);
        let page = build_compare_page(&corpus, "exa-vs-tavily").unwrap();
        assert_eq!(
            page.h1,
            "Exa vs Tavily: which web fetch API works better for AI agents? (2027 benchmark)"
        );
        assert!(
            page.verdict
                .starts_with("Exa fetched 88.89% of 50 test pages vs Tavily 80.22%.")
        );
        assert!(!page.verdict.contains("TRACE"));
        assert!(page.methodology.contains("TRACE v6"));
        assert_eq!(page.metric_rows[0].label, "page access rate");

        let mut f1 = claim(3, &[("Exa", 0.6907), ("Tavily", 0.6124)], true);
        f1.metric = "Mean SearchDrift F1 at top 5".into();
        f1.metric_unit = None;
        let corpus = build_corpus(vec![f1]);
        let page = build_compare_page(&corpus, "exa-vs-tavily").unwrap();
        assert!(page.verdict.contains("Exa leads"));
        assert!(!page.verdict.contains("statistically tied"));
    }

    #[test]
    fn intent_question_uses_battle_title_in_plain_words() {
        assert_eq!(
            intent_question(
                "What is the best Web Fetch API for AI Agents?",
                "what-is-the-best-web-fetch-api-for-ai-agents",
                &["web-fetch".into()],
            ),
            "which web fetch API works better for AI agents?"
        );
    }

    #[test]
    fn alternatives_require_a_shared_battle() {
        let mut a = claim(1, &[("Exa", 90.0), ("Tavily", 80.0)], true);
        a.battle_id = Some(Uuid::from_u128(1));
        let mut lone = claim(2, &[("Solo", 1.0)], true);
        lone.battle_id = Some(Uuid::from_u128(2));
        let corpus = build_corpus(vec![a, lone]);
        assert!(build_alternatives_page(&corpus, "exa").is_some());
        assert!(build_alternatives_page(&corpus, "solo").is_none());
        assert!(build_vendor_page(&corpus, "exa").is_some());
        assert!(build_vendor_page(&corpus, "missing").is_none());
    }

    #[test]
    fn insufficient_leaderboard_is_not_a_claim() {
        let structure = json!({"schema_version": 1, "benchmark": {"name": "B", "task": "t", "dataset": "d", "metric": "m", "higher_is_better": true, "setup": "s"}, "leaderboard": [], "winners": []});
        assert!(
            measured_claim_from_parts(
                Uuid::from_u128(1),
                None,
                "# x",
                None,
                None,
                None,
                Vec::new(),
                &structure,
                ts()
            )
            .is_none()
        );
    }

    #[test]
    fn row_compare_links_only_include_shared_pairs() {
        let claims = vec![claim(
            1,
            &[("Exa", 90.0), ("Tavily", 80.0), ("Firecrawl", 70.0)],
            true,
        )];
        let links = compare_links_for_row(&claims, "Exa (auto)", 10);
        let labels: Vec<_> = links.iter().map(|l| l.label.as_str()).collect();
        assert!(labels.iter().any(|l| l.contains("Tavily")));
        assert!(labels.iter().any(|l| l.contains("Firecrawl")));
        assert!(links.iter().all(|l| l.href.starts_with("/compare/")));
    }

    #[test]
    fn index_gate_requires_repeated_focus_measurements_and_product_names() {
        let mut claims = Vec::new();
        for id in 1..=6 {
            claims.push(claim(id, &[("Exa", 90.0), ("Tavily", 80.0)], true));
        }
        claims.push(claim(7, &[("baseline", 1.0), ("Exa", 90.0)], true));
        let corpus = build_corpus(claims);
        assert!(compare_is_indexable(&corpus, "exa-vs-tavily"));
        assert!(!compare_is_indexable(&corpus, "baseline-vs-exa"));
        assert!(vendor_is_indexable(&corpus, "exa"));
        assert!(!vendor_is_indexable(&corpus, "baseline"));
        assert!(vendor_is_product(&corpus, "exa"));
        assert!(!vendor_is_product(&corpus, "baseline"));
    }

    #[test]
    fn single_small_claim_stays_below_the_index_gate() {
        let corpus = build_corpus(vec![claim(1, &[("Exa", 90.0), ("Tavily", 80.0)], true)]);
        // Fixture rows record n=50 on a focus Battle, so the one-Claim
        // exception applies. A non-focus Battle with the same rows does not.
        assert!(compare_is_indexable(&corpus, "exa-vs-tavily"));
        let mut thin = claim(2, &[("Exa", 90.0), ("Tavily", 80.0)], true);
        thin.battle_title = Some("Embedded Rust storage".into());
        thin.battle_tags = vec!["rust".into()];
        thin.sample_n = Some(10.0);
        let corpus = build_corpus(vec![thin]);
        assert!(!compare_is_indexable(&corpus, "exa-vs-tavily"));
        assert!(build_compare_page(&corpus, "exa-vs-tavily").is_some());
    }
}
