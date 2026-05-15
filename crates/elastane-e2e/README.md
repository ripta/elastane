# elastane-e2e

Binary-level end-to-end tests for the `elastane` CLI. Each test stands up a
hermetic project under a tempdir-backed `HOME`, invokes the real binary via
[`assert_cmd`], and asserts on observable CLI output and filesystem state.

## Running the suite

The suite is run via `cargo-nextest` for per-test process isolation:

```sh
make install-nextest   # one-time, uses `cargo install --locked cargo-nextest`
make test-e2e          # cargo nextest run -p elastane-e2e
```

`cargo test -p elastane-e2e` is a valid fallback for developers who have not
installed nextest locally.

The harness builds `elastane-cli` with the `test-fakes` cargo feature into a
dedicated artifact path so other workspace builds cannot overwrite it with a
non-fake binary. The first run therefore takes longer than subsequent runs.

## Updating snapshots with `cargo insta review`

Snapshots live under `tests/snapshots/`. When a test asserts a JSON or text
shape and the output drifts, `insta` writes a `.snap.new` file and the test
fails. To inspect and accept changes:

```sh
cargo install cargo-insta   # one-time
cargo insta review          # interactive: accept, reject, or skip per snapshot
```

Commit the resulting `.snap` files alongside the test or production change
that motivated them.

The canonical redaction set lives in `redact_e2e()` in `src/lib.rs` (path
filters keyed off the project's actual `home`/`db_dir`, ISO-8601 timestamps,
and RFC-4122 UUIDs). Per-journey redactions chain on top via
`Settings::add_filter` before binding the settings with `.bind(|| { ... })`.
Add provably-unstable fields to the shared set rather than duplicating
filters across journeys.

## Scope guard

> An e2e test proves cross-crate wiring — that the CLI correctly invokes and
> composes multiple crates' APIs to accomplish a user-facing journey. Tests
> MUST NOT assert on content that depends on subsystem internals: numeric
> similarity scores, rank order of results, fusion weights, or
> extraction-content shape. If a test would still pass with any single
> subsystem (embedding, extraction, layer storage, timeline, sync) replaced
> by a trivial stub, the test belongs in that subsystem's integration tests,
> not here.

The `--json` shapes asserted by these tests are test-oriented and may change
between releases. Operators should not script against them until a future
graduation ADR.
