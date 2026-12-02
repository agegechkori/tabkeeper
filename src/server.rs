//! `tabkeeper serve`: a server on this computer for the browser extension.
//!
//! The extension sends tabs, each with its URL, its title and, when the tab
//! is loaded, its HTML as the browser has it. The server adds the URLs to the
//! archive as `import` adds the URLs of a list, and keeps each page's HTML in
//! the archive's `captures` folder. A worker then processes the waiting pages
//! as `import` does, with the same text extraction cut to
//! `llm.max_input_chars`, the same summary and tags, and the same note, but
//! reads the browser's copy of a page instead of fetching it. Pages sent
//! without HTML are fetched. The tag review is left to `tabkeeper revise-tags`.
//!
//! A request can also ask for summaries only (`tags_later`): its pages get a
//! title and summary, and `tabkeeper revise-tags` tags them from those before
//! it reviews the tags, as after `import --tags-later`. That's quicker, as the
//! model writes less for each page. `serve --tags-later` does that for every
//! page.
//!
//! The server only listens on 127.0.0.1, and every request needs the token
//! kept in `<out>/server-token`, which `serve` prints. Web pages open in the
//! browser can send requests to a local server too, but they can't know the
//! token. A request addressed to any other host name is refused, which stops
//! DNS rebinding.

use std::collections::{HashMap, HashSet};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, TryLockError};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::config::Config;
use crate::db::{self, Db};
use crate::fetch::{self, CapturedFetcher, FetchedPage, Fetcher};
use crate::filter::{Filter, Found, List};
use crate::llm::{LangMode, Llm};
use crate::pipeline::{self, Stop};
use crate::render;
use crate::urls::{Rejected, normalize};

/// The port `serve` listens on unless told otherwise, and the extension's
/// default.
pub const DEFAULT_PORT: u16 = 7343;
/// The archive's folder for the pages the browser sent, until they're done.
pub const CAPTURES_DIR: &str = "captures";
const TOKEN_FILE: &str = "server-token";
/// The largest request: a batch of pages with their HTML.
const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;
/// After a run stops on an error, such as the model's server being down, the
/// waiting pages are tried again after this long, or as soon as more arrive.
const RETRY_AFTER_ERROR: Duration = Duration::from_secs(120);
/// How much older than its page's save a note may look and still count as
/// written after it (`note_written`).
const NOTE_TIME_LEEWAY: Duration = Duration::from_secs(5);
/// How often the server looks whether its config file changed.
const CONFIG_CHECK: Duration = Duration::from_secs(2);
/// After the file changes, how long it's left to settle before it's read,
/// as an editor may write it in steps.
const CONFIG_SETTLE: Duration = Duration::from_millis(300);

/// Reads the config file's contents, with the command line's settings over
/// them: the config and the filter of its and the command line's rules.
pub type LoadConfig = Box<dyn Fn(&[u8]) -> Result<(Config, Filter)> + Send + Sync>;

/// The config file `serve` watches, and how to read it.
pub struct WatchConfig {
    pub path: PathBuf,
    /// What the file held when the server's settings were read from it;
    /// None if there was none.
    pub seen: Option<Vec<u8>>,
    pub load: LoadConfig,
}

pub struct ServeOptions {
    pub port: u16,
    pub lang: LangMode,
    pub filter: Filter,
    /// The config file, read again when it changes.
    pub watch: Option<WatchConfig>,
}

/// The settings the server works with; a changed config file replaces them.
struct Settings {
    config: Config,
    /// The config's and command line's rules, without those added later.
    base_filter: Filter,
    /// Counts the config files read; the worker starts anew when it changes.
    version: u64,
}

/// What the HTTP side and the worker share.
struct Shared {
    token: String,
    port: u16,
    /// The HTTP side's connection; the worker has its own.
    db: Mutex<Db>,
    captures: PathBuf,
    /// The archive's notes, to tell whether a page's note is written.
    notes: PathBuf,
    /// The config, and its and the command line's rules.
    settings: RwLock<Arc<Settings>>,
    /// Those and the rules added later (`/api/filter`), kept in the archive.
    filter: RwLock<Arc<Filter>>,
    /// Wakes the worker when pages arrive.
    arrived: Notify,
    worker: Mutex<WorkerStatus>,
}

#[derive(Debug, Default, Clone)]
struct WorkerStatus {
    working: bool,
    /// Why the last run stopped, until a run ends without an error.
    error: Option<String>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Deserialize)]
struct PagesRequest {
    pages: Vec<SentPage>,
    /// Summaries only: the pages' tags come later, from `tabkeeper
    /// revise-tags`. The latest request decides for a page still waiting,
    /// except one whose summary is being written at that moment: it keeps
    /// the choice it was started with. Left out or null: a new page gets its
    /// tags now, and a page already waiting keeps its choice.
    #[serde(default)]
    tags_later: Option<bool>,
}

#[derive(Deserialize)]
struct SentPage {
    url: String,
    #[serde(default)]
    title: Option<String>,
    /// The page's HTML as the browser has it. Without it, the page is fetched.
    #[serde(default)]
    html: Option<String>,
    /// The name of its tab's group, for `group:` filter rules. Left out for
    /// a tab in no group, or in one without a name.
    #[serde(default)]
    group: Option<String>,
    /// Its tab is in a group whose name the browser couldn't read.
    #[serde(default)]
    group_unknown: bool,
}

impl SentPage {
    /// Its tab's group, as `tab_group` keeps it: '' for none, or
    /// `UNKNOWN_GROUP`.
    fn tab_group(&self) -> &str {
        if self.group_unknown {
            return db::UNKNOWN_GROUP;
        }
        self.group.as_deref().map_or("", str::trim)
    }
}

/// What became of the pages of a request.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
struct Received {
    /// New pages, now waiting to be processed.
    added: usize,
    /// Pages that had failed or were unreachable, waiting again: with the
    /// browser's copy, the one kept from before, or to be fetched anew.
    retried: usize,
    /// Pages already waiting. A copy sent replaces the one kept.
    waiting: usize,
    /// Pages already in the archive.
    known: usize,
    /// Repeats within the request, including the same page with different
    /// tracking parameters or fragments.
    duplicates: usize,
    filtered: usize,
    not_web: usize,
    invalid: Vec<String>,
    /// The waiting pages get summaries only, their tags coming later: the
    /// request asked for that, or the server does it for every page. Only
    /// the request's own choice counts here: a request without one leaves
    /// pages already waiting with theirs, which this doesn't show.
    tags_later: bool,
    /// What became of each page, in the order they were sent.
    pages: Vec<PageOutcome>,
}

/// What became of one sent page.
#[derive(Debug, PartialEq, Eq, Serialize)]
struct PageOutcome {
    /// added, retried or waiting (it waits to be archived); archived
    /// (already); failed_before (failed, and sent without the browser's
    /// copy, which a page not found, behind a login or not HTML needs to be
    /// tried again); duplicate (of a page earlier in the request); filtered;
    /// not_web; invalid.
    outcome: &'static str,
    /// The page as the archive knows it (its URL, normalized), to ask about
    /// it later (`/api/pages/status`). Null for a page not in the archive.
    key: Option<String>,
    /// The server has what it needs of the page, so its tab isn't needed
    /// for it any more: it waits with a copy from the browser kept. Not a
    /// page archived before: the archive keeps that earlier copy, not what
    /// the tab shows now; nor one tried again without this tab's copy, as
    /// the tab may be needed should it fail again. A duplicate says what its
    /// page's tab says.
    kept: bool,
    /// For a duplicate: the position, in the request, of the tab its page
    /// was taken from, whose outcome is the page's.
    #[serde(skip_serializing_if = "Option::is_none")]
    same_as: Option<usize>,
    /// For failed_before: why it failed ('not_found', 'blocked',
    /// 'unsupported_type'), so the extension can say what would help.
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

impl PageOutcome {
    fn not_kept(outcome: &'static str, key: Option<String>) -> Self {
        Self {
            outcome,
            key,
            kept: false,
            same_as: None,
            reason: None,
        }
    }
}

#[derive(Serialize)]
struct Status {
    version: &'static str,
    pending: usize,
    done: usize,
    failed: usize,
    unreachable: usize,
    /// Archived pages waiting for `tabkeeper revise-tags` to tag them.
    waiting_for_tags: usize,
    /// Pages are tagged as they're archived unless a request asks for
    /// summaries only. False: the server leaves every page's tags for later.
    tags_at_import: bool,
    /// Pages are being processed.
    working: bool,
    error: Option<String>,
}

/// Runs the server until Ctrl-C.
pub async fn serve(out: &Path, config: Config, options: ServeOptions) -> Result<()> {
    let ServeOptions {
        port,
        lang,
        filter,
        watch,
    } = options;
    std::fs::create_dir_all(out).with_context(|| format!("creating {}", out.display()))?;
    let token = load_or_create_token(&out.join(TOKEN_FILE))?;
    let db_path = out.join("tabkeeper.db");
    let db = Db::open(&db_path)?;
    let added = filter.with_added(&db.added_filter_rules()?);
    let shared = Arc::new(Shared {
        token,
        port,
        db: Mutex::new(db),
        captures: out.join(CAPTURES_DIR),
        notes: out.join(render::NOTES_DIR),
        filter: RwLock::new(Arc::new(added)),
        settings: RwLock::new(Arc::new(Settings {
            config: config.clone(),
            base_filter: filter,
            version: 0,
        })),
        arrived: Notify::new(),
        worker: Mutex::default(),
    });
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .with_context(|| format!("listening on 127.0.0.1:{port} (is another `tabkeeper serve` running?)"))?;

    println!("Listening on http://127.0.0.1:{port} for the tabkeeper browser extension.");
    println!("Token for the extension's settings: {}", shared.token);
    // For the extension to find this server by itself (`connect-browsers`).
    if let Err(err) = crate::native::write_connection(port, &shared.token) {
        eprintln!("warning: the extension can't find this server by itself: {err:#}");
    }
    println!(
        "Pages it sends are archived in {} as `tabkeeper import` archives them, with {} at {}.",
        out.display(),
        config.llm.model,
        config.llm.base_url
    );
    if config.tags.at_import {
        println!(
            "Pages get tags as they're archived, unless the extension asks for summaries only; `tabkeeper revise-tags` then tags them."
        );
    } else {
        println!(
            "Pages get summaries only (--tags-later, or tags.at_import = false in the config); `tabkeeper revise-tags` tags them."
        );
    }
    println!(
        "The tags aren't reviewed here: run `tabkeeper revise-tags` for that. Ctrl-C stops the server; pages still waiting are processed when it starts again."
    );
    if let Some(watch) = watch {
        println!(
            "Changes to {} are read as soon as it's saved: block and allow rules apply at once, the rest from the next pages. The port and the archive stay as started.",
            watch.path.display()
        );
        tokio::spawn(watch_config(Arc::clone(&shared), watch));
    }

    // The pipeline runs its pages on one thread, so the worker gets a thread
    // and a runtime of its own.
    let worker = Arc::clone(&shared);
    let out_dir = out.to_path_buf();
    std::thread::Builder::new()
        .name("tabkeeper-worker".into())
        .spawn(move || {
            let started = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .context("starting the worker")
                .and_then(|runtime| runtime.block_on(start_worker(&worker, &out_dir, &lang)));
            if let Err(err) = started {
                eprintln!("error: the worker stopped: {err:#}");
                lock(&worker.worker).error = Some(format!("the worker stopped: {err:#}"));
            }
        })
        .context("starting the worker")?;

    axum::serve(listener, router(Arc::clone(&shared)))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .context("serving")?;
    let waiting = lock(&shared.db).status_counts()?.pending;
    println!(
        "Stopped. {waiting} pages are waiting; they're processed the next time `tabkeeper serve` or `tabkeeper import` runs."
    );
    Ok(())
}

fn router(shared: Arc<Shared>) -> Router {
    Router::new()
        .route("/api/status", get(status))
        .route("/api/pages", post(receive))
        .route("/api/pages/status", post(page_states))
        .route("/api/filter", get(filter_rules).post(add_filter_rule))
        .route("/api/filter/remove", post(remove_filter_rule))
        .route_layer(middleware::from_fn_with_state(Arc::clone(&shared), guard))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(shared)
}

/// Refuses requests without the token, or addressed to another host,
/// before their body is read.
async fn guard(State(shared): State<Arc<Shared>>, request: Request, next: Next) -> Response {
    match check(request.headers(), &shared.token, shared.port) {
        Ok(()) => next.run(request).await,
        Err(refused) => refused.into_response(),
    }
}

fn check(headers: &HeaderMap, token: &str, port: u16) -> Result<(), (StatusCode, &'static str)> {
    let host = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or_default();
    if host != format!("127.0.0.1:{port}") && host != format!("localhost:{port}") {
        return Err((
            StatusCode::FORBIDDEN,
            "requests must be addressed to 127.0.0.1 or localhost",
        ));
    }
    let sent = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .unwrap_or_default();
    if !same(sent.as_bytes(), token.as_bytes()) {
        return Err((
            StatusCode::UNAUTHORIZED,
            "wrong or missing token: copy the one `tabkeeper serve` prints into the extension's settings",
        ));
    }
    Ok(())
}

/// Compares in the same time wherever the bytes differ, so response times
/// don't give the token away byte by byte.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn status(State(shared): State<Arc<Shared>>) -> Response {
    let db = Arc::clone(&shared);
    let counted = tokio::task::spawn_blocking(move || {
        let db = lock(&db.db);
        anyhow::Ok((db.status_counts()?, db.count_waiting_for_tags()?))
    })
    .await;
    match counted {
        Ok(Ok((counts, waiting_for_tags))) => {
            let worker = lock(&shared.worker).clone();
            Json(Status {
                version: env!("CARGO_PKG_VERSION"),
                pending: counts.pending,
                done: counts.done,
                failed: counts.failed,
                unreachable: counts.unreachable,
                waiting_for_tags,
                tags_at_import: settings(&shared).config.tags.at_import,
                working: worker.working,
                error: worker.error,
            })
            .into_response()
        }
        Ok(Err(err)) => internal(&err),
        Err(err) => internal(&err.into()),
    }
}

#[derive(Deserialize)]
struct StatesRequest {
    /// Pages as the archive knows them: the `key` of each page in the answer
    /// to the request that sent it. A plain URL works too.
    keys: Vec<String>,
}

/// Where one page is.
#[derive(Debug, Serialize)]
struct PageState {
    key: String,
    /// waiting (to be archived, or for its note); archived (summarized and
    /// saved, its note written); failed; unreachable; unknown (not in the
    /// archive).
    state: &'static str,
}

fn page_state(db: &Db, notes: &Path, key: String) -> Result<PageState> {
    let url = normalize(&key).unwrap_or_else(|_| key.clone());
    let state = match db.page_status_and_note(&url)? {
        None => "unknown",
        Some(page) => match page.status.as_str() {
            "done" if note_written(notes, page.note_file.as_deref(), page.saved.as_deref()) => "archived",
            "done" | "pending" => "waiting",
            "failed" => "failed",
            "unreachable" => "unreachable",
            _ => "unknown",
        },
    };
    Ok(PageState { key, state })
}

/// Whether a page's note is on disk as it was saved: written at or after
/// the page was saved (its name is set before it's written, and an earlier
/// note, such as the one of a failed try, keeps the name).
fn note_written(notes: &Path, note: Option<&str>, saved: Option<&str>) -> bool {
    let (Some(note), Some(saved)) = (note, saved) else {
        return false;
    };
    let Ok(saved) = chrono::DateTime::parse_from_rfc3339(saved) else {
        return false;
    };
    std::fs::metadata(notes.join(note))
        .and_then(|m| m.modified())
        // A few seconds' leeway, for file systems with coarse times (FAT's
        // two seconds) or a share whose clock runs a little behind. The note
        // of a failed try is written by an earlier run, long before.
        .is_ok_and(|written| written + NOTE_TIME_LEEWAY >= SystemTime::from(saved))
}

/// `POST /api/pages/status`: where each of these pages is, so the extension
/// can close a tab once its page is archived.
async fn page_states(State(shared): State<Arc<Shared>>, Json(request): Json<StatesRequest>) -> Response {
    let looking = Arc::clone(&shared);
    let states = tokio::task::spawn_blocking(move || {
        let db = lock(&looking.db);
        request
            .keys
            .into_iter()
            .map(|key| page_state(&db, &looking.notes, key))
            .collect::<Result<Vec<_>>>()
    })
    .await;
    match states {
        Ok(Ok(pages)) => Json(serde_json::json!({ "pages": pages })).into_response(),
        Ok(Err(err)) => internal(&err),
        Err(err) => internal(&err.into()),
    }
}

async fn receive(State(shared): State<Arc<Shared>>, Json(request): Json<PagesRequest>) -> Response {
    let accepting = Arc::clone(&shared);
    match tokio::task::spawn_blocking(move || accept(&accepting, request)).await {
        Ok(Ok(received)) => {
            if received.added + received.retried + received.waiting > 0 {
                shared.arrived.notify_one();
            }
            Json(received).into_response()
        }
        Ok(Err(err)) => internal(&err),
        Err(err) => internal(&err.into()),
    }
}

/// The filter as it is now: the config's rules and those added since.
fn current_filter(shared: &Shared) -> Arc<Filter> {
    Arc::clone(&shared.filter.read().unwrap_or_else(PoisonError::into_inner))
}

/// `GET /api/filter`: every rule, with its list (allow or deny) and where it
/// comes from (config, command_line or added).
async fn filter_rules(State(shared): State<Arc<Shared>>) -> Response {
    Json(serde_json::json!({ "rules": current_filter(&shared).entries() })).into_response()
}

#[derive(Deserialize)]
struct RuleRequest {
    rule: String,
    list: List,
}

/// `POST /api/filter` with `{"rule": "domain:example.com", "list": "deny"}`:
/// keeps the rule in the archive, and answers as `GET /api/filter` does.
async fn add_filter_rule(State(shared): State<Arc<Shared>>, Json(request): Json<RuleRequest>) -> Response {
    change_filter(shared, request, true).await
}

/// `POST /api/filter/remove`: forgets a rule added before. Rules of the
/// config or the command line stay.
async fn remove_filter_rule(State(shared): State<Arc<Shared>>, Json(request): Json<RuleRequest>) -> Response {
    change_filter(shared, request, false).await
}

async fn change_filter(shared: Arc<Shared>, request: RuleRequest, add: bool) -> Response {
    let rule = match Filter::canonical(&request.rule) {
        Ok(rule) => rule,
        Err(err) => return (StatusCode::BAD_REQUEST, format!("{err:#}")).into_response(),
    };
    let changing = Arc::clone(&shared);
    let changed = tokio::task::spawn_blocking(move || {
        // Under the HTTP side's lock, so changes don't cross.
        let db = lock(&changing.db);
        let list = request.list;
        // A group's name in other case would be a second rule for the same
        // tabs, and removing one would leave the other. The lists change
        // only under this lock, so the filter has every rule.
        let twin = current_filter(&changing)
            .entries()
            .iter()
            .find(|e| add && e.list == list && e.rule != rule && Filter::same_rule(&e.rule, &rule))
            .map(|e| e.rule.clone());
        if let Some(twin) = twin {
            let name = if list == List::Deny { "block" } else { "allow" };
            return Ok(Some(format!(
                "{twin} is already on the {name} list, and covers the same tabs as {rule}"
            )));
        }
        // One transaction: the rule and what it leaves out go in together.
        let forgotten = db.in_transaction(|| {
            if !add {
                db.remove_filter_rule(&rule, list)?;
                return Ok(Vec::new());
            }
            db.add_filter_rule(&rule, list)?;
            if list == List::Allow {
                // Pages it holds back wait, as for a rule in the config.
                return Ok(Vec::new());
            }
            // A block rule: nothing of the pages it covers is read or kept.
            // Waiting ones go, and failed or unreachable ones lose the
            // browser's copy.
            let blocks = Filter::default().with_added(&[(rule.clone(), List::Deny)]);
            let mut forgotten = Vec::new();
            for (url, group) in db.urls_that_may_read_a_copy()? {
                // A page whose group isn't known waits instead: the rule may
                // not cover it, and while there are group rules no run reads
                // it.
                let found = match db::found(group.as_deref()) {
                    Found::InUnknownGroup => Found::InTab(None),
                    found => found,
                };
                if !blocks.allows_found(&url, found) {
                    db.forget_pending_page(&url)?;
                    forgotten.push(url);
                }
            }
            Ok(forgotten)
        })?;
        for url in forgotten {
            let _ = std::fs::remove_file(fetch::saved_path(&changing.captures, &url));
        }
        let filter = settings(&changing)
            .base_filter
            .with_added(&db.added_filter_rules()?);
        *changing.filter.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(filter);
        // Pages the old lists held back may go through now.
        changing.arrived.notify_one();
        anyhow::Ok(None)
    })
    .await;
    match changed {
        Ok(Ok(None)) => filter_rules(State(shared)).await,
        Ok(Ok(Some(refused))) => (StatusCode::BAD_REQUEST, refused).into_response(),
        Ok(Err(err)) => internal(&err),
        Err(err) => internal(&err.into()),
    }
}

fn internal(err: &anyhow::Error) -> Response {
    eprintln!("error: {err:#}");
    (StatusCode::INTERNAL_SERVER_ERROR, format!("{err:#}")).into_response()
}

/// What `accept` does with a page that is to wait.
enum Waits {
    Added { original: String, title: Option<String> },
    Retried,
    Already,
}

/// A sent page that is to wait, once its copy is kept.
struct Waiting {
    url: String,
    /// Its tab's group (`SentPage::tab_group`).
    group: String,
    /// The archive has another for it, or none: an import, or a new page.
    regroup: bool,
    waits: Waits,
    /// The browser's copy was kept.
    copy: bool,
}

/// Adds the sent pages to the archive, keeping the browser's copy of each,
/// and marks the waiting ones for tags now or later as the request asks. The
/// server's own setting (`serve --tags-later`) isn't stored with the pages:
/// it applies when they're archived, as for any run.
///
/// First the copies are kept, then the pages are added in one short
/// transaction: the worker, on its own connection, never sees a page waiting
/// without its tags choice, and doesn't wait on files being written. If the
/// request fails, no page is added; a copy already kept stays until a run
/// forgets it. Runs under the HTTP side's lock, which the worker takes to
/// forget copies, so it never forgets one whose page isn't added yet, and to
/// save each page, so a copy kept for a page being archived is seen then
/// (`NewerCopies`).
fn accept(shared: &Shared, request: PagesRequest) -> Result<Received> {
    let db = lock(&shared.db);
    let tags_later = request.tags_later;
    let (received, waiting) = keep_copies(shared, &db, request)?;
    // A request with nothing to write doesn't take the write lock, as
    // before pages could leave their tags for later: no page waits, or only
    // pages already waiting are sent again, without a copy or a choice.
    let writes = !waiting.is_empty()
        && (tags_later.is_some()
            || waiting
                .iter()
                .any(|w| w.copy || w.regroup || matches!(w.waits, Waits::Added { .. } | Waits::Retried)));
    if !writes {
        return Ok(received);
    }
    db.in_transaction(|| {
        for Waiting {
            url,
            group,
            regroup,
            waits,
            copy,
        } in &waiting
        {
            match waits {
                Waits::Added { original, title } => {
                    db.add_page(url, original, title.as_deref(), "browser")?;
                }
                // A page that failed is tried again (from the browser's copy,
                // the one kept, or fetched); so is one sent with a copy that
                // failed after its status was read. retry_page only changes
                // failed and unreachable pages.
                Waits::Retried => {
                    db.retry_page(url)?;
                }
                Waits::Already if *copy => {
                    db.retry_page(url)?;
                }
                Waits::Already => {}
            }
            // As long as it waits, rules on tab groups ask about the tab it
            // was last sent from.
            if *regroup {
                db.set_tab_group(url, group)?;
            }
            // Left out, a page already waiting keeps its choice.
            if let Some(later) = tags_later {
                db.set_tags_later(url, later)?;
            }
        }
        Ok(())
    })?;
    Ok(received)
}

/// Sorts the sent pages and keeps the browser's copy of each one that is to
/// wait. Changes nothing in the database. Each waiting page comes with
/// whether its copy was kept.
fn keep_copies(shared: &Shared, db: &Db, request: PagesRequest) -> Result<(Received, Vec<Waiting>)> {
    let mut received = Received {
        tags_later: request.tags_later.unwrap_or(false) || !settings(shared).config.tags.at_import,
        ..Received::default()
    };
    let mut waiting = Vec::new();
    let urls: Vec<_> = request.pages.iter().map(|page| normalize(&page.url)).collect();
    // Each page is handled once, from the first tab that sent its HTML, or
    // its first tab if none did; its other tabs are repeats of that one.
    let filter = current_filter(shared);
    let mut chosen: HashMap<&str, usize> = HashMap::new();
    for (i, url) in urls.iter().enumerate() {
        let Ok(url) = url else { continue };
        match chosen.get(url.as_str()) {
            Some(&first) if request.pages[first].html.is_some() || request.pages[i].html.is_none() => {}
            _ => {
                chosen.insert(url, i);
            }
        }
    }
    let chosen: HashMap<String, usize> = chosen.into_iter().map(|(url, i)| (url.to_string(), i)).collect();
    let mut outcomes: Vec<Option<PageOutcome>> = Vec::with_capacity(urls.len());
    let mut repeats = Vec::new();
    for (i, (page, url)) in request.pages.into_iter().zip(urls).enumerate() {
        let url = match url {
            Ok(url) => url,
            Err(Rejected::NotWeb(_)) => {
                received.not_web += 1;
                outcomes.push(Some(PageOutcome::not_kept("not_web", None)));
                continue;
            }
            Err(Rejected::Invalid) => {
                received.invalid.push(page.url);
                outcomes.push(Some(PageOutcome::not_kept("invalid", None)));
                continue;
            }
        };
        let first = chosen[&url];
        if first != i {
            received.duplicates += 1;
            repeats.push((i, first));
            outcomes.push(None);
            continue;
        }
        let group = page.tab_group().to_string();
        if !filter.allows_found(&url, db::found(Some(&group))) {
            received.filtered += 1;
            outcomes.push(Some(PageOutcome::not_kept("filtered", None)));
            continue;
        }
        let known = db.page_retry(&url)?;
        let status = known.as_ref().map(|k| k.status.clone());
        let tried_before = known.as_ref().is_some_and(|k| k.tried_before);
        // Sent again, a page that failed or couldn't be fetched is tried
        // again: from the browser's copy if it has one (a page the server
        // couldn't fetch may work from it), else from the copy kept from
        // before or fetched anew, as settings or the site may have changed.
        // Without the browser's copy, not a page whose failure won't change
        // that way: one not found or not HTML would fail again on every send,
        // and one behind a login could be archived as its sign-in page.
        // A 429 is stored as blocked too, but passes.
        let lasting = known.as_ref().is_some_and(|k| {
            matches!(k.error_kind.as_deref(), Some("not_found" | "unsupported_type"))
                || (k.error_kind.as_deref() == Some("blocked")
                    && !k.error.as_deref().is_some_and(|e| e.contains("429")))
        });
        let retry =
            matches!(status.as_deref(), Some("failed" | "unreachable")) && (page.html.is_some() || !lasting);
        if status.is_some() && status.as_deref() != Some("pending") && !retry {
            received.known += 1;
            let archived = status.as_deref() == Some("done");
            outcomes.push(Some(PageOutcome {
                // Already in the archive, where what the tab shows now isn't
                // kept, as the archive keeps its earlier copy of a page; or
                // failed in a way only the tab's copy can change.
                outcome: if archived { "archived" } else { "failed_before" },
                key: Some(url.clone()),
                kept: false,
                same_as: None,
                reason: if archived {
                    None
                } else {
                    known.as_ref().and_then(|k| k.error_kind.clone())
                },
            }));
            continue;
        }
        // Kept before the page waits, so the worker never fetches a page the
        // browser sent.
        let copy_kept = page.html.is_some();
        // The server has the page once it has a copy of it: this one, or
        // one an earlier request sent for a page still waiting.
        // Not a page tried again (now, or waiting since an earlier send)
        // from the copy of a try that failed: the tab may be needed to send
        // it loaded, should it fail again. A copy sent since that try, by a
        // send that tried it again, is the tab's own, though.
        let saved = fetch::saved_path(&shared.captures, &url);
        let fresh_copy = known
            .as_ref()
            .and_then(|k| k.processed_at.as_deref())
            .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
            .is_some_and(|at| {
                std::fs::metadata(&saved)
                    .and_then(|m| m.modified())
                    .is_ok_and(|written| written > SystemTime::from(at))
            });
        let kept = copy_kept || (saved.exists() && (!tried_before || fresh_copy));
        if let Some(mut html) = page.html {
            fetch::cut_html(&mut html);
            let copy = FetchedPage {
                final_url: page.url.clone(),
                html,
            };
            fetch::write_saved(&shared.captures, &url, &copy)
                .with_context(|| format!("keeping the page in {}", shared.captures.display()))?;
        }
        let (waits, outcome) = match status {
            None => {
                received.added += 1;
                let title = page.title.as_deref().map(str::trim).filter(|t| !t.is_empty());
                let added = Waits::Added {
                    original: page.url,
                    title: title.map(str::to_string),
                };
                (added, "added")
            }
            Some(_) if retry => {
                received.retried += 1;
                (Waits::Retried, "retried")
            }
            Some(_) => {
                received.waiting += 1;
                (Waits::Already, "waiting")
            }
        };
        outcomes.push(Some(PageOutcome {
            outcome,
            key: Some(url.clone()),
            kept,
            same_as: None,
            reason: None,
        }));
        let regroup = known
            .as_ref()
            .is_none_or(|k| k.tab_group.as_deref() != Some(&group));
        waiting.push(Waiting {
            url,
            group,
            regroup,
            waits,
            copy: copy_kept,
        });
    }
    // A repeat says what its page's chosen tab got.
    for (i, first) in repeats {
        let of = outcomes[first].as_ref().expect("the chosen tab was handled");
        outcomes[i] = Some(PageOutcome {
            outcome: "duplicate",
            key: of.key.clone(),
            kept: of.kept,
            same_as: Some(first),
            reason: None,
        });
    }
    received.pages = outcomes
        .into_iter()
        .map(|o| o.expect("every tab has an outcome"))
        .collect();
    Ok((received, waiting))
}

async fn start_worker(shared: &Shared, out: &Path, lang: &LangMode) -> Result<()> {
    let mut db = loop {
        match Db::open(&out.join("tabkeeper.db")) {
            Ok(db) => break db,
            Err(err) => {
                let error = format!("the worker can't open the archive: {err:#}");
                eprintln!(
                    "error: {error}\nIt tries again in {} minutes.",
                    RETRY_AFTER_ERROR.as_secs() / 60
                );
                set_worker_error(shared, error);
                let _ = tokio::time::timeout(RETRY_AFTER_ERROR, shared.arrived.notified()).await;
            }
        }
    };
    // The model's client, kept while its settings stay the same, so a
    // reload doesn't restart its requests-per-minute spacing.
    let mut kept_llm: Option<crate::llm::OpenAiCompatible> = None;
    // Anew with each config the server reads.
    loop {
        let settings = settings(shared);
        let config = &settings.config;
        let reuse = kept_llm.take().filter(|llm| llm.config() == &config.llm);
        let built = fetch::HttpFetcher::new(&config.fetch).and_then(|http| {
            let llm = match reuse {
                Some(llm) => llm,
                None => crate::llm::OpenAiCompatible::new(&config.llm)?,
            };
            Ok((http, llm))
        });
        let (http, llm) = match built {
            Ok(built) => built,
            Err(err) => {
                // Settings it can't start with: it waits for the config
                // file to change.
                let error = format!("the worker can't start with these settings: {err:#}");
                eprintln!(
                    "error: {error}\nIt starts once the config file is fixed and saved; a missing environment \
                     variable needs the server started again with it set."
                );
                set_worker_error(shared, error);
                while self::settings(shared).version == settings.version {
                    shared.arrived.notified().await;
                }
                continue;
            }
        };
        // What stopped it before is fixed.
        lock(&shared.worker).error = None;
        let fetcher = fetch::CapturedFetcher::recording(
            fetch::CachedFetcher::new(http, std::env::var_os(fetch::PAGE_CACHE_VAR).map(Into::into)),
            shared.captures.clone(),
        );
        work(
            shared,
            &mut db,
            &fetcher,
            &llm,
            config,
            lang,
            out,
            settings.version,
        )
        .await;
        kept_llm = Some(llm);
    }
}

/// Says why the worker isn't working.
fn set_worker_error(shared: &Shared, error: String) {
    *lock(&shared.worker) = WorkerStatus {
        working: false,
        error: Some(error),
    };
}

/// The settings as they are now.
fn settings(shared: &Shared) -> Arc<Settings> {
    Arc::clone(&shared.settings.read().unwrap_or_else(PoisonError::into_inner))
}

/// Reads the config file again whenever it changes, until the server stops.
async fn watch_config(shared: Arc<Shared>, watch: WatchConfig) {
    let WatchConfig { path, mut seen, load } = watch;
    let load = Arc::new(load);
    let shown = path.display().to_string();
    // A problem that lasts is reported once, not every few seconds: a file
    // that can't be read, or a reload that fails for another reason.
    let mut unreadable = None;
    let mut failing = None;
    loop {
        tokio::time::sleep(CONFIG_CHECK).await;
        let first = read_config_file(&path).await;
        if first.is_ok() {
            unreadable = None;
        }
        if first.as_ref().is_ok_and(|now| *now == seen) {
            continue;
        }
        let mut now = first;
        if let Ok(changed) = &now {
            let changed = changed.is_some();
            tokio::time::sleep(CONFIG_SETTLE).await;
            now = read_config_file(&path).await;
            // Gone just after it changed: an editor between moving the old
            // file aside and writing the new one. It's read next time.
            if changed && now.as_ref().is_ok_and(Option::is_none) {
                continue;
            }
        }
        let bytes = match now {
            Ok(bytes) => bytes,
            Err(err) => {
                let err = err.to_string();
                if unreadable.as_ref() != Some(&err) {
                    eprintln!("warning: can't read {shown} ({err}); the server keeps the settings it has.");
                    unreadable = Some(err);
                }
                continue;
            }
        };
        if bytes == seen {
            continue;
        }
        let Some(bytes) = bytes else {
            eprintln!("warning: {shown} is gone; the server keeps the settings it has.");
            seen = None;
            continue;
        };
        let (from, load, text) = (Arc::clone(&shared), Arc::clone(&load), bytes.clone());
        let reloaded = tokio::task::spawn_blocking(move || reload_config(&from, &load, &text)).await;
        if !matches!(reloaded, Ok(Err(_))) {
            failing = None;
        }
        match reloaded {
            Ok(Ok(Ok(config))) => {
                seen = Some(bytes);
                let tags = if config.tags.at_import {
                    "Pages get tags as they're archived, unless the extension asks for summaries only"
                } else {
                    "Pages get summaries only; `tabkeeper revise-tags` tags them"
                };
                println!(
                    "Read {shown} again: {} at {}. {tags}. Block and allow rules apply now; the rest from the next pages, as a run under way finishes with the settings it started with.",
                    config.llm.model, config.llm.base_url
                );
            }
            // The file's fault: it waits for the next change.
            Ok(Ok(Err(err))) => {
                seen = Some(bytes);
                eprintln!("warning: {shown} changed, but the server keeps the settings it has: {err:#}");
            }
            // Reading it panicked: the file's fault too.
            Err(err) => {
                seen = Some(bytes);
                eprintln!(
                    "warning: {shown} changed, but reading it failed, so the server keeps the settings it has: {err}"
                );
            }
            // Not the file's fault (the archive, say): it's tried again.
            Ok(Err(err)) => {
                let err = format!("{err:#}");
                if failing.as_ref() != Some(&err) {
                    eprintln!("warning: taking the changes to {shown} failed, and is tried again: {err}");
                    failing = Some(err);
                }
            }
        }
    }
}

/// The config file's contents; None if there's no file.
/// Off the HTTP side's threads, as a file on a slow disk could hold one up.
async fn read_config_file(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || match std::fs::read(&path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    })
    .await
    .unwrap_or_else(|err| Err(std::io::Error::other(err)))
}

/// Takes the config from the file's contents, if they can be used (the
/// inner result: an error is the file's), and the worker starts anew with
/// it when it's done with what it's doing. The outer error isn't the file's.
fn reload_config(shared: &Shared, load: &LoadConfig, text: &[u8]) -> Result<Result<Config>> {
    let checked = load(text).and_then(|(config, base_filter)| {
        // Settings the worker couldn't start with are refused here.
        fetch::HttpFetcher::new(&config.fetch)?;
        crate::llm::OpenAiCompatible::new(&config.llm)?;
        Ok((config, base_filter))
    });
    let (config, base_filter) = match checked {
        Ok(checked) => checked,
        Err(err) => return Ok(Err(err)),
    };
    // Under the HTTP side's lock, as a rule added from the extension is.
    let db = lock(&shared.db);
    let filter = base_filter.with_added(&db.added_filter_rules()?);
    // The filter first: a worker that sees the new settings has their rules.
    *shared.filter.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(filter);
    let mut settings = shared.settings.write().unwrap_or_else(PoisonError::into_inner);
    *settings = Arc::new(Settings {
        config: config.clone(),
        base_filter,
        version: settings.version + 1,
    });
    drop(settings);
    drop(db);
    // A worker waiting after an error tries again now, with these settings.
    shared.arrived.notify_one();
    Ok(Ok(config))
}

/// Processes the waiting pages whenever pages arrive, starting with those
/// left waiting by an earlier run.
#[allow(clippy::too_many_arguments)]
async fn work<F: Fetcher, L: Llm>(
    shared: &Shared,
    db: &mut Db,
    fetcher: &CapturedFetcher<F>,
    llm: &L,
    config: &Config,
    lang: &LangMode,
    out: &Path,
    version: u64,
) {
    // Until the config file is read again.
    while settings(shared).version == version {
        lock(&shared.worker).working = true;
        let error = match run_once(shared, db, fetcher, llm, config, lang, out).await {
            Ok(summary) => {
                let s = &summary.stats;
                if s.done + s.unreachable + s.failed > 0 {
                    println!(
                        "Archived {} ({} unreachable, {} failed); notes in {}.",
                        crate::reconcile::pages(s.done),
                        s.unreachable,
                        s.failed,
                        out.join(render::NOTES_DIR).display()
                    );
                    match db.count_waiting_for_tags() {
                        Ok(0) => {}
                        Ok(1) => println!("1 page waits for tags: `tabkeeper revise-tags` tags it."),
                        Ok(n) => println!("{n} pages wait for tags: `tabkeeper revise-tags` tags them."),
                        Err(err) => eprintln!("error: counting the pages waiting for tags: {err:#}"),
                    }
                }
                match summary.stop {
                    Some(Stop::Error(err)) => Some(format!("{err:#}")),
                    _ => None,
                }
            }
            Err(err) => Some(format!("{err:#}")),
        };
        if let Some(err) = &error {
            eprintln!(
                "error: {err}\nThe waiting pages are tried again in {} minutes, or as soon as more arrive.",
                RETRY_AFTER_ERROR.as_secs() / 60
            );
        }
        let failed = error.is_some();
        *lock(&shared.worker) = WorkerStatus {
            working: false,
            error,
        };
        if failed {
            let _ = tokio::time::timeout(RETRY_AFTER_ERROR, shared.arrived.notified()).await;
        } else {
            shared.arrived.notified().await;
        }
    }
}

/// Processes the waiting pages as `import` does, renders the notes, and
/// forgets the browser's copies of the pages that are done.
async fn run_once<F: Fetcher, L: Llm>(
    shared: &Shared,
    db: &mut Db,
    fetcher: &CapturedFetcher<F>,
    llm: &L,
    config: &Config,
    lang: &LangMode,
    out: &Path,
) -> Result<pipeline::RunSummary> {
    let started = SystemTime::now();
    // What earlier runs read without saving, such as a run an error
    // stopped: each page is read again.
    fetcher.forget_reads();
    let gate = NewerCopies { shared, fetcher };
    // The rules as this run starts; one added meanwhile applies from the next.
    let filter = current_filter(shared);
    let options = pipeline::RunOptions {
        config,
        lang,
        filter: &filter,
        limit: None,
        budget: pipeline::Budget::default(),
        progress_to_stderr: true,
        // Each page's note as soon as it's archived, so the extension can
        // close its tab then (`/api/pages/status`).
        notes: Some(pipeline::NoteWriting {
            out,
            title: config.notes.title,
            tags: config.tags.style,
        }),
        saving: Some(&gate),
        for_server: true,
    };
    let run = async {
        let summary = pipeline::process_pending(&mut *db, fetcher, llm, &options).await?;
        let s = &summary.stats;
        if s.done + s.unreachable + s.failed > 0 {
            render::render_all(db, out, config.notes.title, config.tags.style)?;
        }
        anyhow::Ok(summary)
    }
    .await;
    // A save whose rollback failed may have left its transaction open: it
    // would keep the archive locked until the next run's first save. If it
    // can't be ended, a new connection replaces this one, whose closing ends
    // it.
    if let Err(err) = db.rollback_open() {
        eprintln!("warning: {err:#}");
        match Db::open(&out.join("tabkeeper.db")) {
            Ok(fresh) => *db = fresh,
            Err(err) => eprintln!("warning: opening the archive again: {err:#}"),
        }
    }
    // Under the HTTP side's lock, which `accept` holds from reading a page's
    // status until its copy is kept and the page added, so no copy is
    // forgotten between being kept and its page being added. Only file
    // names are compared, so it's quick enough for every run.
    if let Err(err) = forget_captures(&lock(&shared.db), &shared.captures, started) {
        eprintln!("warning: forgetting the browser's copies of archived pages: {err:#}");
    }
    run
}

/// Holds back saving a page whose copy the browser sent while the page was
/// being archived, from the web or from an older copy: the page waits
/// again, to be archived from the copy `accept` told the browser the server
/// has, by the next run, which starts at once, or after a restart. Nothing
/// of what was read before is saved, so the page isn't reported archived
/// meanwhile. The copy is compared, and the page saved, under the HTTP
/// side's lock, which `accept` holds from reading a page's status until its
/// copy is kept: a copy is either kept before the comparison, and the page
/// waits again, or after the page is saved, when the page is archived and
/// gets no copy.
///
/// The worker tries that lock only once it holds the archive's write lock
/// (`SaveGate`), and doesn't wait for it while it does: so no request waits
/// behind the worker for another program's write, such as `revise-tags`'s,
/// nor `accept` for the worker's.
struct NewerCopies<'a, F> {
    shared: &'a Shared,
    fetcher: &'a CapturedFetcher<F>,
}

impl<F: Fetcher> pipeline::SaveGate for NewerCopies<'_, F> {
    fn try_save(
        &self,
        url: &str,
        found: Found,
        save: &mut dyn FnMut() -> Result<()>,
    ) -> Option<Result<bool>> {
        let _http = match self.shared.db.try_lock() {
            Ok(held) => held,
            Err(TryLockError::Poisoned(held)) => held.into_inner(),
            Err(TryLockError::WouldBlock) => return None,
        };
        if self.fetcher.copy_changed(url) {
            self.shared.arrived.notify_one();
            return Some(Ok(false));
        }
        // Left out by a rule added since the run started: not archived.
        if !current_filter(self.shared).allows_found(url, found) {
            return Some(Ok(false));
        }
        Some(save().map(|()| true))
    }

    fn wait(&self) {
        drop(lock(&self.shared.db));
    }

    fn wanted(&self, url: &str, found: Found) -> bool {
        current_filter(self.shared).allows_found(url, found)
    }
}

fn modified_before(path: &Path, before: SystemTime) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .is_ok_and(|modified| modified < before)
}

/// Deletes the browser's copies no page needs any more, among those kept
/// before `before` (a later one is left for the next run to judge):
/// those of pages that are done or not in the archive, and half-written
/// ones. A page still waiting, failed or unreachable keeps its copy, which
/// trying it again reads. A copy's file name comes from its page's URL, so
/// no copy is read. A copy that can't be deleted is reported and left.
/// `import` forgets the copies of the pages it archived this way.
pub(crate) fn forget_captures(db: &Db, captures: &Path, before: SystemTime) -> Result<usize> {
    let Ok(entries) = std::fs::read_dir(captures) else {
        return Ok(0);
    };
    let needed: HashSet<std::ffi::OsString> = db
        .urls_that_may_read_a_copy()?
        .iter()
        .filter_map(|(url, _)| {
            fetch::saved_path(captures, url)
                .file_name()
                .map(ToOwned::to_owned)
        })
        .collect();
    let mut forgotten = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let ours = matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("json" | "partial")
        );
        if !ours || needed.contains(&entry.file_name()) || !modified_before(&path, before) {
            continue;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => forgotten += 1,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => eprintln!("warning: couldn't delete {}: {err}", path.display()),
        }
    }
    Ok(forgotten)
}

fn load_or_create_token(path: &Path) -> Result<String> {
    if let Ok(text) = std::fs::read_to_string(path) {
        let token = text.trim();
        if !token.is_empty() {
            return Ok(token.to_string());
        }
    }
    let mut bytes = [0u8; 24];
    getrandom::getrandom(&mut bytes).map_err(|err| anyhow::anyhow!("making the token: {err}"))?;
    let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    write_private(path, &token).with_context(|| format!("writing {}", path.display()))?;
    Ok(token)
}

/// Writes a file only its owner can read.
#[cfg(unix)]
pub(crate) fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?
        .write_all(text.as_bytes())
}

#[cfg(not(unix))]
pub(crate) fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    std::fs::write(path, text)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use futures_util::FutureExt;

    use super::*;
    use crate::fetch::{CapturedFetcher, FetchError, FetchErrorKind};
    use crate::filter::FromConfig;
    use crate::llm::{PageSummary, PageTag, SummaryRequest};

    const TOKEN: &str = "secret";

    /// The HTTP side's state, on an archive in `dir`.
    fn shared(dir: &Path, port: u16) -> Shared {
        let rules = crate::config::FilterConfig {
            mode: crate::config::FilterMode::Deny,
            rules: vec!["domain:bank.example.com".into()],
        };
        Shared {
            token: TOKEN.into(),
            port,
            db: Mutex::new(Db::open(&dir.join("tabkeeper.db")).unwrap()),
            captures: dir.join(CAPTURES_DIR),
            notes: dir.join(render::NOTES_DIR),
            settings: RwLock::new(Arc::new(Settings {
                config: Config::default(),
                base_filter: Filter::from_config(&rules, &[], &[]).unwrap(),
                version: 0,
            })),
            filter: RwLock::new(Arc::new(Filter::from_config(&rules, &[], &[]).unwrap())),
            arrived: Notify::new(),
            worker: Mutex::default(),
        }
    }

    fn page(url: &str, html: Option<&str>) -> SentPage {
        SentPage {
            url: url.into(),
            title: Some(format!("Tab {url}")),
            html: html.map(Into::into),
            group: None,
            group_unknown: false,
        }
    }

    fn in_group(url: &str, group: &str) -> SentPage {
        SentPage {
            group: Some(group.into()),
            ..page(url, Some("<p>Text</p>"))
        }
    }

    /// Sends pages without a tags choice, as a script or an older extension.
    fn send(shared: &Shared, pages: Vec<SentPage>) -> Received {
        accept(
            shared,
            PagesRequest {
                pages,
                tags_later: None,
            },
        )
        .unwrap()
    }

    /// Sends pages with tags now (false) or later (true), as the extension does.
    fn send_choosing(shared: &Shared, pages: Vec<SentPage>, later: bool) -> Received {
        accept(
            shared,
            PagesRequest {
                pages,
                tags_later: Some(later),
            },
        )
        .unwrap()
    }

    fn outcome(outcome: &'static str, key: Option<&str>, kept: bool) -> PageOutcome {
        PageOutcome {
            outcome,
            key: key.map(Into::into),
            kept,
            same_as: None,
            reason: None,
        }
    }

    /// A page that failed, not tried again without its tab's copy.
    fn failed_before(key: &str, reason: &str) -> PageOutcome {
        PageOutcome {
            reason: Some(reason.into()),
            ..outcome("failed_before", Some(key), false)
        }
    }

    fn repeat(of: usize, key: Option<&str>, kept: bool) -> PageOutcome {
        PageOutcome {
            same_as: Some(of),
            ..outcome("duplicate", key, kept)
        }
    }

    /// Sends pages for summaries only, their tags left for later.
    fn send_for_tags_later(shared: &Shared, pages: Vec<SentPage>) -> Received {
        send_choosing(shared, pages, true)
    }

    /// Refuses every page, as a model server refuses a request it can't take.
    struct Refusing;

    impl Llm for Refusing {
        async fn summarize(&self, _: &SummaryRequest<'_>) -> Result<PageSummary> {
            Err(crate::llm::PageRejected::rejected("too long for the model".into()).into())
        }
    }

    /// Records the URLs it's asked for, and finds nothing at any of them.
    #[derive(Default)]
    struct Offline(RefCell<Vec<String>>);

    impl Fetcher for &Offline {
        async fn fetch(&self, url: &str) -> Result<FetchedPage, FetchError> {
            self.0.borrow_mut().push(url.to_string());
            Err(FetchError {
                kind: FetchErrorKind::Connection,
                message: "offline".into(),
            })
        }
    }

    /// Summarizes every page as being about the start of its text.
    struct Reader;

    impl Llm for Reader {
        async fn summarize(&self, request: &SummaryRequest<'_>) -> Result<PageSummary> {
            let start: String = request
                .text
                .split_whitespace()
                .take(3)
                .collect::<Vec<_>>()
                .join(" ");
            Ok(PageSummary {
                title: start.clone(),
                summary: format!("A page that begins: {start}."),
                language: "en".into(),
                tags: vec![PageTag {
                    name: "reading".into(),
                    description: "pages read in the browser".into(),
                }],
            })
        }
    }

    /// One run of the worker, with its own connection, as the server's has.
    async fn run(shared: &Shared, dir: &Path, fetcher: &Offline) -> pipeline::Stats {
        run_with(shared, dir, fetcher).await
    }

    async fn run_with<F: Fetcher>(shared: &Shared, dir: &Path, fetcher: F) -> pipeline::Stats {
        let mut db = Db::open(&dir.join("tabkeeper.db")).unwrap();
        let fetcher = CapturedFetcher::recording(fetcher, shared.captures.clone());
        let config = Config::default();
        run_once(
            shared,
            &mut db,
            &fetcher,
            &Reader,
            &config,
            &LangMode::English,
            dir,
        )
        .await
        .unwrap()
        .stats
    }

    fn captures(shared: &Shared) -> usize {
        std::fs::read_dir(&shared.captures)
            .map(|d| d.count())
            .unwrap_or(0)
    }

    #[test]
    fn only_requests_to_this_computer_with_the_token_get_through() {
        let headers = |host: &str, auth: Option<&str>| {
            let mut h = HeaderMap::new();
            h.insert(header::HOST, host.parse().unwrap());
            if let Some(auth) = auth {
                h.insert(header::AUTHORIZATION, auth.parse().unwrap());
            }
            h
        };
        assert!(check(&headers("127.0.0.1:7343", Some("Bearer secret")), TOKEN, 7343).is_ok());
        assert!(check(&headers("localhost:7343", Some("Bearer secret")), TOKEN, 7343).is_ok());
        for (host, auth, refused) in [
            ("127.0.0.1:7343", None, StatusCode::UNAUTHORIZED),
            ("127.0.0.1:7343", Some("Bearer secreT"), StatusCode::UNAUTHORIZED),
            ("127.0.0.1:7343", Some("Bearer secret2"), StatusCode::UNAUTHORIZED),
            ("127.0.0.1:7343", Some("secret"), StatusCode::UNAUTHORIZED),
            ("evil.example:7343", Some("Bearer secret"), StatusCode::FORBIDDEN),
            ("127.0.0.1:8080", Some("Bearer secret"), StatusCode::FORBIDDEN),
        ] {
            assert_eq!(
                check(&headers(host, auth), TOKEN, 7343).unwrap_err().0,
                refused,
                "{host} {auth:?}"
            );
        }
    }

    #[test]
    fn sent_pages_are_added_like_an_import_adds_a_list() {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared(dir.path(), 7343);
        let received = send(
            &shared,
            vec![
                page("https://a.example/post?utm_source=feed", Some("<p>A</p>")),
                page("https://a.example/post#comments", Some("<p>A again</p>")),
                page("https://b.example/", None),
                page("chrome://newtab/", None),
                page("not a url", None),
                page("https://bank.example.com/account", Some("<p>balance</p>")),
            ],
        );
        let a = Some("https://a.example/post");
        assert_eq!(
            received,
            Received {
                added: 2,
                duplicates: 1,
                filtered: 1,
                not_web: 1,
                invalid: vec!["not a url".into()],
                // Tab by tab, for the extension: a page sent without the
                // browser's copy isn't kept until it's fetched and archived.
                pages: vec![
                    outcome("added", a, true),
                    repeat(0, a, true),
                    outcome("added", Some("https://b.example/"), false),
                    outcome("not_web", None, false),
                    outcome("invalid", None, false),
                    outcome("filtered", None, false),
                ],
                ..Default::default()
            }
        );
        assert_eq!(
            captures(&shared),
            1,
            "only the page with HTML is kept, and not the filtered one"
        );
        let kept = fetch::read_saved(&shared.captures, "https://a.example/post").unwrap();
        assert_eq!(kept.html, "<p>A</p>");
        assert_eq!(kept.final_url, "https://a.example/post?utm_source=feed");
        let again = send(
            &shared,
            vec![page("https://a.example/post", Some("<p>newer</p>"))],
        );
        assert_eq!(
            again,
            Received {
                waiting: 1,
                pages: vec![outcome("waiting", Some("https://a.example/post"), true)],
                ..Default::default()
            }
        );
        assert_eq!(
            fetch::read_saved(&shared.captures, "https://a.example/post")
                .unwrap()
                .html,
            "<p>newer</p>"
        );
    }

    #[tokio::test]
    async fn the_browsers_copy_is_archived_without_fetching_and_then_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared(dir.path(), 7343);
        let article = format!(
            "<html><head><title>Sourdough</title></head><body><article><p>{}</p></article></body></html>",
            "Sourdough bread rises with wild yeast. It needs a starter, flour and time. ".repeat(10)
        );
        let article = article.as_str();
        send(
            &shared,
            vec![
                page("https://bread.example/", Some(article)),
                page("https://down.example/", None),
            ],
        );
        let fetcher = Offline::default();
        let stats = run(&shared, dir.path(), &fetcher).await;
        assert_eq!((stats.done, stats.unreachable), (1, 1));
        assert_eq!(
            *fetcher.0.borrow(),
            ["https://down.example/"],
            "only the page sent without HTML is fetched"
        );
        assert_eq!(
            captures(&shared),
            0,
            "the copy is forgotten once the page is done"
        );
        let notes: Vec<String> = std::fs::read_dir(dir.path().join(render::NOTES_DIR))
            .unwrap()
            .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
            .collect();
        let note = notes
            .iter()
            .find(|n| n.contains("https://bread.example/"))
            .expect("a note for the page");
        assert!(note.contains("source: browser"), "{note}");
        assert!(
            note.contains("A page that begins:") && note.contains("Sourdough"),
            "{note}"
        );

        // The page that couldn't be fetched works once the browser sends its copy.
        let known = send(
            &shared,
            vec![
                page("https://bread.example/", Some(article)),
                page("https://down.example/", Some(article)),
            ],
        );
        assert_eq!(
            known,
            Received {
                known: 1,
                retried: 1,
                pages: vec![
                    outcome("archived", Some("https://bread.example/"), false),
                    outcome("retried", Some("https://down.example/"), true),
                ],
                ..Default::default()
            }
        );
        assert_eq!(captures(&shared), 1, "a known page's copy isn't kept");
        let stats = run(&shared, dir.path(), &fetcher).await;
        assert_eq!((stats.done, stats.unreachable), (1, 0));
        assert_eq!(fetcher.0.borrow().len(), 1, "nothing more was fetched");
        assert_eq!(
            lock(&shared.db)
                .page_status("https://down.example/")
                .unwrap()
                .as_deref(),
            Some("done")
        );
    }

    fn note_for(dir: &Path, url: &str) -> String {
        std::fs::read_dir(dir.join(render::NOTES_DIR))
            .unwrap()
            .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
            .find(|n| n.contains(url))
            .expect("a note for the page")
    }

    #[tokio::test]
    async fn pages_sent_for_summaries_only_wait_for_their_tags() {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared(dir.path(), 7343);
        let article = format!(
            "<html><head><title>Sourdough</title></head><body><article><p>{}</p></article></body></html>",
            "Sourdough bread rises with wild yeast. It needs a starter, flour and time. ".repeat(10)
        );
        let article = Some(article.as_str());
        assert!(!send(&shared, vec![page("https://now.example/", article)]).tags_later);
        let later = send_for_tags_later(
            &shared,
            vec![
                page("https://later.example/", article),
                page("https://changed.example/", article),
            ],
        );
        assert_eq!((later.added, later.tags_later), (2, true));
        // The latest request decides for a page still waiting.
        let again = send_choosing(&shared, vec![page("https://changed.example/", article)], false);
        assert_eq!((again.waiting, again.tags_later), (1, false));

        let stats = run(&shared, dir.path(), &Offline::default()).await;
        assert_eq!(stats.done, 3);
        let waiting: Vec<String> = lock(&shared.db)
            .pages_waiting_for_tags()
            .unwrap()
            .into_iter()
            .map(|p| p.url)
            .collect();
        assert_eq!(waiting, ["https://later.example/"]);
        let later_note = note_for(dir.path(), "https://later.example/");
        assert!(
            later_note.contains("A page that begins:") && !later_note.contains("reading"),
            "a summary and no tags: {later_note}"
        );
        for url in ["https://now.example/", "https://changed.example/"] {
            let note = note_for(dir.path(), url);
            assert!(note.contains("reading"), "tagged: {note}");
        }
    }

    fn sourdough() -> String {
        format!(
            "<html><head><title>Sourdough</title></head><body><article><p>{}</p></article></body></html>",
            "Sourdough bread rises with wild yeast. It needs a starter, flour and time. ".repeat(10)
        )
    }

    #[tokio::test]
    async fn a_page_that_fails_keeps_its_tags_choice_for_a_retry() {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared(dir.path(), 7343);
        send_for_tags_later(&shared, vec![page("https://down.example/", None)]);
        let stats = run(&shared, dir.path(), &Offline::default()).await;
        assert_eq!(stats.unreachable, 1);
        let db = lock(&shared.db);
        assert_eq!(db.retry_failed().unwrap(), 1);
        let id = db.pending_pages().unwrap()[0].id;
        assert!(
            db.tags_later(id).unwrap(),
            "tried again, it still gets a summary only"
        );
    }

    #[tokio::test]
    async fn each_page_says_where_it_is_and_its_note_comes_as_soon_as_it_is_archived() {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared(dir.path(), 7343);
        let article = sourdough();
        let bread = "https://bread.example/";
        let down = "https://down.example/";
        send(&shared, vec![page(bread, Some(&article)), page(down, None)]);
        // Sent again without a copy, a waiting page is still kept: the
        // server has the copy an earlier request sent.
        let again = send(&shared, vec![page(bread, None)]);
        assert_eq!(again.pages, vec![outcome("waiting", Some(bread), true)]);
        let state = |key: &str| {
            page_state(&lock(&shared.db), &shared.notes, key.to_string())
                .unwrap()
                .state
        };
        assert_eq!(
            (state(bread), state(down), state("https://never.example/")),
            ("waiting", "waiting", "unknown")
        );

        // The pipeline alone, as `serve` runs it: each note is written as its
        // page is archived, before the notes of the archive are rendered.
        let mut db = Db::open(&dir.path().join("tabkeeper.db")).unwrap();
        let offline = Offline::default();
        let fetcher = CapturedFetcher::new(&offline, shared.captures.clone());
        let config = Config::default();
        let options = pipeline::RunOptions {
            config: &config,
            lang: &LangMode::English,
            filter: &current_filter(&shared),
            limit: None,
            budget: pipeline::Budget::default(),
            progress_to_stderr: false,
            notes: Some(pipeline::NoteWriting {
                out: dir.path(),
                title: config.notes.title,
                tags: config.tags.style,
            }),
            saving: None,
            for_server: true,
        };
        pipeline::process_pending(&mut db, &fetcher, &Reader, &options)
            .await
            .unwrap();
        assert_eq!((state(bread), state(down)), ("archived", "unreachable"));
        let note = note_for(dir.path(), bread);
        assert!(
            note.contains("A page that begins:") && note.contains("reading"),
            "{note}"
        );
        assert!(
            !dir.path().join("_index.md").exists(),
            "only the page's own note so far"
        );

        // Sent again: the archive keeps its earlier copy of an archived page,
        // not what the tab shows now; the page that couldn't be fetched is
        // tried again, fetched anew without a copy from the browser.
        let again = send(&shared, vec![page(bread, None), page(down, None)]);
        assert_eq!(
            again.pages,
            vec![
                outcome("archived", Some(bread), false),
                outcome("retried", Some(down), false)
            ]
        );
        assert_eq!(
            lock(&shared.db).page_status(down).unwrap().as_deref(),
            Some("pending")
        );
    }

    #[test]
    fn a_failed_page_sent_without_its_html_is_tried_again_only_if_that_can_help() {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared(dir.path(), 7343);
        let pages = [
            "https://a.example/",
            "https://b.example/",
            "https://c.example/",
            "https://d.example/",
        ];
        // a was sent loaded: its copy is kept.
        send(&shared, vec![page(pages[0], Some("<p>A</p>"))]);
        send(&shared, pages[1..].iter().map(|url| page(url, None)).collect());
        let db = lock(&shared.db);
        let failures = [
            ("invalid_reply", "the reply was cut off"),
            ("not_found", "HTTP 404 Not Found"),
            ("blocked", "HTTP 403 Forbidden"),
            ("blocked", "HTTP 429 Too Many Requests"),
        ];
        for (url, (kind, error)) in pages.iter().zip(failures) {
            db.conn_execute_for_tests(&format!(
                "UPDATE pages SET status = 'failed', error_kind = '{kind}', error = '{error}', \
                 processed_at = '2099-01-01T00:00:00Z' WHERE url = '{url}'"
            ))
            .unwrap();
        }
        drop(db);
        let again = send(&shared, pages.iter().map(|url| page(url, None)).collect());
        assert_eq!(
            again.pages,
            vec![
                // From the copy kept, but its tab isn't taken as no longer needed.
                outcome("retried", Some(pages[0]), false),
                failed_before(pages[1], "not_found"),
                failed_before(pages[2], "blocked"),
                // A 429 passes.
                outcome("retried", Some(pages[3]), false),
            ]
        );
        // Sent once more while it waits: still not taken as kept.
        let waiting = send(&shared, vec![page(pages[0], None)]);
        assert_eq!(waiting.pages, vec![outcome("waiting", Some(pages[0]), false)]);
        // But a copy sent after the failed try is the tab's own: kept.
        lock(&shared.db)
            .conn_execute_for_tests(&format!(
                "UPDATE pages SET processed_at = '2000-01-01T00:00:00Z' WHERE url = '{}'",
                pages[0]
            ))
            .unwrap();
        let fresh = send(&shared, vec![page(pages[0], None)]);
        assert_eq!(fresh.pages, vec![outcome("waiting", Some(pages[0]), true)]);
        // With the tab's copy, any page is tried again.
        let loaded = send(&shared, vec![page(pages[2], Some("<p>Signed in</p>"))]);
        assert_eq!(loaded.pages, vec![outcome("retried", Some(pages[2]), true)]);
    }

    /// Reads `text` as the config file, as `serve` does when it changes.
    fn loader() -> LoadConfig {
        Box::new(move |text| {
            let config = Config::parse(std::str::from_utf8(text)?)?;
            let filter = Filter::from_config(&config.filter, &[], &[])?;
            Ok((config, filter))
        })
    }

    #[tokio::test]
    async fn a_changed_config_is_taken_and_a_broken_one_refused() {
        let dir = tempfile::tempdir().unwrap();
        let shared = Arc::new(shared(dir.path(), 7343));
        add_filter_rule(
            State(Arc::clone(&shared)),
            rule("domain:added.example", List::Deny),
        )
        .await;
        let changed = "[llm]\nmodel = \"other:1b\"\n[tags]\nat_import = false\n[filter]\nrules = [\"domain:new.example\"]";
        reload_config(&shared, &loader(), changed.as_bytes())
            .unwrap()
            .unwrap();
        let now = settings(&shared);
        assert_eq!((now.version, now.config.llm.model.as_str()), (1, "other:1b"));
        assert!(send(&shared, vec![page("https://a.example/", Some("<p>A</p>"))]).tags_later);
        let filter = current_filter(&shared);
        assert!(!filter.allows("https://new.example/"), "the config's new rule");
        assert!(
            !filter.allows("https://added.example/"),
            "a rule added from the extension stays"
        );
        assert!(
            filter.allows("https://bank.example.com/"),
            "the old config's rule is gone"
        );

        let err = reload_config(&shared, &loader(), b"[llm]\nmodle = \"typo\"")
            .unwrap()
            .unwrap_err();
        assert!(format!("{err:#}").contains("modle"), "{err:#}");
        assert_eq!(settings(&shared).version, 1, "the settings it had are kept");
    }

    /// Waits up to 5 seconds for the worker's status to pass `check`.
    fn wait_for_worker(shared: &Shared, check: impl Fn(&WorkerStatus) -> bool) -> bool {
        (0..100).any(|_| {
            std::thread::sleep(Duration::from_millis(50));
            check(&lock(&shared.worker))
        })
    }

    #[test]
    fn a_worker_that_cant_start_waits_for_a_config_it_can_use() {
        let dir = tempfile::tempdir().unwrap();
        let shared = Arc::new(shared(dir.path(), 7343));
        let mut config = Config::default();
        config.llm.api_key_env = Some("TABKEEPER_TEST_KEY_NOBODY_SETS".into());
        *shared.settings.write().unwrap() = Arc::new(Settings {
            config,
            base_filter: Filter::default(),
            version: 0,
        });
        let (worker, out) = (Arc::clone(&shared), dir.path().to_path_buf());
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let _ = runtime.block_on(start_worker(&worker, &out, &LangMode::English));
        });
        assert!(
            wait_for_worker(&shared, |w| w
                .error
                .as_deref()
                .is_some_and(|e| e.contains("TABKEEPER_TEST_KEY"))),
            "it says why it can't start"
        );
        reload_config(&shared, &loader(), b"").unwrap().unwrap();
        // It starts: a run with nothing to do ends without an error.
        assert!(
            wait_for_worker(&shared, |w| w.error.is_none() && !w.working),
            "{:?}",
            lock(&shared.worker).error
        );
    }

    #[test]
    fn a_page_sent_twice_is_kept_from_the_tab_that_has_its_html() {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared(dir.path(), 7343);
        let received = send(
            &shared,
            vec![
                page("https://a.example/", None),
                page("https://a.example/#top", Some("<p>A</p>")),
            ],
        );
        let a = Some("https://a.example/");
        assert_eq!(
            received.pages,
            vec![repeat(1, a, true), outcome("added", a, true)]
        );
        assert_eq!((received.added, received.duplicates), (1, 1));
        assert_eq!(
            fetch::read_saved(&shared.captures, "https://a.example/")
                .unwrap()
                .html,
            "<p>A</p>"
        );
    }

    /// Fails every fetch. Before it does, the browser sends the page again
    /// with its HTML, as after the person reloads a tab that wasn't loaded.
    struct CopyComesWhileFetched<'a> {
        shared: &'a Shared,
        html: String,
    }

    impl Fetcher for &CopyComesWhileFetched<'_> {
        async fn fetch(&self, url: &str) -> Result<FetchedPage, FetchError> {
            let again = send(self.shared, vec![page(url, Some(&self.html))]);
            assert_eq!((again.waiting, again.pages[0].kept), (1, true));
            Err(FetchError {
                kind: FetchErrorKind::Connection,
                message: "offline".into(),
            })
        }
    }

    #[tokio::test]
    async fn a_copy_that_comes_while_the_page_is_fetched_is_the_one_archived() {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared(dir.path(), 7343);
        send(&shared, vec![page("https://a.example/", None)]);
        let fetcher = CopyComesWhileFetched {
            shared: &shared,
            html: sourdough(),
        };
        let stats = run_with(&shared, dir.path(), &fetcher).await;
        assert_eq!(
            (stats.done, stats.unreachable),
            (1, 0),
            "the fetch failed, the copy didn't"
        );
        assert!(note_for(dir.path(), "https://a.example/").contains("Sourdough"));
    }

    /// Before refusing every page, has the browser send it again with its
    /// HTML: a copy that comes once the page is fetched, while the model
    /// works on it.
    struct RefusingOnceCopied<'a> {
        shared: &'a Shared,
    }

    impl Llm for RefusingOnceCopied<'_> {
        async fn summarize(&self, request: &SummaryRequest<'_>) -> Result<PageSummary> {
            send(self.shared, vec![page(request.url, Some(&sourdough()))]);
            Err(crate::llm::PageRejected::rejected("too long for the model".into()).into())
        }
    }

    #[tokio::test]
    async fn a_page_that_fails_after_its_copy_came_waits_again_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared(dir.path(), 7343);
        send(&shared, vec![page("https://a.example/", None)]);
        let mut db = Db::open(&dir.path().join("tabkeeper.db")).unwrap();
        let online = Online;
        let fetcher = CapturedFetcher::recording(&online, shared.captures.clone());
        let llm = RefusingOnceCopied { shared: &shared };
        let stats = run_once(
            &shared,
            &mut db,
            &fetcher,
            &llm,
            &Config::default(),
            &LangMode::English,
            dir.path(),
        )
        .await
        .unwrap()
        .stats;
        assert_eq!((stats.done, stats.failed), (0, 0), "it isn't saved as failed");
        assert_eq!(
            lock(&shared.db)
                .page_status("https://a.example/")
                .unwrap()
                .as_deref(),
            Some("pending"),
            "it waits again"
        );
        assert!(
            shared.arrived.notified().now_or_never().is_some(),
            "and the next run starts at once"
        );
        assert_eq!(run(&shared, dir.path(), &Offline::default()).await.done, 1);
    }

    /// Summarizes as `Reader` does, after the browser sends the page again
    /// with its HTML: a copy that comes once the page was fetched.
    struct ReaderOnceCopied<'a> {
        shared: &'a Shared,
    }

    impl Llm for ReaderOnceCopied<'_> {
        async fn summarize(&self, request: &SummaryRequest<'_>) -> Result<PageSummary> {
            send(self.shared, vec![page(request.url, Some(&sourdough()))]);
            Reader.summarize(request).await
        }
    }

    #[tokio::test]
    async fn a_copy_that_comes_while_the_model_works_on_the_page_from_the_web_is_the_one_archived() {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared(dir.path(), 7343);
        send(&shared, vec![page("https://a.example/", None)]);
        let mut db = Db::open(&dir.path().join("tabkeeper.db")).unwrap();
        let online = Online;
        let fetcher = CapturedFetcher::recording(&online, shared.captures.clone());
        let llm = ReaderOnceCopied { shared: &shared };
        let stats = run_once(
            &shared,
            &mut db,
            &fetcher,
            &llm,
            &Config::default(),
            &LangMode::English,
            dir.path(),
        )
        .await
        .unwrap()
        .stats;
        assert_eq!(stats.done, 0, "what the web gave isn't saved");
        let state = page_state(
            &lock(&shared.db),
            &dir.path().join(render::NOTES_DIR),
            "https://a.example/".into(),
        )
        .unwrap();
        assert_eq!(state.state, "waiting", "nor reported archived");
        assert!(
            shared.arrived.notified().now_or_never().is_some(),
            "the next run starts at once"
        );
        // A worker that starts afresh, as after a restart, finds the copy.
        assert_eq!(run(&shared, dir.path(), &Offline::default()).await.done, 1);
        assert!(note_for(dir.path(), "https://a.example/").contains("Sourdough"));
    }

    #[tokio::test]
    async fn a_newer_copy_that_comes_while_the_model_works_on_an_older_one_is_the_one_archived() {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared(dir.path(), 7343);
        send(
            &shared,
            vec![page(
                "https://a.example/",
                Some("<p>Please sign in to read on.</p>"),
            )],
        );
        let mut db = Db::open(&dir.path().join("tabkeeper.db")).unwrap();
        let offline = Offline::default();
        let fetcher = CapturedFetcher::recording(&offline, shared.captures.clone());
        let llm = ReaderOnceCopied { shared: &shared };
        let stats = run_once(
            &shared,
            &mut db,
            &fetcher,
            &llm,
            &Config::default(),
            &LangMode::English,
            dir.path(),
        )
        .await
        .unwrap()
        .stats;
        assert_eq!(stats.done, 0, "the older copy isn't saved");
        assert_eq!(run(&shared, dir.path(), &offline).await.done, 1);
        assert!(note_for(dir.path(), "https://a.example/").contains("Sourdough"));
        assert!(offline.0.borrow().is_empty(), "nothing was fetched");
    }

    #[tokio::test]
    async fn the_same_copy_sent_again_while_the_model_works_does_not_make_the_page_wait() {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared(dir.path(), 7343);
        send(&shared, vec![page("https://a.example/", Some(&sourdough()))]);
        let mut db = Db::open(&dir.path().join("tabkeeper.db")).unwrap();
        let offline = Offline::default();
        let fetcher = CapturedFetcher::recording(&offline, shared.captures.clone());
        let llm = ReaderOnceCopied { shared: &shared };
        let stats = run_once(
            &shared,
            &mut db,
            &fetcher,
            &llm,
            &Config::default(),
            &LangMode::English,
            dir.path(),
        )
        .await
        .unwrap()
        .stats;
        assert_eq!(stats.done, 1, "the model had that copy");
    }

    #[test]
    fn no_request_waits_behind_the_worker_for_another_programs_write() {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared(dir.path(), 7343);
        send(&shared, vec![page("https://a.example/", Some(&sourdough()))]);
        let path = dir.path().join("tabkeeper.db");
        let (held, writing) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            // Another program holds the archive's write lock for a while, as
            // `revise-tags` can.
            scope.spawn(move || {
                Db::open(&path)
                    .unwrap()
                    .in_transaction(|| {
                        held.send(()).unwrap();
                        std::thread::sleep(Duration::from_millis(1500));
                        Ok(())
                    })
                    .unwrap();
            });
            writing.recv().unwrap();
            // The worker gets to the page's save, and waits for that lock.
            let worker = scope.spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(run(&shared, dir.path(), &Offline::default()))
            });
            std::thread::sleep(Duration::from_millis(500));
            let started = std::time::Instant::now();
            drop(lock(&shared.db));
            assert!(
                started.elapsed() < Duration::from_millis(300),
                "a request takes the HTTP side's lock at once"
            );
            assert_eq!(
                worker.join().unwrap().done,
                1,
                "the page is saved once the write ends"
            );
        });
    }

    /// Finds a short page at every URL.
    struct Online;

    impl Fetcher for &Online {
        async fn fetch(&self, url: &str) -> Result<FetchedPage, FetchError> {
            Ok(FetchedPage {
                final_url: url.to_string(),
                html: "<html><body><article><p>A page from the web, a little different from the tab.</p></article></body></html>".into(),
            })
        }
    }

    #[test]
    fn a_note_counts_as_written_only_if_written_after_its_page_was_saved() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.md"), "note").unwrap();
        let at = |shift: i64| {
            let when = if shift < 0 {
                SystemTime::now() - Duration::from_secs(shift.unsigned_abs())
            } else {
                SystemTime::now() + Duration::from_secs(shift.unsigned_abs())
            };
            chrono::DateTime::<chrono::Utc>::from(when).to_rfc3339()
        };
        assert!(note_written(dir.path(), Some("a.md"), Some(&at(-10))));
        assert!(
            !note_written(dir.path(), Some("a.md"), Some(&at(10))),
            "an older note, such as the one of a failed try"
        );
        assert!(
            !note_written(dir.path(), Some("b.md"), Some(&at(-10))),
            "not on disk"
        );
        assert!(!note_written(dir.path(), None, Some(&at(-10))));
    }

    #[tokio::test]
    async fn a_failed_page_keeps_the_browsers_copy_for_a_retry() {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared(dir.path(), 7343);
        send(&shared, vec![page("https://login.example/", Some(&sourdough()))]);
        let mut db = Db::open(&dir.path().join("tabkeeper.db")).unwrap();
        let offline = Offline::default();
        let fetcher = CapturedFetcher::new(&offline, shared.captures.clone());
        let stats = run_once(
            &shared,
            &mut db,
            &fetcher,
            &Refusing,
            &Config::default(),
            &LangMode::English,
            dir.path(),
        )
        .await
        .unwrap()
        .stats;
        assert_eq!(stats.failed, 1);
        assert_eq!(captures(&shared), 1, "kept for a retry");
        // Tried again, the page is read from the copy, and then the copy goes.
        assert_eq!(lock(&shared.db).retry_failed().unwrap(), 1);
        let stats = run(&shared, dir.path(), &offline).await;
        assert_eq!(stats.done, 1);
        assert!(offline.0.borrow().is_empty(), "nothing was fetched");
        assert_eq!(captures(&shared), 0);
    }

    #[test]
    fn a_request_without_a_choice_leaves_a_waiting_pages_choice_alone() {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared(dir.path(), 7343);
        send_for_tags_later(&shared, vec![page("https://a.example/", None)]);
        assert_eq!(send(&shared, vec![page("https://a.example/", None)]).waiting, 1);
        let db = lock(&shared.db);
        let id = db.pending_pages().unwrap()[0].id;
        assert!(db.tags_later(id).unwrap());
    }

    #[tokio::test]
    async fn copies_are_forgotten_by_the_pages_in_the_archive() {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared(dir.path(), 7343);
        send(&shared, vec![page("https://login.example/", Some(&sourdough()))]);
        let mut db = Db::open(&dir.path().join("tabkeeper.db")).unwrap();
        let offline = Offline::default();
        let fetcher = CapturedFetcher::new(&offline, shared.captures.clone());
        run_once(
            &shared,
            &mut db,
            &fetcher,
            &Refusing,
            &Config::default(),
            &LangMode::English,
            dir.path(),
        )
        .await
        .unwrap();
        // A copy no page in the archive reads, as a request that failed
        // after keeping it leaves.
        let orphan = FetchedPage {
            final_url: "https://gone.example/".into(),
            html: "<p>Gone</p>".into(),
        };
        fetch::write_saved(&shared.captures, "https://gone.example/", &orphan).unwrap();
        assert_eq!(captures(&shared), 2);
        let later = SystemTime::now() + Duration::from_secs(1);
        assert_eq!(
            forget_captures(&lock(&shared.db), &shared.captures, later).unwrap(),
            1
        );
        assert!(
            fetch::read_saved(&shared.captures, "https://login.example/").is_some(),
            "the failed page keeps its copy"
        );
    }

    #[test]
    fn re_sending_waiting_pages_without_a_copy_or_a_choice_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared(dir.path(), 7343);
        send(&shared, vec![page("https://a.example/", None)]);
        let other = Db::open(&dir.path().join("tabkeeper.db")).unwrap();
        let started = std::time::Instant::now();
        let received = other
            .in_transaction(|| Ok(send(&shared, vec![page("https://a.example/", None)])))
            .unwrap();
        assert_eq!(received.waiting, 1);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "it didn't wait for the lock"
        );
    }

    async fn rules_after(response: Response) -> (StatusCode, serde_json::Value) {
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null),
        )
    }

    fn rule(rule: &str, list: List) -> Json<RuleRequest> {
        Json(RuleRequest {
            rule: rule.into(),
            list,
        })
    }

    #[tokio::test]
    async fn an_allow_rule_keeps_waiting_pages_and_a_block_rule_drops_failed_pages_copies() {
        let dir = tempfile::tempdir().unwrap();
        let shared = Arc::new(shared(dir.path(), 7343));
        send(&shared, vec![page("https://a.example/", Some("<p>A</p>"))]);
        send(&shared, vec![page("https://b.example/", Some("<p>B</p>"))]);
        add_filter_rule(
            State(Arc::clone(&shared)),
            rule("domain:other.example", List::Allow),
        )
        .await;
        assert_eq!(
            captures(&shared),
            2,
            "an allow rule holds pages back, and forgets nothing"
        );
        assert_eq!(
            lock(&shared.db)
                .page_status("https://a.example/")
                .unwrap()
                .as_deref(),
            Some("pending")
        );
        // b fails, keeping its copy for a retry; then a rule blocks it.
        run_with(&shared, dir.path(), &Offline::default()).await;
        let b_copy = fetch::saved_path(&shared.captures, "https://b.example/");
        lock(&shared.db)
            .conn_execute_for_tests("UPDATE pages SET status = 'failed' WHERE url = 'https://b.example/'")
            .unwrap();
        assert!(b_copy.exists());
        add_filter_rule(State(Arc::clone(&shared)), rule("domain:b.example", List::Deny)).await;
        assert!(!b_copy.exists(), "nothing of a blocked page is kept");
    }

    /// Before its first page, a rule comes that blocks the next one.
    struct BlocksAsItReads<'a> {
        shared: &'a Arc<Shared>,
    }

    impl Fetcher for &BlocksAsItReads<'_> {
        async fn fetch(&self, url: &str) -> Result<FetchedPage, FetchError> {
            if url.contains("a.example") {
                add_filter_rule(
                    State(Arc::clone(self.shared)),
                    rule("domain:b.example", List::Deny),
                )
                .await;
            }
            assert!(
                !url.contains("b.example"),
                "a page blocked during the run isn't fetched"
            );
            Ok(FetchedPage {
                final_url: url.into(),
                html: "<p>Text</p>".into(),
            })
        }
    }

    #[tokio::test]
    async fn group_rules_ask_about_the_tab_a_page_was_sent_from() {
        let dir = tempfile::tempdir().unwrap();
        let shared = Arc::new(shared(dir.path(), 7343));
        let status = |url: &str| lock(&shared.db).page_status(url).unwrap();
        add_filter_rule(State(Arc::clone(&shared)), rule("group:Bank", List::Deny)).await;
        let received = send(
            &shared,
            vec![
                in_group("https://a.example/", " bank "),
                in_group("https://b.example/", "Work"),
            ],
        );
        assert_eq!((received.filtered, received.added), (1, 1));
        assert_eq!(status("https://a.example/"), None);
        // Waiting from a group a block rule then covers: it goes.
        add_filter_rule(State(Arc::clone(&shared)), rule("group:work", List::Deny)).await;
        assert_eq!(
            status("https://b.example/"),
            None,
            "a waiting page of a blocked group goes"
        );
        assert_eq!(captures(&shared), 0);

        // An allow rule on a group: a page waits with its tab's group, and
        // the run asks about it, not about the page's address alone.
        send(
            &shared,
            vec![
                in_group("https://c.example/", "Reading"),
                page("https://d.example/", Some("<p>D</p>")),
            ],
        );
        lock(&shared.db)
            .add_page("https://e.example/", "https://e.example/", None, "import")
            .unwrap();
        add_filter_rule(State(Arc::clone(&shared)), rule("group:Reading", List::Allow)).await;
        add_filter_rule(State(Arc::clone(&shared)), rule("domain:e.example", List::Allow)).await;
        let stats = run_with(&shared, dir.path(), &Offline::default()).await;
        assert_eq!(
            status("https://c.example/").as_deref(),
            Some("done"),
            "its tab's group is allowed"
        );
        assert_eq!(
            status("https://d.example/").as_deref(),
            Some("pending"),
            "a tab in no group isn't, so it waits"
        );
        assert_eq!(
            status("https://e.example/").as_deref(),
            Some("unreachable"),
            "imported: tried, as the other allow rule covers it"
        );
        assert_eq!(stats.done, 1);
    }

    #[tokio::test]
    async fn a_waiting_page_takes_the_group_of_the_tab_it_was_last_sent_from() {
        let dir = tempfile::tempdir().unwrap();
        let shared = Arc::new(shared(dir.path(), 7343));
        let group = |shared: &Shared| lock(&shared.db).pending_pages().unwrap()[0].tab_group.clone();
        lock(&shared.db)
            .add_page("https://a.example/", "https://a.example/", None, "import")
            .unwrap();
        assert_eq!(group(&shared), None);
        // Sent from a tab while it waits, without a copy: no longer an import.
        let tab = SentPage {
            html: None,
            ..in_group("https://a.example/", "Reading")
        };
        assert_eq!(send(&shared, vec![tab]).waiting, 1);
        assert_eq!(group(&shared).as_deref(), Some("Reading"));
        send(&shared, vec![page("https://a.example/", None)]);
        assert_eq!(group(&shared).as_deref(), Some(""), "then from a tab in no group");
    }

    #[tokio::test]
    async fn a_page_whose_group_isnt_known_waits_while_there_are_group_rules() {
        let dir = tempfile::tempdir().unwrap();
        let shared = Arc::new(shared(dir.path(), 7343));
        let status = |url: &str| lock(&shared.db).page_status(url).unwrap();
        let unknown = SentPage {
            group_unknown: true,
            ..page("https://a.example/", Some("<p>A</p>"))
        };
        assert_eq!(send(&shared, vec![unknown]).added, 1, "no group rules yet");
        add_filter_rule(State(Arc::clone(&shared)), rule("group:Bank", List::Deny)).await;
        assert_eq!(
            (status("https://a.example/").as_deref(), captures(&shared)),
            (Some("pending"), 1),
            "the rule may not cover it: it waits, with its copy"
        );
        let stats = run_with(&shared, dir.path(), &Offline::default()).await;
        assert_eq!((stats.done, stats.filtered), (0, 1), "but isn't read");
        let unknown = SentPage {
            group_unknown: true,
            ..page("https://b.example/", Some("<p>B</p>"))
        };
        assert_eq!(
            send(&shared, vec![unknown]).filtered,
            1,
            "nor taken while the rule is there"
        );
        remove_filter_rule(State(Arc::clone(&shared)), rule("group:Bank", List::Deny)).await;
        run_with(&shared, dir.path(), &Offline::default()).await;
        assert_eq!(status("https://a.example/").as_deref(), Some("done"));
    }

    #[tokio::test]
    async fn a_group_rule_in_other_case_is_refused_as_already_there() {
        let dir = tempfile::tempdir().unwrap();
        let shared = Arc::new(shared(dir.path(), 7343));
        let add = |r: &str, list| add_filter_rule(State(Arc::clone(&shared)), rule(r, list));
        assert_eq!(
            rules_after(add("group:Bank", List::Deny).await).await.0,
            StatusCode::OK
        );
        let refused = add("group: BANK", List::Deny).await;
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(refused.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&body),
            "group:Bank is already on the block list, and covers the same tabs as group:BANK"
        );
        assert_eq!(
            rules_after(add("group:Bank", List::Deny).await).await.0,
            StatusCode::OK,
            "the same again is fine"
        );
        assert_eq!(
            rules_after(add("group:bank", List::Allow).await).await.0,
            StatusCode::OK,
            "on the other list"
        );
        assert_eq!(lock(&shared.db).added_filter_rules().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_page_blocked_during_a_run_is_not_fetched() {
        let dir = tempfile::tempdir().unwrap();
        let shared = Arc::new(shared(dir.path(), 7343));
        send(
            &shared,
            vec![page("https://a.example/", None), page("https://b.example/", None)],
        );
        let fetcher = BlocksAsItReads { shared: &shared };
        let stats = run_with(&shared, dir.path(), &fetcher).await;
        assert_eq!(stats.done, 1);
    }

    #[tokio::test]
    async fn rules_added_by_the_extension_filter_pages_are_kept_and_can_go_again() {
        let dir = tempfile::tempdir().unwrap();
        let shared = Arc::new(shared(dir.path(), 7343));
        // Sent before the rule: it waits, with the browser's copy.
        assert_eq!(
            send(
                &shared,
                vec![page("https://news.example.com/b", Some("<p>B</p>"))]
            )
            .added,
            1
        );
        assert_eq!(captures(&shared), 1);
        let (status, body) = rules_after(
            add_filter_rule(
                State(Arc::clone(&shared)),
                rule(" domain: News.Example.com ", List::Deny),
            )
            .await,
        )
        .await;
        assert_eq!(captures(&shared), 0, "the waiting page goes, with its copy");
        assert_eq!(
            lock(&shared.db)
                .page_status("https://news.example.com/b")
                .unwrap(),
            None
        );
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body["rules"],
            serde_json::json!([
                {"rule": "domain:bank.example.com", "list": "deny", "from": "config"},
                {"rule": "domain:news.example.com", "list": "deny", "from": "added"},
            ])
        );
        let received = send(
            &shared,
            vec![page("https://news.example.com/a", Some("<p>A</p>"))],
        );
        assert_eq!(received.filtered, 1);
        assert_eq!(captures(&shared), 0, "nothing of it is kept");
        // Kept in the archive: a server that starts again has it.
        assert_eq!(
            lock(&shared.db).added_filter_rules().unwrap(),
            [("domain:news.example.com".to_string(), List::Deny)]
        );
        // A config rule stays; an added one goes.
        remove_filter_rule(
            State(Arc::clone(&shared)),
            rule("domain:bank.example.com", List::Deny),
        )
        .await;
        let (_, body) = rules_after(
            remove_filter_rule(
                State(Arc::clone(&shared)),
                rule("domain:news.example.com", List::Deny),
            )
            .await,
        )
        .await;
        assert_eq!(body["rules"].as_array().unwrap().len(), 1);
        assert_eq!(
            send(&shared, vec![page("https://news.example.com/a", None)]).filtered,
            0
        );
        let (status, _) =
            rules_after(add_filter_rule(State(shared), rule("regex:(", List::Allow)).await).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn a_request_in_which_nothing_waits_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared(dir.path(), 7343);
        // Another program holds the archive's write lock, as `revise-tags` can.
        let other = Db::open(&dir.path().join("tabkeeper.db")).unwrap();
        let started = std::time::Instant::now();
        let received = other
            .in_transaction(|| {
                // As the extension sends, with a choice, and as a script may, without one.
                let without = send(
                    &shared,
                    vec![page("https://bank.example.com/", None), page("about:blank", None)],
                );
                let with = send_choosing(&shared, vec![page("about:blank", None)], false);
                Ok((without, with))
            })
            .unwrap();
        assert_eq!(
            (received.0.filtered, received.0.not_web, received.1.not_web),
            (1, 1, 1)
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "it didn't wait for the lock"
        );
    }

    #[test]
    fn tags_later_may_be_left_out_or_null() {
        for body in [r#"{"pages": []}"#, r#"{"pages": [], "tags_later": null}"#] {
            let request: PagesRequest = serde_json::from_str(body).unwrap();
            assert_eq!(request.tags_later, None, "{body}");
        }
        let request: PagesRequest = serde_json::from_str(r#"{"pages": [], "tags_later": true}"#).unwrap();
        assert_eq!(request.tags_later, Some(true));
    }

    #[test]
    fn a_request_that_fails_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut shared = shared(dir.path(), 7343);
        // A file where the folder for the browser's copies should be, so
        // keeping the second page's copy fails.
        let blocked = dir.path().join("not-a-folder");
        std::fs::write(&blocked, "").unwrap();
        shared.captures = blocked;
        let failed = accept(
            &shared,
            PagesRequest {
                pages: vec![
                    page("https://a.example/", None),
                    page("https://b.example/", Some("<p>B</p>")),
                ],
                tags_later: Some(true),
            },
        );
        assert!(failed.is_err());
        assert_eq!(
            lock(&shared.db).status_counts().unwrap().pending,
            0,
            "the first page isn't left waiting either"
        );
    }

    #[tokio::test]
    async fn the_servers_own_setting_isnt_kept_with_the_pages() {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared(dir.path(), 7343);
        let mut config = Config::default();
        config.tags.at_import = false;
        *shared.settings.write().unwrap() = Arc::new(Settings {
            config,
            base_filter: Filter::default(),
            version: 0,
        });
        let article = sourdough();
        // `serve --tags-later` answers that every page waits for its tags...
        assert!(send(&shared, vec![page("https://a.example/", Some(&article))]).tags_later);
        // ...but a run after a restart without it tags the page: the
        // setting of the run that archives a page applies, as for `import`.
        let stats = run(&shared, dir.path(), &Offline::default()).await;
        assert_eq!(stats.done, 1);
        assert!(lock(&shared.db).pages_waiting_for_tags().unwrap().is_empty());
    }

    /// Serves an article for every URL. Before it does, the browser sends the
    /// page again for summaries only, as a person might while the server
    /// works through the waiting pages.
    struct SentAgainWhileFetched<'a> {
        shared: &'a Shared,
        html: String,
    }

    impl Fetcher for &SentAgainWhileFetched<'_> {
        async fn fetch(&self, url: &str) -> Result<FetchedPage, FetchError> {
            let again = send_for_tags_later(self.shared, vec![page(url, None)]);
            assert_eq!((again.waiting, again.tags_later), (1, true));
            Ok(FetchedPage {
                final_url: url.to_string(),
                html: self.html.clone(),
            })
        }
    }

    #[tokio::test]
    async fn a_choice_sent_while_a_run_works_holds_for_pages_not_yet_summarized() {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared(dir.path(), 7343);
        assert!(!send(&shared, vec![page("https://a.example/", None)]).tags_later);
        let fetcher = SentAgainWhileFetched {
            shared: &shared,
            html: sourdough(),
        };
        let stats = run_with(&shared, dir.path(), &fetcher).await;
        assert_eq!(stats.done, 1);
        let waiting: Vec<String> = lock(&shared.db)
            .pages_waiting_for_tags()
            .unwrap()
            .into_iter()
            .map(|p| p.url)
            .collect();
        assert_eq!(
            waiting,
            ["https://a.example/"],
            "summarized without tags, as the later request asked"
        );
    }

    #[test]
    fn copies_kept_during_a_run_are_kept_for_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared(dir.path(), 7343);
        send(&shared, vec![page("https://a.example/", Some("<p>A</p>"))]);
        let before_it = SystemTime::now() - Duration::from_secs(60);
        let db = lock(&shared.db);
        assert_eq!(
            forget_captures(&db, &shared.captures, before_it).unwrap(),
            0,
            "kept after the run started"
        );
        assert_eq!(
            forget_captures(&db, &shared.captures, SystemTime::now()).unwrap(),
            0,
            "still waiting"
        );
        std::fs::write(shared.captures.join("0123.partial"), "{").unwrap();
        assert_eq!(
            forget_captures(&db, &shared.captures, SystemTime::now() + Duration::from_secs(1)).unwrap(),
            1,
            "a half-written copy goes"
        );
    }

    #[tokio::test]
    async fn the_server_needs_the_token_and_reports_the_archive() {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let shared = Arc::new(shared(dir.path(), port));
        let app = router(Arc::clone(&shared));
        tokio::spawn(async move { axum::serve(listener, app).await });
        let client = reqwest::Client::new();
        let base = format!("http://127.0.0.1:{port}");

        let refused = client.get(format!("{base}/api/status")).send().await.unwrap();
        assert_eq!(refused.status(), reqwest::StatusCode::UNAUTHORIZED);
        let refused = client
            .post(format!("{base}/api/pages"))
            .bearer_auth("wrong")
            .json(&serde_json::json!({"pages": [{"url": "https://a.example/"}]}))
            .send()
            .await
            .unwrap();
        assert_eq!(refused.status(), reqwest::StatusCode::UNAUTHORIZED);
        assert_eq!(
            lock(&shared.db).status_counts().unwrap().pending,
            0,
            "a refused request adds nothing"
        );

        let sent: serde_json::Value = client
            .post(format!("{base}/api/pages"))
            .bearer_auth(TOKEN)
            .json(&serde_json::json!({"pages": [
                {"url": "https://a.example/", "title": "A", "html": "<p>A</p>"},
                {"url": "https://b.example/"}
            ]}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(sent["added"], 2);
        // Tab by tab: the page sent with its HTML is kept, the other isn't yet.
        assert_eq!(
            (
                sent["pages"][0]["kept"].as_bool(),
                sent["pages"][1]["kept"].as_bool()
            ),
            (Some(true), Some(false))
        );
        let states: serde_json::Value = client
            .post(format!("{base}/api/pages/status"))
            .bearer_auth(TOKEN)
            .json(&serde_json::json!({"keys": [sent["pages"][0]["key"], "https://nowhere.example/"]}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            (
                states["pages"][0]["state"].as_str(),
                states["pages"][1]["state"].as_str()
            ),
            (Some("waiting"), Some("unknown"))
        );
        let refused = client
            .post(format!("{base}/api/pages/status"))
            .json(&serde_json::json!({"keys": []}))
            .send()
            .await
            .unwrap();
        assert_eq!(refused.status(), reqwest::StatusCode::UNAUTHORIZED);
        let status: serde_json::Value = client
            .get(format!("{base}/api/status"))
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(status["pending"], 2);
        assert_eq!(status["working"], false);
        assert_eq!(status["tags_at_import"], true);
        assert_eq!(status["waiting_for_tags"], 0);
        assert_eq!(sent["tags_later"], false);
        assert!(
            shared.arrived.notified().now_or_never().is_some(),
            "the worker was woken"
        );

        let later: serde_json::Value = client
            .post(format!("{base}/api/pages"))
            .bearer_auth(TOKEN)
            .json(&serde_json::json!({"pages": [{"url": "https://c.example/"}], "tags_later": true}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            (later["added"].as_u64(), later["tags_later"].as_bool()),
            (Some(1), Some(true))
        );
        {
            let db = lock(&shared.db);
            let c = db
                .pending_pages()
                .unwrap()
                .into_iter()
                .find(|p| p.url == "https://c.example/")
                .unwrap();
            assert!(db.tags_later(c.id).unwrap());
        }

        let malformed = client
            .post(format!("{base}/api/pages"))
            .bearer_auth(TOKEN)
            .header("content-type", "application/json")
            .body("{\"pages\": 3}")
            .send()
            .await
            .unwrap();
        assert!(malformed.status().is_client_error());
    }

    #[test]
    fn the_token_is_made_once_and_only_its_owner_can_read_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(TOKEN_FILE);
        let token = load_or_create_token(&path).unwrap();
        assert_eq!(token.len(), 48);
        assert_eq!(load_or_create_token(&path).unwrap(), token);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
}
