use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use anyhow::{Context, Result};
use futures_util::future::ready;
use futures_util::stream::{self, StreamExt};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::config::{Config, TagConfig};
use crate::db::{Db, DonePage, PageResult, PendingPage};
use crate::extract::{extract, html_title};
use crate::fetch::Fetcher;
use crate::filter::Filter;
use crate::llm::{
    LangMode, Llm, PageRejected, PageSummary, PageTag, Reviewer, SummaryRequest, tag_system_prompt,
    tags_schema, user_prompt,
};
use crate::progress::Progress;
use crate::tags::normalize_name;

/// Reserved tags for the stub notes of pages without a summary.
pub const UNREACHABLE_TAG: &str = "status/unreachable";
pub const FAILED_TAG: &str = "status/failed";

enum Stub {
    /// The page couldn't be loaded (404, dead domain, timeout, blocked).
    Unreachable,
    /// The page loaded but couldn't be summarized (PDF, invalid model reply).
    Failed,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub done: usize,
    pub failed: usize,
    pub unreachable: usize,
    /// Pending pages the filter excludes; they stay pending.
    pub filtered: usize,
    /// Pages whose text was cut to fit `llm.max_input_chars`.
    pub pages_cut: usize,
    /// Pages that were sent to the model (done, or failed at the model).
    pub model_pages: usize,
    /// Unreachable and failed pages of this run by cause, e.g. `not_found`.
    pub causes: std::collections::BTreeMap<String, usize>,
}

/// Limits on what a run may spend; it stops starting pages once one is reached.
#[derive(Debug, Default, Clone, Copy)]
pub struct Budget {
    /// Input plus output tokens of the summaries.
    pub max_tokens: Option<u64>,
    /// US dollars, using the prices in the config.
    pub max_cost: Option<f64>,
}

/// Why a run ended before all pending pages were processed.
#[derive(Debug)]
pub enum Stop {
    /// A problem that would affect every page; the run should exit with an error.
    Error(anyhow::Error),
    /// A --max-tokens or --max-cost limit was reached.
    Budget(String),
}

/// What a run did. Returned even when the run stopped early, so it can be
/// reported.
#[derive(Debug, Default)]
pub struct RunSummary {
    pub stats: Stats,
    /// Time spent fetching pages, added up over all pages.
    pub fetch_secs: f64,
    /// Time spent waiting for summaries, added up over all pages.
    pub model_secs: f64,
    pub stop: Option<Stop>,
}

/// What happened to one page.
enum Outcome {
    Done(String),
    /// Saved as a stub note: the cause, and what happened.
    Unreachable(&'static str, String),
    /// Saved as a stub note and recorded as failed; the page is skipped until
    /// `--retry-failed`.
    Failed(&'static str, String),
    /// Every page would fail (e.g. the LLM server is down): stop the run. The
    /// page stays pending.
    Fatal(anyhow::Error),
    /// Saved as failed, and the run should stop: too many pages in a row
    /// failed at the model.
    FailedAndStop(&'static str, String, anyhow::Error),
    /// Not saved: the page waits again, to be read anew (`SaveGate`).
    Waits,
    /// Not read further nor saved: a rule added during the run leaves it out
    /// (`SaveGate::wanted`).
    LeftOut,
}

/// Limits how many pages are fetched from one domain at the same time.
struct DomainLimiter {
    per_domain: usize,
    semaphores: RefCell<HashMap<String, Arc<Semaphore>>>,
}

impl DomainLimiter {
    async fn acquire(&self, url: &str) -> OwnedSemaphorePermit {
        let host = url::Url::parse(url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_default();
        let semaphore = self
            .semaphores
            .borrow_mut()
            .entry(host)
            .or_insert_with(|| Arc::new(Semaphore::new(self.per_domain)))
            .clone();
        semaphore
            .acquire_owned()
            .await
            .expect("semaphores are never closed")
    }
}

/// What to process and how, for one run.
pub struct RunOptions<'a> {
    pub config: &'a Config,
    pub lang: &'a LangMode,
    pub filter: &'a Filter,
    /// Process at most this many pages.
    pub limit: Option<usize>,
    pub budget: Budget,
    /// Print progress to stderr, keeping stdout for a JSON report.
    pub progress_to_stderr: bool,
    /// Write each archived page's note as soon as the page is saved, not
    /// only when the notes are rendered after the run.
    pub notes: Option<NoteWriting<'a>>,
    /// Each page's result is saved through this, if given.
    pub saving: Option<&'a dyn SaveGate>,
    /// A run of `serve`, where tabs of pages that keep failing are sent again
    /// and again: pages tried before go after the new ones, those that failed
    /// at the model before and fail there again weigh less toward stopping
    /// the run (`RETRIES_PER_FAILURE`), and a stop says to send the tabs
    /// again. For `import` (false), pages go in the order they came, every
    /// failure counts in full, as `--retry-failed` checks a fix, and a stop
    /// says to run again with it.
    pub for_server: bool,
}

/// Holds back saving a page that should be read again first: `tabkeeper
/// serve`'s, when the browser sent a newer copy of the page while it was
/// being archived.
///
/// A page is saved in a write transaction begun before the gate is tried, so
/// while the gate's lock is held the save never waits for another program's
/// write, and whatever else takes that lock never waits behind one.
pub trait SaveGate {
    /// Runs `save`, which saves what came of `url`'s page and commits, with
    /// the gate's lock held, unless the page should wait again instead
    /// (`Some(Ok(false))`, and `save` isn't run). `None` if the lock is held
    /// elsewhere: the save waits (`wait`) and tries again.
    /// `found` is where the page was found, for the filter's group rules.
    fn try_save(
        &self,
        url: &str,
        found: crate::filter::Found,
        save: &mut dyn FnMut() -> Result<()>,
    ) -> Option<Result<bool>>;
    /// Waits until the gate's lock may be free.
    fn wait(&self);
    /// Whether a page at this address may still be read and archived: false
    /// once a rule added during the run leaves it out. Asked before a page
    /// is fetched, and of the address its fetch ended at.
    fn wanted(&self, _url: &str, _found: crate::filter::Found) -> bool {
        true
    }
}

/// Where and how a page's note is written as soon as the page is saved
/// (`tabkeeper serve`, so a browser tab can close once its note is there).
#[derive(Clone, Copy)]
pub struct NoteWriting<'a> {
    pub out: &'a std::path::Path,
    pub title: crate::config::TitleStyle,
    pub tags: crate::config::TagStyle,
}

#[cfg(test)]
impl RunSummary {
    /// The counts, or the error if the run stopped on one (a budget stop isn't an error).
    pub fn into_result(self) -> Result<Stats> {
        match self.stop {
            Some(Stop::Error(err)) => Err(err),
            _ => Ok(self.stats),
        }
    }
}

/// Processes pending pages, several at a time. Each page is saved as soon as
/// it is done, so an interrupted run continues where it stopped.
pub async fn process_pending<F: Fetcher, L: Llm>(
    db: &mut Db,
    fetcher: &F,
    llm: &L,
    options: &RunOptions<'_>,
) -> Result<RunSummary> {
    let RunOptions {
        config,
        lang,
        filter,
        limit,
        budget,
        progress_to_stderr,
        notes,
        saving,
        for_server,
    } = *options;
    let mut stats = Stats::default();
    let mut pending = db.pending_pages()?;
    if for_server {
        // Pages tried before after those never tried, so pages that keep
        // failing don't hold up new ones.
        pending.sort_by_key(|page| page.tried_before);
    }
    pending.retain(|page| {
        let allowed = filter.allows_found(&page.url, page.found());
        stats.filtered += usize::from(!allowed);
        allowed
    });
    if let Some(n) = limit {
        pending.truncate(n);
    }

    let progress = Progress::new(pending.len(), progress_to_stderr);
    let run = Run {
        db: RefCell::new(db),
        fetcher,
        llm,
        config,
        lang,
        notes,
        saving,
        domains: DomainLimiter {
            per_domain: config.run.per_domain,
            semaphores: RefCell::default(),
        },
        model_failures: Cell::new(0),
        model_failure_weight: Cell::new(0),
        for_server,
        fetch_secs: Cell::new(0.0),
        model_secs: Cell::new(0.0),
        pages_cut: Cell::new(0),
        model_pages: Cell::new(0),
        spent_before: Cell::new((0, 0.0)),
    };
    run.spent_before.set(run.spent());
    let stats = RefCell::new(stats);
    let fatal: RefCell<Option<(String, anyhow::Error)>> = RefCell::new(None);
    let budget_stop: RefCell<Option<String>> = RefCell::new(None);
    let in_flight = Cell::new(0usize);
    let stopped = Cell::new(false);
    let run = &run;

    // The first pages go one at a time, so the tags they create are there for
    // the pages after them; the rest run concurrently.
    let first = pending.len().min(config.run.sequential_start);
    let (sequential, concurrent) = pending.split_at(first);
    for (pages, concurrency) in [(sequential, 1), (concurrent, config.run.concurrency)] {
        stream::iter(pages)
            .take_while(|_| {
                // Checked before each page starts, so a budget isn't overshot by
                // everything that was already started.
                if !stopped.get() && budget_stop.borrow().is_none() {
                    let finished = {
                        let s = stats.borrow();
                        s.done + s.unreachable + s.failed
                    };
                    if let Some(reason) = run.over_budget(&budget, in_flight.get(), finished) {
                        progress.line(&format!("Stopping: {reason}. Pages already started will finish."));
                        stopped.set(true);
                        *budget_stop.borrow_mut() = Some(reason);
                    }
                }
                ready(!stopped.get())
            })
            .map(|page| {
                in_flight.set(in_flight.get() + 1);
                async move { (page, run.process(page).await) }
            })
            .buffer_unordered(concurrency)
            .for_each(|(page, outcome)| {
                in_flight.set(in_flight.get() - 1);
                let mut stats = stats.borrow_mut();
                let line = match outcome {
                    Outcome::Done(title) => {
                        stats.done += 1;
                        format!("done         {} -> {title}", page.url)
                    }
                    Outcome::Unreachable(kind, why) => {
                        stats.unreachable += 1;
                        *stats.causes.entry(kind.to_string()).or_default() += 1;
                        format!("unreachable  {}: {why}", page.url)
                    }
                    Outcome::Failed(kind, why) => {
                        stats.failed += 1;
                        *stats.causes.entry(kind.to_string()).or_default() += 1;
                        format!("failed       {}: {why}", page.url)
                    }
                    Outcome::FailedAndStop(kind, why, stop) => {
                        stats.failed += 1;
                        *stats.causes.entry(kind.to_string()).or_default() += 1;
                        stopped.set(true);
                        fatal.borrow_mut().get_or_insert((page.url.clone(), stop));
                        format!("failed       {}: {why}", page.url)
                    }
                    Outcome::Fatal(err) => {
                        stopped.set(true);
                        fatal.borrow_mut().get_or_insert((page.url.clone(), err));
                        return ready(());
                    }
                    Outcome::Waits => format!(
                        "again        {}: the browser sent a newer copy meanwhile",
                        page.url
                    ),
                    Outcome::LeftOut => format!("left out     {}: by a rule added during the run", page.url),
                };
                progress.line(&line);
                progress.advance(format!(
                    "{} done, {} unreachable, {} failed",
                    stats.done, stats.unreachable, stats.failed
                ));
                ready(())
            })
            .await;
    }
    progress.finish();

    let mut stats = stats.into_inner();
    stats.pages_cut = run.pages_cut.get();
    stats.model_pages = run.model_pages.get();
    let stop = match (fatal.into_inner(), budget_stop.into_inner()) {
        (Some((url, err)), _) => Some(Stop::Error(err.context(format!(
            "stopped at {url} ({} done, {} unreachable, {} failed so far; run again to continue)",
            stats.done, stats.unreachable, stats.failed
        )))),
        (None, Some(reason)) => Some(Stop::Budget(reason)),
        (None, None) => None,
    };
    Ok(RunSummary {
        stats,
        fetch_secs: run.fetch_secs.get(),
        model_secs: run.model_secs.get(),
        stop,
    })
}

/// Shared state of a run. Pages run concurrently on one task, so the database
/// is only borrowed between awaits, never across one.
struct Run<'r, F, L> {
    db: RefCell<&'r mut Db>,
    fetcher: &'r F,
    llm: &'r L,
    config: &'r Config,
    lang: &'r LangMode,
    notes: Option<NoteWriting<'r>>,
    saving: Option<&'r dyn SaveGate>,
    domains: DomainLimiter,
    /// Pages in a row that failed at the model.
    model_failures: Cell<usize>,
    /// The same pages, weighed: `RETRIES_PER_FAILURE` for a page never
    /// tried, 1 for one tried again in `serve`.
    model_failure_weight: Cell<usize>,
    /// `RunOptions::for_server`.
    for_server: bool,
    fetch_secs: Cell<f64>,
    model_secs: Cell<f64>,
    pages_cut: Cell<usize>,
    model_pages: Cell<usize>,
    /// Tokens and cost already spent when the pages started; not part of
    /// what a page costs.
    spent_before: Cell<(u64, f64)>,
}

/// After this many pages in a row fail at the model, the problem is most
/// likely the model or its settings rather than the pages, so the run stops.
/// The pages keep their failed stubs, so a run can't get stuck on pages that
/// really are bad; --retry-failed brings them back after a settings fix.
const MODEL_FAILURE_STREAK: usize = 5;
/// In `serve`, how many pages that failed at the model before and fail again
/// (`RunOptions::for_server`) weigh as much, toward that stop, as one page never tried: tabs of
/// pages that keep failing come with every send, but a model that's really
/// broken still stops the run, after 4 times as many.
const RETRIES_PER_FAILURE: usize = 4;

impl<F: Fetcher, L: Llm> Run<'_, F, L> {
    /// Whether starting another page could cross a budget limit: the tokens
    /// and cost so far, plus what the `in_flight` pages will likely add at
    /// the average of the `finished` ones.
    fn over_budget(&self, budget: &Budget, in_flight: usize, finished: usize) -> Option<String> {
        let (tokens, cost) = self.spent();
        let (tokens_before, cost_before) = self.spent_before.get();
        // What the running pages will likely add, at the average of the
        // finished ones, not counting what was spent before pages started.
        let still_running = |used: f64| match finished {
            0 => 0.0,
            n => used / n as f64 * in_flight as f64,
        };
        let (tokens_by_pages, cost_by_pages) = ((tokens - tokens_before) as f64, cost - cost_before);
        if let Some(max) = budget.max_tokens {
            if tokens >= max {
                return Some(format!("the token limit was reached ({tokens} of {max})"));
            }
            let coming = still_running(tokens_by_pages);
            if tokens as f64 + coming >= max as f64 {
                return Some(format!(
                    "the token limit would be reached by the pages already running ({tokens} used, about {coming:.0} \
                     more coming, limit {max})"
                ));
            }
        }
        if let Some(max) = budget.max_cost {
            if cost >= max {
                return Some(format!("the cost limit was reached (${cost:.2} of ${max:.2})"));
            }
            let coming = still_running(cost_by_pages);
            if cost + coming >= max {
                return Some(format!(
                    "the cost limit would be reached by the pages already running (${cost:.2} spent, about \
                     ${coming:.2} more coming, limit ${max:.2})"
                ));
            }
        }
        None
    }

    /// Tokens and cost of the run's summaries so far.
    fn spent(&self) -> (u64, f64) {
        let summaries = self.llm.usage();
        let cost = self
            .config
            .llm
            .prices()
            .cost(summaries.input_tokens, summaries.output_tokens);
        (summaries.total_tokens(), cost)
    }

    async fn process(&self, page: &PendingPage) -> Outcome {
        match self.try_process(page).await {
            Ok(outcome) => outcome,
            Err(err) => Outcome::Fatal(err),
        }
    }

    /// Saves what came of a page with `save`, through the run's `SaveGate`
    /// if it has one. False: the page waits again, and nothing was saved.
    fn save(
        &self,
        page: &PendingPage,
        db: &mut Db,
        mut save: impl FnMut(&mut Db) -> Result<()>,
    ) -> Result<bool> {
        let Some(gate) = self.saving else {
            save(db)?;
            return Ok(true);
        };
        loop {
            // The archive's write lock first: waiting for another program's
            // write, the worker doesn't hold the gate's lock.
            db.begin_write()?;
            let tried = gate.try_save(&page.url, page.found(), &mut || {
                save(db)?;
                db.commit()
            });
            match tried {
                Some(Ok(true)) => return Ok(true),
                Some(Ok(false)) => {
                    db.rollback()?;
                    return Ok(false);
                }
                Some(Err(err)) => {
                    // Still open if the save failed before its commit.
                    let _ = db.rollback();
                    return Err(err);
                }
                // The gate's lock is held elsewhere, maybe by a request that
                // waits for this write lock: let it go first.
                None => {
                    db.rollback()?;
                    gate.wait();
                }
            }
        }
    }

    /// `Err` is only for problems that affect every page.
    async fn try_process(&self, page: &PendingPage) -> Result<Outcome> {
        let wanted = |url: &str| self.saving.is_none_or(|gate| gate.wanted(url, page.found()));
        if !wanted(&page.url) {
            return Ok(Outcome::LeftOut);
        }
        let fetched = {
            let _permit = self.domains.acquire(&page.url).await;
            let started = std::time::Instant::now();
            let fetched = self.fetcher.fetch(&page.url).await;
            self.fetch_secs
                .set(self.fetch_secs.get() + started.elapsed().as_secs_f64());
            fetched
        };
        let fetched = match fetched {
            Ok(fetched) => fetched,
            Err(err) => {
                let unreachable = err.kind.is_unreachable();
                let stub = if unreachable {
                    Stub::Unreachable
                } else {
                    Stub::Failed
                };
                if !self.save_stub(page, stub, err.kind.as_str(), &err.message, None)? {
                    return Ok(Outcome::Waits);
                }
                return Ok(if unreachable {
                    Outcome::Unreachable(err.kind.as_str(), err.message)
                } else {
                    Outcome::Failed(err.kind.as_str(), err.message)
                });
            }
        };

        // A redirect may end at an address the rules leave out.
        if !crate::urls::normalize(&fetched.final_url).is_ok_and(|url| wanted(&url))
            && fetched.final_url != page.url
        {
            return Ok(Outcome::LeftOut);
        }
        let extracted = extract(&fetched.html, &fetched.final_url, self.config.llm.max_input_chars);
        // The page's own title, as the tab shows it: the one saved with the
        // link if there is one, else the HTML <title>.
        let html_page_title = html_title(&fetched.html);
        let page_title = page
            .browser_title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string)
            .or_else(|| html_page_title.clone());
        if extracted.truncated {
            self.pages_cut.set(self.pages_cut.get() + 1);
        }
        let title = [Some(extracted.title.as_str()), page.browser_title.as_deref()]
            .into_iter()
            .flatten()
            .find(|t| !t.trim().is_empty())
            .unwrap_or("");
        let detected_lang = whatlang::detect(&extracted.text)
            .filter(|info| info.is_reliable())
            .map(|info| info.lang().eng_name());

        // A page can leave its tags for later even when the run tags pages:
        // the browser extension asks for that page by page. Read now, not
        // when the run listed the waiting pages: a request can change it
        // until the page's summary is asked for.
        let at_import = self.config.tags.at_import && !self.db.borrow().tags_later(page.id)?;
        let request = SummaryRequest {
            url: &page.url,
            title,
            text: &extracted.text,
            lang: self.lang,
            detected_lang,
            tags: at_import.then_some(&self.config.tags),
        };
        self.model_pages.set(self.model_pages.get() + 1);
        let started = std::time::Instant::now();
        let result = self.llm.summarize(&request).await;
        self.model_secs
            .set(self.model_secs.get() + started.elapsed().as_secs_f64());
        let summary = match result {
            Ok(summary) => {
                self.model_failures.set(0);
                self.model_failure_weight.set(0);
                summary
            }
            Err(err) => {
                let Some(rejected) = err.downcast_ref::<PageRejected>() else {
                    return Err(err.context("LLM request failed"));
                };
                let message = format!("{err:#}");
                if !self.save_stub(
                    page,
                    Stub::Failed,
                    rejected.kind,
                    &message,
                    html_page_title.as_deref(),
                )? {
                    return Ok(Outcome::Waits);
                }
                // A page that failed at the model before and fails again says
                // less about the model: in `serve` it weighs a quarter toward
                // stopping the run.
                let light = page.failed_at_model && self.for_server;
                let streak = self.model_failures.get() + 1;
                self.model_failures.set(streak);
                let weight = self.model_failure_weight.get() + if light { 1 } else { RETRIES_PER_FAILURE };
                self.model_failure_weight.set(weight);
                if weight >= MODEL_FAILURE_STREAK * RETRIES_PER_FAILURE {
                    let again = if self.for_server {
                        "send their tabs again to retry the failed pages (the server picks up a changed \
                         config file)"
                    } else {
                        "run again with --retry-failed to retry the failed pages"
                    };
                    let stop = anyhow::anyhow!(
                        "{streak} pages in a row failed at the model, the last one with: {message}. This \
                         usually means a problem with the model or its settings rather than with the pages, \
                         e.g. a parameter the server doesn't accept, or a model that has stopped responding. \
                         Fix it and {again}"
                    );
                    return Ok(Outcome::FailedAndStop(rejected.kind, message, stop));
                }
                return Ok(Outcome::Failed(rejected.kind, message));
            }
        };

        // Resolving and saving happen without an await in between, so two
        // pages can't create the same tag twice.
        let title = summary.title.trim();
        let language = summary.language.trim().to_ascii_lowercase();
        let mut db = self.db.borrow_mut();
        let saved = self.save(page, &mut db, |db| {
            let page_tags = if at_import {
                resolve_tags(db, &summary, &self.config.tags)?
            } else {
                Vec::new()
            };
            let result = PageResult {
                title,
                summary: summary.summary.trim(),
                lang: (!language.is_empty()).then_some(language.as_str()),
                tags: &page_tags,
                page_title: page_title.as_deref(),
            };
            if at_import {
                db.save_result(page.id, &result)
            } else {
                db.save_untagged_result(page.id, &result)
            }
            .context("saving result")
        })?;
        if !saved {
            return Ok(Outcome::Waits);
        }
        // The page is archived: its note follows now, if wanted. A note that
        // can't be written yet is written with the others after the run.
        if let Some(notes) = self.notes
            && let Err(err) = crate::render::render_note(&db, notes.out, page.id, notes.title, notes.tags)
        {
            eprintln!("warning: writing the note of {}: {err:#}", page.url);
        }
        Ok(Outcome::Done(title.to_string()))
    }

    /// Saves a stub note for a page without a summary, so every tab still
    /// shows up in the archive: a title, a sentence saying why, and a
    /// reserved status tag. False if the page waits again instead (`save`).
    /// `html_title` is the page's own `<title>`, when the page loaded.
    fn save_stub(
        &self,
        page: &PendingPage,
        stub: Stub,
        kind: &str,
        message: &str,
        html_title: Option<&str>,
    ) -> Result<bool> {
        let (tag_name, tag_description, not_what) = match stub {
            Stub::Unreachable => (UNREACHABLE_TAG, "Pages that could not be loaded", "loaded"),
            Stub::Failed => (
                FAILED_TAG,
                "Pages that loaded but could not be summarized",
                "summarized",
            ),
        };
        let saved = page
            .browser_title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty());
        let (title, title_note) = match (saved, html_title) {
            (Some(saved), _) => (saved.to_string(), "The title is the one saved with the link."),
            (None, Some(own)) => (own.to_string(), "The title is the page's own."),
            (None, None) => (
                page.url
                    .split_once("://")
                    .map_or(page.url.as_str(), |(_, rest)| rest)
                    .to_string(),
                "The title is the page's address.",
            ),
        };
        let summary =
            format!("This page could not be {not_what} ({message}), so there is no summary. {title_note}");

        let mut db = self.db.borrow_mut();
        self.save(page, &mut db, |db| {
            let tag = match db.find_tag(tag_name)? {
                Some((id, _)) => id,
                None => db.create_tag(tag_name, Some(tag_description))?,
            };
            let tags = [(tag_name.to_string(), tag)];
            let result = PageResult {
                title: &title,
                summary: &summary,
                lang: None,
                tags: &tags,
                page_title: saved.or(html_title),
            };
            match stub {
                Stub::Unreachable => db.save_unreachable(page.id, &result, kind, message),
                Stub::Failed => db.save_failed(page.id, &result, kind, message),
            }
        })
    }
}

/// What tagging the pages waiting for tags did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TagPass {
    pub tagged: usize,
    /// Pages the model couldn't tag: they go on without tags, as a page the
    /// import gave none.
    pub failed: usize,
}

/// Tags the pages an import summarized without tags, from their titles and
/// summaries, as their notes show them: the page prompt's tag rules
/// (`llm::tag_system_prompt`), the page prompt's user message with the title
/// and summary as the page content, and the import's tag resolution, in page
/// order. Each page is saved as its reply comes, so an interrupted pass goes
/// on where it stopped. A page the model can't tag (an invalid reply) goes on
/// without tags, but after `MODEL_FAILURE_STREAK` of them in a row the pass
/// stops with an error and they keep waiting: the model or its settings are
/// the likely problem. So does an error that isn't the page's, such as a
/// server that stopped answering.
pub async fn tag_waiting_pages<R: Reviewer>(
    db: &mut Db,
    llm: &R,
    config: &Config,
    progress_to_stderr: bool,
) -> Result<TagPass> {
    let pages = db.pages_waiting_for_tags()?;
    let mut pass = TagPass::default();
    if pages.is_empty() {
        return Ok(pass);
    }
    let system = tag_system_prompt(&config.tags);
    let system = &system;
    let progress = Progress::new(pages.len(), progress_to_stderr);
    let mut replies = stream::iter(
        pages
            .iter()
            .map(|page| async move { (page, ask_tags(llm, system, page).await) }),
    )
    .buffered(config.run.concurrency.max(1));
    // The pages the model couldn't tag since the last one it could.
    let mut streak: Vec<&DonePage> = Vec::new();
    let outcome: Result<()> = async {
        while let Some((page, reply)) = replies.next().await {
            let line = match reply {
                Ok(summary) => {
                    for failed in streak.drain(..) {
                        db.tag_waiting_page(failed.id, &[])?;
                    }
                    let tags = resolve_tags(db, &summary, &config.tags)?;
                    db.tag_waiting_page(page.id, &tags)?;
                    pass.tagged += 1;
                    let names: Vec<&str> = summary.tags.iter().map(|t| t.name.as_str()).collect();
                    format!("tagged       {} -> {}", page.url, names.join(", "))
                }
                Err(err) if err.downcast_ref::<PageRejected>().is_some() => {
                    pass.failed += 1;
                    streak.push(page);
                    if streak.len() >= MODEL_FAILURE_STREAK {
                        anyhow::bail!(
                            "{} pages in a row couldn't be tagged, the last one with: {err:#}. This usually means \
                             a problem with the model or its settings rather than with the pages; they wait for \
                             their tags until the next `tabkeeper revise-tags`",
                            streak.len()
                        );
                    }
                    format!("not tagged   {}: {err:#}", page.url)
                }
                Err(err) => {
                    return Err(err.context(format!(
                        "LLM request failed ({} of {} pages tagged; the rest wait for the next `tabkeeper \
                         revise-tags`)",
                        pass.tagged,
                        pages.len()
                    )));
                }
            };
            progress.line(&line);
            progress.advance(format!("{} tagged, {} not", pass.tagged, pass.failed));
        }
        for failed in streak.drain(..) {
            db.tag_waiting_page(failed.id, &[])?;
        }
        Ok(())
    }
    .await;
    progress.finish();
    outcome.map(|()| pass)
}

/// Asks for a page's tags from its title and summary.
async fn ask_tags<R: Reviewer>(llm: &R, system: &str, page: &DonePage) -> Result<PageSummary> {
    let content = format!("{}\n\n{}", page.title, page.summary);
    let request = SummaryRequest {
        url: &page.url,
        title: page.page_title.as_deref().unwrap_or(&page.title),
        text: &content,
        lang: &LangMode::English,
        detected_lang: None,
        tags: None,
    };
    let reply = llm
        .ask_json(system, &user_prompt(&request), "summary_tags", tags_schema())
        .await?;
    let tags: Vec<PageTag> = serde_json::from_value(reply["tags"].clone())
        .map_err(|err| PageRejected::invalid_reply(format!("the reply's tags: {err}")))?;
    // The title names the page a new tag was first used for.
    Ok(PageSummary {
        title: page.title.clone(),
        summary: page.summary.clone(),
        language: String::new(),
        tags,
    })
}

/// Normalizes the model's tags, maps spelling variants to existing tags,
/// enforces the per-page limits, and creates new tags with their
/// descriptions. Returns (raw tag as the model wrote it, tag id) for each of
/// the page's tags.
fn resolve_tags(db: &Db, summary: &PageSummary, limits: &TagConfig) -> Result<Vec<(String, i64)>> {
    let descriptions: HashMap<String, &str> = summary
        .tags
        .iter()
        .filter_map(|t| {
            let desc = t.description.trim();
            if desc.is_empty() {
                return None;
            }
            Some((normalize_name(&t.name)?, desc))
        })
        .collect();

    let mut seen = HashSet::new();
    let mut resolved = Vec::new();
    let mut created = 0;
    for raw in summary.tags.iter().map(|t| &t.name) {
        if resolved.len() >= limits.max_per_page {
            break;
        }
        let Some(name) = normalize_name(raw) else { continue };
        let id = match db.find_tag(&name)? {
            Some((id, under_other_name)) => {
                if under_other_name {
                    db.add_alias(&name, id, "rule")?;
                }
                id
            }
            None => {
                // Over the new-tag limit: skip, unless the page would end up untagged.
                if created >= limits.max_new_per_page && !resolved.is_empty() {
                    continue;
                }
                // Without a description from the model, naming the page the tag
                // was first used for still tells later pages what it means, e.g.
                // that `rust` was the programming language, not corrosion.
                let description = match descriptions.get(&name) {
                    Some(d) => d.to_string(),
                    None => format!("first used for: {}", summary.title.trim()),
                };
                created += 1;
                db.create_tag(&name, Some(&description))?
            }
        };
        if seen.insert(id) {
            resolved.push((raw.clone(), id));
        }
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use anyhow::bail;

    use std::collections::BTreeMap;

    use super::*;
    use crate::fetch::{FetchError, FetchErrorKind, FetchedPage};
    use crate::filter::FromConfig;
    use crate::llm::PageTag;

    struct FakeFetcher;

    impl Fetcher for FakeFetcher {
        async fn fetch(&self, url: &str) -> Result<FetchedPage, FetchError> {
            // Lets other pages run, as a real fetch would.
            tokio::task::yield_now().await;
            let fail = |kind, message: &str| {
                Err(FetchError {
                    kind,
                    message: message.to_string(),
                })
            };
            if url.contains("broken") {
                return fail(FetchErrorKind::NotFound, "HTTP 404 Not Found");
            }
            if url.ends_with(".pdf") {
                return fail(
                    FetchErrorKind::UnsupportedType,
                    "unsupported content type: application/pdf",
                );
            }
            let sentence = if url.contains("bread") {
                "Sourdough bread is leavened with a starter of wild yeast and flour. "
            } else {
                "Rust is a systems programming language focused on safety and speed. "
            };
            Ok(FetchedPage {
                final_url: url.to_string(),
                html: format!(
                    "<html><head><title>Page {url}</title></head><body><article><p>{}</p></article></body></html>",
                    sentence.repeat(10)
                ),
            })
        }
    }

    /// Returns queued replies in order and counts the requests.
    struct FakeLlm {
        replies: RefCell<Vec<Result<PageSummary, &'static str>>>,
        requests: std::cell::Cell<u64>,
    }

    impl FakeLlm {
        fn new(replies: Vec<Result<PageSummary, &'static str>>) -> Self {
            Self {
                replies: RefCell::new(replies),
                requests: Default::default(),
            }
        }
    }

    impl Llm for FakeLlm {
        async fn summarize(&self, _request: &SummaryRequest<'_>) -> Result<PageSummary> {
            self.requests.set(self.requests.get() + 1);
            match self.replies.borrow_mut().remove(0) {
                Ok(s) => Ok(s),
                Err("reject") => Err(PageRejected::rejected("too long".into()).into()),
                Err(other) => bail!("{other}"),
            }
        }

        /// 80 input and 20 output tokens per request.
        fn usage(&self) -> crate::usage::StageUsage {
            let requests = self.requests.get();
            crate::usage::StageUsage {
                requests,
                input_tokens: 80 * requests,
                output_tokens: 20 * requests,
                ..Default::default()
            }
        }
    }

    fn summary(title: &str, tags: &[&str], new: &[(&str, &str)]) -> PageSummary {
        PageSummary {
            title: title.into(),
            summary: "A summary.".into(),
            language: "EN".into(),
            tags: tags
                .iter()
                .map(|t| PageTag {
                    name: t.to_string(),
                    description: new
                        .iter()
                        .find(|(n, _)| normalize_name(n) == normalize_name(t))
                        .map(|(_, d)| d.to_string())
                        .unwrap_or_default(),
                })
                .collect(),
        }
    }

    fn db_with(urls: &[&str]) -> Db {
        let db = Db::open_in_memory().unwrap();
        for url in urls {
            db.add_page(url, url, None, "import").unwrap();
        }
        db
    }

    async fn run(db: &mut Db, llm: &FakeLlm) -> Result<Stats> {
        run_for(db, llm, false).await
    }

    async fn run_for(db: &mut Db, llm: &FakeLlm, for_server: bool) -> Result<Stats> {
        process_pending(
            db,
            &FakeFetcher,
            llm,
            &RunOptions {
                config: &Config::default(),
                lang: &LangMode::English,
                filter: &Filter::default(),
                limit: None,
                budget: Budget::default(),
                progress_to_stderr: false,
                notes: None,
                saving: None,
                for_server,
            },
        )
        .await
        .and_then(RunSummary::into_result)
    }

    fn page_tag_names(db: &Db) -> Vec<String> {
        let tags = db.tags().unwrap();
        let mut names: Vec<String> = db
            .tag_links()
            .unwrap()
            .iter()
            .map(|(_, id)| tags.iter().find(|t| t.id == *id).unwrap().name.clone())
            .collect();
        names.sort();
        names
    }

    /// An import that leaves the tags for later.
    fn tags_later() -> Config {
        let mut config = Config::default();
        config.tags.at_import = false;
        config
    }

    #[tokio::test]
    async fn an_import_can_leave_the_tags_for_later() {
        let mut db = db_with(&["https://a.com/", "https://broken.com/", "https://b.com/"]);
        let config = tags_later();
        let import = AskedForTags(
            RefCell::default(),
            FakeLlm::new(vec![
                Ok(summary("Rust intro", &["ignored"], &[])),
                Ok(summary("More Rust", &[], &[])),
            ]),
        );
        let options = RunOptions {
            config: &config,
            lang: &LangMode::English,
            filter: &Filter::default(),
            limit: None,
            budget: Budget::default(),
            progress_to_stderr: false,
            notes: None,
            saving: None,
            for_server: false,
        };
        let stats = process_pending(&mut db, &FakeFetcher, &import, &options)
            .await
            .and_then(RunSummary::into_result)
            .unwrap();
        assert_eq!((stats.done, stats.unreachable), (2, 1));
        // Asked for no tags, and keeps none; the stub has its status tag.
        assert_eq!(*import.0.borrow(), [false, false]);
        assert_eq!(page_tag_names(&db), ["status/unreachable"]);
        assert_eq!(db.count_waiting_for_tags().unwrap(), 2);
        assert_eq!(db.untagged_pages().unwrap(), 0, "waiting, not untagged");

        // The tag pass: the page prompt's tag rules, its user message with
        // the note's title and summary as the page content, and the
        // import's resolution of the reply's tags.
        let tagger = Reading(
            RefCell::default(),
            FakeLlm::new(vec![
                Ok(summary(
                    "Not used",
                    &["programming-languages", "rust"],
                    &[("programming-languages", "Languages for programming")],
                )),
                Err("reject"),
            ]),
        );
        let pass = tag_waiting_pages(&mut db, &tagger, &config, false).await.unwrap();
        assert_eq!(pass, TagPass { tagged: 1, failed: 1 });
        let asked = tagger.0.borrow().clone();
        assert!(asked[0].starts_with("Page URL: https://a.com/\n"), "{}", asked[0]);
        assert!(
            asked[0].ends_with("Page content:\n<<<\nRust intro\n\nA summary.\n>>>"),
            "{}",
            asked[0]
        );
        assert_eq!(
            page_tag_names(&db),
            ["programming-languages", "rust", "status/unreachable"]
        );
        let described: Vec<(String, Option<String>)> = db
            .tags()
            .unwrap()
            .into_iter()
            .map(|t| (t.name, t.description))
            .collect();
        assert!(described.contains(&("rust".to_string(), Some("first used for: Rust intro".to_string()))));
        // The page the model couldn't tag goes on without tags; nothing waits.
        assert_eq!(db.count_waiting_for_tags().unwrap(), 0);
        assert_eq!(db.untagged_pages().unwrap(), 1);
        let again = tag_waiting_pages(&mut db, &tagger, &config, false).await.unwrap();
        assert_eq!(again, TagPass::default());
        // The pages keep the import's titles.
        let titles: Vec<String> = db
            .note_pages()
            .unwrap()
            .into_iter()
            .filter(|p| !p.url.contains("broken"))
            .map(|p| p.title)
            .collect();
        assert_eq!(titles, ["Rust intro", "More Rust"]);
    }

    /// An archive of `n` pages that an import summarized without tags.
    async fn waiting(n: usize) -> Db {
        let urls: Vec<String> = (0..n).map(|i| format!("https://p{i}.com/")).collect();
        let mut db = db_with(&urls.iter().map(String::as_str).collect::<Vec<_>>());
        let replies = (0..n)
            .map(|i| Ok(summary(&format!("Page {i}"), &[], &[])))
            .collect();
        let options = RunOptions {
            config: &tags_later(),
            lang: &LangMode::English,
            filter: &Filter::default(),
            limit: None,
            budget: Budget::default(),
            progress_to_stderr: false,
            notes: None,
            saving: None,
            for_server: false,
        };
        process_pending(&mut db, &FakeFetcher, &FakeLlm::new(replies), &options)
            .await
            .unwrap();
        assert_eq!(db.count_waiting_for_tags().unwrap(), n);
        db
    }

    #[tokio::test]
    async fn pages_the_model_keeps_failing_to_tag_keep_waiting() {
        let mut db = waiting(7).await;
        let mut replies = vec![Err("reject"), Ok(summary("", &["rust"], &[]))];
        replies.extend((0..MODEL_FAILURE_STREAK).map(|_| Err("reject")));
        let tagger = Reading(RefCell::default(), FakeLlm::new(replies));
        let err = tag_waiting_pages(&mut db, &tagger, &tags_later(), false)
            .await
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("5 pages in a row couldn't be tagged"),
            "{err:#}"
        );
        // The first failure was followed by a page the model could tag, so
        // that page goes on without tags; the five in a row keep waiting.
        assert_eq!(db.count_waiting_for_tags().unwrap(), MODEL_FAILURE_STREAK);
        assert_eq!(db.untagged_pages().unwrap(), 1);
        let replies = (0..MODEL_FAILURE_STREAK)
            .map(|_| Ok(summary("", &["rust"], &[])))
            .collect();
        let tagger = Reading(RefCell::default(), FakeLlm::new(replies));
        let pass = tag_waiting_pages(&mut db, &tagger, &tags_later(), false)
            .await
            .unwrap();
        assert_eq!(
            pass,
            TagPass {
                tagged: MODEL_FAILURE_STREAK,
                failed: 0
            }
        );
        assert_eq!(db.count_waiting_for_tags().unwrap(), 0);
    }

    #[tokio::test]
    async fn a_server_error_stops_the_tagging_and_the_rest_keep_waiting() {
        let mut db = waiting(3).await;
        let replies = vec![
            Ok(summary("", &["rust"], &[])),
            Err("connection refused"),
            Ok(summary("", &["go"], &[])),
        ];
        let tagger = Reading(RefCell::default(), FakeLlm::new(replies));
        let err = tag_waiting_pages(&mut db, &tagger, &tags_later(), false)
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("1 of 3 pages tagged"), "{err:#}");
        assert_eq!(page_tag_names(&db), ["rust"]);
        assert_eq!(db.count_waiting_for_tags().unwrap(), 2);
    }

    #[tokio::test]
    async fn the_import_tags_can_be_forgotten_until_a_review_has_seen_them() {
        let mut db = db_with(&["https://a.com/", "https://broken.com/", "https://b.com/"]);
        let import = FakeLlm::new(vec![
            Ok(summary(
                "Rust intro",
                &["rust", "memory-safety"],
                &[("rust", "The Rust language")],
            )),
            Ok(summary("More Rust", &["rust-lang"], &[])),
        ]);
        run(&mut db, &import).await.unwrap();
        db.forget_import_tags().unwrap();
        // Gone from the pages and the archive; the stub keeps its own.
        assert_eq!(page_tag_names(&db), ["status/unreachable"]);
        let names: Vec<String> = db.tags().unwrap().into_iter().map(|t| t.name).collect();
        assert_eq!(names, ["status/unreachable"]);
        assert_eq!(db.count_waiting_for_tags().unwrap(), 2);
        // Not once a review has seen the archive: its work would be lost.
        db.freeze_review_topics().unwrap();
        assert!(format!("{:#}", db.forget_import_tags().unwrap_err()).contains("reviewed"));
    }

    /// Records whether each page request asked for tags.
    struct AskedForTags(RefCell<Vec<bool>>, FakeLlm);

    impl Llm for AskedForTags {
        async fn summarize(&self, request: &SummaryRequest<'_>) -> Result<PageSummary> {
            self.0.borrow_mut().push(request.tags.is_some());
            self.1.summarize(request).await
        }
    }

    /// Records the user message of each request for a page's tags, and
    /// answers with the tags of the fake's replies.
    struct Reading(RefCell<Vec<String>>, FakeLlm);

    impl Reviewer for Reading {
        async fn ask_json(
            &self,
            system: &str,
            user: &str,
            name: &str,
            schema: serde_json::Value,
        ) -> Result<serde_json::Value> {
            assert_eq!(name, "summary_tags");
            assert!(system.starts_with("You tag a web page"), "{system}");
            assert_eq!(schema, crate::llm::tags_schema());
            self.0.borrow_mut().push(user.to_string());
            let unused = SummaryRequest {
                url: "",
                title: "",
                text: "",
                lang: &LangMode::English,
                detected_lang: None,
                tags: None,
            };
            let reply = self.1.summarize(&unused).await?;
            let tags: Vec<serde_json::Value> = reply
                .tags
                .iter()
                .map(|t| serde_json::json!({"name": t.name, "description": t.description}))
                .collect();
            Ok(serde_json::json!({ "tags": tags }))
        }
    }

    #[tokio::test]
    async fn processes_pages() {
        let mut db = db_with(&["https://a.com/", "https://broken.com/", "https://b.com/"]);
        let llm = FakeLlm::new(vec![
            Ok(summary(
                "Rust intro",
                &["Rust Programming", "technology/Memory Safety"],
                &[("rust-programming", "The Rust language")],
            )),
            Ok(summary(
                "More Rust",
                &["rust-programming", "status/unreachable"],
                &[],
            )),
        ]);
        let stats = run(&mut db, &llm).await.unwrap();
        assert_eq!(
            stats,
            Stats {
                done: 2,
                unreachable: 1,
                causes: BTreeMap::from([("not_found".into(), 1)]),
                model_pages: 2,
                ..Stats::default()
            }
        );

        // The model's status/ tag was dropped and paths became flat names; the
        // only status tag is the one tabkeeper put on the unreachable page.
        assert_eq!(
            page_tag_names(&db),
            [
                "memory-safety",
                "rust-programming",
                "rust-programming",
                "status/unreachable"
            ]
        );
        let pages = db.note_pages().unwrap();
        assert_eq!(pages[0].lang.as_deref(), Some("en"));
        assert_eq!(db.status_counts().unwrap().unreachable, 1);

        // The unreachable page got a stub note saying why.
        let stub = pages.iter().find(|p| p.url.contains("broken")).unwrap();
        assert_eq!(stub.title, "broken.com/");
        assert_eq!(
            stub.summary,
            "This page could not be loaded (HTTP 404 Not Found), so there is no summary. The title is the page's address."
        );
    }

    #[tokio::test]
    async fn pages_that_load_but_cant_be_used_get_failed_stubs() {
        let mut db = db_with(&["https://a.com/paper.pdf", "https://b.com/"]);
        let llm = FakeLlm::new(vec![Err("reject")]);
        let stats = run(&mut db, &llm).await.unwrap();
        assert_eq!(
            stats,
            Stats {
                failed: 2,
                causes: BTreeMap::from([("rejected".into(), 1), ("unsupported_type".into(), 1)]),
                model_pages: 1,
                ..Stats::default()
            }
        );
        let kinds = db.failure_kinds().unwrap();
        assert_eq!(
            kinds,
            [("rejected".to_string(), 1), ("unsupported_type".to_string(), 1)]
        );

        // Both still get a note, so no tab is lost from the archive.
        assert_eq!(page_tag_names(&db), ["status/failed", "status/failed"]);
        let pages = db.note_pages().unwrap();
        assert_eq!(
            pages[0].summary,
            "This page could not be summarized (unsupported content type: application/pdf), so there is no \
             summary. The title is the page's address."
        );
        assert!(
            pages[1]
                .summary
                .starts_with("This page could not be summarized (too long)"),
            "{}",
            pages[1].summary
        );
        // The page loaded, so its stub has the page's own title, not the address.
        assert_eq!(pages[1].title, "Page https://b.com/");
        assert_eq!(pages[1].page_title.as_deref(), Some("Page https://b.com/"));
        assert!(
            pages[1].summary.ends_with("The title is the page's own."),
            "{}",
            pages[1].summary
        );
    }

    #[tokio::test]
    async fn retried_stub_that_fails_again_is_rewritten() {
        // An earlier run found the page unreachable and wrote its stub note.
        let mut db = db_with(&["https://a.com/paper.pdf"]);
        let page = db.pending_pages().unwrap()[0].id;
        let tag = db.create_tag(UNREACHABLE_TAG, None).unwrap();
        let tags = [(UNREACHABLE_TAG.to_string(), tag)];
        let stub = PageResult {
            title: "Paper",
            summary: "Unreachable.",
            lang: None,
            tags: &tags,
            page_title: None,
        };
        db.save_unreachable(page, &stub, "timeout", "timed out").unwrap();
        let dir = tempfile::tempdir().unwrap();
        crate::render::render_all(
            &db,
            dir.path(),
            crate::config::TitleStyle::Both,
            crate::config::TagStyle::Hierarchical,
        )
        .unwrap();

        // This time it loads, but it's a PDF.
        db.retry_failed().unwrap();
        run(&mut db, &FakeLlm::new(vec![])).await.unwrap();
        crate::render::render_all(
            &db,
            dir.path(),
            crate::config::TitleStyle::Both,
            crate::config::TagStyle::Hierarchical,
        )
        .unwrap();
        let note = std::fs::read_to_string(dir.path().join("notes/paper.md")).unwrap();
        assert!(
            note.contains("could not be summarized (unsupported content type"),
            "{note}"
        );
        assert!(
            note.ends_with("#status/failed\n"),
            "the old status tag is gone: {note}"
        );
        assert_eq!(db.failure_kinds().unwrap(), [("unsupported_type".to_string(), 1)]);
    }

    #[tokio::test]
    async fn keeps_the_page_title_from_the_link_or_the_html() {
        let db = Db::open_in_memory().unwrap();
        db.add_page("https://a.com/", "https://a.com/", None, "import")
            .unwrap();
        db.add_page(
            "https://b.com/",
            "https://b.com/",
            Some("Saved Tab Title"),
            "import",
        )
        .unwrap();
        let mut db = db;
        let llm = FakeLlm::new(vec![
            Ok(summary("Model A", &["a"], &[])),
            Ok(summary("Model B", &["b"], &[])),
        ]);
        run(&mut db, &llm).await.unwrap();
        let titles: Vec<(String, Option<String>)> = db
            .note_pages()
            .unwrap()
            .into_iter()
            .map(|p| (p.title, p.page_title))
            .collect();
        assert_eq!(
            titles,
            [
                ("Model A".to_string(), Some("Page https://a.com/".to_string())),
                ("Model B".to_string(), Some("Saved Tab Title".to_string())),
            ]
        );
    }

    #[tokio::test]
    async fn a_retry_replaces_the_page_title_from_the_earlier_attempt() {
        let mut db = db_with(&["https://broken.com/x"]);
        let id = db.pending_pages().unwrap()[0].id;
        // An earlier attempt loaded the page and stored its title...
        db.save_failed(
            id,
            &PageResult {
                title: "Foo",
                summary: "S.",
                lang: None,
                tags: &[],
                page_title: None,
            },
            "rejected",
            "x",
        )
        .unwrap();
        db.set_page_title(id, "Foo").unwrap();
        // ...but on retry the page is gone: the stub's title is the address.
        db.retry_failed().unwrap();
        run(&mut db, &FakeLlm::new(vec![])).await.unwrap();
        let page = &db.note_pages().unwrap()[0];
        assert_eq!(
            (page.title.as_str(), page.page_title.as_deref()),
            ("broken.com/x", None)
        );
    }

    #[tokio::test]
    async fn browser_title_is_used_for_stub_notes() {
        let db = Db::open_in_memory().unwrap();
        db.add_page(
            "https://broken.com/x",
            "https://broken.com/x",
            Some("My saved tab"),
            "import",
        )
        .unwrap();
        let mut db = db;
        run(&mut db, &FakeLlm::new(vec![])).await.unwrap();
        let stub = &db.note_pages().unwrap()[0];
        assert_eq!(stub.title, "My saved tab");
        assert!(
            stub.summary
                .ends_with("The title is the one saved with the link.")
        );
        // Retrying makes it pending again.
        assert_eq!(db.retry_failed().unwrap(), 1);
        assert_eq!(db.pending_pages().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn filter_leaves_excluded_pages_pending() {
        let mut db = db_with(&["https://a.com/", "https://skip.example.com/"]);
        let llm = FakeLlm::new(vec![Ok(summary("A", &["alpha"], &[]))]);
        let config = crate::config::FilterConfig {
            mode: crate::config::FilterMode::Deny,
            rules: vec!["domain:example.com".into()],
        };
        let filter = Filter::from_config(&config, &[], &[]).unwrap();
        let stats = process_pending(
            &mut db,
            &FakeFetcher,
            &llm,
            &RunOptions {
                config: &Config::default(),
                lang: &LangMode::English,
                filter: &filter,
                limit: None,
                budget: Budget::default(),
                progress_to_stderr: false,
                notes: None,
                saving: None,
                for_server: false,
            },
        )
        .await
        .unwrap()
        .into_result()
        .unwrap();
        assert_eq!(
            stats,
            Stats {
                done: 1,
                filtered: 1,
                model_pages: 1,
                ..Stats::default()
            }
        );
        assert_eq!(db.pending_pages().unwrap()[0].url, "https://skip.example.com/");
    }

    #[tokio::test]
    async fn concurrent_pages_share_one_tag_and_all_finish() {
        let urls: Vec<String> = (0..12).map(|i| format!("https://site{i}.com/")).collect();
        let mut db = db_with(&urls.iter().map(String::as_str).collect::<Vec<_>>());
        let replies = (0..12)
            .map(|i| {
                Ok(summary(
                    &format!("Page {i}"),
                    &["shared-topic", &format!("own-{i}")],
                    &[],
                ))
            })
            .collect();
        let llm = FakeLlm::new(replies);
        let mut config = Config::default();
        config.run.sequential_start = 2;
        config.run.concurrency = 5;
        let stats = process_pending(
            &mut db,
            &FakeFetcher,
            &llm,
            &RunOptions {
                config: &config,
                lang: &LangMode::English,
                filter: &Filter::default(),
                limit: None,
                budget: Budget::default(),
                progress_to_stderr: false,
                notes: None,
                saving: None,
                for_server: false,
            },
        )
        .await
        .unwrap()
        .into_result()
        .unwrap();
        assert_eq!(
            stats,
            Stats {
                done: 12,
                model_pages: 12,
                ..Stats::default()
            }
        );
        let shared: Vec<_> = db
            .tags()
            .unwrap()
            .into_iter()
            .filter(|t| t.name == "shared-topic")
            .collect();
        assert_eq!(shared.len(), 1);
        assert_eq!(
            db.tag_links()
                .unwrap()
                .iter()
                .filter(|(_, id)| *id == shared[0].id)
                .count(),
            12
        );
    }

    #[tokio::test]
    async fn merges_spelling_variants_into_existing_tags() {
        let mut db = db_with(&["https://a.com/", "https://b.com/", "https://c.com/"]);
        let llm = FakeLlm::new(vec![
            Ok(summary("T", &["board-games", "machine-learning"], &[])),
            Ok(summary("T", &["Board Games", "machinelearning", "glass"], &[])),
            Ok(summary("T", &["glasses"], &[])),
        ]);
        run(&mut db, &llm).await.unwrap();
        // Spacing and hyphen variants resolve to the existing tags; a plural is
        // a new tag until reconciliation decides whether it means the same.
        let names: Vec<String> = db.tags().unwrap().into_iter().map(|t| t.name).collect();
        assert_eq!(names, ["board-games", "glass", "glasses", "machine-learning"]);
        // The variant is recorded, so the next page finds it directly.
        assert_eq!(
            db.find_tag("machinelearning").unwrap().map(|(_, other)| other),
            Some(true)
        );
    }

    #[tokio::test]
    async fn enforces_new_tag_limit() {
        let mut db = db_with(&["https://a.com/"]);
        let llm = FakeLlm::new(vec![Ok(summary("T", &["a", "b", "c", "d", "e"], &[]))]);
        run(&mut db, &llm).await.unwrap();
        // Two new tags per page by default.
        assert_eq!(page_tag_names(&db), ["a", "b"]);
    }

    #[tokio::test]
    async fn five_model_failures_in_a_row_stop_the_run_without_getting_stuck() {
        let urls: Vec<String> = (0..7).map(|i| format!("https://site{i}.com/")).collect();
        let mut db = db_with(&urls.iter().map(String::as_str).collect::<Vec<_>>());
        let llm = FakeLlm::new(vec![Err("reject"); 5]);
        let err = run(&mut db, &llm).await.unwrap_err();
        let message = format!("{err:#}");
        assert!(
            message.contains("5 pages in a row failed at the model"),
            "{message}"
        );
        assert!(
            message.contains("5 failed so far"),
            "the count matches the database: {message}"
        );
        // The five keep their failed stubs, so the next run moves past them...
        let counts = db.status_counts().unwrap();
        assert_eq!((counts.failed, counts.pending), (5, 2));
        let llm = FakeLlm::new(vec![Ok(summary("F", &["f"], &[])), Ok(summary("G", &["g"], &[]))]);
        assert_eq!(
            run(&mut db, &llm).await.unwrap(),
            Stats {
                done: 2,
                model_pages: 2,
                ..Stats::default()
            }
        );
        // ...and --retry-failed brings them back once the cause is fixed.
        assert_eq!(db.retry_failed().unwrap(), 5);
    }

    #[tokio::test]
    async fn the_server_reads_new_pages_before_those_tried_again() {
        for (for_server, first) in [(true, "https://new.example/"), (false, "https://old.example/")] {
            let mut db = db_with(&["https://old.example/", "https://new.example/"]);
            db.conn_execute_for_tests(
                "UPDATE pages SET processed_at = '2026-01-01' WHERE url = 'https://old.example/'",
            )
            .unwrap();
            let llm = FakeLlm::new(vec![Ok(summary("First", &["f"], &[]))]);
            let options = RunOptions {
                config: &Config::default(),
                lang: &LangMode::English,
                filter: &Filter::default(),
                limit: Some(1),
                budget: Budget::default(),
                progress_to_stderr: false,
                notes: None,
                saving: None,
                for_server,
            };
            process_pending(&mut db, &FakeFetcher, &llm, &options)
                .await
                .unwrap();
            assert_eq!(
                db.page_status(first).unwrap().as_deref(),
                Some("done"),
                "for_server: {for_server}"
            );
        }
    }

    #[tokio::test]
    async fn pages_that_fail_at_the_model_again_stop_an_import_sooner_than_the_server() {
        let failed_at_model = |n: usize| {
            let urls: Vec<String> = (0..n).map(|i| format!("https://site{i}.com/")).collect();
            let db = db_with(&urls.iter().map(String::as_str).collect::<Vec<_>>());
            db.conn_execute_for_tests(
                "UPDATE pages SET processed_at = '2026-01-01', error_kind = 'invalid_reply'",
            )
            .unwrap();
            db
        };
        // `import --retry-failed` checking a fix: a model still broken stops it.
        let err = run_for(
            &mut failed_at_model(6),
            &FakeLlm::new(vec![Err("reject"); 6]),
            false,
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("5 pages in a row failed at the model"));
        assert!(format!("{err:#}").contains("--retry-failed"));
        // `serve`, where tabs of pages that keep failing come again: it goes on...
        let stats = run_for(
            &mut failed_at_model(6),
            &FakeLlm::new(vec![Err("reject"); 6]),
            true,
        )
        .await
        .unwrap();
        assert_eq!(stats.failed, 6);
        // ...but a model that's really broken stops it after 4 times as many.
        let err = run_for(
            &mut failed_at_model(21),
            &FakeLlm::new(vec![Err("reject"); 21]),
            true,
        )
        .await
        .unwrap_err();
        let err = format!("{err:#}");
        assert!(err.contains("20 pages in a row failed at the model"), "{err}");
        assert!(
            err.contains("send their tabs again") && !err.contains("--retry-failed"),
            "{err}"
        );
        // A page tried again that failed elsewhere before (it couldn't be
        // fetched) counts in full: its model failure is news.
        let urls: Vec<String> = (0..6).map(|i| format!("https://site{i}.com/")).collect();
        let mut db = db_with(&urls.iter().map(String::as_str).collect::<Vec<_>>());
        db.conn_execute_for_tests("UPDATE pages SET processed_at = '2026-01-01', error_kind = 'timeout'")
            .unwrap();
        let err = run_for(&mut db, &FakeLlm::new(vec![Err("reject"); 6]), true)
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("5 pages in a row"), "{err:#}");
    }

    #[tokio::test]
    async fn a_success_resets_the_model_failure_count() {
        let urls: Vec<String> = (0..9).map(|i| format!("https://site{i}.com/")).collect();
        let mut db = db_with(&urls.iter().map(String::as_str).collect::<Vec<_>>());
        let mut replies = vec![Err("reject"); 4];
        replies.push(Ok(summary("E", &["e"], &[])));
        replies.extend(vec![Err("reject"); 4]);
        let stats = run(&mut db, &FakeLlm::new(replies)).await.unwrap();
        assert_eq!(
            stats,
            Stats {
                done: 1,
                failed: 8,
                causes: BTreeMap::from([("rejected".into(), 8)]),
                model_pages: 9,
                ..Stats::default()
            }
        );
    }

    #[tokio::test]
    async fn a_budget_stops_starting_pages() {
        let urls: Vec<String> = (0..6).map(|i| format!("https://site{i}.com/")).collect();
        let mut db = db_with(&urls.iter().map(String::as_str).collect::<Vec<_>>());
        let llm = FakeLlm::new(
            (0..6)
                .map(|i| Ok(summary(&format!("P{i}"), &["t"], &[])))
                .collect(),
        );
        let budget = Budget {
            max_tokens: Some(250),
            max_cost: None,
        };
        let options = RunOptions {
            config: &Config::default(),
            lang: &LangMode::English,
            filter: &Filter::default(),
            limit: None,
            budget,
            progress_to_stderr: false,
            notes: None,
            saving: None,
            for_server: false,
        };
        let summary = process_pending(&mut db, &FakeFetcher, &llm, &options)
            .await
            .unwrap();
        // 100 tokens per page: the third page reaches 300 of 250.
        assert_eq!(summary.stats.done, 3);
        assert!(
            matches!(&summary.stop, Some(Stop::Budget(reason)) if reason.contains("300 of 250")),
            "{:?}",
            summary.stop
        );
        assert_eq!(
            db.status_counts().unwrap().pending,
            3,
            "the rest is left for the next run"
        );
        assert!(summary.into_result().is_ok(), "a budget stop is not an error");
    }

    #[tokio::test]
    async fn a_budget_counts_the_pages_already_running() {
        let urls: Vec<String> = (0..8).map(|i| format!("https://site{i}.com/")).collect();
        let mut db = db_with(&urls.iter().map(String::as_str).collect::<Vec<_>>());
        let llm = FakeLlm::new(
            (0..8)
                .map(|i| Ok(summary(&format!("P{i}"), &["t"], &[])))
                .collect(),
        );
        let mut config = Config::default();
        config.run.sequential_start = 1;
        config.run.concurrency = 4;
        let options = RunOptions {
            config: &config,
            lang: &LangMode::English,
            filter: &Filter::default(),
            limit: None,
            budget: Budget {
                max_tokens: Some(350),
                max_cost: None,
            },
            progress_to_stderr: false,
            notes: None,
            saving: None,
            for_server: false,
        };
        let summary = process_pending(&mut db, &FakeFetcher, &llm, &options)
            .await
            .unwrap();
        // After the first page (100 tokens), pages start while 100 used plus
        // 100 for each page running stays under 350: three more, not seven.
        assert_eq!(summary.stats.done, 4);
        assert!(
            matches!(&summary.stop, Some(Stop::Budget(reason)) if reason.contains("pages already running")),
            "{:?}",
            summary.stop
        );
        assert_eq!(db.status_counts().unwrap().pending, 4);
    }

    #[tokio::test]
    async fn tokens_spent_before_pages_start_dont_inflate_the_projection() {
        let urls: Vec<String> = (0..8).map(|i| format!("https://site{i}.com/")).collect();
        let mut db = db_with(&urls.iter().map(String::as_str).collect::<Vec<_>>());
        let llm = FakeLlm::new(
            (0..8)
                .map(|i| Ok(summary(&format!("P{i}"), &["t"], &[])))
                .collect(),
        );
        // 2,000 tokens already used before the first page.
        llm.requests.set(20);
        let mut config = Config::default();
        config.run.sequential_start = 1;
        config.run.concurrency = 4;
        let options = RunOptions {
            config: &config,
            lang: &LangMode::English,
            filter: &Filter::default(),
            limit: None,
            budget: Budget {
                max_tokens: Some(2_350),
                max_cost: None,
            },
            progress_to_stderr: false,
            notes: None,
            saving: None,
            for_server: false,
        };
        let summary = process_pending(&mut db, &FakeFetcher, &llm, &options)
            .await
            .unwrap();
        // Pages cost 100 each, not 2,100: same as without the earlier 2,000.
        assert_eq!(summary.stats.done, 4);
    }

    #[tokio::test]
    async fn a_cost_budget_uses_the_configured_prices() {
        let mut db = db_with(&["https://a.com/", "https://b.com/", "https://c.com/"]);
        let llm = FakeLlm::new(
            (0..3)
                .map(|i| Ok(summary(&format!("P{i}"), &["t"], &[])))
                .collect(),
        );
        let mut config = Config::default();
        // $10,000 per million input tokens: 80 tokens cost $0.80.
        config.llm.price_input_per_mtok = 10_000.0;
        let options = RunOptions {
            config: &config,
            lang: &LangMode::English,
            filter: &Filter::default(),
            limit: None,
            budget: Budget {
                max_tokens: None,
                max_cost: Some(1.5),
            },
            progress_to_stderr: false,
            notes: None,
            saving: None,
            for_server: false,
        };
        let summary = process_pending(&mut db, &FakeFetcher, &llm, &options)
            .await
            .unwrap();
        assert_eq!(summary.stats.done, 2);
        assert!(
            matches!(&summary.stop, Some(Stop::Budget(reason)) if reason.contains("$1.60 of $1.50")),
            "{:?}",
            summary.stop
        );
    }

    #[tokio::test]
    async fn rejected_page_fails_but_server_error_stops_the_run() {
        let mut db = db_with(&["https://a.com/", "https://b.com/", "https://c.com/"]);
        let llm = FakeLlm::new(vec![Err("reject"), Err("connection refused")]);
        let err = run(&mut db, &llm).await.unwrap_err();
        assert!(format!("{err:#}").contains("connection refused"), "{err:#}");
        let counts = db.status_counts().unwrap();
        // a.com failed; b.com and c.com stay pending for the next run.
        assert_eq!((counts.failed, counts.pending), (1, 2));
    }
}
