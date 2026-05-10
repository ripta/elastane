//! Secret scanning for ingestion content.
//!
//! Loads a vendored gitleaks-style TOML ruleset and exposes a `scan` function
//! that returns byte offsets of every match. The matched bytes themselves are
//! never carried in the returned `Hit` values — callers that need to redact or
//! display context must derive that from the offsets.

mod allowlist;
mod context;
mod error;
mod policy;
mod redact;
mod rules;
mod scanner;
mod version;

pub use allowlist::{Allowlist, AllowlistPatternKind, CompiledAllowlistEntry, ParsePatternKindError};
pub use context::{DEFAULT_CONTEXT_CHARS, ELISION_MARKER, elide_context};
pub use error::{Error, Result};
pub use policy::{ParsePolicyError, SecretScanPolicy};
pub use redact::{RedactionTuple, redact_text};
pub use rules::{Rule, Ruleset};
pub use scanner::{Hit, scan, scan_with_allowlist};
pub use version::RulesetVersion;
