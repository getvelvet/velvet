//! A lazily loaded, immutable snapshot of the title search tables.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use anyhow::{Context, Result};

use crate::sqlite::Connection;
use crate::stamp::OpenLease;

use super::recall_index::RecallIndex;
use super::text::{TitleForm, query_terms, strip_article};
use super::*;

/// Turso does not expose SQLite's `PRAGMA data_version`. A transactional
/// revision makes the cache coherent even when another handle (or an older
/// build) writes directly to these tables. Rollbacks also roll back the stamp.
pub(super) async fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS search_revision (id INTEGER PRIMARY KEY, revision INTEGER NOT NULL);
         INSERT OR IGNORE INTO search_revision (id, revision) VALUES (1, 0);",
    )
    .await?;
    for table in [
        "works",
        "work_titles",
        "work_title_tokens",
        "entity_names",
        "entity_name_tokens",
        "entity_edges",
        "work_tags",
    ] {
        for op in ["INSERT", "UPDATE", "DELETE"] {
            conn.execute_batch(format!(
                "CREATE TRIGGER IF NOT EXISTS search_revision_{table}_{op} AFTER {op} ON {table}
                 BEGIN UPDATE search_revision SET revision = revision + 1 WHERE id = 1; END;"
            ))
            .await?;
        }
    }
    Ok(())
}

async fn revision(conn: &Connection) -> Result<i64> {
    let row = conn
        .prepare_cached("SELECT revision FROM search_revision WHERE id = 1")
        .await?
        .query_row(())
        .await?;
    col_i64(&row, 0)
}

type WalPosition = (u32, u64);

pub(crate) fn file_id(path: impl AsRef<std::path::Path>) -> Option<(u64, u64)> {
    Some(file_info(path.as_ref()).ok()??.id)
}

/// What names a file, whatever it is called.
pub(crate) struct FileInfo {
    /// Device and inode, or volume and index on Windows.
    pub(crate) id: (u64, u64),
    /// How many hard links it has.
    pub(crate) links: u64,
}

/// `None` for anything that is not a regular file. Never opens the file for
/// reading, so it cannot drop a POSIX lock (see [`crate::stamp`]).
pub(crate) fn file_info(path: &std::path::Path) -> std::io::Result<Option<FileInfo>> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(path)?;
        Ok(meta.is_file().then(|| FileInfo {
            id: (meta.dev(), meta.ino()),
            links: meta.nlink(),
        }))
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::HANDLE;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_READ_ATTRIBUTES,
            FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TYPE_DISK,
            GetFileInformationByHandle, GetFileType,
        };

        let file = std::fs::OpenOptions::new()
            .read(false)
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(path)?;
        let handle = file.as_raw_handle() as HANDLE;
        // SAFETY: `handle` is an open Win32 file handle owned by `file`.
        if unsafe { GetFileType(handle) } != FILE_TYPE_DISK {
            return Ok(None);
        }
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is valid writable storage for `BY_HANDLE_FILE_INFORMATION`.
        if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0 {
            return Ok(None);
        }
        let ino = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
        Ok(Some(FileInfo {
            id: (u64::from(info.dwVolumeSerialNumber), ino),
            links: u64::from(info.nNumberOfLinks),
        }))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Ok(None)
    }
}

static NEXT_OBSERVER_GEN: AtomicU32 = AtomicU32::new(1);

struct WalReader {
    gen_id: u32,
    conn: Connection,
}

impl WalReader {
    fn open(lease: &Arc<OpenLease>, expected: (u64, u64)) -> Option<Self> {
        if file_id(lease.path()) != Some(expected) {
            return None;
        }
        let conn = Connection::open_stamp(lease).ok()?;
        if file_id(lease.path()) != Some(expected) {
            return None;
        }
        let gen_id = NEXT_OBSERVER_GEN.fetch_add(1, Ordering::Relaxed);
        Some(Self { gen_id, conn })
    }

    fn position(&self) -> Option<WalPosition> {
        let ver = self.conn.data_version_sync().ok()?;
        u64::try_from(ver).ok().map(|v| (self.gen_id, v))
    }
}

struct Published {
    index: Arc<TitleIndex>,
    wal: Option<WalPosition>,
}

#[derive(Default)]
pub(crate) struct SearchCache {
    published: RwLock<Option<Published>>,
    file: Option<(Arc<OpenLease>, (u64, u64))>,
    reader: OnceLock<Option<WalReader>>,
}

impl SearchCache {
    pub(crate) fn new(lease: Option<&Arc<OpenLease>>) -> Self {
        Self {
            file: lease.and_then(|lease| Some((Arc::clone(lease), file_id(lease.path())?))),
            ..Self::default()
        }
    }

    fn init_reader(&self) {
        self.reader.get_or_init(|| {
            let (lease, id) = self.file.as_ref()?;
            WalReader::open(lease, *id)
        });
    }

    fn position(&self) -> Option<WalPosition> {
        self.reader.get()?.as_ref()?.position()
    }

    pub(crate) fn stamp(&self) -> Option<crate::CommittedRevision> {
        self.init_reader();
        self.position().map(crate::CommittedRevision)
    }

    #[cfg(test)]
    pub(crate) fn disable_stamp(&self) {
        let _ = self.reader.set(None);
    }

    #[cfg(all(test, any(unix, windows)))]
    pub(super) fn has_wal_snapshot(&self) -> bool {
        read(&self.published)
            .as_ref()
            .is_some_and(|p| p.wal.is_some())
    }

    fn publish(&self, index: &Arc<TitleIndex>, before: Option<WalPosition>) {
        // Only bind a snapshot to a WAL position if no commit raced its
        // version probe or bulk read. Otherwise the version remains usable
        // and the next caller will verify it through SQL.
        let wal = before.filter(|&old| self.position() == Some(old));
        *write(&self.published) = Some(Published {
            index: Arc::clone(index),
            wal,
        });
    }
}

impl VelvetDb {
    /// A conservative, read-only stamp for materialized views of this DB.
    /// Any committed WAL write can invalidate it, including changes outside
    /// the title index (progress, catalog, schedules, ratings and aliases).
    /// Compare only within one open DB; `None` means bypass the view cache.
    pub async fn committed_revision(&self) -> Result<Option<crate::CommittedRevision>> {
        // Wait for in-process writers to finish publishing their memory caches
        // too. A WAL-only read could see the commit before that publication.
        let _conn = self.lock_conn().await?;
        Ok(self.cache.search.stamp())
    }

    pub(super) async fn title_index(&self) -> Result<Arc<TitleIndex>> {
        let cache = &self.cache.search;
        if let Some(pos) = cache.position()
            && let Some(published) = read(&cache.published)
                .as_ref()
                .filter(|p| p.wal == Some(pos))
        {
            return Ok(Arc::clone(&published.index));
        }
        let conn = self.lock_conn().await?;
        cache.init_reader();
        let before = cache.position();
        let current = revision(&conn).await?;
        let cached = read(&cache.published)
            .as_ref()
            .filter(|p| p.index.revision == current)
            .map(|p| Arc::clone(&p.index));
        if let Some(index) = cached {
            cache.publish(&index, before);
            return Ok(index);
        }
        conn.execute("BEGIN", ()).await?;
        let index = match TitleIndex::load(&conn).await {
            Ok(index) => index,
            Err(err) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                return Err(err);
            }
        };
        commit_or_rollback(&conn, "finish title index snapshot").await?;
        let index = Arc::new(index);
        cache.publish(&index, before);
        Ok(index)
    }

    /// Local multilingual title search: exact titles, then whole-title
    /// prefixes (shorter match first), then word prefixes/CJK substrings
    /// (shorter sort title first). Ties use sort title and work id.
    pub async fn search_works(
        &self,
        query: &str,
        domain: Option<WorkDomain>,
        limit: usize,
    ) -> Result<Vec<WorkSearchHit>> {
        let norm = normalize_title(query);
        if norm.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        Ok(self
            .title_index()
            .await?
            .search(query, &norm, domain, limit))
    }
}

struct Title {
    norm: String,
    title: String,
    kind: TitleKind,
}

struct Work {
    record: WorkRecord,
    canonical_norm: String,
    titles: Vec<Title>,
}

impl Work {
    fn titles(&self) -> impl Iterator<Item = (&str, &str, Option<TitleKind>)> {
        std::iter::once((
            self.canonical_norm.as_str(),
            self.record.canonical_title.as_str(),
            None,
        ))
        .chain(
            self.titles
                .iter()
                .map(|t| (t.norm.as_str(), t.title.as_str(), Some(t.kind))),
        )
    }

    fn hit(&self, title: &str, title_kind: Option<TitleKind>, tier: MatchTier) -> WorkSearchHit {
        WorkSearchHit {
            work: self.record.clone(),
            matched_title: title.to_string(),
            title_kind,
            tier,
        }
    }
}

pub(super) struct Token {
    pub(super) text: String,
    pub(super) postings: Vec<u32>,
    pub(super) chars: usize,
    bitmap: Option<Box<[u64]>>,
}

/// Token ranges selected by a binary lower bound. Dense document numbers make
/// term unions and intersections cheap even for library-wide postings.
const TOKENS_PER_BLOCK: usize = 32;

#[derive(Default)]
pub(super) struct Tokens {
    entries: Vec<Token>,
    // Dense prefix unions, only where a bitmap costs no more than the
    // equivalent sparse IDs. Blocks under the density threshold stay sparse.
    blocks: Vec<Option<Box<[u64]>>>,
}

impl Tokens {
    pub(super) fn new(map: BTreeMap<String, Vec<u32>>) -> Self {
        Self {
            entries: map
                .into_iter()
                .map(|(text, mut postings)| {
                    postings.sort_unstable();
                    postings.dedup();
                    let chars = text.chars().count();
                    Token {
                        text,
                        postings,
                        chars,
                        bitmap: None,
                    }
                })
                .collect(),
            blocks: Vec::new(),
        }
    }

    fn word_index(map: BTreeMap<String, Vec<u32>>, docs: usize) -> Self {
        let mut index = Self::new(map);
        let words = docs.div_ceil(64);
        if words == 0 {
            return index;
        }
        let dense_at = (words * 2).max(64);
        for token in &mut index.entries {
            if token.postings.len() >= dense_at {
                let mut mask = vec![0; words];
                Self::mark_token(token, &mut mask);
                token.bitmap = Some(mask.into_boxed_slice());
            }
        }
        index.blocks = index
            .entries
            .chunks(TOKENS_PER_BLOCK)
            .map(|tokens| {
                let upper_bound: usize = tokens.iter().map(|t| t.postings.len()).sum();
                if upper_bound < dense_at {
                    return None;
                }
                let mut mask = vec![0; words];
                for token in tokens {
                    Self::mark_token(token, &mut mask);
                }
                (mask.iter().map(|m| m.count_ones() as usize).sum::<usize>() >= dense_at)
                    .then(|| mask.into_boxed_slice())
            })
            .collect();
        index
    }

    fn bounds(&self, q: &str) -> (usize, usize) {
        let start = self
            .entries
            .partition_point(|token| token.text.as_str() < q);
        let end = start + self.entries[start..].partition_point(|token| token.text.starts_with(q));
        (start, end)
    }

    pub(super) fn prefix(&self, q: &str) -> &[Token] {
        let (start, end) = self.bounds(q);
        &self.entries[start..end]
    }

    fn union(bits: &mut [u64], mask: &[u64]) {
        for (word, other) in bits.iter_mut().zip(mask) {
            *word |= other;
        }
    }

    fn mark_token(token: &Token, bits: &mut [u64]) {
        if let Some(mask) = &token.bitmap {
            Self::union(bits, mask);
        } else {
            for &doc in &token.postings {
                let doc = doc as usize;
                bits[doc / 64] |= 1 << (doc % 64);
            }
        }
    }

    fn mark(&self, (mut start, end): (usize, usize), bits: &mut [u64]) {
        while start < end {
            if start.is_multiple_of(TOKENS_PER_BLOCK)
                && end - start >= TOKENS_PER_BLOCK
                && let Some(Some(block)) = self.blocks.get(start / TOKENS_PER_BLOCK)
            {
                Self::union(bits, block);
                start += TOKENS_PER_BLOCK;
            } else {
                Self::mark_token(&self.entries[start], bits);
                start += 1;
            }
        }
    }

    pub(super) fn matching_words(
        &self,
        terms: &[String],
        compact: Option<&str>,
        len: usize,
    ) -> Vec<u64> {
        let mut ranges = terms.iter().map(|q| self.bounds(q));
        let mut matches = vec![0; len.div_ceil(64)];
        if let Some(first) = ranges.next() {
            self.mark(first, &mut matches);
            let mut next = Vec::new();
            for range in ranges {
                if range.0 == range.1 || matches.iter().all(|&word| word == 0) {
                    matches.fill(0);
                    break;
                }
                next.resize(matches.len(), 0);
                self.mark(range, &mut next);
                for (word, other) in matches.iter_mut().zip(&next) {
                    *word &= other;
                }
                next.fill(0);
            }
        }
        if let Some(q) = compact {
            self.mark(self.bounds(q), &mut matches);
        }
        matches
    }
}

pub(crate) struct TitleIndex {
    revision: i64,
    /// Dense IDs are already in word-tier ranking order.
    works: Vec<Work>,
    by_id: HashMap<i64, u32>,
    pub(super) spine: Option<super::spine::SpineGraph>,
    words: Tokens,
    whole_titles: Tokens,
    /// Ordinal of (sort title, work ID); avoids random reads of sort strings
    /// when selecting the best whole-title prefixes from a broad range.
    sort_ord: Vec<u32>,
    recall: RecallIndex,
}

impl TitleIndex {
    async fn load(conn: &Connection) -> Result<Self> {
        let revision = revision(conn).await?;
        let mut records = Vec::new();
        let mut rows = conn
            .query(format!("SELECT {WORK_COLS} FROM works"), ())
            .await?;
        while let Some(row) = rows.next().await? {
            records.extend(decode_work(&row)?);
        }
        drop(rows);
        let mut records: Vec<_> = records
            .into_iter()
            .map(|w| (w.sort_title.chars().count(), w))
            .collect();
        records.sort_unstable_by(|(al, a), (bl, b)| {
            (al, &a.sort_title, a.work_id).cmp(&(bl, &b.sort_title, b.work_id))
        });
        let mut by_id = HashMap::with_capacity(records.len());
        let mut works = Vec::with_capacity(records.len());
        for (_, record) in records {
            let doc = u32::try_from(works.len()).context("too many works for the title index")?;
            by_id.insert(record.work_id, doc);
            works.push(Work {
                canonical_norm: normalize_title(&record.canonical_title),
                record,
                titles: Vec::new(),
            });
        }
        conn.for_each(
            "SELECT work_id, title_kind, title, norm_title FROM work_titles ORDER BY work_id, title_kind, title",
            (),
            |row| {
                let work_id: i64 = row.get(0)?;
                if let Some(&doc) = by_id.get(&work_id) {
                    let kind_str: String = row.get(1)?;
                    if let Some(kind) = TitleKind::parse(&kind_str) {
                        works[doc as usize].titles.push(Title {
                            kind,
                            title: row.get(2)?,
                            norm: row.get(3)?,
                        });
                    }
                }
                Ok(())
            },
        )
        .await?;
        // Use the stored posting table rather than regenerating it: legacy
        // tokenizer upgrades and bounded evidence imports own its contents.
        let mut words = BTreeMap::<String, Vec<u32>>::new();
        let mut whole_titles = BTreeMap::<String, Vec<u32>>::new();
        conn.for_each("SELECT token, work_id FROM work_title_tokens", (), |row| {
            let work_id: i64 = row.get(1)?;
            if let Some(&doc) = by_id.get(&work_id) {
                let token: String = row.get(0)?;
                // Both title forms were probed with both query forms. Their
                // union has the same candidates and ranking, without reading
                // the duplicate full/stripped posting for article-free titles.
                if let Some(title) =
                    token.strip_prefix([TitleForm::Full.mark(), TitleForm::Stripped.mark()])
                {
                    whole_titles.entry(title.to_owned()).or_default().push(doc);
                } else {
                    words.entry(token).or_default().push(doc);
                }
            }
            Ok(())
        })
        .await?;
        let mut lex: Vec<_> = (0..works.len()).collect();
        lex.sort_unstable_by_key(|&doc| (&works[doc].record.sort_title, works[doc].record.work_id));
        let mut sort_ord = vec![0; works.len()];
        for (rank, doc) in lex.into_iter().enumerate() {
            sort_ord[doc] = rank as u32;
        }
        let recall = RecallIndex::load(conn, &by_id, |doc| &works[doc as usize].record).await?;
        let spine = super::spine::SpineGraph::load(conn).await?;
        Ok(Self {
            by_id,
            spine,
            revision,
            words: Tokens::word_index(words, works.len()),
            works,
            whole_titles: Tokens::new(whole_titles),
            sort_ord,
            recall,
        })
    }

    pub(super) fn work(&self, id: i64) -> Option<&WorkRecord> {
        self.by_id
            .get(&id)
            .map(|&doc| &self.works[doc as usize].record)
    }

    pub(super) fn recall(&self, query: &str, norm: &str, limit: usize) -> RecallHits {
        let titles = self.search(query, norm, None, limit);
        self.recall.search(query, norm, titles, limit, |doc| {
            &self.works[doc as usize].record
        })
    }

    pub(super) fn search(
        &self,
        query: &str,
        norm: &str,
        domain: Option<WorkDomain>,
        limit: usize,
    ) -> Vec<WorkSearchHit> {
        let limit = limit.min(SEARCH_CANDIDATE_CAP);
        let stripped = strip_article(norm);
        let forms = [norm, stripped];
        let forms = &forms[..if stripped == norm { 1 } else { 2 }];
        let domain_matches =
            |doc: u32| domain.is_none_or(|d| self.works[doc as usize].record.domain == d);

        let mut ranges = [(&[][..], ""); 2];
        for (&q, range) in forms.iter().zip(&mut ranges) {
            *range = (self.whole_titles.prefix(q), q);
        }
        let posting_count: usize = ranges
            .iter()
            .flat_map(|(tokens, _)| *tokens)
            .map(|t| t.postings.len())
            .sum();
        let mut ranked = Vec::new();
        if posting_count > 64 && posting_count >= self.works.len() / 8 {
            let none = (true, usize::MAX);
            let mut best = vec![none; self.works.len()];
            for (tokens, q) in ranges {
                for token in tokens {
                    let key = (token.text != q, token.chars);
                    for &doc in &token.postings {
                        let slot = &mut best[doc as usize];
                        *slot = (*slot).min(key);
                    }
                }
            }
            ranked.extend(best.into_iter().enumerate().filter_map(|(doc, key)| {
                (key != none && domain_matches(doc as u32)).then_some((doc as u32, key))
            }));
        } else {
            for (tokens, q) in ranges {
                for token in tokens {
                    let key = (token.text != q, token.chars);
                    ranked.extend(
                        token
                            .postings
                            .iter()
                            .filter(|&&doc| domain_matches(doc))
                            .map(|&doc| (doc, key)),
                    );
                }
            }
            ranked.sort_unstable();
            ranked.dedup_by_key(|hit| hit.0);
        }
        let cmp = |(a, key_a): &(u32, (bool, usize)), (b, key_b): &(u32, (bool, usize))| {
            (key_a, self.sort_ord[*a as usize]).cmp(&(key_b, self.sort_ord[*b as usize]))
        };
        if ranked.len() > limit {
            ranked.select_nth_unstable_by(limit, cmp);
            ranked.truncate(limit);
        }
        let mut hits = Vec::with_capacity(limit.min(self.works.len()));
        let mut accepted = Vec::with_capacity(ranked.len());
        let mut verified = Vec::with_capacity(ranked.len());
        for (doc, _) in ranked {
            let work = &self.works[doc as usize];
            let mut best = None;
            // Iteration order breaks ties: canonical first, then alternatives
            // in their persisted (kind, title) order.
            for (norm, title, kind) in work.titles() {
                for form in [norm, strip_article(norm)] {
                    for &q in forms {
                        if form.starts_with(q) {
                            let key = (form != q, form.chars().count());
                            if best.is_none_or(|(prior, _, _)| key < prior) {
                                best = Some((key, title, kind));
                            }
                        }
                    }
                }
            }
            if let Some((key, title, kind)) = best {
                verified.push((doc, key, title, kind));
                accepted.push(doc);
            }
        }
        verified.sort_unstable_by(|a, b| cmp(&(a.0, a.1), &(b.0, b.1)));
        for (doc, (not_exact, _), title, kind) in verified {
            let tier = if not_exact {
                MatchTier::Prefix
            } else {
                MatchTier::Exact
            };
            hits.push(self.works[doc as usize].hit(title, kind, tier));
        }
        if hits.len() < limit {
            let (terms, compact) = query_terms(query);
            let mut bits = self
                .words
                .matching_words(&terms, compact.as_deref(), self.works.len());
            for doc in accepted {
                let doc = doc as usize;
                bits[doc / 64] &= !(1 << (doc % 64));
            }
            for (block, mut word) in bits.into_iter().enumerate() {
                while word != 0 {
                    let doc = (block * 64 + word.trailing_zeros() as usize) as u32;
                    word &= word - 1;
                    if !domain_matches(doc) {
                        continue;
                    }
                    let work = &self.works[doc as usize];
                    let best = work
                        .titles()
                        .filter(|(norm, _, _)| api::words_match(norm, &terms, compact.as_deref()))
                        .min_by_key(|(norm, _, _)| norm.len());
                    let (title, kind) = best.map_or(
                        (work.record.canonical_title.as_str(), None),
                        |(_, title, kind)| (title, kind),
                    );
                    hits.push(work.hit(title, kind, MatchTier::Words));
                    if hits.len() == limit {
                        return hits;
                    }
                }
            }
        }
        hits
    }
}
