use anyhow::{Result, bail};

use crate::config::{FilterConfig, FilterMode};
pub use tabkeeper_filter::{Filter, List, Source};

/// A filter from tabkeeper's config.
pub trait FromConfig: Sized {
    /// The config's rules go on its mode's list; `--allow` and `--deny` rules
    /// from the command line are added for this run.
    fn from_config(config: &FilterConfig, extra_allow: &[String], extra_deny: &[String]) -> Result<Self>;
}

impl FromConfig for Filter {
    fn from_config(config: &FilterConfig, extra_allow: &[String], extra_deny: &[String]) -> Result<Self> {
        let mut filter = Filter::default();
        for rule in extra_allow {
            filter.push(rule, List::Allow, Source::CommandLine)?;
        }
        for rule in extra_deny {
            filter.push(rule, List::Deny, Source::CommandLine)?;
        }
        let list = match config.mode {
            FilterMode::Allow => {
                if config.rules.is_empty() {
                    bail!("filter.mode = \"allow\" needs at least one rule in filter.rules");
                }
                List::Allow
            }
            FilterMode::Deny => List::Deny,
        };
        for rule in &config.rules {
            filter.push(rule, list, Source::Config)?;
        }
        Ok(filter)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filter(mode: FilterMode, rules: &[&str], allow: &[&str], deny: &[&str]) -> Result<Filter> {
        let strings = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        Filter::from_config(
            &FilterConfig {
                mode,
                rules: strings(rules),
            },
            &strings(allow),
            &strings(deny),
        )
    }

    #[test]
    fn deny_rules_of_each_kind() {
        let f = filter(
            FilterMode::Deny,
            &[
                "domain:bank.example.com",
                "glob:https://*.corp.internal/*",
                "regex:^https://mail\\.google\\.com/",
                "prefix:http://localhost",
            ],
            &[],
            &[],
        )
        .unwrap();
        assert!(!f.allows("https://bank.example.com/login"));
        assert!(
            !f.allows("https://www.bank.example.com/"),
            "subdomains are included"
        );
        assert!(
            f.allows("https://notbank.example.com/"),
            "only whole labels match"
        );
        assert!(!f.allows("https://wiki.corp.internal/page"));
        assert!(!f.allows("https://mail.google.com/mail/u/0/"));
        assert!(!f.allows("http://localhost:3000/"));
        assert!(f.allows("https://en.wikipedia.org/wiki/Rust"));
    }

    #[test]
    fn allow_mode_and_command_line_rules() {
        let f = filter(
            FilterMode::Allow,
            &["domain:wikipedia.org"],
            &[],
            &["prefix:https://en.wikipedia.org/wiki/Special:"],
        )
        .unwrap();
        assert!(f.allows("https://en.wikipedia.org/wiki/Rust"));
        assert!(
            !f.allows("https://en.wikipedia.org/wiki/Special:Random"),
            "deny wins over allow"
        );
        assert!(!f.allows("https://github.com/"));

        let f = filter(FilterMode::Deny, &[], &["domain:github.com"], &[]).unwrap();
        assert!(f.allows("https://github.com/rust-lang/rust"));
        assert!(
            !f.allows("https://example.com/"),
            "an --allow rule limits the run to matching URLs"
        );

        assert!(
            filter(FilterMode::Deny, &[], &[], &[])
                .unwrap()
                .allows("https://anything.example/")
        );
    }

    #[test]
    fn rejects_bad_rules() {
        assert!(
            filter(FilterMode::Allow, &[], &[], &[]).is_err(),
            "allow mode without rules would skip everything"
        );
        assert!(filter(FilterMode::Deny, &["example.com"], &[], &[]).is_err());
        assert!(filter(FilterMode::Deny, &["host:example.com"], &[], &[]).is_err());
        assert!(filter(FilterMode::Deny, &["regex:("], &[], &[]).is_err());
        assert!(filter(FilterMode::Deny, &["domain:"], &[], &[]).is_err());
    }

    #[test]
    fn a_page_rule_matches_that_page_only() {
        let f = filter(
            FilterMode::Deny,
            &["page:https://Example.com/a?utm_source=x#top"],
            &[],
            &[],
        )
        .unwrap();
        assert!(!f.allows("https://example.com/a"));
        assert!(f.allows("https://example.com/a/b"));
        assert!(f.allows("https://example.com/"));
        assert!(Filter::canonical("page:not a page").is_err());
    }

    #[test]
    fn keeps_rules_in_one_form_and_adds_rules_kept_in_the_archive() {
        assert_eq!(
            Filter::canonical(" domain: *.Bank.Example.com ").unwrap(),
            "domain:bank.example.com"
        );
        assert_eq!(
            Filter::canonical("page:https://example.com/a#x").unwrap(),
            "page:https://example.com/a"
        );
        let base = filter(
            FilterMode::Deny,
            &["domain:bank.example.com"],
            &[],
            &["prefix:http://localhost"],
        )
        .unwrap();
        let added = base.with_added(&[
            ("domain:news.example.com".into(), List::Deny),
            ("regex:(".into(), List::Deny),
        ]);
        assert!(!added.allows("https://news.example.com/a"));
        assert!(!added.allows("https://bank.example.com/"));
        assert_eq!(
            added
                .entries()
                .iter()
                .map(|e| (e.rule.as_str(), e.from))
                .collect::<Vec<_>>(),
            [
                ("prefix:http://localhost", Source::CommandLine),
                ("domain:bank.example.com", Source::Config),
                ("domain:news.example.com", Source::Added),
            ]
        );
        // Added again, the earlier added ones go; an allow rule limits to it.
        let again = added.with_added(&[("domain:other.example.com".into(), List::Allow)]);
        assert!(again.allows("https://other.example.com/"));
        assert!(!again.allows("https://example.org/"));
        assert_eq!(again.entries().len(), 3);
    }

    #[test]
    fn domain_rules_are_hosts_and_prefixes_addresses() {
        assert_eq!(
            Filter::canonical("domain:.*.Example.com.").unwrap(),
            "domain:example.com"
        );
        assert_eq!(
            Filter::canonical("domain:bücher.de").unwrap(),
            "domain:xn--bcher-kva.de"
        );
        assert!(Filter::canonical("domain:https://bank.example.com/").is_err());
        assert!(Filter::canonical("domain:example.com:8080").is_err());
        assert!(Filter::canonical("prefix:example.com/docs").is_err());
        let f = filter(FilterMode::Deny, &["domain:bank.example.com"], &[], &[]).unwrap();
        assert!(
            !f.allows("https://bank.example.com./account"),
            "a trailing dot is the same host"
        );
    }

    #[test]
    fn prefix_rules_are_written_as_addresses_are() {
        assert_eq!(
            Filter::canonical("prefix:HTTPS://Bank.Example.com:443/Docs").unwrap(),
            "prefix:https://bank.example.com/Docs"
        );
        assert_eq!(
            Filter::canonical("prefix:https://bücher.de").unwrap(),
            "prefix:https://xn--bcher-kva.de"
        );
        let f = filter(FilterMode::Deny, &["prefix:HTTPS://Bank.Example.com/"], &[], &[]).unwrap();
        let url = crate::urls::normalize("https://u@bank.example.com./x").unwrap();
        assert!(
            !f.allows(&url),
            "who signs in, case and a trailing dot change nothing"
        );
    }

    #[test]
    fn an_added_allow_rule_it_cant_read_lets_nothing_through() {
        let base = filter(FilterMode::Deny, &[], &[], &[]).unwrap();
        let f = base.with_added(&[("future:x".into(), List::Allow), ("regex:(".into(), List::Deny)]);
        assert!(!f.allows("https://example.com/"));
        assert_eq!(f.unread(), ["future:x", "regex:("]);
    }
}
