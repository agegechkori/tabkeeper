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
//! The server only listens on 127.0.0.1, and every request needs the token
//! kept in `<out>/server-token`, which `serve` prints. Web pages open in the
//! browser can send requests to a local server too, but they can't know the
//! token. A request addressed to any other host name is refused, which stops
//! DNS rebinding.

use std::collections::HashSet;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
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
use crate::db::Db;
use crate::fetch::{self, FetchedPage, Fetcher};
use crate::filter::Filter;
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

pub struct ServeOptions {
    pub port: u16,
    pub lang: LangMode,
    pub filter: Filter,
}

/// What the HTTP side and the worker share.
struct Shared {
    token: String,
    port: u16,
    /// The HTTP side's connection; the worker has its own.
    db: Mutex<Db>,
    captures: PathBuf,
    filter: Filter,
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
}

#[derive(Deserialize)]
struct SentPage {
    url: String,
    #[serde(default)]
    title: Option<String>,
    /// The page's HTML as the browser has it. Without it, the page is fetched.
    #[serde(default)]
    html: Option<String>,
}

/// What became of the pages of a request.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
struct Received {
    /// New pages, now waiting to be processed.
    added: usize,
    /// Pages that had failed or were unreachable, waiting again with the
    /// browser's copy.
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
}

#[derive(Serialize)]
struct Status {
    version: &'static str,
    pending: usize,
    done: usize,
    failed: usize,
    unreachable: usize,
    /// Pages are being processed.
    working: bool,
    error: Option<String>,
}

/// Runs the server until Ctrl-C.
pub async fn serve(out: &Path, config: Config, options: ServeOptions) -> Result<()> {
    let ServeOptions { port, lang, filter } = options;
    std::fs::create_dir_all(out).with_context(|| format!("creating {}", out.display()))?;
    let token = load_or_create_token(&out.join(TOKEN_FILE))?;
    let db_path = out.join("tabkeeper.db");
    let shared = Arc::new(Shared {
        token,
        port,
        db: Mutex::new(Db::open(&db_path)?),
        captures: out.join(CAPTURES_DIR),
        filter,
        arrived: Notify::new(),
        worker: Mutex::default(),
    });
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .with_context(|| format!("listening on 127.0.0.1:{port} (is another `tabkeeper serve` running?)"))?;

    println!("Listening on http://127.0.0.1:{port} for the tabkeeper browser extension.");
    println!("Token for the extension's settings: {}", shared.token);
    println!(
        "Pages it sends are archived in {} as `tabkeeper import` archives them, with {} at {}.",
        out.display(),
        config.llm.model,
        config.llm.base_url
    );
    println!(
        "The tags aren't reviewed here: run `tabkeeper revise-tags` for that. Ctrl-C stops the server; pages still waiting are processed when it starts again."
    );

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
                .and_then(|runtime| runtime.block_on(start_worker(&worker, &out_dir, &config, &lang)));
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
    match tokio::task::spawn_blocking(move || lock(&db.db).status_counts()).await {
        Ok(Ok(counts)) => {
            let worker = lock(&shared.worker).clone();
            Json(Status {
                version: env!("CARGO_PKG_VERSION"),
                pending: counts.pending,
                done: counts.done,
                failed: counts.failed,
                unreachable: counts.unreachable,
                working: worker.working,
                error: worker.error,
            })
            .into_response()
        }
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

fn internal(err: &anyhow::Error) -> Response {
    eprintln!("error: {err:#}");
    (StatusCode::INTERNAL_SERVER_ERROR, format!("{err:#}")).into_response()
}

/// Adds the sent pages to the archive, keeping the browser's copy of each.
fn accept(shared: &Shared, request: PagesRequest) -> Result<Received> {
    let db = lock(&shared.db);
    let mut received = Received::default();
    let mut seen = HashSet::new();
    for page in request.pages {
        let url = match normalize(&page.url) {
            Ok(url) => url,
            Err(Rejected::NotWeb(_)) => {
                received.not_web += 1;
                continue;
            }
            Err(Rejected::Invalid) => {
                received.invalid.push(page.url);
                continue;
            }
        };
        if !seen.insert(url.clone()) {
            received.duplicates += 1;
            continue;
        }
        if !shared.filter.allows(&url) {
            received.filtered += 1;
            continue;
        }
        let status = db.page_status(&url)?;
        // A page the server couldn't fetch may work from the browser's copy.
        let retry = page.html.is_some() && matches!(status.as_deref(), Some("failed" | "unreachable"));
        if status.is_some() && status.as_deref() != Some("pending") && !retry {
            received.known += 1;
            continue;
        }
        // Kept before the page waits, so the worker never fetches a page the
        // browser sent.
        if let Some(mut html) = page.html {
            fetch::cut_html(&mut html);
            let copy = FetchedPage {
                final_url: page.url.clone(),
                html,
            };
            fetch::write_saved(&shared.captures, &url, &copy)
                .with_context(|| format!("keeping the page in {}", shared.captures.display()))?;
        }
        let title = page.title.as_deref().map(str::trim).filter(|t| !t.is_empty());
        match status {
            None => {
                db.add_page(&url, &page.url, title, "browser")?;
                received.added += 1;
            }
            Some(_) if retry => {
                db.retry_page(&url)?;
                received.retried += 1;
            }
            Some(_) => received.waiting += 1,
        }
    }
    Ok(received)
}

async fn start_worker(shared: &Shared, out: &Path, config: &Config, lang: &LangMode) -> Result<()> {
    let mut db = Db::open(&out.join("tabkeeper.db"))?;
    let fetcher = fetch::CapturedFetcher::new(
        fetch::CachedFetcher::new(
            fetch::HttpFetcher::new(&config.fetch)?,
            std::env::var_os(fetch::PAGE_CACHE_VAR).map(Into::into),
        ),
        shared.captures.clone(),
    );
    let llm = crate::llm::OpenAiCompatible::new(&config.llm)?;
    work(shared, &mut db, &fetcher, &llm, config, lang, out).await;
    Ok(())
}

/// Processes the waiting pages whenever pages arrive, starting with those
/// left waiting by an earlier run.
async fn work<F: Fetcher, L: Llm>(
    shared: &Shared,
    db: &mut Db,
    fetcher: &F,
    llm: &L,
    config: &Config,
    lang: &LangMode,
    out: &Path,
) {
    loop {
        lock(&shared.worker).working = true;
        let error = match run_once(
            db,
            fetcher,
            llm,
            config,
            lang,
            &shared.filter,
            out,
            &shared.captures,
        )
        .await
        {
            Ok(summary) => {
                let s = &summary.stats;
                if s.done + s.unreachable + s.failed > 0 {
                    println!(
                        "Archived {} pages ({} unreachable, {} failed); notes in {}.",
                        s.done,
                        s.unreachable,
                        s.failed,
                        out.join(render::NOTES_DIR).display()
                    );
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
#[allow(clippy::too_many_arguments)]
async fn run_once<F: Fetcher, L: Llm>(
    db: &mut Db,
    fetcher: &F,
    llm: &L,
    config: &Config,
    lang: &LangMode,
    filter: &Filter,
    out: &Path,
    captures: &Path,
) -> Result<pipeline::RunSummary> {
    let started = SystemTime::now();
    let options = pipeline::RunOptions {
        config,
        lang,
        filter,
        limit: None,
        budget: pipeline::Budget::default(),
        progress_to_stderr: true,
    };
    let summary = pipeline::process_pending(db, fetcher, llm, &options).await?;
    let s = &summary.stats;
    if s.done + s.unreachable + s.failed > 0 {
        render::render_all(db, out, config.notes.title, config.tags.style)?;
    }
    forget_captures(db, captures, started)?;
    Ok(summary)
}

/// Deletes the browser's copies of pages that no longer wait, among the
/// copies kept before `before`: one kept since may be of a page that is
/// about to wait again.
fn forget_captures(db: &Db, captures: &Path, before: SystemTime) -> Result<usize> {
    let Ok(entries) = std::fs::read_dir(captures) else {
        return Ok(0);
    };
    let mut forgotten = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let kept_before = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|modified| modified < before);
        if !kept_before {
            continue;
        }
        let waiting = match path.extension().and_then(|e| e.to_str()) {
            Some("json") => match fetch::read_saved_file(&path) {
                Some((url, _)) => db.page_status(&url)?.as_deref() == Some("pending"),
                None => false,
            },
            // Left by a write that didn't finish.
            Some("partial") => false,
            _ => continue,
        };
        if !waiting {
            std::fs::remove_file(&path).with_context(|| format!("deleting {}", path.display()))?;
            forgotten += 1;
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
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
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
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    std::fs::write(path, text)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use futures_util::FutureExt;

    use super::*;
    use crate::fetch::{CapturedFetcher, FetchError, FetchErrorKind};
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
            filter: Filter::new(&rules, &[], &[]).unwrap(),
            arrived: Notify::new(),
            worker: Mutex::default(),
        }
    }

    fn page(url: &str, html: Option<&str>) -> SentPage {
        SentPage {
            url: url.into(),
            title: Some(format!("Tab {url}")),
            html: html.map(Into::into),
        }
    }

    fn send(shared: &Shared, pages: Vec<SentPage>) -> Received {
        accept(shared, PagesRequest { pages }).unwrap()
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
        let mut db = Db::open(&dir.join("tabkeeper.db")).unwrap();
        let fetcher = CapturedFetcher::new(fetcher, shared.captures.clone());
        let config = Config::default();
        run_once(
            &mut db,
            &fetcher,
            &Reader,
            &config,
            &LangMode::English,
            &shared.filter,
            dir,
            &shared.captures,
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
        assert_eq!(
            received,
            Received {
                added: 2,
                duplicates: 1,
                filtered: 1,
                not_web: 1,
                invalid: vec!["not a url".into()],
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
        assert!(
            shared.arrived.notified().now_or_never().is_some(),
            "the worker was woken"
        );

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
