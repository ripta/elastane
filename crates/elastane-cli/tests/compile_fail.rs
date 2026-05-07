//! Compile-time contract tests.
//!
//! Each `tests/ui/*.rs` snippet must fail to compile, and its sibling
//! `*.stderr` file pins the failure reason. This guards the registry
//! construction visibility narrowing: an external consumer must not be
//! able to construct a [`elastane_core::LayerRegistry`] from a path —
//! only [`elastane_engine::DatabaseManager`] may, after acquiring the
//! project advisory lock.
//!
//! When the snapshot drifts (e.g. on a rustc upgrade), regenerate it via:
//!
//! ```text
//! TRYBUILD=overwrite cargo test -p elastane-cli --test compile_fail
//! ```
//!
//! Inspect the regenerated `.stderr` to confirm the failure reason is the
//! expected visibility error before committing.

#[test]
fn registry_open_visibility() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/ui/registry_open_visibility.rs");
}
