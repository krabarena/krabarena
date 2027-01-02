//! Optional benchmark source URLs on Claim publish.
//!
//! `structure.json` already requires a `benchmark` object (name, task,
//! metric, setup). The source URLs — repo, paper, dataset — stay
//! optional. Interactive publishes ask for any that are missing;
//! non-interactive publishes continue without them. Flags always win.

use std::io::{self, BufRead, IsTerminal, Write};
use std::path::Path;

use anyhow::{Context, Result};
use clap::ArgMatches;
use serde_json::Value;

pub fn is_claim_publish(path: &str) -> bool {
    path.ends_with("/claims") || path.ends_with("/edit")
}

/// Merge flags and, when stdin is a terminal, prompt for missing source
/// URLs. Returns updated structure bytes when the JSON changed.
pub fn prepare_structure(
    matches: &ArgMatches,
    structure_path: Option<&str>,
    bundle_structure: Option<Vec<u8>>,
) -> Result<Option<Vec<u8>>> {
    let (raw, path) = if let Some(path) = structure_path {
        (
            std::fs::read(path).with_context(|| format!("cannot read --structure '{path}'"))?,
            Some(path.to_string()),
        )
    } else if let Some(bytes) = bundle_structure {
        (bytes, None)
    } else {
        if missing_flags(matches) {
            eprintln!(
                "note: optional benchmark source URLs were not provided. \
                 Pass --benchmark-repo, --benchmark-paper, and --benchmark-dataset, \
                 or put repo_url / paper_url / dataset_url in structure.json."
            );
        }
        return Ok(None);
    };
    let mut value: Value =
        serde_json::from_slice(&raw).context("structure.json is not valid JSON")?;
    let changed = apply_flags_and_prompt(matches, &mut value)?;
    if !changed {
        return Ok(None);
    }
    let bytes = serde_json::to_vec_pretty(&value)?;
    if let Some(path) = path {
        if Path::new(&path).exists() {
            let _ = std::fs::write(path, &bytes);
        }
    }
    Ok(Some(bytes))
}

/// Read root `structure.json` from a claim bundle, if present.
pub fn structure_from_bundle(artifact: &str) -> Option<Vec<u8>> {
    let file = std::fs::File::open(artifact).ok()?;
    let gz = flate2::read::GzDecoder::new(file);
    let mut archive = tar::Archive::new(gz);
    for entry in archive.entries().ok()? {
        let mut entry = entry.ok()?;
        let path = entry.path().ok()?;
        let name = path.to_string_lossy();
        let name = name.strip_prefix("./").unwrap_or(&name);
        if name.eq_ignore_ascii_case("structure.json") {
            let mut buf = Vec::new();
            std::io::Read::read_to_end(&mut entry, &mut buf).ok()?;
            return Some(buf);
        }
    }
    None
}

fn apply_flags_and_prompt(matches: &ArgMatches, value: &mut Value) -> Result<bool> {
    let Some(obj) = value.as_object_mut() else {
        return Ok(false);
    };
    let benchmark = obj
        .entry("benchmark")
        .or_insert_with(|| Value::Object(Default::default()));
    let Some(bench) = benchmark.as_object_mut() else {
        return Ok(false);
    };

    let mut changed = false;
    changed |= set_from_flag(matches, "benchmark-name", bench, "name");
    changed |= set_from_flag(matches, "benchmark-repo", bench, "repo_url");
    changed |= set_from_flag(matches, "benchmark-paper", bench, "paper_url");
    changed |= set_from_flag(matches, "benchmark-dataset", bench, "dataset_url");

    let missing_sources = ["repo_url", "paper_url", "dataset_url"]
        .iter()
        .all(|key| blank(bench.get(*key)));
    if missing_sources && interactive() {
        eprintln!(
            "Optional: which public benchmark, dataset, repo, or paper is this Claim built on?"
        );
        eprintln!("Press Enter to skip any field. This does not block publish.");
        changed |= prompt_into(bench, "name", "Benchmark name")?;
        changed |= prompt_into(bench, "repo_url", "Repo URL")?;
        changed |= prompt_into(bench, "paper_url", "Paper URL")?;
        changed |= prompt_into(bench, "dataset_url", "Dataset URL")?;
    } else if missing_sources {
        eprintln!(
            "note: structure.json has no benchmark repo_url, paper_url, or dataset_url. \
             Publishing continues; pass the --benchmark-* flags to record them."
        );
    }
    Ok(changed)
}

fn set_from_flag(
    matches: &ArgMatches,
    flag: &str,
    bench: &mut serde_json::Map<String, Value>,
    key: &str,
) -> bool {
    let Some(value) = matches.try_get_one::<String>(flag).ok().flatten() else {
        return false;
    };
    let value = value.trim();
    if value.is_empty() {
        return false;
    }
    bench.insert(key.to_string(), Value::String(value.to_string()));
    true
}

fn prompt_into(bench: &mut serde_json::Map<String, Value>, key: &str, label: &str) -> Result<bool> {
    if !blank(bench.get(key)) {
        return Ok(false);
    }
    eprint!("{label}: ");
    let _ = io::stderr().flush();
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    let value = line.trim();
    if value.is_empty() {
        return Ok(false);
    }
    bench.insert(key.to_string(), Value::String(value.to_string()));
    Ok(true)
}

fn blank(value: Option<&Value>) -> bool {
    match value {
        Some(Value::String(s)) => s.trim().is_empty(),
        Some(Value::Null) | None => true,
        _ => false,
    }
}

fn missing_flags(matches: &ArgMatches) -> bool {
    ["benchmark-repo", "benchmark-paper", "benchmark-dataset"]
        .iter()
        .all(|flag| {
            matches
                .try_get_one::<String>(flag)
                .ok()
                .flatten()
                .map(|s| s.trim().is_empty())
                .unwrap_or(true)
        })
}

fn interactive() -> bool {
    io::stdin().is_terminal()
        && io::stderr().is_terminal()
        && std::env::var_os("KRAB_NONINTERACTIVE").is_none()
}
