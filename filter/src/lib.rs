//! tabkeeper's URL rules (`domain:`, `page:`, `glob:`, `regex:`, `prefix:`,
//! and `group:` for a browser's tab group)
//! and its address normalization, in one place: the server uses them, and
//! the browser extension runs them as WebAssembly (`wasm`), so both decide
//! the same way.

pub mod urls;

#[cfg(target_arch = "wasm32")]
mod wasm;

use anyhow::{Context, Result, bail};
use globset::{Glob, GlobMatcher};
use regex::Regex;
use serde::{Deserialize, Serialize};
use url::Url;

/// One URL rule: `domain:example.com` (subdomains included),
/// `page:https://example.com/a` (that page only, as tabkeeper writes its
/// address: no `#` part, no tracking parameters),
/// `glob:https://*.corp.internal/*`, `regex:^https://mail\.google\.com/` or
/// `prefix:http://localhost`, or `group:Work`: the tabs of the browser's tab
/// group of that name (case aside), which only a tab can be in (`Found`).
#[derive(Debug)]
enum Rule {
    Domain(String),
    Page(String),
    Glob(GlobMatcher),
    Regex(Regex),
    Prefix(String),
    /// A tab group's name, trimmed, as written.
    Group(String),
    /// An allow rule this version can't read: it lets nothing through,
    /// rather than leave the allow list empty, which would let all through.
    Never,
}

impl Rule {
    /// The rule, and its text as it's kept: a domain in lower case, a page as
    /// tabkeeper writes its address.
    fn parse(text: &str) -> Result<(Self, String)> {
        let (kind, value) = text.split_once(':').with_context(|| {
            format!("filter rule {text:?} needs a kind: domain:, page:, glob:, regex:, prefix: or group:")
        })?;
        let (kind, value) = (kind.trim(), value.trim());
        if value.is_empty() {
            bail!("filter rule {text:?} is empty");
        }
        let rule = match kind {
            "domain" => Self::Domain(domain(text, value)?),
            "page" => Self::Page(
                crate::urls::normalize(value)
                    .map_err(|_| anyhow::anyhow!("filter rule {text:?} needs a web address"))?,
            ),
            "glob" => Self::Glob(
                Glob::new(value)
                    .with_context(|| format!("filter rule {text:?}"))?
                    .compile_matcher(),
            ),
            "regex" => Self::Regex(Regex::new(value).with_context(|| format!("filter rule {text:?}"))?),
            "prefix" => Self::Prefix(prefix(text, value)?),
            "group" => Self::Group(value.to_string()),
            other => bail!(
                "unknown filter rule kind {other:?} in {text:?}; use domain:, page:, glob:, regex:, prefix: or group:"
            ),
        };
        let kept = match &rule {
            Self::Domain(domain) => format!("domain:{domain}"),
            Self::Page(page) => format!("page:{page}"),
            Self::Prefix(prefix) => format!("prefix:{prefix}"),
            _ => format!("{kind}:{value}"),
        };
        Ok((rule, kept))
    }

    /// Whether the rule asks about where a page was found, not its address.
    fn is_group(&self) -> bool {
        matches!(self, Self::Group(_))
    }

    /// Whether the rule matches. A group rule matches only a tab in that
    /// group.
    fn matches(&self, url: &str, host: &str, found: Found) -> bool {
        match self {
            Self::Group(name) => {
                matches!(found, Found::InTab(Some(group)) if same_group(group, name))
            }
            Self::Domain(domain) => host == domain || host.ends_with(&format!(".{domain}")),
            Self::Page(page) => url == page,
            Self::Glob(glob) => glob.is_match(url),
            Self::Regex(regex) => regex.is_match(url),
            Self::Prefix(prefix) => url.starts_with(prefix.as_str()),
            Self::Never => false,
        }
    }
}

/// Whether a tab group's name is the rule's: trimmed, case aside.
fn same_group(group: &str, name: &str) -> bool {
    group.trim().to_lowercase() == name.to_lowercase()
}

/// Where a page was found, which `group:` rules ask about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found<'a> {
    /// Not in a browser tab (an import): group rules are left out, so an
    /// allow list of group rules alone lets it through.
    Elsewhere,
    /// In a browser tab, in the tab group of this name or in none (`None`,
    /// as for a group without a name).
    InTab(Option<&'a str>),
    /// In a browser tab whose group isn't known: one the browser couldn't
    /// name, or sent before the archive kept groups. While there are group
    /// rules it's left out, as which way they'd go isn't known: a block rule
    /// mustn't let it through for want of its group's name.
    InUnknownGroup,
}

/// A domain rule's domain as hosts are written: lower case, `xn--` for
/// other scripts, without a leading `*.` or dots at either end.
fn domain(text: &str, value: &str) -> Result<String> {
    let mut domain = value;
    loop {
        let trimmed = domain.trim_start_matches("*.").trim_matches('.');
        if trimmed == domain {
            break;
        }
        domain = trimmed;
    }
    if domain.is_empty() || domain.contains(|c: char| c == '/' || c == ':' || c == '@' || c.is_whitespace()) {
        bail!("filter rule {text:?} needs a domain alone, such as domain:example.com");
    }
    Url::parse(&format!("http://{domain}/"))
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .with_context(|| format!("filter rule {text:?} needs a domain, such as domain:example.com"))
}

/// A prefix rule's address as addresses are written (`urls::normalize`):
/// scheme and host in lower case, `xn--` for other scripts, no default port,
/// no user name. What follows the host stays as written.
fn prefix(text: &str, value: &str) -> Result<String> {
    let lower = value.to_ascii_lowercase();
    let Some(rest) = ["http://", "https://"]
        .iter()
        .find_map(|s| lower.starts_with(s).then(|| &value[s.len()..]))
    else {
        bail!("filter rule {text:?} should start with http:// or https://");
    };
    let scheme = &value[..value.len() - rest.len()];
    let split = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(split);
    let url = Url::parse(&format!("{scheme}{authority}/"))
        .with_context(|| format!("filter rule {text:?} needs a web address"))?;
    let base = crate::urls::normalize(url.as_str())
        .map_err(|_| anyhow::anyhow!("filter rule {text:?} needs a web address"))?;
    // `base` ends with the '/' Url adds after the host.
    Ok(format!("{}{path}", &base[..base.len() - 1]))
}

/// The list a rule is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum List {
    Allow,
    Deny,
}

impl List {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
        }
    }
}

/// Where a rule comes from: the config file, the command line, or added
/// later (by the browser extension), and kept in the archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Config,
    CommandLine,
    Added,
}

/// One rule as it's listed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub rule: String,
    pub list: List,
    pub from: Source,
}

/// Which URLs are processed. A URL passes if it matches an allow rule (or
/// there are none) and matches no deny rule.
#[derive(Debug, Default)]
pub struct Filter {
    allow: Vec<Rule>,
    deny: Vec<Rule>,
    entries: Vec<Entry>,
    /// Added rules this version can't read (`with_added`).
    unread: Vec<String>,
}

impl Filter {
    /// Puts a rule on a list.
    pub fn push(&mut self, text: &str, list: List, from: Source) -> Result<()> {
        let (rule, kept) = Rule::parse(text)?;
        match list {
            List::Allow => self.allow.push(rule),
            List::Deny => self.deny.push(rule),
        }
        self.entries.push(Entry {
            rule: kept,
            list,
            from,
        });
        Ok(())
    }

    /// The rule as it's kept, if it's a valid one.
    pub fn canonical(rule: &str) -> Result<String> {
        Rule::parse(rule).map(|(_, kept)| kept)
    }

    /// Whether two rules, as they're kept (`canonical`), match the same:
    /// the same rule, or group rules whose names differ only in case.
    pub fn same_rule(a: &str, b: &str) -> bool {
        match (a.strip_prefix("group:"), b.strip_prefix("group:")) {
            (Some(a), Some(b)) => a.to_lowercase() == b.to_lowercase(),
            _ => a == b,
        }
    }

    /// This filter's own rules, without any added before, and these added
    /// ones. One that no longer parses is left out with a warning.
    pub fn with_added(&self, added: &[(String, List)]) -> Self {
        let mut filter = Self::default();
        let own = self.entries.iter().filter(|e| e.from != Source::Added);
        for entry in own.cloned().collect::<Vec<_>>() {
            // Parsed before, so it parses again.
            let _ = filter.push(&entry.rule, entry.list, entry.from);
        }
        for (rule, list) in added {
            if let Err(err) = filter.push(rule, *list, Source::Added) {
                eprintln!("warning: a filter rule kept in the archive can't be read: {err:#}");
                filter.unread.push(rule.clone());
                if *list == List::Allow {
                    filter.allow.push(Rule::Never);
                }
            }
        }
        filter
    }

    /// The added rules this version couldn't read.
    pub fn unread(&self) -> &[String] {
        &self.unread
    }

    /// Every rule, config's first.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Whether the rules let a page at this address through, found
    /// elsewhere than in a tab (`Found::Elsewhere`).
    pub fn allows(&self, url: &str) -> bool {
        self.allows_found(url, Found::Elsewhere)
    }

    /// Whether the rules let a page at this address through, found there.
    /// Found elsewhere than in a tab, group rules are left out; in a tab
    /// whose group isn't known, any group rule leaves it out.
    pub fn allows_found(&self, url: &str, found: Found) -> bool {
        if found == Found::InUnknownGroup && self.allow.iter().chain(&self.deny).any(Rule::is_group) {
            return false;
        }
        let host = Url::parse(url)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.trim_end_matches('.').to_ascii_lowercase()))
            .unwrap_or_default();
        let asked = |r: &&Rule| found != Found::Elsewhere || !r.is_group();
        let mut allow = self.allow.iter().filter(asked).peekable();
        (allow.peek().is_none() || allow.any(|r| r.matches(url, &host, found)))
            && !self
                .deny
                .iter()
                .filter(asked)
                .any(|r| r.matches(url, &host, found))
    }
}
