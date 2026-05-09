//! Build-time validation of the vendored gitleaks ruleset.
//!
//! Three things happen here:
//!
//! 1. The SHA-256 of `vendor/gitleaks.toml` is verified against the
//!    `sha256` field of `vendor/metadata.toml`. Any drift fails the build.
//! 2. Every rule's `regex` is fed through `regex::Regex::new`. Any rule the
//!    Rust `regex` crate cannot compile fails the build with the rule id and
//!    the regex error, eliminating the catastrophic-backtracking class of
//!    failure by construction (the `regex` crate is RE2-style, guaranteed
//!    linear time). Nested `[[rules.allowlists]]` regexes are NOT validated
//!    here. They are not run at scan time.
//! 3. The vendor metadata is exposed to the crate's source via
//!    `cargo:rustc-env`, where `version.rs` reads it via `env!`.

use std::fs;
use std::path::PathBuf;

use serde::Deserialize;
use sha2::{Digest, Sha256};

#[derive(Debug, Deserialize)]
struct Metadata {
    tag: String,
    commit_sha: String,
    vendor_date: String,
    source_url: String,
    sha256: String,
}

#[derive(Debug, Deserialize)]
struct RawConfig {
    #[serde(default)]
    rules: Vec<RawRule>,
}

#[derive(Debug, Deserialize)]
struct RawRule {
    id: String,
    regex: Option<String>,
}

fn main() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let vendor_dir = manifest_dir.join("vendor");
    let toml_path = vendor_dir.join("gitleaks.toml");
    let metadata_path = vendor_dir.join("metadata.toml");

    println!("cargo:rerun-if-changed={}", toml_path.display());
    println!("cargo:rerun-if-changed={}", metadata_path.display());

    let metadata_str = fs::read_to_string(&metadata_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", metadata_path.display()));
    let metadata: Metadata =
        toml::from_str(&metadata_str).unwrap_or_else(|e| panic!("failed to parse {}: {e}", metadata_path.display()));

    let toml_bytes = fs::read(&toml_path).unwrap_or_else(|e| panic!("failed to read {}: {e}", toml_path.display()));

    // SHA-256 integrity check.
    let actual_sha = hex_lower(&Sha256::digest(&toml_bytes));
    let expected_sha = metadata.sha256.to_ascii_lowercase();
    if actual_sha != expected_sha {
        panic!(
            "vendored ruleset SHA mismatch:\n  file:     {}\n  expected: {}\n  actual:   {}\n\
             update `vendor/metadata.toml` to match the file, or restore the file to match the SHA.",
            toml_path.display(),
            expected_sha,
            actual_sha,
        );
    }

    // Regex compile check on every pattern that ships in the binary.
    let toml_str = std::str::from_utf8(&toml_bytes).unwrap_or_else(|e| panic!("vendored ruleset is not UTF-8: {e}"));
    let config: RawConfig =
        toml::from_str(toml_str).unwrap_or_else(|e| panic!("failed to parse {}: {e}", toml_path.display()));

    // The default regex NFA size limit (10 MiB) is too small for some
    // gitleaks rules (notably `generic-api-key`). Match the runtime limit
    // in `rules.rs` so the build-time check exercises the same compiler
    // configuration as the runtime parser.
    const REGEX_SIZE_LIMIT: usize = 64 * 1024 * 1024;
    for rule in &config.rules {
        if let Some(pattern) = &rule.regex {
            regex::RegexBuilder::new(pattern)
                .size_limit(REGEX_SIZE_LIMIT)
                .build()
                .unwrap_or_else(|e| {
                    panic!("rule `{}` failed to compile: {e}", rule.id);
                });
        }
    }

    // Surface vendor metadata to the source via env!.
    println!("cargo:rustc-env=ELASTANE_GITLEAKS_TAG={}", metadata.tag);
    println!("cargo:rustc-env=ELASTANE_GITLEAKS_COMMIT_SHA={}", metadata.commit_sha);
    println!("cargo:rustc-env=ELASTANE_GITLEAKS_VENDOR_DATE={}", metadata.vendor_date);
    println!("cargo:rustc-env=ELASTANE_GITLEAKS_SOURCE_URL={}", metadata.source_url);
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}
