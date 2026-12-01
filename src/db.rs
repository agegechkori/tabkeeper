use std::path::Path;

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, params};

use crate::tags::TagRow;

mod review;
pub use review::{AnalyzedPage, PageTags, SplitPart, TagChange, TagInfo};

const SCHEMA_VERSION: i32 = 14;

/// Added in version 6: the tag review.
const REVIEW_TABLES: &str = "
-- Applied tag reviews: the changes, and what applying them did, to undo it.
CREATE TABLE revisions (
    id         INTEGER PRIMARY KEY,
    created_at TEXT NOT NULL,
    status     TEXT NOT NULL CHECK (status IN ('applied', 'undone')),
    changes    TEXT NOT NULL,
    undo       TEXT NOT NULL,
    -- The changes' tag_decisions keys: undoing the revision declines them.
    decision_keys TEXT NOT NULL DEFAULT '[]'
);

-- Review answers that should stick: pairs the model found different, tags it
-- found to have one meaning, and changes the user declined. key is e.g.
-- 'merge:a|b' or 'split:rust'.
CREATE TABLE tag_decisions (
    key        TEXT PRIMARY KEY,
    decision   TEXT NOT NULL,
    source     TEXT NOT NULL CHECK (source IN ('llm', 'user')),
    created_at TEXT NOT NULL
);
";

/// Added in version 8: a tag's place in its page's list, the broadest topic
/// first.
const PAGE_TAG_POSITION_COLUMN: &str =
    "ALTER TABLE page_tags ADD COLUMN position INTEGER NOT NULL DEFAULT 0;";

/// Added in version 9: the tag review a revision belongs to, so that undo
/// reverts a whole review (its retag and its tree placements) at once.
const REVISION_REVIEW_COLUMN: &str = "ALTER TABLE revisions ADD COLUMN review INTEGER;";

/// Added in version 10: the topics the tag review reads for a page, as JSON
/// [[name, description], ...], frozen the first time a review sees the page.
/// A review then never reads its own earlier output, so reviewing again
/// gives the same tags.
const REVIEW_TOPICS_COLUMN: &str = "ALTER TABLE pages ADD COLUMN review_topics TEXT;";

/// Added in version 11. On an archived page (status 'done'): the page was
/// summarized without tags (`tags.at_import = false`, or the browser
/// extension asked) and waits for the next tag review, which tags it from its
/// title and summary before anything else. On a page still waiting (status
/// 'pending'): it's to be summarized without tags, as the browser extension
/// asked (`set_tags_later`). On a failed or unreachable page: the same, kept
/// for when the page is tried again. Count pages waiting for tags with status
/// 'done'.
const TAGS_PENDING_COLUMN: &str = "ALTER TABLE pages ADD COLUMN tags_pending INTEGER NOT NULL DEFAULT 0;";

/// Added in version 12: URL filter rules added after the config's, by the
/// browser extension (`filter::Source::Added`).
const FILTER_RULES_TABLE: &str = "
CREATE TABLE filter_rules (
    rule     TEXT NOT NULL,
    list     TEXT NOT NULL CHECK (list IN ('allow', 'deny')),
    added_at TEXT NOT NULL,
    PRIMARY KEY (rule, list)
);";

/// Added in version 13: where the browser sent the page from, for `group:`
/// filter rules: the name of its tab's group, or '' for a tab in no group.
/// NULL for a page not sent from a tab (an import). `UNKNOWN_GROUP` for one
/// whose group isn't known.
const TAB_GROUP_COLUMN: &str = "ALTER TABLE pages ADD COLUMN tab_group TEXT;";

/// `tab_group` for a page sent from a tab whose group isn't known: the
/// browser couldn't name it, or the page came before the archive kept groups
/// (version 14 marks those). No group's name, as names are trimmed.
pub const UNKNOWN_GROUP: &str = "\u{1}unknown";

/// Version 14: pages sent from the browser before version 13 kept no group,
/// so group rules would take them for imports. Those still to be read are
/// marked as in a group that isn't known.
const UNKNOWN_GROUPS_BEFORE: &str = "UPDATE pages SET tab_group = char(1) || 'unknown'
    WHERE source = 'browser' AND tab_group IS NULL AND status != 'done';";

/// Added in version 5: the page's own title, as in the browser tab or its
/// HTML <title>, shown next to the model's title.
const PAGE_TITLE_COLUMN: &str = "ALTER TABLE pages ADD COLUMN page_title TEXT;";

/// Added in version 7: whether the tag has been put in the tag tree. A tag
/// without a parent is either at the top of the tree (placed) or not in it
/// yet, waiting for the next tag review to place it.
const TREE_COLUMN: &str = "ALTER TABLE tags ADD COLUMN placed INTEGER NOT NULL DEFAULT 0;";

const PAGES_TABLE: &str = "
CREATE TABLE pages (
    id            INTEGER PRIMARY KEY,
    url           TEXT NOT NULL UNIQUE,   -- normalized, used for deduplication
    original_url  TEXT NOT NULL,
    browser_title TEXT,
    source        TEXT NOT NULL,          -- where the URL came from, e.g. 'import'
    status        TEXT NOT NULL DEFAULT 'pending'
                  CHECK (status IN ('pending', 'done', 'failed', 'unreachable')),
    error         TEXT,
    error_kind    TEXT,                   -- why it failed or was unreachable, e.g. 'not_found'
    title         TEXT,
    summary       TEXT,
    lang          TEXT,
    note_file     TEXT UNIQUE,            -- file name under notes/, kept stable across renders
    added_at      TEXT NOT NULL,
    processed_at  TEXT
);
";

const SCHEMA: &str = "
-- Every tag has a unique flat name. parent_id places it in the tag tree,
-- which the end-of-run reconciliation builds; until then all tags are roots.
-- AUTOINCREMENT keeps the id of a deleted tag from being reused, so undoing a
-- tag review can put the tag back under its old id.
CREATE TABLE tags (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    name        TEXT NOT NULL UNIQUE,
    parent_id   INTEGER REFERENCES tags(id),
    description TEXT,
    locked      INTEGER NOT NULL DEFAULT 0,
    created_at  TEXT NOT NULL
);

-- raw_tag is exactly what the model returned and is never modified; tag
-- revisions change how it resolves, not the raw value.
CREATE TABLE page_tags (
    page_id         INTEGER NOT NULL REFERENCES pages(id) ON DELETE CASCADE,
    raw_tag         TEXT NOT NULL,
    resolved_tag_id INTEGER NOT NULL REFERENCES tags(id),
    PRIMARY KEY (page_id, raw_tag)
);
CREATE INDEX page_tags_by_tag ON page_tags(resolved_tag_id);

-- Other names that resolve to a tag. source: rule (spelling variants merged
-- in code), llm (merges from reconciliation) or user.
CREATE TABLE tag_aliases (
    alias      TEXT PRIMARY KEY,
    tag_id     INTEGER NOT NULL REFERENCES tags(id),
    source     TEXT NOT NULL CHECK (source IN ('rule', 'llm', 'user')),
    locked     INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);

-- Unit-length f32 vectors, little-endian. kind 'tag' refers to tags.id,
-- 'page' to pages.id (the page's title and summary).
CREATE TABLE embeddings (
    kind   TEXT NOT NULL CHECK (kind IN ('tag', 'page')),
    ref_id INTEGER NOT NULL,
    model  TEXT NOT NULL,
    vector BLOB NOT NULL,
    PRIMARY KEY (kind, ref_id, model)
);
";

/// Added in version 4.
const RUNS_TABLE: &str = "
-- One row per run, with its final report as JSON, so `tabkeeper report`
-- can show the latest one and --dry-run can estimate from past runs.
CREATE TABLE runs (
    id          INTEGER PRIMARY KEY,
    started_at  TEXT NOT NULL,
    finished_at TEXT NOT NULL,
    report      TEXT NOT NULL
);
";

pub struct Db {
    conn: Connection,
    /// Schema version: always the current one, except for a database opened
    /// read-only, which is never upgraded.
    version: i32,
}

/// A page's status, and its note: its file name, if it has one, and when
/// the page was last saved (RFC 3339).
#[derive(Debug, Clone)]
pub struct PageNote {
    pub status: String,
    pub note_file: Option<String>,
    pub saved: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PendingPage {
    pub id: i64,
    pub url: String,
    pub browser_title: Option<String>,
    /// Tried before: it failed, and waits to be tried again.
    pub tried_before: bool,
    /// It failed at the model last time (an invalid reply, a request the
    /// model's server refused, or one that timed out).
    pub failed_at_model: bool,
    /// The tab it was sent from: the name of its group, '' for none, or
    /// `UNKNOWN_GROUP`. None if it wasn't sent from a tab.
    pub tab_group: Option<String>,
}

impl PendingPage {
    /// Where the page was found, for the filter's `group:` rules.
    pub fn found(&self) -> crate::filter::Found<'_> {
        found(self.tab_group.as_deref())
    }
}

/// Where a page was found, from its `tab_group`.
pub fn found(tab_group: Option<&str>) -> crate::filter::Found<'_> {
    use crate::filter::Found;
    match tab_group {
        None => Found::Elsewhere,
        Some("") => Found::InTab(None),
        Some(UNKNOWN_GROUP) => Found::InUnknownGroup,
        Some(group) => Found::InTab(Some(group)),
    }
}

/// What a page sent again needs known: whether it can be tried again.
pub struct PageRetry {
    pub status: String,
    /// Why it failed or was unreachable, e.g. 'not_found', and the message.
    pub error_kind: Option<String>,
    pub error: Option<String>,
    /// Tried before: true of a failed page, and of one waiting again.
    pub tried_before: bool,
    /// When it was last saved (RFC 3339), if it was.
    pub processed_at: Option<String>,
    /// The tab it was last sent from (`PendingPage::tab_group`).
    pub tab_group: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DonePage {
    pub id: i64,
    pub url: String,
    pub source: String,
    /// The model's title, or for a stub note the page's own title or address.
    pub title: String,
    /// The page's own title: the one saved with the link, or its HTML <title>.
    pub page_title: Option<String>,
    pub summary: String,
    pub lang: Option<String>,
    pub note_file: Option<String>,
    pub processed_at: String,
}

pub struct PageResult<'a> {
    pub title: &'a str,
    pub summary: &'a str,
    pub lang: Option<&'a str>,
    /// (raw tag as returned by the model, resolved tag id)
    pub tags: &'a [(String, i64)],
    /// The page's own title, if this attempt found one; saved in the same
    /// update, so a page is never left done without it.
    pub page_title: Option<&'a str>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct StatusCounts {
    pub pending: usize,
    pub done: usize,
    pub failed: usize,
    pub unreachable: usize,
}

/// What a stored vector is of. Earlier versions also stored tag vectors
/// ("tag"); nothing reads those.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbeddingKind {
    Page,
}

impl EmbeddingKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Page => "page",
        }
    }
}

pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn vector_to_blob(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn blob_to_vector(b: &[u8]) -> Vec<f32> {
    b.chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

/// A page's tags in place of the ones it had, in order, in a transaction or
/// savepoint `tx` of the connection.
fn replace_page_tags(tx: &rusqlite::Connection, page_id: i64, tags: &[(String, i64)]) -> Result<()> {
    tx.execute("DELETE FROM page_tags WHERE page_id = ?1", [page_id])?;
    for (position, (raw, tag_id)) in tags.iter().enumerate() {
        tx.execute(
            "INSERT OR IGNORE INTO page_tags (page_id, raw_tag, resolved_tag_id, position) VALUES (?1, ?2, ?3, ?4)",
            params![page_id, raw, tag_id, position as i64],
        )?;
    }
    Ok(())
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        Self::init(conn)
    }

    /// Opens an existing database for reading only, without upgrading it, for
    /// --dry-run. Page queries work on every supported version; past runs
    /// are only there from version 4.
    pub fn open_read_only(path: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| format!("opening {}", path.display()))?;
        let version: i32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if !(2..=SCHEMA_VERSION).contains(&version) {
            bail!(
                "{} has database schema version {version}, which this tabkeeper can't read",
                path.display()
            );
        }
        Ok(Self { conn, version })
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        let mut version: i32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version == 0 {
            conn.execute_batch(&format!(
                "BEGIN; {PAGES_TABLE} {PAGE_TITLE_COLUMN} {SCHEMA} {TREE_COLUMN} {PAGE_TAG_POSITION_COLUMN} {RUNS_TABLE} {REVIEW_TABLES} {REVISION_REVIEW_COLUMN} {REVIEW_TOPICS_COLUMN} {TAGS_PENDING_COLUMN} {FILTER_RULES_TABLE} {TAB_GROUP_COLUMN} COMMIT;"
            ))?;
            conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            version = SCHEMA_VERSION;
        }
        if version == 1 {
            bail!(
                "this output folder was created by an early development version of tabkeeper that used \
                 hierarchical tags per page; use a new --out folder"
            );
        }
        if version == 2 {
            migrate_v2_to_v3(&conn)?;
            version = 3;
        }
        if version == 3 {
            conn.execute_batch(&format!("BEGIN; {RUNS_TABLE} PRAGMA user_version = 4; COMMIT;"))?;
            version = 4;
        }
        if version == 4 {
            conn.execute_batch(&format!(
                "BEGIN; {PAGE_TITLE_COLUMN} PRAGMA user_version = 5; COMMIT;"
            ))?;
            version = 5;
        }
        if version == 5 {
            migrate_v5_to_v6(&conn)?;
            version = 6;
        }
        if version == 6 {
            conn.execute_batch(&format!(
                "BEGIN; {TREE_COLUMN}
                 UPDATE tags SET placed = 1
                 WHERE parent_id IS NOT NULL OR id IN (SELECT parent_id FROM tags WHERE parent_id IS NOT NULL);
                 PRAGMA user_version = 7; COMMIT;"
            ))?;
            version = 7;
        }
        if version == 7 {
            // Rows were added in the order the tags were given.
            conn.execute_batch(&format!(
                "BEGIN; {PAGE_TAG_POSITION_COLUMN}
                 UPDATE page_tags SET position =
                     (SELECT count(*) FROM page_tags y WHERE y.page_id = page_tags.page_id AND y.rowid < page_tags.rowid);
                 PRAGMA user_version = 8; COMMIT;"
            ))?;
            version = 8;
        }
        if version == 8 {
            conn.execute_batch(&format!(
                "BEGIN; {REVISION_REVIEW_COLUMN} PRAGMA user_version = 9; COMMIT;"
            ))?;
            version = 9;
        }
        if version == 9 {
            conn.execute_batch(&format!(
                "BEGIN; {REVIEW_TOPICS_COLUMN} PRAGMA user_version = 10; COMMIT;"
            ))?;
            version = 10;
        }
        if version == 10 {
            conn.execute_batch(&format!(
                "BEGIN; {TAGS_PENDING_COLUMN} PRAGMA user_version = 11; COMMIT;"
            ))?;
            version = 11;
        }
        if version == 11 {
            conn.execute_batch(&format!(
                "BEGIN; {FILTER_RULES_TABLE} PRAGMA user_version = 12; COMMIT;"
            ))?;
            version = 12;
        }
        if version == 12 {
            conn.execute_batch(&format!(
                "BEGIN; {TAB_GROUP_COLUMN} PRAGMA user_version = 13; COMMIT;"
            ))?;
            version = 13;
        }
        if version == 13 {
            conn.execute_batch(&format!(
                "BEGIN; {UNKNOWN_GROUPS_BEFORE} PRAGMA user_version = 14; COMMIT;"
            ))?;
            version = 14;
        }
        if version != SCHEMA_VERSION {
            bail!(
                "database schema version {version} is newer than this tabkeeper supports ({SCHEMA_VERSION})"
            );
        }
        Ok(Self {
            conn,
            version: SCHEMA_VERSION,
        })
    }

    /// Adds a page to process. Returns false if the URL is already known.
    pub fn add_page(
        &self,
        url: &str,
        original_url: &str,
        browser_title: Option<&str>,
        source: &str,
    ) -> Result<bool> {
        let n = self.conn.execute(
            "INSERT OR IGNORE INTO pages (url, original_url, browser_title, source, added_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![url, original_url, browser_title, source, now()],
        )?;
        Ok(n == 1)
    }

    /// Notes the tab a page was sent from (`tab_group`): the name of its
    /// group, or '' for none.
    pub fn set_tab_group(&self, url: &str, group: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE pages SET tab_group = ?2 WHERE url = ?1",
            params![url, group],
        )?;
        Ok(())
    }

    /// Makes one failed or unreachable page pending again. Returns whether it
    /// was one. Why it failed (`error_kind`) stays until it's saved again, so
    /// a run knows a page that failed at the model before.
    pub fn retry_page(&self, url: &str) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE pages SET status = 'pending', error = NULL
             WHERE url = ?1 AND status IN ('failed', 'unreachable')",
            [url],
        )? == 1)
    }

    /// Makes failed and unreachable pages pending again, keeping why they
    /// failed as `retry_page` does.
    pub fn retry_failed(&self) -> Result<usize> {
        Ok(self.conn.execute(
            "UPDATE pages SET status = 'pending', error = NULL
             WHERE status IN ('failed', 'unreachable')",
            [],
        )?)
    }

    /// Whether a waiting page is archived with its tags (false) or with a
    /// title and summary only, its tags coming later from them (true). Only a
    /// page still waiting changes: an archived one keeps what it got.
    pub fn set_tags_later(&self, url: &str, later: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE pages SET tags_pending = ?2 WHERE url = ?1 AND status = 'pending'",
            params![url, later],
        )?;
        Ok(())
    }

    /// The filter rules added after the config's, oldest first.
    pub fn added_filter_rules(&self) -> Result<Vec<(String, crate::filter::List)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT rule, list FROM filter_rules ORDER BY added_at, rowid")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut rules = Vec::new();
        for row in rows {
            let (rule, list) = row?;
            let list = if list == "allow" {
                crate::filter::List::Allow
            } else {
                crate::filter::List::Deny
            };
            rules.push((rule, list));
        }
        Ok(rules)
    }

    /// Keeps a filter rule; false if it was kept already.
    pub fn add_filter_rule(&self, rule: &str, list: crate::filter::List) -> Result<bool> {
        Ok(self.conn.execute(
            "INSERT OR IGNORE INTO filter_rules (rule, list, added_at) VALUES (?1, ?2, ?3)",
            params![rule, list.as_str(), now()],
        )? == 1)
    }

    /// Forgets a page that is still waiting, as a filter rule now leaves it
    /// out; false if it wasn't waiting.
    pub fn forget_pending_page(&self, url: &str) -> Result<bool> {
        Ok(self
            .conn
            .execute("DELETE FROM pages WHERE url = ?1 AND status = 'pending'", [url])?
            == 1)
    }

    /// Forgets a kept filter rule; false if it wasn't kept.
    pub fn remove_filter_rule(&self, rule: &str, list: crate::filter::List) -> Result<bool> {
        Ok(self.conn.execute(
            "DELETE FROM filter_rules WHERE rule = ?1 AND list = ?2",
            params![rule, list.as_str()],
        )? == 1)
    }

    /// Begins a write transaction on this connection at once (IMMEDIATE),
    /// waiting as long as the busy timeout allows for another connection's
    /// to end. `commit` or `rollback` ends it.
    pub fn begin_write(&self) -> Result<()> {
        self.rollback_open()?;
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        Ok(())
    }

    /// Ends a transaction left open on this connection, as a failed rollback
    /// can leave one: it would keep the archive's write lock.
    pub fn rollback_open(&self) -> Result<()> {
        if !self.conn.is_autocommit() {
            self.conn
                .execute_batch("ROLLBACK")
                .context("ending a transaction left open")?;
        }
        Ok(())
    }

    pub fn commit(&self) -> Result<()> {
        self.conn.execute_batch("COMMIT")?;
        Ok(())
    }

    pub fn rollback(&self) -> Result<()> {
        self.conn.execute_batch("ROLLBACK")?;
        Ok(())
    }

    /// Runs `f` in one write transaction on this connection, begun at once
    /// (IMMEDIATE, so a write later in it can't fail on a stale read):
    /// other connections see all of its writes, or none if it fails.
    pub fn in_transaction<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, rusqlite::TransactionBehavior::Immediate)?;
        let out = f()?;
        tx.commit()?;
        Ok(out)
    }

    /// The URLs of the pages that may still read the copy the browser sent:
    /// those waiting, failed or unreachable, as trying them again reads it.
    /// Each with its `tab_group`.
    pub fn urls_that_may_read_a_copy(&self) -> Result<Vec<(String, Option<String>)>> {
        let mut stmt = self.conn.prepare(
            "SELECT url, tab_group FROM pages WHERE status IN ('pending', 'failed', 'unreachable')",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Whether a waiting page is to be summarized without tags
    /// (`set_tags_later`), as the database says now: a request can change it
    /// while a run works through the waiting pages.
    pub fn tags_later(&self, page_id: i64) -> Result<bool> {
        let later: Option<bool> = self
            .conn
            .query_row(
                "SELECT tags_pending FROM pages WHERE id = ?1 AND status = 'pending'",
                [page_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(later.unwrap_or(false))
    }

    pub fn pending_pages(&self) -> Result<Vec<PendingPage>> {
        // Read only (--dry-run), an older archive has no tab groups.
        let tab_group = if self.version >= 13 { "tab_group" } else { "NULL" };
        let mut stmt = self.conn.prepare(&format!(
            "SELECT id, url, browser_title, processed_at IS NOT NULL,
                        error_kind IN ('invalid_reply', 'rejected', 'model_timeout'), {tab_group}
                 FROM pages WHERE status = 'pending' ORDER BY id"
        ))?;
        let rows = stmt.query_map([], |r| {
            Ok(PendingPage {
                id: r.get(0)?,
                url: r.get(1)?,
                browser_title: r.get(2)?,
                tried_before: r.get(3)?,
                failed_at_model: r.get::<_, Option<bool>>(4)?.unwrap_or(false),
                tab_group: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn status_counts(&self) -> Result<StatusCounts> {
        let mut counts = StatusCounts::default();
        let mut stmt = self
            .conn
            .prepare("SELECT status, COUNT(*) FROM pages GROUP BY status")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for row in rows {
            let (status, n) = row?;
            let n = usize::try_from(n)?;
            match status.as_str() {
                "pending" => counts.pending = n,
                "done" => counts.done = n,
                "unreachable" => counts.unreachable = n,
                _ => counts.failed = n,
            }
        }
        Ok(counts)
    }

    /// (error kind, pages) for failed and unreachable pages, by kind.
    pub fn failure_kinds(&self) -> Result<Vec<(String, usize)>> {
        self.counts(
            "SELECT ifnull(error_kind, 'unknown'), COUNT(*) FROM pages
             WHERE status IN ('failed', 'unreachable') GROUP BY 1 ORDER BY 1",
        )
    }

    /// Saves a stub for a page that couldn't be reached: a title and a
    /// one-line summary saying why, tagged `status/unreachable`.
    /// The stub keeps the page's tags choice (`set_tags_later`) for when it's
    /// tried again.
    pub fn save_unreachable(
        &mut self,
        page_id: i64,
        stub: &PageResult,
        kind: &str,
        error: &str,
    ) -> Result<()> {
        self.save(page_id, "unreachable", Some((kind, error)), stub, None)
    }

    /// Saves a stub note for a page that loaded but couldn't be summarized,
    /// e.g. a PDF, tagged `status/failed`. The stub keeps the page's tags
    /// choice for when it's tried again.
    pub fn save_failed(&mut self, page_id: i64, stub: &PageResult, kind: &str, error: &str) -> Result<()> {
        self.save(page_id, "failed", Some((kind, error)), stub, None)
    }

    pub fn save_result(&mut self, page_id: i64, result: &PageResult) -> Result<()> {
        self.save(page_id, "done", None, result, Some(false))
    }

    /// Saves a page summarized without tags, by an import that leaves the
    /// tags for later: it waits, untagged, for the next tag review to tag it
    /// from its title and summary.
    pub fn save_untagged_result(&mut self, page_id: i64, result: &PageResult) -> Result<()> {
        self.save(
            page_id,
            "done",
            None,
            &PageResult { tags: &[], ..*result },
            Some(true),
        )
    }

    /// `tags_pending`: None keeps the page's value. A savepoint, so it can be
    /// part of a transaction already begun (`begin_write`).
    fn save(
        &mut self,
        page_id: i64,
        status: &str,
        error: Option<(&str, &str)>,
        result: &PageResult,
        tags_pending: Option<bool>,
    ) -> Result<()> {
        let (kind, message) = error.unzip();
        let tx = self.conn.savepoint()?;
        tx.execute(
            "UPDATE pages SET status = ?2, error_kind = ?3, error = ?4, title = ?5, summary = ?6, lang = ?7,
                              processed_at = ?8, page_title = ?9, tags_pending = COALESCE(?10, tags_pending)
             WHERE id = ?1",
            params![
                page_id,
                status,
                kind,
                message,
                result.title,
                result.summary,
                result.lang,
                now(),
                result.page_title,
                tags_pending
            ],
        )?;
        replace_page_tags(&tx, page_id, result.tags)?;
        tx.commit()?;
        Ok(())
    }

    /// Gives a page waiting for tags its tags: (raw tag as the model wrote
    /// it, tag id), the broad topic first, or none if the model couldn't tag
    /// it. Either way it waits no more.
    pub fn tag_waiting_page(&mut self, page_id: i64, tags: &[(String, i64)]) -> Result<()> {
        let tx = self.conn.transaction()?;
        replace_page_tags(&tx, page_id, tags)?;
        tx.execute("UPDATE pages SET tags_pending = 0 WHERE id = ?1", [page_id])?;
        tx.commit()?;
        Ok(())
    }

    /// Summarized pages waiting for tags, in the order they were added.
    pub fn pages_waiting_for_tags(&self) -> Result<Vec<DonePage>> {
        self.pages_where("status = 'done' AND tags_pending = 1")
    }

    pub fn count_waiting_for_tags(&self) -> Result<usize> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM pages WHERE status = 'done' AND tags_pending = 1",
            [],
            |r| r.get(0),
        )?;
        Ok(usize::try_from(n)?)
    }

    /// Fails if a review has seen the archive: frozen review topics, an
    /// applied change, or a tag that is locked or in the tree.
    pub fn ensure_unreviewed(&self) -> Result<()> {
        let reviewed: i64 = self.conn.query_row(
            "SELECT (SELECT count(*) FROM pages WHERE review_topics IS NOT NULL)
                  + (SELECT count(*) FROM revisions)
                  + (SELECT count(*) FROM tags WHERE locked = 1 OR parent_id IS NOT NULL)",
            [],
            |r| r.get(0),
        )?;
        if reviewed > 0 {
            bail!("this archive has been reviewed; tag pages again only in one no review has seen");
        }
        Ok(())
    }

    /// Removes the summarized pages' tags, the tags and aliases no page uses
    /// any more, and the stored vectors they and the pages had, and marks the
    /// pages as waiting for tags, as if the import had left the tags for
    /// later. The stub pages keep their status tags. Only for an archive no
    /// review has seen, whose tags are all the import's: a review's tags,
    /// tree, locks and undo history would be lost.
    pub fn forget_import_tags(&mut self) -> Result<()> {
        self.ensure_unreviewed()?;
        let tx = self.conn.transaction()?;
        tx.execute_batch(
            "DELETE FROM page_tags WHERE page_id IN (SELECT id FROM pages WHERE status = 'done');
             DELETE FROM tag_aliases WHERE tag_id NOT IN (SELECT resolved_tag_id FROM page_tags);
             DELETE FROM tags WHERE id NOT IN (SELECT resolved_tag_id FROM page_tags);
             DELETE FROM embeddings WHERE kind = 'tag' AND ref_id NOT IN (SELECT id FROM tags);
             DELETE FROM embeddings WHERE kind = 'page'
                 AND ref_id IN (SELECT id FROM pages WHERE status = 'done');
             UPDATE pages SET tags_pending = 1 WHERE status = 'done';",
        )?;
        tx.commit()?;
        Ok(())
    }

    fn tag_id_where(&self, condition: &str, value: &str) -> Result<Option<i64>> {
        let sql = format!("SELECT id FROM tags WHERE {condition} LIMIT 1");
        Ok(self.conn.query_row(&sql, [value], |r| r.get(0)).optional()?)
    }

    /// Finds the existing tag a normalized name refers to: the tag itself, a
    /// recorded alias, or the same words without hyphens (`machinelearning` /
    /// `machine-learning`). Returns the tag id and whether it was found under a
    /// different name. Plural and singular forms are not matched here: `glasses`
    /// is not `glass`, so those merges are left to the reconciliation pass,
    /// where they are confirmed.
    pub fn find_tag(&self, name: &str) -> Result<Option<(i64, bool)>> {
        if let Some(id) = self.tag_id_where("name = ?1", name)? {
            return Ok(Some((id, false)));
        }
        let alias: Option<i64> = self
            .conn
            .query_row("SELECT tag_id FROM tag_aliases WHERE alias = ?1", [name], |r| {
                r.get(0)
            })
            .optional()?;
        if let Some(id) = alias {
            return Ok(Some((id, true)));
        }
        let squashed = name.replace('-', "");
        Ok(self
            .tag_id_where("replace(name, '-', '') = ?1", &squashed)?
            .map(|id| (id, true)))
    }

    pub fn create_tag(&self, name: &str, description: Option<&str>) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO tags (name, description, created_at) VALUES (?1, ?2, ?3)",
            params![name, description, now()],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Every alias, with the tag it stands for.
    pub fn aliases(&self) -> Result<Vec<(String, i64)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT alias, tag_id FROM tag_aliases ORDER BY alias")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Records that `alias` resolves to `tag_id`. An existing alias is kept.
    pub fn add_alias(&self, alias: &str, tag_id: i64, source: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO tag_aliases (alias, tag_id, source, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![alias, tag_id, source, now()],
        )?;
        Ok(())
    }

    pub fn tags(&self) -> Result<Vec<TagRow>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT id, parent_id, name, description, {placed}, locked FROM tags ORDER BY name",
            // A read-only database from before version 7 has no tree.
            placed = if self.version >= 7 { "placed" } else { "0" }
        ))?;
        let rows = stmt.query_map([], |r| {
            Ok(TagRow {
                id: r.get(0)?,
                parent_id: r.get(1)?,
                name: r.get(2)?,
                description: r.get(3)?,
                placed: r.get(4)?,
                locked: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Distinct (page id, tag id) pairs for pages with notes: every page that
    /// isn't pending.
    pub fn tag_links(&self) -> Result<Vec<(i64, i64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT pt.page_id, pt.resolved_tag_id
             FROM page_tags pt JOIN pages p ON p.id = pt.page_id
             WHERE p.status != 'pending'",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// One page's links of `tag_links`.
    pub fn tag_links_of(&self, page_id: i64) -> Result<Vec<(i64, i64)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT DISTINCT page_id, resolved_tag_id FROM page_tags WHERE page_id = ?1")?;
        let rows = stmt.query_map([page_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Pages that get a note: done ones, and the unreachable and failed ones,
    /// which get stub notes.
    pub fn note_pages(&self) -> Result<Vec<DonePage>> {
        self.pages_where("status != 'pending'")
    }

    /// One page with a note (`note_pages`), if it's one.
    pub fn note_page(&self, page_id: i64) -> Result<Option<DonePage>> {
        Ok(self
            .pages_where(&format!("status != 'pending' AND id = {page_id}"))?
            .into_iter()
            .next())
    }

    fn pages_where(&self, condition: &str) -> Result<Vec<DonePage>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT id, url, source, ifnull(title, url), ifnull(summary, ''), lang, note_file,
                    ifnull(processed_at, added_at), ifnull(page_title, browser_title)
             FROM pages WHERE {condition} ORDER BY id"
        ))?;
        let rows = stmt.query_map([], |r| {
            Ok(DonePage {
                id: r.get(0)?,
                url: r.get(1)?,
                source: r.get(2)?,
                title: r.get(3)?,
                summary: r.get(4)?,
                lang: r.get(5)?,
                note_file: r.get(6)?,
                processed_at: r.get(7)?,
                page_title: r.get(8)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every note file name in use, including those of pages that went back to
    /// pending with --retry-failed: they keep their file for when they're done.
    pub fn note_files(&self) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT note_file FROM pages WHERE note_file IS NOT NULL")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The status of a page with this (normalized) URL, if it's known.
    pub fn page_status(&self, url: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT status FROM pages WHERE url = ?1", [url], |r| r.get(0))
            .optional()?)
    }

    /// A page's status, why it failed if it did, and whether it was tried
    /// before; None if it isn't in the archive.
    pub fn page_retry(&self, url: &str) -> Result<Option<PageRetry>> {
        Ok(self
            .conn
            .query_row(
                "SELECT status, error_kind, error, processed_at IS NOT NULL, processed_at, tab_group
                 FROM pages WHERE url = ?1",
                [url],
                |r| {
                    Ok(PageRetry {
                        status: r.get(0)?,
                        error_kind: r.get(1)?,
                        error: r.get(2)?,
                        tried_before: r.get(3)?,
                        processed_at: r.get(4)?,
                        tab_group: r.get(5)?,
                    })
                },
            )
            .optional()?)
    }

    /// A page's status, its note's file name and when it was last saved.
    pub fn page_status_and_note(&self, url: &str) -> Result<Option<PageNote>> {
        Ok(self
            .conn
            .query_row(
                "SELECT status, note_file, processed_at FROM pages WHERE url = ?1",
                [url],
                |r| {
                    Ok(PageNote {
                        status: r.get(0)?,
                        note_file: r.get(1)?,
                        saved: r.get(2)?,
                    })
                },
            )
            .optional()?)
    }

    /// URLs of pages with any of these statuses.
    /// Each with its `tab_group` (`PendingPage::tab_group`), none in an
    /// archive older than tab groups (read only, for --dry-run).
    pub fn urls_with_status(&self, statuses: &[&str]) -> Result<Vec<(String, Option<String>)>> {
        let placeholders = vec!["?"; statuses.len()].join(", ");
        let tab_group = if self.version >= 13 { "tab_group" } else { "NULL" };
        let mut stmt = self.conn.prepare(&format!(
            "SELECT url, {tab_group} FROM pages WHERE status IN ({placeholders})"
        ))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(statuses), |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// (language, pages) for done pages, most common first.
    pub fn language_counts(&self) -> Result<Vec<(String, usize)>> {
        self.counts(
            "SELECT ifnull(lang, 'unknown'), COUNT(*) FROM pages WHERE status = 'done'
             GROUP BY 1 ORDER BY 2 DESC, 1",
        )
    }

    /// URLs of all pages with notes.
    pub fn note_page_urls(&self) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT url FROM pages WHERE status != 'pending'")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Done pages without a single tag, not counting those waiting for tags.
    pub fn untagged_pages(&self) -> Result<usize> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM pages p WHERE p.status = 'done' AND p.tags_pending = 0
             AND NOT EXISTS (SELECT 1 FROM page_tags pt WHERE pt.page_id = p.id)",
            [],
            |r| r.get(0),
        )?;
        Ok(usize::try_from(n)?)
    }

    /// Topic tags (not `status/` ones) created at or after `since`.
    pub fn tags_created_since(&self, since: &str) -> Result<usize> {
        let n: i64 = self.conn.query_row(
            // Categories the tag tree adds have no pages of their own.
            "SELECT COUNT(*) FROM tags WHERE created_at >= ?1 AND name NOT LIKE 'status/%'
             AND id IN (SELECT resolved_tag_id FROM page_tags)",
            [since],
            |r| r.get(0),
        )?;
        Ok(usize::try_from(n)?)
    }

    /// (url, status, cause, error) of every failed or unreachable page.
    pub fn failed_pages(&self) -> Result<Vec<(String, String, String, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT url, status, ifnull(error_kind, 'unknown'), ifnull(error, '') FROM pages
             WHERE status IN ('failed', 'unreachable') ORDER BY status, error_kind, url",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn save_run(&self, started_at: &str, finished_at: &str, report_json: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO runs (started_at, finished_at, report) VALUES (?1, ?2, ?3)",
            params![started_at, finished_at, report_json],
        )?;
        Ok(())
    }

    /// The report of the latest run, as JSON.
    pub fn latest_run_report(&self) -> Result<Option<String>> {
        if self.version < 4 {
            return Ok(None);
        }
        Ok(self
            .conn
            .query_row("SELECT report FROM runs ORDER BY id DESC LIMIT 1", [], |r| {
                r.get(0)
            })
            .optional()?)
    }

    fn counts(&self, sql: &str) -> Result<Vec<(String, usize)>> {
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        rows.map(|row| {
            let (key, n) = row?;
            Ok((key, usize::try_from(n)?))
        })
        .collect()
    }

    /// Runs a statement, for a test to set up a page as it needs.
    #[cfg(test)]
    pub fn conn_execute_for_tests(&self, sql: &str) -> Result<usize> {
        Ok(self.conn.execute(sql, [])?)
    }

    #[cfg(test)]
    pub fn set_page_title(&self, page_id: i64, title: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE pages SET page_title = ?2 WHERE id = ?1",
            params![page_id, title],
        )?;
        Ok(())
    }

    pub fn set_note_file(&self, page_id: i64, file: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE pages SET note_file = ?2 WHERE id = ?1",
            params![page_id, file],
        )?;
        Ok(())
    }

    pub fn put_embedding(&self, kind: EmbeddingKind, ref_id: i64, model: &str, vector: &[f32]) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO embeddings (kind, ref_id, model, vector) VALUES (?1, ?2, ?3, ?4)",
            params![kind.as_str(), ref_id, model, vector_to_blob(vector)],
        )?;
        Ok(())
    }

    pub fn embeddings(&self, kind: EmbeddingKind, model: &str) -> Result<Vec<(i64, Vec<f32>)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT ref_id, vector FROM embeddings WHERE kind = ?1 AND model = ?2")?;
        let rows = stmt.query_map(params![kind.as_str(), model], |r| {
            Ok((r.get::<_, i64>(0)?, blob_to_vector(&r.get::<_, Vec<u8>>(1)?)))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Text to embed for every done page that has no vector for `model` yet.
    pub fn pages_missing_embedding(&self, model: &str) -> Result<Vec<(i64, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT p.id, p.title, p.summary FROM pages p
             WHERE p.status = 'done'
               AND NOT EXISTS (SELECT 1 FROM embeddings e WHERE e.kind = 'page' AND e.ref_id = p.id AND e.model = ?1)
             ORDER BY p.id",
        )?;
        let rows = stmt.query_map([model], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                page_embedding_text(&r.get::<_, String>(1)?, &r.get::<_, String>(2)?),
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

/// Version 3 adds the 'unreachable' page status and pages.error_kind. SQLite
/// Version 6 adds the tag review's tables, and rebuilds the tags table with
/// AUTOINCREMENT (see SCHEMA), keeping every row and id.
fn migrate_v5_to_v6(conn: &Connection) -> Result<()> {
    const COLUMNS: &str = "id, name, parent_id, description, locked, created_at";
    let start = SCHEMA.find("CREATE TABLE tags (").expect("tags table in SCHEMA");
    let end = start + SCHEMA[start..].find(");").expect("end of tags table") + 2;
    let new_table = SCHEMA[start..end].replace("CREATE TABLE tags (", "CREATE TABLE tags_v6 (");
    // Foreign keys can only be switched off outside a transaction.
    conn.pragma_update(None, "foreign_keys", "OFF")?;
    let result = conn.execute_batch(&format!(
        "BEGIN;
         {new_table}
         INSERT INTO tags_v6 ({COLUMNS}) SELECT {COLUMNS} FROM tags;
         DROP TABLE tags;
         ALTER TABLE tags_v6 RENAME TO tags;
         {REVIEW_TABLES}
         PRAGMA user_version = 6;
         COMMIT;"
    ));
    if result.is_err() {
        conn.execute_batch("ROLLBACK").ok();
    }
    conn.pragma_update(None, "foreign_keys", "ON")?;
    result.context("upgrading the database to version 6")?;
    Ok(())
}

/// can't change a CHECK constraint, so the pages table is rebuilt, keeping
/// every row and id. Pages that failed under version 2 have no stub note and
/// no cause (a 404 and a PDF were both just 'failed'), so they become pending
/// again: the next run processes them and records why they fail.
fn migrate_v2_to_v3(conn: &Connection) -> Result<()> {
    const COLUMNS: &str = "id, url, original_url, browser_title, source, status, error, title, summary, lang, \
                           note_file, added_at, processed_at";
    // Foreign keys can only be switched off outside a transaction.
    conn.pragma_update(None, "foreign_keys", "OFF")?;
    let result = conn.execute_batch(&format!(
        "BEGIN;
         {new_table}
         INSERT INTO pages_v3 ({COLUMNS}) SELECT {COLUMNS} FROM pages;
         UPDATE pages_v3 SET status = 'pending', error = NULL WHERE status = 'failed';
         DROP TABLE pages;
         ALTER TABLE pages_v3 RENAME TO pages;
         PRAGMA user_version = 3;
         COMMIT;",
        new_table = PAGES_TABLE.replace("CREATE TABLE pages (", "CREATE TABLE pages_v3 ("),
    ));
    if result.is_err() {
        conn.execute_batch("ROLLBACK").ok();
    }
    conn.pragma_update(None, "foreign_keys", "ON")?;
    result.context("upgrading the database to version 3")?;
    Ok(())
}

/// What is embedded for a processed page: its title and summary.
pub fn page_embedding_text(title: &str, summary: &str) -> String {
    format!("{title}\n{summary}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedupes_pages() {
        let db = Db::open_in_memory().unwrap();
        assert!(
            db.add_page("https://a.com/", "https://a.com/#x", None, "import")
                .unwrap()
        );
        assert!(
            !db.add_page("https://a.com/", "https://a.com/", None, "import")
                .unwrap()
        );
        assert_eq!(db.pending_pages().unwrap().len(), 1);
    }

    #[test]
    fn find_tag_matches_variants_and_aliases() {
        let db = Db::open_in_memory().unwrap();
        let games = db.create_tag("board-games", Some("Board games")).unwrap();
        let ml = db.create_tag("machine-learning", None).unwrap();
        assert_eq!(db.find_tag("board-games").unwrap(), Some((games, false)));
        assert_eq!(db.find_tag("boardgames").unwrap(), Some((games, true)));
        // Plurals are not matched: glasses (eyewear) is not glass.
        assert_eq!(db.find_tag("board-game").unwrap(), None);
        assert_eq!(db.find_tag("machinelearning").unwrap(), Some((ml, true)));
        assert_eq!(db.find_tag("ml").unwrap(), None);
        db.add_alias("ml", ml, "user").unwrap();
        assert_eq!(db.find_tag("ml").unwrap(), Some((ml, true)));
        assert_eq!(db.find_tag("gardening").unwrap(), None);
    }

    #[test]
    fn save_result_replaces_tags() {
        let mut db = Db::open_in_memory().unwrap();
        db.add_page("https://a.com/", "https://a.com/", None, "import")
            .unwrap();
        let page = db.pending_pages().unwrap()[0].id;
        let a = db.create_tag("a", None).unwrap();
        let b = db.create_tag("b", None).unwrap();
        let first = [("A".to_string(), a)];
        db.save_result(
            page,
            &PageResult {
                title: "T",
                summary: "S",
                lang: Some("en"),
                tags: &first,
                page_title: None,
            },
        )
        .unwrap();
        let second = [("b".to_string(), b)];
        db.save_result(
            page,
            &PageResult {
                title: "T",
                summary: "S",
                lang: None,
                tags: &second,
                page_title: None,
            },
        )
        .unwrap();
        assert_eq!(db.tag_links().unwrap(), [(page, b)]);
        assert_eq!(
            db.status_counts().unwrap(),
            StatusCounts {
                pending: 0,
                done: 1,
                failed: 0,
                unreachable: 0
            }
        );
    }

    #[test]
    fn embeddings_round_trip_and_missing_lists() {
        let mut db = Db::open_in_memory().unwrap();
        db.add_page("https://a.com/", "https://a.com/", None, "import")
            .unwrap();
        let page = db.pending_pages().unwrap()[0].id;
        assert!(
            db.pages_missing_embedding("m").unwrap().is_empty(),
            "pending pages are not embedded"
        );
        db.save_result(
            page,
            &PageResult {
                title: "T",
                summary: "S.",
                lang: None,
                tags: &[],
                page_title: None,
            },
        )
        .unwrap();
        assert_eq!(
            db.pages_missing_embedding("m").unwrap(),
            [(page, "T\nS.".to_string())]
        );
        db.put_embedding(EmbeddingKind::Page, page, "m", &[0.6, -0.8])
            .unwrap();
        assert_eq!(
            db.embeddings(EmbeddingKind::Page, "m").unwrap(),
            [(page, vec![0.6, -0.8])]
        );
        assert!(db.pages_missing_embedding("m").unwrap().is_empty());
        // A different model needs its own vectors.
        assert_eq!(db.pages_missing_embedding("other").unwrap().len(), 1);
    }

    /// The version 2 schema, as released in phase 2a.
    const SCHEMA_V2_PAGES: &str = "
        CREATE TABLE pages (
            id INTEGER PRIMARY KEY, url TEXT NOT NULL UNIQUE, original_url TEXT NOT NULL, browser_title TEXT,
            source TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'done', 'failed')),
            error TEXT, title TEXT, summary TEXT, lang TEXT, note_file TEXT UNIQUE, added_at TEXT NOT NULL,
            processed_at TEXT
        );";

    #[test]
    fn marks_pages_sent_from_the_browser_before_groups_were_kept() {
        let file = tempfile::NamedTempFile::new().unwrap();
        {
            let db = Db::open(file.path()).unwrap();
            for (url, source) in [
                ("https://a.com/", "browser"),
                ("https://b.com/", "import"),
                ("https://c.com/", "browser"),
            ] {
                db.add_page(url, url, None, source).unwrap();
            }
            db.set_tab_group("https://c.com/", "Work").unwrap();
            db.conn
                .execute_batch("UPDATE pages SET tab_group = NULL WHERE url != 'https://c.com/'; PRAGMA user_version = 13;")
                .unwrap();
        }
        let db = Db::open(file.path()).unwrap();
        let groups: Vec<_> = db
            .pending_pages()
            .unwrap()
            .into_iter()
            .map(|p| p.tab_group)
            .collect();
        assert_eq!(
            groups,
            [Some(UNKNOWN_GROUP.to_string()), None, Some("Work".to_string())]
        );
        assert_eq!(
            db.pending_pages().unwrap()[0].found(),
            crate::filter::Found::InUnknownGroup
        );
    }

    #[test]
    fn migrates_version_seven_keeping_the_order_of_page_tags() {
        let file = tempfile::NamedTempFile::new().unwrap();
        {
            let conn = Connection::open(file.path()).unwrap();
            conn.execute_batch(&format!(
                "{PAGES_TABLE} {PAGE_TITLE_COLUMN} {SCHEMA} {TREE_COLUMN} {RUNS_TABLE} {REVIEW_TABLES}
                 INSERT INTO pages (id, url, original_url, source, status, title, summary, note_file, added_at,
                                    processed_at)
                 VALUES (7, 'https://a.com/', 'https://a.com/', 'import', 'done', 'T', 'S.', 't.md', 'x', 'y');
                 INSERT INTO tags (id, name, created_at) VALUES (1, 'zeta', 'x'), (2, 'alpha', 'x');
                 INSERT INTO page_tags VALUES (7, 'zeta', 1);
                 INSERT INTO page_tags VALUES (7, 'alpha', 2);
                 PRAGMA user_version = 7;"
            ))
            .unwrap();
        }
        let db = Db::open(file.path()).unwrap();
        // The order the tags were added in, not the order of their names.
        assert_eq!(db.analyzed_pages().unwrap()[0].tags, ["zeta", "alpha"]);
    }

    #[test]
    fn migrates_version_two_keeping_pages_and_tags() {
        let file = tempfile::NamedTempFile::new().unwrap();
        {
            let conn = Connection::open(file.path()).unwrap();
            conn.execute_batch(SCHEMA_V2_PAGES).unwrap();
            conn.execute_batch(SCHEMA).unwrap();
            conn.execute_batch(
                "INSERT INTO pages (id, url, original_url, source, status, title, summary, note_file, added_at,
                                    processed_at)
                 VALUES (7, 'https://a.com/', 'https://a.com/', 'import', 'done', 'T', 'S.', 't.md', 'x', 'y'),
                        (8, 'https://b.com/', 'https://b.com/', 'import', 'failed', NULL, NULL, NULL, 'x', 'y');
                 INSERT INTO tags (id, name, created_at) VALUES (3, 'rust', 'x');
                 INSERT INTO page_tags VALUES (7, 'rust', 3);
                 PRAGMA user_version = 2;",
            )
            .unwrap();
        }
        let mut db = Db::open(file.path()).unwrap();
        let version: i32 = db
            .conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        let pages = db.note_pages().unwrap();
        assert_eq!(
            (
                pages[0].id,
                pages[0].title.as_str(),
                pages[0].note_file.as_deref()
            ),
            (7, "T", Some("t.md"))
        );
        assert_eq!(db.tag_links().unwrap(), [(7, 3)]);
        let fk: bool = db
            .conn
            .pragma_query_value(None, "foreign_keys", |r| r.get(0))
            .unwrap();
        assert!(fk, "foreign keys are back on");
        let tags_sql: String = db
            .conn
            .query_row("SELECT sql FROM sqlite_master WHERE name = 'tags'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(tags_sql.contains("AUTOINCREMENT"), "{tags_sql}");
        assert!(tags_sql.contains("placed"), "{tags_sql}");
        assert!(tags_sql.contains("REFERENCES tags(id)"), "{tags_sql}");
        assert_eq!(db.find_tag("rust").unwrap(), Some((3, false)));

        // The page that failed under version 2 is pending again.
        assert_eq!(
            db.pending_pages()
                .unwrap()
                .iter()
                .map(|p| p.id)
                .collect::<Vec<_>>(),
            [8]
        );

        // The new status works.
        let stub = PageResult {
            title: "B",
            summary: "Unreachable.",
            lang: None,
            tags: &[],
            page_title: None,
        };
        db.save_unreachable(8, &stub, "not_found", "HTTP 404").unwrap();
        assert_eq!(
            db.status_counts().unwrap(),
            StatusCounts {
                pending: 0,
                done: 1,
                failed: 0,
                unreachable: 1
            }
        );
        assert_eq!(db.failure_kinds().unwrap(), [("not_found".to_string(), 1)]);
    }

    #[test]
    fn read_only_open_reads_older_versions_without_upgrading_them() {
        let file = tempfile::NamedTempFile::new().unwrap();
        {
            let conn = Connection::open(file.path()).unwrap();
            conn.execute_batch(SCHEMA_V2_PAGES).unwrap();
            conn.execute_batch(SCHEMA).unwrap();
            conn.execute_batch(
                "INSERT INTO pages (url, original_url, source, status, added_at)
                 VALUES ('https://a.com/', 'https://a.com/', 'import', 'pending', 'x');
                 PRAGMA user_version = 2;",
            )
            .unwrap();
        }
        let db = Db::open_read_only(file.path()).unwrap();
        assert_eq!(
            db.page_status("https://a.com/").unwrap().as_deref(),
            Some("pending")
        );
        assert_eq!(
            db.urls_with_status(&["pending"]).unwrap(),
            [("https://a.com/".to_string(), None)]
        );
        assert_eq!(
            db.latest_run_report().unwrap(),
            None,
            "no runs table before version 4"
        );
        drop(db);
        let conn = Connection::open(file.path()).unwrap();
        let version: i32 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, 2, "the database was not upgraded");
    }

    #[test]
    fn refuses_phase_one_databases() {
        let conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
        let err = Db::init(conn).err().unwrap();
        assert!(err.to_string().contains("new --out folder"), "{err}");
    }
}
