# Vendored gitleaks ruleset

`gitleaks.toml` is a verbatim copy of `config/gitleaks.toml` from the
[gitleaks](https://github.com/gitleaks/gitleaks) repository at the tag
recorded in `metadata.toml`. It is embedded into the
`elastane-secret-scanner` binary at build time and validated by `build.rs`:

- `sha256` in `metadata.toml` must match the SHA-256 of `gitleaks.toml`
  exactly. Any byte-level drift fails the build loudly.
- Every rule's `regex` (and every nested `[[rules.allowlists]]` regex) is
  fed through `regex::Regex::new`. Any rule the Rust `regex` crate cannot
  compile fails the build with the rule id and the regex error.

## Refreshing the ruleset

1. Pick the new upstream tag, e.g. `v8.31.0`.
2. Download the file:
   ```
   curl -fsSL "https://raw.githubusercontent.com/gitleaks/gitleaks/<tag>/config/gitleaks.toml" \
     -o crates/elastane-secret-scanner/vendor/gitleaks.toml
   ```
3. Compute its SHA-256:
   ```
   shasum -a 256 crates/elastane-secret-scanner/vendor/gitleaks.toml | awk '{print $1}'
   ```
4. Look up the commit SHA the tag points at:
   ```
   gh api repos/gitleaks/gitleaks/git/refs/tags/<tag> --jq .object.sha
   ```
5. Update `metadata.toml` with the new `tag`, `commit_sha`, `vendor_date`,
   `source_url`, and `sha256`.
6. Run `cargo build -p elastane-secret-scanner`. If any new rule introduces
   a non-RE2 feature that the Rust `regex` crate rejects, the build will
   fail with the rule id; either fix the upstream rule or skip the bump.

## Why a vendored copy

Operators need to know precisely which detection patterns their binary
ships with (proposal Q4). Keeping the file in-tree at a pinned tag means
the answer is `git log vendor/`. Network-fetched configs at build time
were rejected: they break offline builds, depend on external availability,
and obscure the diff when patterns change.

## License

The gitleaks project is MIT-licensed; redistributing its rule definitions
is permitted with attribution. The upstream license is preserved in the
gitleaks repository at the tag recorded in `metadata.toml`.
