use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

pub const EXAMPLE: &str = include_str!("../config.example.toml");

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub llm: LlmConfig,
    pub embeddings: EmbeddingsConfig,
    pub fetch: FetchConfig,
    pub tags: TagConfig,
    pub filter: FilterConfig,
    pub run: RunConfig,
    pub notes: NotesConfig,
    pub reconcile: ReconcileConfig,
}

/// The tag review that merges duplicate tags and splits ambiguous ones.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReconcileConfig {
    /// Review the tags at the end of every `import` run.
    pub at_end_of_run: bool,
    /// Model for the review; defaults to `llm.model`. The review asks about
    /// every page once (which tags fit it), with short replies.
    pub model: Option<String>,
    /// Replaces `llm.extra_body` for the review, e.g. `{}` to let a thinking
    /// model think.
    pub extra_body: Option<serde_json::Map<String, serde_json::Value>>,
    /// Replaces `llm.max_output_tokens` for the review, e.g. for a review
    /// model that thinks: thinking counts toward the limit.
    pub max_output_tokens: Option<u32>,
    /// The review's temperature, instead of `llm.temperature`. At 0 a review
    /// of the same archive gives the same tags.
    pub temperature: f32,
    /// Tags whose embeddings are at least this similar are checked for being
    /// the same tag (cosine similarity, 0 to 1).
    pub similarity: f32,
    /// Tags on at least this many pages are checked for covering different
    /// meanings.
    pub split_min_pages: usize,
    /// Build the vocabulary from the whole archive and retag every page from
    /// it. Off: only merge duplicate tags and split ambiguous ones.
    pub vocabulary: bool,
    /// Pages at least this alike (cosine similarity) form a cluster that gets
    /// a tag.
    pub cluster_similarity: f32,
    /// A tag needs at least this many pages to stay in the vocabulary.
    pub min_support: usize,
    /// Vocabulary tags offered to the model for each page.
    pub candidates: usize,
    /// Put an umbrella tag first on the pages of tags that are parts of one
    /// interest (lisbon and algarve on a trip to portugal).
    pub umbrellas: bool,
    /// A tag is asked about with each smaller tag whose pages are at least
    /// this alike to its own (cosine similarity of their mean page vectors),
    /// as belonging to one interest.
    pub umbrella_similarity: f32,
    /// Pages of one tag whose embeddings fall into two groups at most this
    /// similar to each other are checked for a split.
    pub split_similarity: f32,
    /// Tag pairs per review request.
    pub batch_size: usize,
}

impl Default for ReconcileConfig {
    fn default() -> Self {
        Self {
            at_end_of_run: true,
            model: None,
            extra_body: None,
            max_output_tokens: None,
            temperature: 0.0,
            similarity: 0.80,
            split_min_pages: 2,
            vocabulary: true,
            cluster_similarity: 0.75,
            min_support: 3,
            candidates: 8,
            umbrellas: true,
            umbrella_similarity: 0.85,
            split_similarity: 0.75,
            batch_size: 20,
        }
    }
}

impl ReconcileConfig {
    /// The `[llm]` settings with the review's model and options.
    pub fn llm_config(&self, llm: &LlmConfig) -> LlmConfig {
        let mut config = llm.clone();
        if let Some(model) = &self.model {
            config.model = model.clone();
        }
        if let Some(extra_body) = &self.extra_body {
            config.extra_body_set = Some(extra_body.clone());
        }
        if let Some(cap) = self.max_output_tokens {
            config.max_output_tokens = cap;
        }
        config.temperature = self.temperature;
        config
    }
}

/// What a note's title shows.
#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TitleStyle {
    /// The page's own title, then the model's in parentheses.
    #[default]
    Both,
    /// The page's own title, as in the browser tab.
    Page,
    /// The title the model wrote.
    Summary,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NotesConfig {
    pub title: TitleStyle,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FilterMode {
    Allow,
    #[default]
    Deny,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FilterConfig {
    pub mode: FilterMode,
    /// `domain:`, `glob:`, `regex:` or `prefix:` rules; see `filter.rs`.
    pub rules: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RunConfig {
    /// Pages processed at the same time, in an import and when the tag
    /// review tags them.
    pub concurrency: usize,
    /// Pages fetched at the same time from one domain.
    pub per_domain: usize,
    /// The first pages of a run are processed one at a time, so the tags they
    /// create are there for the pages after them.
    pub sequential_start: usize,
}

impl Default for RunConfig {
    fn default() -> Self {
        Self {
            concurrency: 4,
            per_domain: 2,
            sequential_start: 20,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EmbeddingsConfig {
    pub enabled: bool,
    pub model: String,
    /// Defaults to `llm.base_url`.
    pub base_url: Option<String>,
    /// Defaults to `llm.api_key_env`.
    pub api_key_env: Option<String>,
    /// No longer used; accepted so that older config files still load.
    #[allow(dead_code)]
    page_chars: Option<serde::de::IgnoredAny>,
    pub timeout_secs: u64,
    /// US dollars per million tokens.
    pub price_per_mtok: f64,
}

impl Default for EmbeddingsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            model: "nomic-embed-text".into(),
            base_url: None,
            api_key_env: None,
            page_chars: None,
            timeout_secs: 60,
            price_per_mtok: 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    #[default]
    OpenaiCompatible,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StructuredOutput {
    #[default]
    JsonSchema,
    JsonObject,
    None,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct LlmConfig {
    pub provider: Provider,
    pub base_url: String,
    pub model: String,
    pub api_key_env: Option<String>,
    pub structured_output: StructuredOutput,
    pub max_input_chars: usize,
    pub temperature: f32,
    pub timeout_secs: u64,
    /// Most tokens a reply may have; 0 means no limit.
    pub max_output_tokens: u32,
    /// Extra fields merged into every request body, for server-specific
    /// options such as turning off a model's thinking step. Unset, see
    /// `extra_body()`.
    #[serde(rename = "extra_body")]
    pub extra_body_set: Option<serde_json::Map<String, serde_json::Value>>,
    /// Retries after a connection error, timeout, HTTP 429 or server error.
    pub retries: u32,
    /// Limit on requests per minute, for cloud APIs; 0 means no limit.
    pub requests_per_minute: u32,
    /// US dollars per million tokens, for cost estimates and --max-cost.
    pub price_input_per_mtok: f64,
    pub price_output_per_mtok: f64,
}

/// The field and value that turn a model's thinking off on Ollama.
pub const THINKING_OFF: (&str, &str) = ("reasoning_effort", "none");

impl LlmConfig {
    /// The fields merged into every request: the config's, and, on Ollama,
    /// thinking off (`reasoning_effort = "none"`, `THINKING_OFF`) unless they
    /// say how the model thinks (`reasoning_effort`, `reasoning`, or `think` other than false).
    /// Thinking models such as qwen3 then answer many times faster and within
    /// `max_output_tokens`; models that don't think ignore it. Elsewhere
    /// nothing, as some APIs reject the field. An empty table
    /// (`extra_body = {}`) lets a model think, as does setting one of those.
    pub fn extra_body(&self) -> serde_json::Map<String, serde_json::Value> {
        let mut body = self.extra_body_set.clone().unwrap_or_default();
        if self.thinking_off_by_default() {
            body.insert(THINKING_OFF.0.into(), THINKING_OFF.1.into());
        }
        body
    }

    /// Whether tabkeeper turns thinking off itself (`extra_body`), rather than
    /// the config saying how the model thinks.
    pub fn thinking_off_by_default(&self) -> bool {
        // `think = false` isn't a choice here: Ollama's OpenAI-style API,
        // which tabkeeper uses, ignores `think`, so thinking stays off.
        let says = |body: &serde_json::Map<String, serde_json::Value>| {
            body.is_empty()
                || body.contains_key("reasoning_effort")
                || body.contains_key("reasoning")
                || body
                    .get("think")
                    .is_some_and(|think| think != &serde_json::Value::Bool(false))
        };
        self.is_ollama() && !self.extra_body_set.as_ref().is_some_and(says)
    }

    /// Whether requests go to Ollama, as far as tabkeeper can tell: a server
    /// at Ollama's port, here or on another computer. An Ollama at another
    /// port needs `reasoning_effort = "none"` set in the config.
    fn is_ollama(&self) -> bool {
        url::Url::parse(&self.base_url).is_ok_and(|url| url.port() == Some(11434))
    }

    pub fn prices(&self) -> crate::usage::Prices {
        crate::usage::Prices {
            input_per_mtok: self.price_input_per_mtok,
            output_per_mtok: self.price_output_per_mtok,
        }
    }
}

/// Page text the model reads. Past this, more text slows the model down
/// (it spends most of a page reading the prompt) without better tags.
pub const DEFAULT_MAX_INPUT_CHARS: usize = 4_000;

/// Room for every reply tabkeeper asks for: the longest seen, a page summary
/// or a batch of tree placements, is about 450 tokens. A reply that runs on
/// past this ends early instead of holding the request until it times out.
pub const DEFAULT_MAX_OUTPUT_TOKENS: u32 = 1_500;

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            provider: Provider::default(),
            base_url: "http://localhost:11434/v1".into(),
            model: "llama3.1:8b".into(),
            api_key_env: None,
            structured_output: StructuredOutput::default(),
            max_input_chars: DEFAULT_MAX_INPUT_CHARS,
            temperature: 0.2,
            timeout_secs: 300,
            max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            extra_body_set: None,
            retries: 3,
            requests_per_minute: 0,
            price_input_per_mtok: 0.0,
            price_output_per_mtok: 0.0,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FetchConfig {
    pub timeout_secs: u64,
    pub user_agent: String,
    /// Retries after a timeout, connection error, HTTP 429 or server error.
    pub retries: u32,
}

impl Default for FetchConfig {
    fn default() -> Self {
        Self {
            timeout_secs: 20,
            retries: 2,
            user_agent: "Mozilla/5.0 (compatible; tabkeeper/0.1; +https://github.com/agegechkori/tabkeeper)"
                .into(),
        }
    }
}

/// How tags appear in notes.
#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TagStyle {
    /// Paths in the tag tree, like `technology/programming-languages/rust`.
    #[default]
    Hierarchical,
    /// Tag names only, like `rust`.
    Flat,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TagConfig {
    pub style: TagStyle,
    /// Levels in the tag tree, counting the tag itself.
    pub max_depth: usize,
    /// A file with your own top-level categories; see `taxonomy.example.toml`.
    pub taxonomy: Option<PathBuf>,
    pub max_per_page: usize,
    pub max_new_per_page: usize,
    /// Tag pages as they are imported. Off: the import writes only titles
    /// and summaries, and the next tag review tags the pages from them first.
    pub at_import: bool,
    /// No longer used; accepted so that older config files still load.
    #[allow(dead_code)]
    vocabulary_limit: Option<serde::de::IgnoredAny>,
}

impl Default for TagConfig {
    fn default() -> Self {
        Self {
            style: TagStyle::Hierarchical,
            max_depth: 3,
            taxonomy: None,
            max_per_page: 3,
            max_new_per_page: 2,
            at_import: true,
            vocabulary_limit: None,
        }
    }
}

impl Config {
    /// Loads the config from `explicit` (which must exist), or else from the
    /// default location if a file is there, or else returns the defaults.
    pub fn load(explicit: Option<&Path>) -> Result<(Self, Option<PathBuf>)> {
        let path = match explicit {
            Some(p) => {
                if !p.exists() {
                    bail!("config file {} does not exist", p.display());
                }
                Some(p.to_path_buf())
            }
            None => default_path().filter(|p| p.exists()),
        };
        let config = match &path {
            Some(p) => {
                let text = std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))?;
                Self::parse(&text).with_context(|| format!("parsing {}", p.display()))?
            }
            None => Self::default(),
        };
        Ok((config, path))
    }

    pub fn parse(text: &str) -> Result<Self> {
        let config: Self = toml::from_str(text)?;
        if config.llm.timeout_secs == 0
            || config.fetch.timeout_secs == 0
            || config.embeddings.timeout_secs == 0
        {
            bail!("timeout_secs must be at least 1 in [llm], [fetch] and [embeddings]");
        }
        if config.reconcile.batch_size == 0 || config.reconcile.split_min_pages < 2 {
            bail!("reconcile.batch_size must be at least 1 and reconcile.split_min_pages at least 2");
        }
        if config.reconcile.min_support < 2 || config.reconcile.candidates == 0 {
            bail!("reconcile.min_support must be at least 2 and reconcile.candidates at least 1");
        }
        if config.run.concurrency == 0 || config.run.per_domain == 0 {
            bail!("run.concurrency and run.per_domain must be at least 1");
        }
        if config.tags.max_depth == 0 || config.tags.max_per_page == 0 {
            bail!("tags.max_depth and tags.max_per_page must be at least 1");
        }
        Ok(config)
    }
}

pub fn default_path() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "tabkeeper").map(|d| d.config_dir().join("config.toml"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_matches_defaults() {
        let parsed = Config::parse(EXAMPLE).unwrap();
        let defaults = Config::default();
        assert_eq!(parsed.llm.base_url, defaults.llm.base_url);
        assert_eq!(parsed.llm.model, defaults.llm.model);
        assert_eq!(parsed.llm.max_input_chars, defaults.llm.max_input_chars);
        assert_eq!(parsed.fetch.user_agent, defaults.fetch.user_agent);
        assert_eq!(parsed.tags.at_import, defaults.tags.at_import);
    }

    #[test]
    fn rejects_unknown_keys() {
        assert!(Config::parse("[llm]\nmodle = \"x\"").is_err());
    }

    #[test]
    fn partial_config_keeps_other_defaults() {
        let c = Config::parse("[llm]\nmodel = \"qwen3:8b\"").unwrap();
        assert_eq!(c.llm.model, "qwen3:8b");
        assert_eq!(c.llm.base_url, "http://localhost:11434/v1");
        assert_eq!(c.tags.max_depth, 3);
    }

    #[test]
    fn the_review_can_have_its_own_reply_limit() {
        let c = Config::parse("[llm]\nmax_output_tokens = 800").unwrap();
        assert_eq!(c.reconcile.llm_config(&c.llm).max_output_tokens, 800);
        let c = Config::parse("[llm]\nmax_output_tokens = 800\n[reconcile]\nmax_output_tokens = 0").unwrap();
        assert_eq!(c.llm.max_output_tokens, 800);
        assert_eq!(c.reconcile.llm_config(&c.llm).max_output_tokens, 0);
    }

    #[test]
    fn the_review_runs_at_temperature_zero_unless_set() {
        let c = Config::parse("[llm]\ntemperature = 0.7").unwrap();
        assert_eq!(c.llm.temperature, 0.7);
        assert_eq!(c.reconcile.llm_config(&c.llm).temperature, 0.0);
        let c = Config::parse("[reconcile]\ntemperature = 1.0").unwrap();
        assert_eq!(c.reconcile.llm_config(&c.llm).temperature, 1.0);
    }
}
