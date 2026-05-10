use clap::{Subcommand, ValueEnum};
use serde::Serialize;

use elastane_secret_scanner::{Ruleset, RulesetVersion};

use crate::CliResult;

#[derive(Debug, Clone, Copy, Default, ValueEnum, PartialEq, Eq)]
pub(crate) enum InfoFormat {
    #[default]
    Text,
    Json,
}

#[derive(Debug, Clone, Copy, Default, ValueEnum, PartialEq, Eq)]
pub(crate) enum ListFormat {
    #[default]
    Table,
    Json,
}

#[derive(Debug, Subcommand)]
pub(crate) enum SecretRulesAction {
    /// Show the embedded gitleaks ruleset's upstream tag, commit SHA,
    /// vendor date, source URL, and rule count.
    Info {
        /// Output format.
        #[arg(long, value_enum, default_value_t = InfoFormat::Text)]
        format: InfoFormat,
    },

    /// Enumerate every rule in the embedded ruleset by `rule_id` and
    /// description, sorted alphabetically.
    List {
        /// Output format.
        #[arg(long, value_enum, default_value_t = ListFormat::Table)]
        format: ListFormat,
    },
}

pub(crate) fn run_secret_rules(action: SecretRulesAction) -> CliResult<()> {
    match action {
        SecretRulesAction::Info { format } => {
            let v = RulesetVersion::current();
            let count = Ruleset::vendored().rules.len();
            print!("{}", render_info(&v, count, format));
            Ok(())
        }
        SecretRulesAction::List { format } => {
            let entries = collect_list();
            print!("{}", render_list(&entries, format));
            Ok(())
        }
    }
}

#[derive(Debug, Serialize)]
struct InfoOutput<'a> {
    tag: &'a str,
    commit_sha: &'a str,
    vendor_date: &'a str,
    source_url: &'a str,
    rule_count: usize,
}

fn render_info(v: &RulesetVersion, rule_count: usize, format: InfoFormat) -> String {
    match format {
        InfoFormat::Json => {
            let out = InfoOutput {
                tag: v.tag,
                commit_sha: v.commit_sha,
                vendor_date: v.vendor_date,
                source_url: v.source_url,
                rule_count,
            };
            let mut s = serde_json::to_string_pretty(&out).expect("InfoOutput serializes infallibly");
            s.push('\n');
            s
        }
        InfoFormat::Text => format!(
            "Ruleset: gitleaks {} (vendored {})\nCommit:  {}\nSource:  {}\nRules:   {}\n",
            v.tag, v.vendor_date, v.commit_sha, v.source_url, rule_count,
        ),
    }
}

#[derive(Debug, Serialize)]
struct RuleListEntry<'a> {
    rule_id: &'a str,
    description: &'a str,
}

fn collect_list() -> Vec<(&'static str, &'static str)> {
    let mut entries: Vec<(&'static str, &'static str)> = Ruleset::vendored()
        .rules
        .iter()
        .map(|r| (r.id.as_str(), r.description.as_str()))
        .collect();
    entries.sort_by(|a, b| a.0.cmp(b.0));
    entries
}

fn render_list(entries: &[(&str, &str)], format: ListFormat) -> String {
    match format {
        ListFormat::Json => {
            let out: Vec<RuleListEntry<'_>> = entries
                .iter()
                .map(|(id, desc)| RuleListEntry {
                    rule_id: id,
                    description: desc,
                })
                .collect();
            let mut s = serde_json::to_string_pretty(&out).expect("RuleListEntry serializes infallibly");
            s.push('\n');
            s
        }
        ListFormat::Table => {
            if entries.is_empty() {
                return "No rules in embedded ruleset.\n".to_string();
            }
            let id_width = entries.iter().map(|(id, _)| id.len()).max().unwrap_or(0);
            let mut s = String::new();
            for (id, desc) in entries {
                s.push_str(&format!("{id:<id_width$}  {desc}\n"));
            }
            s
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_text_contains_tag_and_count() {
        let v = RulesetVersion::current();
        let count = Ruleset::vendored().rules.len();
        let rendered = render_info(&v, count, InfoFormat::Text);
        assert!(rendered.contains(v.tag), "rendered = {rendered}");
        assert!(
            rendered.contains(&count.to_string()),
            "expected rendered to contain count {count}: {rendered}"
        );
        assert!(count > 0, "vendored ruleset is empty");
    }

    #[test]
    fn info_json_round_trips() {
        let v = RulesetVersion::current();
        let count = Ruleset::vendored().rules.len();
        let rendered = render_info(&v, count, InfoFormat::Json);
        let parsed: serde_json::Value = serde_json::from_str(&rendered).unwrap();
        assert_eq!(parsed["tag"], v.tag);
        assert_eq!(parsed["commit_sha"], v.commit_sha);
        assert_eq!(parsed["vendor_date"], v.vendor_date);
        assert_eq!(parsed["source_url"], v.source_url);
        assert_eq!(parsed["rule_count"], count);
    }

    #[test]
    fn list_text_lists_known_rule() {
        // `aws-access-token` is one of the canonical gitleaks rules; the
        // SHA-pinned vendored ruleset has carried it for years upstream.
        let entries = collect_list();
        let rendered = render_list(&entries, ListFormat::Table);
        let line = rendered
            .lines()
            .find(|l| l.starts_with("aws-access-token"))
            .unwrap_or_else(|| {
                panic!("expected `aws-access-token` line in:\n{rendered}");
            });
        assert!(
            line.split_whitespace().count() >= 2,
            "line should carry id and description: `{line}`"
        );
    }

    #[test]
    fn list_sorted_alphabetically() {
        let entries = collect_list();
        let ids: Vec<&str> = entries.iter().map(|(id, _)| *id).collect();
        let mut sorted = ids.clone();
        sorted.sort();
        assert_eq!(ids, sorted);
    }

    #[test]
    fn list_json_count_matches_info() {
        let entries = collect_list();
        let info_count = Ruleset::vendored().rules.len();
        let rendered = render_list(&entries, ListFormat::Json);
        let parsed: serde_json::Value = serde_json::from_str(&rendered).unwrap();
        let arr = parsed.as_array().expect("JSON list is an array");
        assert_eq!(arr.len(), info_count);
    }

    #[test]
    fn list_text_empty_message() {
        let rendered = render_list(&[], ListFormat::Table);
        assert!(rendered.contains("No rules"));
    }
}
