//! Kodi smart playlists (`<config dir>/playlists/*.xsp`) as shelves of the Library.
//!
//! A playlist is read into [`Rule`]s over the [`BrowseEntry`]s every other Library
//! feed is made of, and only ever sees the titles its viewer may see.
//!
//! What Velvet doesn't know (a field, an operator, an element) skips the whole
//! playlist with a warning. Leaving just that rule out would show more titles than
//! the playlist asks for.
//!
//! Files are checked on every read and parsed again only when they changed, so an
//! edit needs no restart. Nothing here watches the folder or runs on its own.

use std::cmp::{Ordering, Reverse};
use std::collections::{HashMap, HashSet};
use std::fs::{Metadata, OpenOptions};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Read};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use chrono::{DateTime, Days, Months, NaiveDate, Utc};
use velvet_proto::MediaKind;

use super::{BrowseEntry, LibrarySort, sort_entries};
use crate::BrainState;
use crate::adapters::xml::{XmlNode, parse_xml};

const FOLDER: &str = "playlists";
const MAX_BYTES: u64 = 64 * 1024;
const MAX_FILES: usize = 64;
const MAX_LABEL_CHARS: usize = 120;

/// A playlist under the id its shelf has in feeds.
#[derive(Clone)]
pub(super) struct Shelf {
    /// Made of `a-z`, `0-9` and `-`.
    pub id: String,
    pub playlist: Arc<Playlist>,
}

/// The playlists read so far, by file name.
#[derive(Default)]
pub(crate) struct Playlists(Mutex<Cache>);

#[derive(Default)]
struct Cache {
    files: HashMap<String, Cached>,
    /// What was last said about the folder itself.
    problem: Option<&'static str>,
}

struct Cached {
    /// `None` after a failed read, which is tried again every time.
    stamp: Option<Stamp>,
    /// `None` for a file that is skipped.
    playlist: Option<Arc<Playlist>>,
}

/// Changes whenever the file does.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    bytes: u64,
    modified: Option<SystemTime>,
    /// Inode and change time, which a copied modification time can't hide.
    #[cfg(unix)]
    unix: (u64, i64, i64),
}

impl Stamp {
    fn of(meta: &Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Self {
            bytes: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            unix: (meta.ino(), meta.ctime(), meta.ctime_nsec()),
        }
    }
}

impl BrainState {
    /// The household's shelves, in the order of their file names.
    pub(super) async fn library_shelves(&self) -> Vec<Shelf> {
        let Some(config) = self.config.config_path.as_deref() else {
            return Vec::new();
        };
        let dir = crate::config::parent_dir(config).join(FOLDER);
        let playlists = self.playlists.clone();
        tokio::task::spawn_blocking(move || playlists.read(&dir))
            .await
            .unwrap_or_default()
    }
}

impl Playlists {
    fn read(&self, dir: &Path) -> Vec<Shelf> {
        let mut cache = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let (mut names, mut problem) = match list(dir) {
            Ok(names) => (names, None),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (Vec::new(), None),
            Err(_) => (Vec::new(), Some("the playlists folder can't be read")),
        };
        if names.len() > MAX_FILES {
            names.truncate(MAX_FILES);
            problem = Some("only the first 64 smart playlists are used");
        }
        if let Some(problem) = problem.filter(|_| cache.problem != problem) {
            tracing::warn!("{problem}");
        }
        cache.problem = problem;
        cache.files.retain(|name, _| names.contains(name));
        ids(&names)
            .into_iter()
            .zip(&names)
            .filter_map(|(id, name)| {
                let playlist = cache.playlist(dir, name)?;
                Some(Shelf { id, playlist })
            })
            .collect()
    }
}

impl Cache {
    fn playlist(&mut self, dir: &Path, name: &str) -> Option<Arc<Playlist>> {
        let path = dir.join(name);
        // Never of what a link points to.
        let meta = std::fs::symlink_metadata(&path).ok()?;
        let stamp = Stamp::of(&meta);
        let before = self.files.get(name);
        if let Some(known) = before.filter(|known| known.stamp == Some(stamp)) {
            return known.playlist.clone();
        }
        let failed_before = before.is_some_and(|known| known.stamp.is_none());
        let (stamp, found) = if !meta.is_file() {
            (Some(stamp), Err("it isn't a regular file".to_owned()))
        } else if meta.len() > MAX_BYTES {
            (Some(stamp), Err("it is larger than 64 KiB".to_owned()))
        } else {
            match read_file(&path) {
                Ok(bytes) => (Some(stamp), Playlist::parse(&bytes, stem(name))),
                Err(_) => (None, Err("it can't be read".to_owned())),
            }
        };
        let playlist = match found {
            Ok(playlist) => Some(Arc::new(playlist)),
            Err(reason) => {
                // A file that stays unreadable is no news on every request.
                if stamp.is_some() || !failed_before {
                    tracing::warn!(playlist = ?stem(name), "smart playlist skipped: {reason}");
                }
                None
            }
        };
        let cached = Cached {
            stamp,
            playlist: playlist.clone(),
        };
        self.files.insert(name.to_owned(), cached);
        playlist
    }
}

/// The `.xsp` files of a folder, sorted. A linked folder counts as unreadable.
fn list(dir: &Path) -> io::Result<Vec<String>> {
    if !std::fs::symlink_metadata(dir)?.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let Ok(name) = entry?.file_name().into_string() else {
            continue;
        };
        let playlist = Path::new(&name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("xsp"));
        // `._name.xsp` is what macOS leaves on other file systems.
        if playlist && !name.starts_with('.') {
            names.push(name);
        }
    }
    names.sort_by_cached_key(|name| (name.to_lowercase(), name.clone()));
    Ok(names)
}

fn stem(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

/// Opens the entry itself, never what a link put in its place points to.
fn read_file(path: &Path) -> io::Result<Vec<u8>> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    Ok(bytes)
}

/// One id per file. It depends on the names alone, not on what is in the files,
/// so a broken playlist doesn't rename the others. The first of several names with
/// the same letters has the plain id.
fn ids(names: &[String]) -> Vec<String> {
    let mut taken = HashSet::new();
    names
        .iter()
        .map(|name| {
            let mut slug = String::new();
            for c in stem(name).chars() {
                if c.is_ascii_alphanumeric() {
                    slug.push(c.to_ascii_lowercase());
                } else if !slug.is_empty() && !slug.ends_with('-') {
                    slug.push('-');
                }
            }
            let slug = match slug.trim_end_matches('-') {
                "" => "playlist",
                slug => slug,
            };
            let hash = velvet_artwork::sha256_hex(name.as_bytes());
            [
                slug.to_owned(),
                format!("{slug}-{}", &hash[..8]),
                format!("{slug}-{hash}"),
            ]
            .into_iter()
            .find(|id| taken.insert(id.clone()))
            .expect("no two names have the same hash")
        })
        .collect()
}

pub(super) struct Playlist {
    pub label: String,
    /// Of shows, anime included. Otherwise of films.
    shows: bool,
    /// One matching rule is enough.
    any: bool,
    rules: Vec<Rule>,
    /// With whether it is descending.
    order: Option<(Order, bool)>,
    limit: Option<usize>,
}

struct Rule {
    test: Test,
    /// Matches where `test` doesn't: no label of a title is any of the values.
    /// Kodi reads several values of a negative text rule the same way.
    negated: bool,
}

/// True for a title when it is for any of the values.
enum Test {
    Text {
        field: TextField,
        op: TextOp,
        /// In lower case.
        values: Vec<String>,
    },
    Number {
        field: NumberField,
        op: Ordering,
        values: Vec<i64>,
    },
    AddedOn {
        op: Ordering,
        values: Vec<NaiveDate>,
    },
    AddedInTheLast(Vec<Period>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TextField {
    Tag,
    Genre,
    Country,
    Path,
    Title,
}

#[derive(Clone, Copy)]
enum TextOp {
    Is,
    Contains,
    StartsWith,
    EndsWith,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NumberField {
    Year,
    PlayCount,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Order {
    Title,
    Year,
    Added,
    Rating,
    PlayCount,
    Random,
}

#[derive(Clone, Copy)]
enum Period {
    Days(u64),
    Months(u32),
}

/// What a playlist is read against besides the titles.
pub(super) struct Now {
    today: NaiveDate,
    viewer: String,
}

impl Now {
    /// For the current viewer.
    pub(super) fn current() -> Self {
        Self {
            today: Utc::now().date_naive(),
            viewer: velvet_db::viewer::current(),
        }
    }
}

/// How [`BrowseEntry::paths`] and the values of `path` rules are compared: with
/// `/` in front and between folders, in lower case.
pub(super) fn path_key(rel_path: &str) -> String {
    format!("/{}", part_key(rel_path).trim_start_matches('/'))
}

fn part_key(path: &str) -> String {
    crate::local::normalize_display_text(path)
        .replace('\\', "/")
        .to_lowercase()
}

impl Playlist {
    /// An error says why the playlist is skipped, without any path.
    fn parse(bytes: &[u8], stem: &str) -> Result<Self, String> {
        // No DOCTYPE, no entities but the five of XML, and every tag closed.
        let root = parse_xml(bytes).map_err(|error| error.to_string())?;
        if root.local_name != "smartplaylist" {
            return Err("it isn't a <smartplaylist>".into());
        }
        no_text(&root)?;
        let shows = match word(root.attr("type")).as_str() {
            "movies" => false,
            "tvshows" => true,
            other => return Err(format!("type {other:?} isn't supported")),
        };
        let mut rules = Vec::new();
        let (mut name, mut combine, mut order, mut limit) = (None, None, None, None);
        for child in &root.children {
            let slot = match child.local_name.as_str() {
                "rule" => {
                    rules.push(Rule::parse(child)?);
                    continue;
                }
                // How Kodi spells a playlist that isn't grouped.
                "group" if matches!(word(Some(&child.text)).as_str(), "" | "none") => continue,
                "name" => &mut name,
                "match" => &mut combine,
                "order" => &mut order,
                "limit" => &mut limit,
                other => return Err(format!("<{other}> isn't supported")),
            };
            if slot.replace(child).is_some() {
                return Err(format!("it has more than one <{}>", child.local_name));
            }
        }
        let any = match combine.map(|node| word(Some(&node.text))).as_deref() {
            None | Some("all") => false,
            Some("one") => true,
            Some(other) => return Err(format!("<match> {other:?} isn't supported")),
        };
        let limit = match limit.map(XmlNode::trimmed_text) {
            None => None,
            Some(raw) => match raw.parse::<u32>() {
                // Kodi's "no limit".
                Ok(0) => None,
                Ok(limit) => Some(limit as usize),
                Err(_) => return Err(format!("<limit> {raw:?} isn't a number")),
            },
        };
        let named = |raw: &str| {
            let words: Vec<&str> = raw.split_whitespace().collect();
            let label: String = words.join(" ").chars().take(MAX_LABEL_CHARS).collect();
            Some(label).filter(|label| !label.is_empty())
        };
        Ok(Self {
            label: name
                .and_then(|node| named(&node.text))
                .or_else(|| named(stem))
                .unwrap_or_else(|| "Playlist".into()),
            shows,
            any,
            rules,
            order: order.map(parse_order).transpose()?,
            limit,
        })
    }

    /// Whether titles need [`super::resolve_watch_states`] first.
    pub(super) fn needs_watch_state(&self) -> bool {
        let plays = NumberField::PlayCount;
        matches!(self.order, Some((Order::PlayCount, _)))
            || (self.rules.iter())
                .any(|rule| matches!(rule.test, Test::Number { field, .. } if field == plays))
    }

    /// Whether titles need their [`BrowseEntry::paths`].
    pub(super) fn needs_paths(&self) -> bool {
        let path = TextField::Path;
        (self.rules.iter())
            .any(|rule| matches!(rule.test, Test::Text { field, .. } if field == path))
    }

    /// A playlist without rules has every title of its type.
    pub(super) fn matches(&self, title: &BrowseEntry, now: &Now) -> bool {
        if (title.card.kind != MediaKind::Movie) != self.shows {
            return false;
        }
        let mut rules = self.rules.iter().map(|rule| rule.matches(title, now));
        if self.any && !self.rules.is_empty() {
            rules.any(|matched| matched)
        } else {
            rules.all(|matched| matched)
        }
    }

    /// The titles on the shelf called `id`, in its order and up to its limit.
    pub(super) fn select(
        &self,
        id: &str,
        mut titles: Vec<BrowseEntry>,
        now: &Now,
    ) -> Vec<BrowseEntry> {
        titles.retain(|title| self.matches(title, now));
        let Some((order, descending)) = self.order else {
            sort_entries(&mut titles, LibrarySort::Recent);
            titles.truncate(self.limit.unwrap_or(usize::MAX));
            return titles;
        };
        // Titles that tie stay in this order.
        sort_entries(&mut titles, LibrarySort::Az);
        let key = |title: &BrowseEntry| match order {
            Order::Title => 0,
            Order::Year => year(title),
            Order::Added => title.added_epoch,
            Order::Rating => (title.card.rating.unwrap_or(0.) * 1000.) as i64,
            Order::PlayCount => play_count(title),
            Order::Random => shuffled(id, title, now),
        };
        if order == Order::Title {
            if descending {
                titles.reverse();
            }
        } else if descending {
            titles.sort_by_cached_key(|title| Reverse(key(title)));
        } else {
            titles.sort_by_cached_key(key);
        }
        titles.truncate(self.limit.unwrap_or(usize::MAX));
        titles
    }
}

/// The place of a title in a random order. It is the same all day (in UTC) for a
/// viewer and a shelf, so pages neither repeat nor miss a title, and a title that
/// comes or goes moves no other one.
fn shuffled(shelf: &str, title: &BrowseEntry, now: &Now) -> i64 {
    let mut hasher = DefaultHasher::new();
    (&now.viewer, shelf, now.today, &title.card.id).hash(&mut hasher);
    hasher.finish().cast_signed()
}

/// A title without a year counts as the year 0, as it does in Kodi.
fn year(title: &BrowseEntry) -> i64 {
    title.card.year.map_or(0, i64::from)
}

/// As Kodi counts a show, 1 means that nothing is left to watch. Velvet doesn't
/// keep how often a film was played, so it is never more.
fn play_count(title: &BrowseEntry) -> i64 {
    i64::from(title.watch.completed())
}

impl Rule {
    fn parse(node: &XmlNode) -> Result<Self, String> {
        let field = word(node.attr("field"));
        let operator = word(node.attr("operator"));
        no_text(node)?;
        if let Some(other) = node.children.iter().find(|c| c.local_name != "value") {
            return Err(format!("<{}> in a rule isn't supported", other.local_name));
        }
        let values: Vec<&str> = node.children.iter().map(XmlNode::trimmed_text).collect();
        // An empty text is part of every other one.
        if values.is_empty() || values.contains(&"") {
            return Err(format!("the rule for {field:?} has no <value>"));
        }
        let (positive, negated) = match operator.as_str() {
            "isnot" => ("is", true),
            "doesnotcontain" => ("contains", true),
            "notinthelast" => ("inthelast", true),
            other => (other, false),
        };
        let unsupported = || format!("operator {operator:?} isn't supported for {field:?}");
        let compare = || match positive {
            "is" => Ok(Ordering::Equal),
            "greaterthan" => Ok(Ordering::Greater),
            "lessthan" => Ok(Ordering::Less),
            _ => Err(unsupported()),
        };
        let text = |field: TextField| {
            let op = match positive {
                "is" => TextOp::Is,
                "contains" => TextOp::Contains,
                "startswith" => TextOp::StartsWith,
                "endswith" => TextOp::EndsWith,
                _ => return Err(unsupported()),
            };
            let values = values
                .iter()
                .map(|value| match (field, op) {
                    (TextField::Path, TextOp::Is | TextOp::StartsWith) => path_key(value),
                    (TextField::Path, _) => part_key(value),
                    _ => value.to_lowercase(),
                })
                .collect();
            Ok(Test::Text { field, op, values })
        };
        let number = |field: NumberField| {
            let op = compare()?;
            let parse = |raw: &&str| {
                raw.parse::<u32>()
                    .map(i64::from)
                    .map_err(|_| format!("{raw:?} isn't a number"))
            };
            let values = values.iter().map(parse).collect::<Result<_, String>>()?;
            Ok::<_, String>(Test::Number { field, op, values })
        };
        let test = match field.as_str() {
            "tag" => text(TextField::Tag)?,
            "genre" => text(TextField::Genre)?,
            "country" => text(TextField::Country)?,
            "path" => text(TextField::Path)?,
            "title" => text(TextField::Title)?,
            "year" => number(NumberField::Year)?,
            "playcount" => number(NumberField::PlayCount)?,
            "dateadded" if positive == "inthelast" => {
                let parse = |raw: &&str| {
                    Period::parse(raw).ok_or_else(|| format!("{raw:?} isn't a period of time"))
                };
                let periods = values.iter().map(parse).collect::<Result<_, String>>()?;
                Test::AddedInTheLast(periods)
            }
            "dateadded" => {
                let op = compare()?;
                let parse =
                    |raw: &&str| parse_date(raw).ok_or_else(|| format!("{raw:?} isn't a date"));
                let values = values.iter().map(parse).collect::<Result<_, String>>()?;
                Test::AddedOn { op, values }
            }
            other => return Err(format!("field {other:?} isn't supported")),
        };
        Ok(Self { test, negated })
    }

    fn matches(&self, title: &BrowseEntry, now: &Now) -> bool {
        let added = || {
            DateTime::from_timestamp(title.added_epoch, 0)
                .unwrap_or_default()
                .date_naive()
        };
        let found = match &self.test {
            Test::Text { field, op, values } => {
                let holds = |have: &str| {
                    values.iter().any(|want| match op {
                        TextOp::Is => have == want,
                        TextOp::Contains => have.contains(want),
                        TextOp::StartsWith => have.starts_with(want),
                        TextOp::EndsWith => have.ends_with(want),
                    })
                };
                let labels = |labels: &[String]| labels.iter().any(|l| holds(&l.to_lowercase()));
                match field {
                    TextField::Tag => labels(&title.tags),
                    TextField::Genre => labels(&title.genres),
                    TextField::Country => labels(&title.countries),
                    TextField::Title => holds(&title.card.title.to_lowercase()),
                    TextField::Path => title.paths.iter().any(|path| holds(path)),
                }
            }
            Test::Number { field, op, values } => {
                let have = match field {
                    NumberField::Year => year(title),
                    NumberField::PlayCount => play_count(title),
                };
                values.iter().any(|want| have.cmp(want) == *op)
            }
            Test::AddedOn { op, values } => {
                let have = added();
                values.iter().any(|want| have.cmp(want) == *op)
            }
            Test::AddedInTheLast(periods) => {
                let have = added();
                periods
                    .iter()
                    .any(|period| have >= period.before(now.today))
            }
        };
        found != self.negated
    }
}

impl Period {
    /// `30 days`, `2 weeks`, `6 months`, `1 year`. A number alone counts days.
    fn parse(raw: &str) -> Option<Self> {
        let digits = raw.bytes().take_while(u8::is_ascii_digit).count();
        let (count, unit) = raw.split_at(digits);
        let count: u32 = count.parse().ok()?;
        Some(match word(Some(unit)).as_str() {
            "" | "day" | "days" => Self::Days(count.into()),
            "week" | "weeks" => Self::Days(u64::from(count) * 7),
            "month" | "months" => Self::Months(count),
            "year" | "years" => Self::Months(count.checked_mul(12)?),
            _ => return None,
        })
    }

    fn before(self, today: NaiveDate) -> NaiveDate {
        match self {
            Self::Days(days) => today.checked_sub_days(Days::new(days)),
            Self::Months(months) => today.checked_sub_months(Months::new(months)),
        }
        // Longer ago than any date.
        .unwrap_or(NaiveDate::MIN)
    }
}

/// `2026-12-31`, or the day of a time with its zone, in UTC.
fn parse_date(raw: &str) -> Option<NaiveDate> {
    let day = NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok();
    day.or_else(|| {
        let time = DateTime::parse_from_rfc3339(raw).ok()?;
        Some(time.with_timezone(&Utc).date_naive())
    })
}

fn parse_order(node: &XmlNode) -> Result<(Order, bool), String> {
    let order = match word(Some(&node.text)).as_str() {
        "title" | "sorttitle" => Order::Title,
        "year" => Order::Year,
        "dateadded" => Order::Added,
        "rating" => Order::Rating,
        "playcount" => Order::PlayCount,
        "random" => Order::Random,
        other => return Err(format!("<order> {other:?} isn't supported")),
    };
    match word(node.attr("direction")).as_str() {
        "" | "ascending" => Ok((order, false)),
        "descending" => Ok((order, true)),
        other => Err(format!("direction {other:?} isn't supported")),
    }
}

/// A keyword as Kodi compares them, in any case.
fn word(raw: Option<&str>) -> String {
    raw.unwrap_or_default().trim().to_lowercase()
}

fn no_text(node: &XmlNode) -> Result<(), String> {
    if node.trimmed_text().is_empty() {
        return Ok(());
    }
    Err(format!("there is text directly in <{}>", node.local_name))
}

#[cfg(test)]
mod tests;
