mod config;
mod db;
mod embed;
mod estimate;
mod extract;
mod fetch;
mod filter;
use filter::FromConfig as _;
mod import;
mod llm;
mod meanings;
mod native;
mod pipeline;
mod progress;
mod reconcile;
mod render;
mod report;
mod server;
mod tags;
mod tree;
mod urls;
mod usage;
mod vocab;

use std::collections::HashSet;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

use crate::config::Config;
use crate::db::Db;
use crate::llm::LangMode;

/// Summarize and tag every open browser tab into Markdown notes.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Output folder for notes and the database.
    #[arg(long, global = true, default_value = "tabkeeper-out")]
    out: PathBuf,

    /// Config file (default: the path shown by `tabkeeper config`).
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Import URLs from a text file (one per line), then summarize and tag them.
    Import {
        file: PathBuf,
        /// Language for titles and summaries: en, a language code such as de,
        /// or "original" for each page's own language.
        #[arg(long, default_value = "en")]
        lang: LangMode,
        /// Process at most this many pages in this run.
        #[arg(long)]
        limit: Option<usize>,
        /// Model to use, overriding the config file.
        #[arg(long)]
        model: Option<String>,
        /// Try pages that failed or were unreachable in earlier runs again.
        #[arg(long)]
        retry_failed: bool,
        /// Only process URLs matching this rule, e.g. domain:github.com. Can
        /// be repeated. Rules: domain:, glob:, regex:, prefix:.
        #[arg(long, value_name = "RULE")]
        allow: Vec<String>,
        /// Skip URLs matching this rule, e.g. domain:mail.google.com. Can be repeated.
        #[arg(long, value_name = "RULE")]
        deny: Vec<String>,
        /// Show what would be processed and an estimate of tokens, cost and
        /// time, without fetching, calling a model or saving anything.
        #[arg(long)]
        dry_run: bool,
        /// Stop starting new pages once this many tokens (input plus output)
        /// have been used.
        #[arg(long, value_name = "TOKENS")]
        max_tokens: Option<u64>,
        /// Stop starting new pages once this many US dollars have been spent,
        /// using the prices in the config.
        #[arg(long, value_name = "DOLLARS")]
        max_cost: Option<f64>,
        /// Print the final report as JSON instead of text.
        #[arg(long)]
        json: bool,
        /// Tabs processed at the same time, overriding run.concurrency.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
        concurrency: Option<u32>,
        /// Maximum tags per page, overriding tags.max_per_page.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
        max_tags: Option<u32>,
        /// Summaries now, tags later: write only titles and summaries, with no
        /// tag review at the end; `tabkeeper revise-tags` tags the pages from
        /// them before it reviews the tags. Overrides tags.at_import.
        #[arg(long)]
        tags_later: bool,
        /// Apply the tag review's changes at the end of the run without asking.
        #[arg(long)]
        yes: bool,
        /// Your own top-level categories for the tag tree, overriding tags.taxonomy.
        #[arg(long, value_name = "FILE")]
        taxonomy: Option<PathBuf>,
    },
    /// Run a server on this computer for the browser extension. The tabs it
    /// sends are archived as `import` archives a list, from the browser's
    /// copy of each page. The tags are reviewed by `tabkeeper revise-tags`.
    Serve {
        /// Port to listen on, at 127.0.0.1.
        #[arg(long, default_value_t = server::DEFAULT_PORT)]
        port: u16,
        /// Language for titles and summaries: en, a language code such as de,
        /// or "original" for each page's own language.
        #[arg(long, default_value = "en")]
        lang: LangMode,
        /// Model to use, overriding the config file.
        #[arg(long)]
        model: Option<String>,
        /// Only archive URLs matching this rule, e.g. domain:github.com. Can
        /// be repeated. Rules: domain:, glob:, regex:, prefix:.
        #[arg(long, value_name = "RULE")]
        allow: Vec<String>,
        /// Skip URLs matching this rule, e.g. domain:mail.google.com. Can be repeated.
        #[arg(long, value_name = "RULE")]
        deny: Vec<String>,
        /// Summaries now, tags later, for every page: archive titles and
        /// summaries only, and leave the tags to `tabkeeper revise-tags`.
        /// Without it, and with tags.at_import on (the default), the
        /// extension chooses for each send. Overrides tags.at_import.
        #[arg(long)]
        tags_later: bool,
    },
    /// Review the tags: merge duplicates, split ambiguous tags and, with
    /// hierarchical tags, put new tags in the tag tree. You approve the
    /// changes; `tabkeeper undo` reverts them. Pages imported with
    /// --tags-later are tagged first, from their titles and summaries.
    ReviseTags {
        /// Apply the changes without asking.
        #[arg(long)]
        yes: bool,
        /// Your own top-level categories for the tag tree, overriding tags.taxonomy.
        #[arg(long, value_name = "FILE")]
        taxonomy: Option<PathBuf>,
    },
    /// Undo the latest tag review that changed tags.
    Undo,
    /// Rewrite all notes, _tags.md and _index.md from the database.
    Render,
    /// Print the report of the latest run.
    Report {
        /// Print it as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show which config file is used, and an example config.
    Config,
    /// Let the browser extension find `tabkeeper serve` by itself, without
    /// its token pasted into its settings: tells Chrome, Chromium, Brave,
    /// Edge, Vivaldi and Firefox, those installed, about `tabkeeper
    /// native-host`. Run it again if this program moves.
    ConnectBrowsers,
    /// What a browser runs for the extension (native messaging): answers it
    /// with where the latest `tabkeeper serve` listens, and its token.
    #[command(hide = true)]
    NativeHost {
        /// What the browser passes: the extension's origin, or the host's
        /// manifest and the extension's ID. Ignored.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        browser_args: Vec<String>,
    },
    /// Send recorded review requests again and print each with its new reply
    /// (for experiments). FILE has one JSON line per request, as a review
    /// writes them to the TABKEEPER_TRACE file: name, system, user, schema.
    #[command(hide = true)]
    Replay {
        file: PathBuf,
        /// Send each request's recorded system prompt, not the current
        /// prompt for its name.
        #[arg(long)]
        recorded_prompts: bool,
    },
    /// Forget the import's tags and tag the pages again from their titles
    /// and summaries, as the tag review first does for pages imported with
    /// --tags-later (for experiments: what the review gets from an import
    /// that leaves the tags for later). Only for an archive no review has
    /// seen.
    #[command(hide = true)]
    TagFromSummaries,
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(Cli::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

/// `tabkeeper connect-browsers`.
fn connect_browsers() -> Result<()> {
    let targets = native::targets();
    if targets.is_empty() {
        anyhow::bail!("found no Chrome, Chromium, Brave, Edge, Vivaldi or Firefox for this user");
    }
    let told = native::connect(&targets)?;
    println!(
        "Told {} about tabkeeper. The extension now finds `tabkeeper serve` by itself: reload it if it's open.",
        told.join(", ")
    );
    println!("Run this again if the tabkeeper program moves.");
    Ok(())
}

/// A taxonomy file named in the config is next to it, wherever you run from.
fn place_taxonomy(config: &mut Config, config_path: Option<&Path>) {
    if let (Some(taxonomy), Some(dir)) = (config.tags.taxonomy.as_mut(), config_path.and_then(Path::parent))
        && taxonomy.is_relative()
    {
        *taxonomy = dir.join(&*taxonomy);
    }
}

async fn run(cli: Cli) -> Result<()> {
    // Before the config is read: the browser reads standard output, and a
    // config file being edited mustn't stop the extension finding the server.
    match &cli.command {
        Command::NativeHost { .. } => {
            let path = native::connection_path();
            return native::run_host(
                &mut std::io::stdin().lock(),
                &mut std::io::stdout().lock(),
                path.as_deref(),
            );
        }
        Command::ConnectBrowsers => return connect_browsers(),
        _ => {}
    }
    let (mut config, config_path) = Config::load(cli.config.as_deref())?;
    place_taxonomy(&mut config, config_path.as_deref());
    match cli.command {
        Command::Import {
            file,
            lang,
            limit,
            model,
            retry_failed,
            allow,
            deny,
            dry_run,
            max_tokens,
            max_cost,
            json,
            concurrency,
            max_tags,
            tags_later,
            yes,
            taxonomy,
        } => {
            if taxonomy.is_some() {
                config.tags.taxonomy = taxonomy;
            }
            if tags_later {
                config.tags.at_import = false;
            }
            // A broken taxonomy file is found before the run, not after it,
            // if the review at the end will build the tree.
            if let Some(path) = &config.tags.taxonomy
                && config.tags.style == config::TagStyle::Hierarchical
                && config.reconcile.at_end_of_run
                && config.tags.at_import
            {
                tree::Taxonomy::load(path)?;
            }
            if let Some(model) = model {
                config.llm.model = model;
            }
            if let Some(n) = concurrency {
                config.run.concurrency = n as usize;
            }
            if let Some(n) = max_tags {
                config.tags.max_per_page = n as usize;
            }
            let filter = with_added_rules(
                filter::Filter::from_config(&config.filter, &allow, &deny)?,
                &cli.out,
            )?;
            for note in filter::import_notes(&filter) {
                eprintln!("note: {note}");
            }
            let text =
                std::fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?;
            if dry_run {
                return estimate::dry_run(&cli.out, &text, &filter, &config, retry_failed, limit);
            }
            if max_cost.is_some() && !usage::is_local(&config.llm.base_url) && !config.llm.prices().is_set() {
                anyhow::bail!(
                    "--max-cost needs prices: set price_input_per_mtok and price_output_per_mtok in [llm]"
                );
            }

            // With --json, stdout is only for the report; everything else goes to stderr.
            let say = |text: &str| {
                if json {
                    eprintln!("{text}")
                } else {
                    println!("{text}")
                }
            };
            let started_at = db::now();
            let started = std::time::Instant::now();
            let mut db = open_db(&cli.out)?;
            let stats = import::import_url_list(&db, &text, &filter)?;
            say(&format!(
                "Imported {} new URLs ({} already known, {} duplicates, {} skipped by the filter, {} non-web).",
                stats.added, stats.known, stats.duplicates, stats.filtered, stats.not_web
            ));
            for bad in &stats.invalid {
                say(&format!("Skipped invalid URL: {bad}"));
            }
            if retry_failed {
                say(&format!(
                    "Retrying {} failed and unreachable pages.",
                    db.retry_failed()?
                ));
            }

            // Pages the browser extension sent, still waiting, are read from
            // the copy the browser sent, as `serve` reads them: a page behind
            // a login fetched here would be its login page.
            let captures = cli.out.join(server::CAPTURES_DIR);
            let fetcher = fetch::CapturedFetcher::new(
                fetch::CachedFetcher::new(
                    fetch::HttpFetcher::new(&config.fetch)?,
                    std::env::var_os(fetch::PAGE_CACHE_VAR).map(Into::into),
                ),
                captures.clone(),
            );
            let llm = llm::OpenAiCompatible::new(&config.llm)?;
            say(&format!(
                "Using model {} at {}.",
                config.llm.model, config.llm.base_url
            ));

            // Embeddings are optional: any problem with them is a warning, and
            // the tag review then leaves the tags as they are. Only the review
            // uses them; checking them here says so before the pages start.
            let unavailable = |err: anyhow::Error| {
                say(&format!(
                    "Warning: embeddings are unavailable ({err:#}).\n\
                     The tag review needs them to build the tag vocabulary. \
                     If the embedding model is missing on Ollama, run: ollama pull {}",
                    config.embeddings.model
                ))
            };
            let embedder = if config.embeddings.enabled {
                embed::OpenAiEmbedder::new(&config.embeddings, &config.llm)
                    .map_err(unavailable)
                    .ok()
            } else {
                None
            };
            let mut embed_errors = 0;
            if let Some(embedder) = &embedder {
                match embed::check(embedder).await {
                    Ok(()) => say(&format!(
                        "Using embedding model {} for the tag review.",
                        config.embeddings.model
                    )),
                    Err(err) => {
                        embed_errors = 1;
                        unavailable(err);
                    }
                }
            }

            let budget = pipeline::Budget { max_tokens, max_cost };
            let options = pipeline::RunOptions {
                config: &config,
                lang: &lang,
                filter: &filter,
                limit,
                budget,
                progress_to_stderr: json,
                notes: None,
                saving: None,
                for_server: false,
            };
            let pages_started = std::time::SystemTime::now();
            let result = pipeline::process_pending(&mut db, &fetcher, &llm, &options).await;
            if let Err(err) = server::forget_captures(&db, &captures, pages_started) {
                say(&format!(
                    "Warning: couldn't delete the browser's copies of archived pages: {err:#}"
                ));
            }

            // Render and report whatever was finished, even if the run stopped early.
            render::render_all(&db, &cli.out, config.notes.title, config.tags.style)?;
            let mut summary = result?;
            // A run stopped by an error skips the review, which would make
            // more model requests; so does a run with a budget, which the
            // review could take it over. With the tags left for later, the
            // review comes later too.
            let budgeted = max_tokens.is_some() || max_cost.is_some();
            let review_now =
                config.reconcile.at_end_of_run && config.tags.at_import && summary.stop.is_none();
            if review_now && budgeted {
                say(
                    "The tag review was skipped because of --max-tokens/--max-cost; run `tabkeeper revise-tags` for it.",
                );
            }
            let review = if review_now && !budgeted {
                let review = review_tags(&mut db, &config, yes, false, json, &say).await;
                render::render_all(&db, &cli.out, config.notes.title, config.tags.style)?;
                Some(review)
            } else {
                None
            };
            // The import embeds nothing but the check: the report only
            // mentions embeddings if they didn't work.
            let embed_usage = embedder
                .as_ref()
                .filter(|_| embed_errors > 0)
                .map(|e| (embed::Embedder::usage(e), embed_errors));
            let ctx = report::RunContext {
                started_at: &started_at,
                started,
                import: Some(&stats),
                summary: &summary,
                summaries: llm::Llm::usage(&llm),
                embeddings: embed_usage,
                review,
                config: &config,
            };
            let report = report::build(&db, &ctx).await?;
            db.save_run(&started_at, &report.finished_at, &serde_json::to_string(&report)?)?;
            let report_path = cli.out.join("_report.md");
            std::fs::write(&report_path, report::markdown(&report))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("\n{}", report::text(&report));
                println!(
                    "\nNotes, _index.md and the full report (with every failed page) are in {}.",
                    cli.out.display()
                );
            }
            if let Some(pipeline::Stop::Error(err)) = summary.stop.take() {
                return Err(err);
            }
        }
        Command::Render => finish(&open_db(&cli.out)?, &cli.out, &config)?,
        Command::Serve {
            port,
            lang,
            model,
            allow,
            deny,
            tags_later,
        } => {
            // The command line's settings, over the config's as it is now and
            // as it's read again when it changes.
            let over = move |mut config: Config| -> Result<(Config, filter::Filter)> {
                if let Some(model) = &model {
                    config.llm.model = model.clone();
                }
                if tags_later {
                    config.tags.at_import = false;
                }
                let filter = filter::Filter::from_config(&config.filter, &allow, &deny)?;
                Ok((config, filter))
            };
            // The file the settings come from; without one, the one tabkeeper
            // would read once it's made. Read here once more, so the server
            // starts with exactly what its watcher compares against.
            let path = config_path.clone().or_else(config::default_path);
            let seen = match &path {
                Some(path) => match std::fs::read(path) {
                    Ok(bytes) => Some(bytes),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
                    Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
                },
                None => None,
            };
            let from_file = {
                let (path, over) = (path.clone(), over.clone());
                move |bytes: &[u8]| -> Result<(Config, filter::Filter)> {
                    let shown = path
                        .as_deref()
                        .map_or("the config".into(), |p| p.display().to_string());
                    let text = std::str::from_utf8(bytes).with_context(|| format!("reading {shown}"))?;
                    let mut config = Config::parse(text).with_context(|| format!("parsing {shown}"))?;
                    place_taxonomy(&mut config, path.as_deref());
                    over(config)
                }
            };
            let (config, filter) = match &seen {
                Some(bytes) => from_file(bytes)?,
                None => over(config)?,
            };
            let watch = path.map(|path| server::WatchConfig {
                path,
                seen,
                load: Box::new(from_file),
            });
            let options = server::ServeOptions {
                port,
                lang,
                filter,
                watch,
            };
            server::serve(&cli.out, config, options).await?;
        }
        Command::ReviseTags { yes, taxonomy } => {
            if taxonomy.is_some() {
                config.tags.taxonomy = taxonomy;
            }
            let mut db = open_db(&cli.out)?;
            let review = review_tags(&mut db, &config, yes, true, false, &|text: &str| {
                println!("{text}")
            })
            .await;
            finish(&db, &cli.out, &config)?;
            if let Some(error) = &review.error {
                bail!("the tag review failed: {error}");
            }
            println!("Tag review: {}.", review.line());
            if !review.revisions.is_empty() {
                let ids: Vec<String> = review.revisions.iter().map(i64::to_string).collect();
                println!(
                    "To revert it: tabkeeper undo (revision{} {}).",
                    if ids.len() == 1 { "" } else { "s" },
                    ids.join(" and ")
                );
            }
            if let Some(error) = &review.tree_error {
                bail!("putting tags in the tree failed: {error}");
            }
        }
        Command::Undo => {
            let mut db = open_db(&cli.out)?;
            match db
                .undo_last_review()
                .context("the undo failed, so nothing was changed")?
            {
                Some((revisions, changes)) => {
                    finish(&db, &cli.out, &config)?;
                    let ids: Vec<String> = revisions.iter().map(i64::to_string).collect();
                    println!(
                        "Undid the last tag review: revision{} {} ({changes} changes).",
                        if revisions.len() == 1 { "" } else { "s" },
                        ids.join(" and ")
                    );
                }
                None => println!("No tag review to undo."),
            }
        }
        Command::Report { json } => {
            let db = open_db(&cli.out)?;
            match db.latest_run_report()? {
                Some(saved) if json => println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::from_str::<serde_json::Value>(&saved)?)?
                ),
                Some(saved) => print!("{}", report::text(&serde_json::from_str(&saved)?)),
                None => {
                    println!("No runs recorded yet. Tags so far:\n");
                    print!(
                        "{}",
                        render::report(&tags::count_tree(&db.tags()?, &db.tag_links()?))
                    );
                }
            }
        }
        Command::Replay {
            file,
            recorded_prompts,
        } => replay(&config, &file, recorded_prompts).await?,
        Command::TagFromSummaries => {
            let mut db = open_db(&cli.out)?;
            let llm = llm::OpenAiCompatible::new(&config.llm)?;
            db.forget_import_tags()?;
            let pass = pipeline::tag_waiting_pages(&mut db, &llm, &config, false).await;
            render::render_all(&db, &cli.out, config.notes.title, config.tags.style)?;
            let pass = pass?;
            println!(
                "Tagged {} pages from their titles and summaries; {} failed and have no tags.",
                pass.tagged, pass.failed
            );
        }
        Command::Config => {
            match (&config_path, config::default_path()) {
                (Some(p), _) => println!("Using config file {}.", p.display()),
                (None, Some(p)) => println!(
                    "No config file; using defaults. Create {} to change them.",
                    p.display()
                ),
                (None, None) => println!("No config file; using defaults."),
            }
            print!("\nExample config:\n\n{}", config::EXAMPLE);
        }
        Command::ConnectBrowsers | Command::NativeHost { .. } => {
            unreachable!("handled before the config is read")
        }
    }
    Ok(())
}

/// Sends the review requests of a trace file again, `run.concurrency` at a
/// time, and prints each line with the new reply or error in place of the
/// old one, in the file's order, and the request's time in `seconds`. A
/// request gets the current system prompt
/// for its name unless `recorded_prompts` is set or the prompt is made per
/// request.
async fn replay(config: &Config, file: &Path, recorded_prompts: bool) -> Result<()> {
    use futures_util::stream::{self, StreamExt};
    use llm::Reviewer;
    let text = std::fs::read_to_string(file).with_context(|| format!("couldn't read {}", file.display()))?;
    let mut cases: Vec<serde_json::Value> = Vec::new();
    for (n, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let case: serde_json::Value = serde_json::from_str(line)
            .with_context(|| format!("line {} of {} isn't JSON", n + 1, file.display()))?;
        if !case["schema"].is_object() {
            bail!("line {} of {} has no schema", n + 1, file.display());
        }
        cases.push(case);
    }
    let reviewer = llm::OpenAiCompatible::new(&config.reconcile.llm_config(&config.llm))?;
    let reviewer = &reviewer;
    let mut replies = stream::iter(cases.into_iter().map(|mut case| async move {
        let name = case["name"].as_str().unwrap_or_default().to_string();
        let user = case["user"].as_str().unwrap_or_default().to_string();
        let system = match vocab::system_prompt(&name, config.tags.max_per_page) {
            Some(current) if !recorded_prompts => current,
            _ => case["system"].as_str().unwrap_or_default().to_string(),
        };
        let started = std::time::Instant::now();
        let result = reviewer
            .ask_json(&system, &user, &name, case["schema"].clone())
            .await;
        // Retries included: a request's own time, which a run's wall-clock
        // time hides (concurrency, other work on the machine).
        let seconds = (started.elapsed().as_secs_f64() * 100.0).round() / 100.0;
        if let Some(fields) = case.as_object_mut() {
            fields.remove("reply");
            fields.remove("error");
            fields.insert("system".to_string(), serde_json::json!(system));
            fields.insert("seconds".to_string(), serde_json::json!(seconds));
            match result {
                Ok(reply) => fields.insert("reply".to_string(), reply),
                Err(err) => fields.insert("error".to_string(), serde_json::json!(format!("{err:#}"))),
            };
        }
        case
    }))
    .buffered(config.run.concurrency.max(1));
    while let Some(case) = replies.next().await {
        println!("{case}");
    }
    Ok(())
}

/// Runs the tag review and asks which changes to apply: first merges and
/// splits, then, with hierarchical tags, where tags go in the tree, which
/// needs the merged and split tags. A failure is reported, not returned: the
/// run's pages are saved either way.
/// `on_demand`: run by `revise-tags` rather than at the end of an import.
/// `progress_to_stderr`: progress lines go to stderr, as `say` sends them.
async fn review_tags(
    db: &mut Db,
    config: &Config,
    yes: bool,
    on_demand: bool,
    progress_to_stderr: bool,
    say: &dyn Fn(&str),
) -> report::ReviewReport {
    let llm_config = config.reconcile.llm_config(&config.llm);
    let mut outcome = report::ReviewReport {
        model: llm_config.model.clone(),
        // Without one, each revision is undone on its own.
        review: db.next_review().ok(),
        ..Default::default()
    };
    let reviewer = match llm::OpenAiCompatible::new(&llm_config) {
        Ok(reviewer) => reviewer,
        Err(err) => {
            outcome.error = Some(format!("{err:#}"));
            return outcome;
        }
    };
    // Pages imported without tags get them first, as their import would
    // have given them; the review reads them as it reads an import's tags.
    // Until every one of them is tagged, the review waits.
    if let Err(err) = tag_waiting(db, config, progress_to_stderr, say, &mut outcome).await {
        outcome.error = Some(format!("{err:#}"));
        return outcome;
    }
    // Without embeddings, only plural/singular pairs are checked.
    let embedder = if config.embeddings.enabled {
        embed::OpenAiEmbedder::new(&config.embeddings, &config.llm).ok()
    } else {
        None
    };
    let mut usable = embedder.as_ref();
    if let Some(e) = usable {
        if let Err(err) = embed::check(e).await {
            say(&format!(
                "Warning: embeddings are unavailable ({err:#}); the review only checks plural/singular pairs."
            ));
            usable = None;
        }
    }

    if config.reconcile.vocabulary {
        match usable {
            None => say("Building the vocabulary needs embeddings; the tags were left as they are."),
            Some(embedder) => {
                vocabulary_review(db, config, &reviewer, embedder, yes, on_demand, say, &mut outcome).await
            }
        }
    } else {
        match reconcile::review(db, &reviewer, usable, &config.reconcile, say).await {
            Ok(review) => {
                outcome.merge_candidates = review.merge_candidates;
                outcome.split_candidates = review.split_candidates;
                if usable_or_fail(
                    &mut outcome,
                    &review.failed_requests,
                    review.proposed.is_empty(),
                    false,
                    say,
                ) {
                    decide_and_apply(
                        db,
                        &review.proposed,
                        "The tag review proposes these changes:",
                        yes,
                        say,
                        &mut outcome,
                        false,
                    );
                }
            }
            Err(err) => outcome.error = Some(format!("{err:#}")),
        }
    }

    if config.tags.style == config::TagStyle::Hierarchical && outcome.error.is_none() {
        // Placing a first tree is many requests; without anyone to approve
        // them, they wait for a run that can ask.
        // The taxonomy only matters for the tree, so only the tree needs it.
        let taxonomy = config
            .tags
            .taxonomy
            .as_deref()
            .map(tree::Taxonomy::load)
            .transpose();
        if let Err(err) = &taxonomy {
            outcome.tree_error = Some(format!("{err:#}"));
        }
        if let Ok(taxonomy) = taxonomy
            && (yes || std::io::stdin().is_terminal())
        {
            let max_depth = config.tags.max_depth;
            match tree::place(
                db,
                &reviewer,
                usable,
                &config.reconcile,
                max_depth,
                taxonomy.as_ref(),
                say,
            )
            .await
            {
                Ok(placement) => {
                    if usable_or_fail(
                        &mut outcome,
                        &placement.failed_requests,
                        placement.proposed.is_empty(),
                        true,
                        say,
                    ) {
                        decide_and_apply(
                            db,
                            &placement.proposed,
                            "Placing tags in the tag tree:",
                            yes,
                            say,
                            &mut outcome,
                            true,
                        );
                    }
                }
                Err(err) => outcome.tree_error = Some(format!("{err:#}")),
            }
        }
        match db.topic_tags() {
            // Locked tags stay where they are.
            Ok(tags) => outcome.unplaced = tags.iter().filter(|t| !t.placed && !t.locked).count(),
            Err(err) => say(&format!(
                "Warning: couldn't count the tags outside the tree: {err:#}"
            )),
        }
    }
    outcome.usage = llm::Reviewer::usage(&reviewer);
    outcome.embed_usage = embedder.as_ref().map(embed::Embedder::usage).unwrap_or_default();
    outcome
}

/// Tags the pages an import summarized without tags, from their titles and
/// summaries, with the import's model (`[llm]`), and records it in `outcome`.
async fn tag_waiting(
    db: &mut Db,
    config: &Config,
    progress_to_stderr: bool,
    say: &dyn Fn(&str),
    outcome: &mut report::ReviewReport,
) -> Result<()> {
    let waiting = db.count_waiting_for_tags()?;
    if waiting == 0 {
        return Ok(());
    }
    say(&format!(
        "Tagging {} from their titles and summaries, with {}.",
        reconcile::count(waiting, "page", "pages"),
        config.llm.model
    ));
    let tagger = llm::OpenAiCompatible::new(&config.llm)?;
    let pass = pipeline::tag_waiting_pages(db, &tagger, config, progress_to_stderr).await;
    let done = pass.as_ref().copied().unwrap_or_default();
    outcome.tagging = Some(report::TaggingReport {
        model: config.llm.model.clone(),
        usage: llm::Reviewer::usage(&tagger),
        tagged: done.tagged,
        failed: done.failed,
    });
    pass.context("tagging the pages imported without tags failed")?;
    Ok(())
}

/// A declined or undone retag is proposed again at the end of an import only
/// once the archive has grown this much since; `revise-tags` always runs it.
const RETAG_AGAIN_GROWTH: f64 = 1.5;

/// A retag that would leave more than this share of the pages without topic
/// tags isn't proposed: in an archive with few pages per topic, most tags
/// have fewer than `min_support` pages and would be dropped. A real archive
/// has many pages on topics of their own, which rightly stay untagged: on a
/// test set with a quarter of such pages, a good retag left 23-27% untagged.
const RETAG_MAX_UNTAGGED: f64 = 0.5;

/// Whether a page's new tags differ from its old ones (`None`: it had none).
/// Their order counts: the first is the broadest, the page's main topic.
fn tags_change(new: &[(String, String)], old: Option<&Vec<String>>) -> bool {
    let old = old.into_iter().flatten().map(String::as_str);
    !new.iter().map(|(name, _)| name.as_str()).eq(old)
}

/// Builds the vocabulary from the whole archive, shows it, and asks whether
/// to retag the pages from it.
#[allow(clippy::too_many_arguments)]
async fn vocabulary_review(
    db: &mut Db,
    config: &Config,
    reviewer: &llm::OpenAiCompatible,
    embedder: &embed::OpenAiEmbedder,
    yes: bool,
    on_demand: bool,
    say: &dyn Fn(&str),
    outcome: &mut report::ReviewReport,
) {
    let done = match db.status_counts() {
        Ok(counts) => counts.done,
        Err(err) => {
            outcome.error = Some(format!("{err:#}"));
            return;
        }
    };
    // Pages in the archive when a retag was last declined or undone.
    let declined_at = match db.tag_decision_keys("retag:") {
        Ok(keys) => keys
            .iter()
            .filter_map(|k| k.strip_prefix("retag:")?.parse::<usize>().ok())
            .max(),
        Err(err) => {
            outcome.error = Some(format!("{err:#}"));
            return;
        }
    };
    if let Some(n) = declined_at
        && !on_demand
        && (done as f64) < n as f64 * RETAG_AGAIN_GROWTH
    {
        say(&format!(
            "The retag declined or skipped at {n} pages is proposed again at {} pages; `tabkeeper revise-tags` runs it now.",
            (n as f64 * RETAG_AGAIN_GROWTH).ceil()
        ));
        return;
    }
    let trial = match vocab::Trial::from_env() {
        Ok(trial) => trial,
        Err(err) => {
            outcome.error = Some(format!("{err:#}"));
            return;
        }
    };
    let r = &config.reconcile;
    let settings = vocab::Settings {
        cluster_similarity: r.cluster_similarity,
        min_support: r.min_support,
        candidates: r.candidates,
        max_tags: config.tags.max_per_page,
        concurrency: config.run.concurrency,
        umbrellas: r.umbrellas,
        umbrella_similarity: r.umbrella_similarity,
        trial,
    };
    let retag = match vocab::retag(db, reviewer, embedder, &settings, say).await {
        Ok(retag) => retag,
        Err(err) => {
            outcome.error = Some(format!("{err:#}"));
            return;
        }
    };
    let before = &retag.before;
    // Only pages whose tags change.
    let changed: Vec<db::PageTags> = retag
        .assignments
        .iter()
        .filter(|(page, tags)| tags_change(tags, before.get(page)))
        .map(|(page, tags)| db::PageTags {
            page: *page,
            tags: tags.clone(),
        })
        .collect();
    if !usable_or_fail(
        outcome,
        &retag.failed_requests,
        retag.vocabulary.is_empty(),
        false,
        say,
    ) || changed.is_empty()
    {
        return;
    }
    outcome.vocabulary_size = retag.vocabulary.len();
    let in_use: std::collections::HashSet<&str> = before.values().flatten().map(String::as_str).collect();
    say(&format!(
        "\nThe vocabulary built from all {} pages:",
        before.len()
    ));
    for t in &retag.vocabulary {
        say(&format!("  {:>4}  {:<28} {}", t.pages, t.name, t.description));
    }
    for (umbrella, parts) in &retag.umbrellas {
        say(&format!(
            "  ({umbrella}: put first on the pages of {})",
            parts.join(", ")
        ));
    }
    for (word, groups) in &retag.checked {
        let verdict = match retag.ambiguous.iter().find(|(w, _)| w == word) {
            Some((_, names)) if names.len() > 1 => format!("several meanings: {}", names.join(", ")),
            // No other meaning had a tag of its own.
            Some(_) => format!("several meanings; pages of the others were tagged again without {word}"),
            None => "one meaning".into(),
        };
        say(&format!(
            "  ({word}: {verdict}; groups starting with {})",
            groups.join(" | ")
        ));
    }
    if retag.untagged > 0 {
        say(&format!(
            "  {} pages fit none of these tags and will have no topic tags.",
            retag.untagged
        ));
    }
    if retag.untagged as f64 > before.len() as f64 * RETAG_MAX_UNTAGGED {
        let why = format!(
            "it would leave {} of {} pages without topic tags, too few pages share a topic yet",
            retag.untagged,
            before.len()
        );
        // Run by hand in a terminal, the retag is shown with a warning and
        // you decide. It isn't applied unseen: with --yes, without a
        // terminal, or at the end of an import.
        if on_demand && !yes && std::io::stdin().is_terminal() {
            say(&format!("Warning: {why}."));
        } else {
            say(&if on_demand {
                format!(
                    "The retag isn't applied: {why}. Run `tabkeeper revise-tags` in a terminal, without --yes, \
                     to see it and decide."
                )
            } else {
                format!(
                    "The retag isn't proposed: {why}. It is proposed again at {} pages; `tabkeeper revise-tags` \
                     shows it now.",
                    (done as f64 * RETAG_AGAIN_GROWTH).ceil()
                )
            });
            // Counts as declined, so the growth rule applies.
            if let Err(err) = db.set_tag_decision(&format!("retag:{done}"), "too_few_pages", "llm") {
                say(&format!("Warning: couldn't remember the skipped retag: {err:#}"));
            }
            return;
        }
    }
    let proposal = reconcile::Proposed {
        description: format!(
            "retag  {} of {} pages from these {} tags (now {} tags in use)",
            changed.len(),
            before.len(),
            retag.vocabulary.len(),
            in_use.len()
        ),
        change: db::TagChange::Retag {
            pages: changed,
            descriptions: retag
                .vocabulary
                .iter()
                .map(|t| (t.name.clone(), t.description.clone()))
                .collect(),
        },
        decision_keys: vec![format!("retag:{done}")],
    };
    let revisions = outcome.revisions.len();
    decide_and_apply(
        db,
        &[proposal],
        "Retagging from the vocabulary:",
        yes,
        say,
        outcome,
        false,
    );
    // An applied retag replaces any declined one.
    if outcome.revisions.len() > revisions
        && let Err(err) = db.forget_tag_decisions("retag:")
    {
        say(&format!("Warning: couldn't forget a declined retag: {err:#}"));
    }
}

/// Records failed review requests. When they leave nothing to propose, the
/// step failed; otherwise it goes on with what it has. Returns whether to go
/// on. The tree step comes after merges and splits may have been applied, so
/// its failure is reported on its own.
fn usable_or_fail(
    outcome: &mut report::ReviewReport,
    failed: &[String],
    nothing: bool,
    tree_step: bool,
    say: &dyn Fn(&str),
) -> bool {
    outcome.failed_requests += failed.len();
    let Some(first) = failed.first() else {
        return true;
    };
    if nothing {
        if tree_step {
            outcome.tree_error = Some(first.clone());
        } else {
            outcome.error = Some(first.clone());
        }
        return false;
    }
    say(&format!(
        "Warning: {} of the review's requests failed (first: {first}); those tags are checked again next time.",
        failed.len()
    ));
    true
}

/// Lists the proposed changes, asks which to apply, and applies them as one
/// revision.
fn decide_and_apply(
    db: &mut Db,
    proposed: &[reconcile::Proposed],
    heading: &str,
    yes: bool,
    say: &dyn Fn(&str),
    outcome: &mut report::ReviewReport,
    tree_step: bool,
) {
    if proposed.is_empty() {
        return;
    }
    outcome.proposed += proposed.len();
    say(&format!("\n{heading}"));
    for (i, p) in proposed.iter().enumerate() {
        say(&format!("  {:>2}. {}", i + 1, p.description));
    }
    let chosen: Vec<bool> = if yes {
        vec![true; proposed.len()]
    } else if !std::io::stdin().is_terminal() {
        outcome.not_asked += proposed.len();
        return;
    } else {
        match ask_which(proposed.len()) {
            Some(chosen) => chosen,
            // No answer: nothing is applied, and nothing counts as declined.
            None => {
                outcome.not_asked += proposed.len();
                return;
            }
        }
    };

    let mut apply = Vec::new();
    let mut keys = Vec::new();
    for (p, keep) in proposed.iter().zip(&chosen) {
        if *keep {
            apply.push(p.change.clone());
            keys.push(p.decision_keys.clone());
        } else {
            outcome.declined += 1;
            for key in &p.decision_keys {
                if let Err(err) = db.set_tag_decision(key, "declined", "user") {
                    say(&format!("Warning: couldn't remember a declined change: {err:#}"));
                }
            }
        }
    }
    // A placement whose path goes through a tag whose own placement was
    // declined would put that tag in the tree anyway; it waits for the next
    // review.
    let declined_tags: HashSet<i64> = proposed
        .iter()
        .zip(&chosen)
        .filter(|(_, keep)| !**keep)
        .filter_map(|(p, _)| match &p.change {
            db::TagChange::Place { tags, .. } => Some(tags.clone()),
            _ => None,
        })
        .flatten()
        .collect();
    if !declined_tags.is_empty() {
        let names: HashSet<String> = db
            .tags()
            .map(|rows| {
                rows.into_iter()
                    .filter(|t| declined_tags.contains(&t.id))
                    .map(|t| t.name)
                    .collect()
            })
            .unwrap_or_default();
        let mut i = 0;
        while i < apply.len() {
            let through = matches!(&apply[i], db::TagChange::Place { parent, .. } if parent.iter().any(|p| names.contains(p)));
            if through {
                apply.remove(i);
                keys.remove(i);
                outcome.held_back += 1;
            } else {
                i += 1;
            }
        }
    }
    if apply.is_empty() {
        return;
    }
    match db.apply_reviewed_changes(&apply, &keys, outcome.review) {
        Ok(applied) => {
            outcome.revisions.extend(applied.revision);
            let failed: HashSet<usize> = applied.failed.iter().map(|(i, _)| *i).collect();
            for (_, change) in apply.iter().enumerate().filter(|(i, _)| !failed.contains(i)) {
                outcome.count_applied(change);
            }
            for (i, reason) in applied.failed {
                let description = proposed
                    .iter()
                    .find(|p| p.change == apply[i])
                    .map_or("a change", |p| p.description.as_str());
                outcome.failed.push(format!(
                    "{}: {reason}",
                    description.split_whitespace().collect::<Vec<_>>().join(" ")
                ));
            }
        }
        Err(err) => {
            let error = Some(format!("applying the changes: {err:#}"));
            if tree_step {
                outcome.tree_error = error;
            } else {
                outcome.error = error;
            }
        }
    }
}

/// Asks which of `n` numbered changes to apply: all (the default), none, or
/// all except the listed numbers. Asked on stderr, so --json output stays
/// clean. `None` if there was no answer.
fn ask_which(n: usize) -> Option<Vec<bool>> {
    loop {
        eprint!("Apply them? [Y]es, [n]o, or the numbers to skip (e.g. 2,5): ");
        let mut answer = String::new();
        // End of input (Ctrl-D) or an error: no answer.
        if !matches!(std::io::stdin().read_line(&mut answer), Ok(read) if read > 0) {
            eprintln!();
            return None;
        }
        match parse_choice(&answer, n) {
            Some(chosen) => return Some(chosen),
            None => eprintln!("Please answer y, n, or numbers between 1 and {n}."),
        }
    }
}

fn parse_choice(answer: &str, n: usize) -> Option<Vec<bool>> {
    match answer.trim().to_lowercase().as_str() {
        "" | "y" | "yes" | "a" | "all" => Some(vec![true; n]),
        "n" | "no" | "none" => Some(vec![false; n]),
        numbers => {
            let mut chosen = vec![true; n];
            for part in numbers
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|p| !p.is_empty())
            {
                let i: usize = part.parse().ok()?;
                *chosen.get_mut(i.checked_sub(1)?)? = false;
            }
            Some(chosen)
        }
    }
}

fn open_db(out: &Path) -> Result<Db> {
    std::fs::create_dir_all(out).with_context(|| format!("creating {}", out.display()))?;
    Db::open(&out.join("tabkeeper.db"))
}

/// Renders the notes and prints what's in the archive.
fn finish(db: &Db, out: &Path, config: &Config) -> Result<()> {
    let rendered = render::render_all(db, out, config.notes.title, config.tags.style)?;
    let counts = db.status_counts()?;
    let causes = db.failure_kinds()?;
    if !causes.is_empty() {
        let list: Vec<String> = causes
            .iter()
            .map(|(kind, n)| format!("{} {n}", kind.replace('_', " ")))
            .collect();
        println!("\nUnreachable or failed pages by cause: {}.", list.join(" · "));
    }
    println!(
        "\n{} notes in {}. Pages: {} done, {} unreachable, {} failed, {} pending.",
        rendered.notes,
        out.display(),
        counts.done,
        counts.unreachable,
        counts.failed,
        counts.pending
    );
    Ok(())
}

/// The filter with the rules added by the browser extension, kept in the
/// archive, if there is one.
fn with_added_rules(filter: filter::Filter, out: &std::path::Path) -> Result<filter::Filter> {
    let path = out.join("tabkeeper.db");
    if !path.exists() {
        return Ok(filter);
    }
    // Read only, as a dry run writes nothing. An archive from before the
    // lists has none; any other failure stops the import rather than let
    // pages the lists leave out through.
    let added = match db::Db::open_read_only(&path)?.added_filter_rules() {
        Ok(added) => added,
        Err(err) if format!("{err:#}").contains("no such table: filter_rules") => Vec::new(),
        Err(err) => return Err(err.context("reading the block and allow lists kept in the archive")),
    };
    Ok(filter.with_added(&added))
}

#[cfg(test)]
mod tests {
    use super::{parse_choice, tags_change};

    #[test]
    fn reordered_tags_are_a_change() {
        let new = |names: &[&str]| -> Vec<(String, String)> {
            names.iter().map(|n| (n.to_string(), String::new())).collect()
        };
        let old = vec!["violin".to_string(), "music".to_string()];
        assert!(!tags_change(&new(&["violin", "music"]), Some(&old)));
        assert!(tags_change(&new(&["music", "violin"]), Some(&old)));
        assert!(tags_change(&new(&["violin"]), Some(&old)));
        assert!(tags_change(&new(&["music"]), None));
        assert!(!tags_change(&new(&[]), None));
    }

    #[test]
    fn approval_answers() {
        assert_eq!(parse_choice("\n", 3), Some(vec![true, true, true]));
        assert_eq!(parse_choice("n", 3), Some(vec![false, false, false]));
        assert_eq!(parse_choice("2, 3", 3), Some(vec![true, false, false]));
        assert_eq!(parse_choice("4", 3), None);
        assert_eq!(parse_choice("0", 3), None);
        assert_eq!(parse_choice("maybe", 3), None);
    }
}
