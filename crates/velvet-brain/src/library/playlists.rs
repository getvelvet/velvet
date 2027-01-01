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
use std::ffi::OsStr;
use std::fs::File;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Read};
use std::path::Path;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Days, Months, NaiveDate, Utc};
use velvet_proto::MediaKind;

use super::{BrowseEntry, LibrarySort, sort_entries};
use crate::BrainState;
use crate::adapters::xml::{XmlNode, parse_xml};
use crate::local::fs_safe::{self, EntryKind, Stat};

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
    /// The file this was read from. `None` when it has to be read again anyway.
    stamp: Option<Stat>,
    found: Result<Arc<Playlist>, Skipped>,
}

/// Why a file is no shelf. This is all the log says about one: what is in a file,
/// and what it is called, is the household's own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Skipped {
    Unreadable,
    NotAFile,
    TooLarge,
    Xml,
    Root,
    Type,
    Element,
    Repeated,
    StrayText,
    Match,
    Limit,
    Order,
    Direction,
    Field,
    Operator,
    NoValue,
    Number,
    Date,
    Period,
}

impl Skipped {
    fn code(self) -> &'static str {
        match self {
            Self::Unreadable => "unreadable",
            Self::NotAFile => "not-a-regular-file",
            Self::TooLarge => "larger-than-64-kib",
            Self::Xml => "invalid-xml",
            Self::Root => "not-a-smartplaylist",
            Self::Type => "unsupported-type",
            Self::Element => "unsupported-element",
            Self::Repeated => "repeated-element",
            Self::StrayText => "text-outside-a-value",
            Self::Match => "unsupported-match",
            Self::Limit => "invalid-limit",
            Self::Order => "unsupported-order",
            Self::Direction => "unsupported-direction",
            Self::Field => "unsupported-field",
            Self::Operator => "unsupported-operator",
            Self::NoValue => "missing-value",
            Self::Number => "invalid-number",
            Self::Date => "invalid-date",
            Self::Period => "invalid-period",
        }
    }
}

impl BrainState {
    /// The household's shelves, in the order of their file names.
    pub(super) async fn library_shelves(&self) -> Vec<Shelf> {
        let Some(config) = self.config.config_path.as_deref() else {
            return Vec::new();
        };
        let config_dir = crate::config::parent_dir(config).to_owned();
        let playlists = self.playlists.clone();
        tokio::task::spawn_blocking(move || playlists.read(&config_dir))
            .await
            .unwrap_or_default()
    }
}

impl Playlists {
    fn read(&self, config_dir: &Path) -> Vec<Shelf> {
        let mut cache = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let listed = open_folder(config_dir).and_then(|dir| Ok((list(&dir)?, dir)));
        let (mut names, dir, mut problem) = match listed {
            Ok((names, dir)) => (names, Some(dir), None),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (Vec::new(), None, None),
            Err(_) => (Vec::new(), None, Some("the playlists folder can't be read")),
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
        let Some(dir) = dir else {
            return Vec::new();
        };
        // Elsewhere an edit can leave every time and number of a file as it was.
        let stamped = fs_safe::dir_cache_reliable(&dir) && fs_safe::stable_inodes(&dir);
        ids(&names)
            .into_iter()
            .zip(&names)
            .filter_map(|(id, name)| {
                let playlist = cache.playlist(&dir, name, stamped)?;
                Some(Shelf { id, playlist })
            })
            .collect()
    }
}

impl Cache {
    fn playlist(&mut self, dir: &File, name: &str, stamped: bool) -> Option<Arc<Playlist>> {
        let pin = match fs_safe::inspect(dir, OsStr::new(name)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
            pin => pin,
        };
        let now = pin.as_ref().ok().and_then(|pin| fs_safe::stat(pin).ok());
        let before = self.files.get(name);
        if let Some(known) = before.filter(|known| stamped && now.is_some() && known.stamp == now) {
            return known.found.clone().ok();
        }
        let (stamp, found) = match pin {
            Ok(pin) => read_file(&pin),
            // macOS doesn't open a link or a pipe at all.
            Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                (None, Err(Skipped::NotAFile))
            }
            Err(_) => (None, Err(Skipped::Unreadable)),
        };
        let found = found
            .and_then(|bytes| Playlist::parse(&bytes, stem(name)))
            .map(Arc::new);
        // A file that stays as it is is no news on every request.
        let news = before.is_none_or(|known| {
            known.stamp != stamp || known.found.as_ref().err() != found.as_ref().err()
        });
        if let Some(reason) = found.as_ref().err().filter(|_| news) {
            let file = file_code(name);
            tracing::warn!(file, reason = reason.code(), "smart playlist skipped");
        }
        let playlist = found.clone().ok();
        self.files.insert(name.to_owned(), Cached { stamp, found });
        playlist
    }
}

/// The folder itself, held open: whatever takes its place later is not looked
/// into. The household chose where its configuration is, and may have linked it
/// there. A linked `playlists` counts as unreadable.
fn open_folder(config_dir: &Path) -> io::Result<File> {
    let config_dir = fs_safe::open_trusted_dir(config_dir)?;
    fs_safe::open_dir(&config_dir, OsStr::new(FOLDER))
}

/// The `.xsp` files of a folder, sorted.
fn list(dir: &File) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for name in fs_safe::read_names(dir)? {
        let Ok(name) = name?.into_string() else {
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

/// Names a file where its name has no place.
fn file_code(name: &str) -> String {
    let mut code = velvet_artwork::sha256_hex(name.as_bytes());
    code.truncate(8);
    code
}

/// What is in a file, with the stamp it had all the while it was read.
fn read_file(pin: &File) -> (Option<Stat>, Result<Vec<u8>, Skipped>) {
    let Ok(before) = fs_safe::stat(pin) else {
        return (None, Err(Skipped::Unreadable));
    };
    // On Windows a link of any kind is no file either.
    if before.kind != EntryKind::File {
        return (Some(before), Err(Skipped::NotAFile));
    }
    let read = || -> io::Result<(Vec<u8>, Stat)> {
        let file = fs_safe::read_regular(pin)?;
        let mut bytes = Vec::new();
        (&file).take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        Ok((bytes, fs_safe::stat(&file)?))
    };
    let Ok((bytes, after)) = read() else {
        return (None, Err(Skipped::Unreadable));
    };
    let stamp = (after == before).then_some(before);
    if bytes.len() as u64 > MAX_BYTES {
        return (stamp, Err(Skipped::TooLarge));
    }
    (stamp, Ok(bytes))
}

/// One id per file. It depends on the names alone, not on what is in the files,
/// so a broken playlist doesn't rename the others. The first of several names with
/// the same letters has the plain id. The others get one that stays when files next
/// to them go, as far as it is free.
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
            let mut id = slug.to_owned();
            let mut tries = 0;
            while !taken.insert(id.clone()) {
                tries += 1;
                id = format!("{slug}-{}", file_code(name));
                if tries > 1 {
                    id = format!("{id}-{tries}");
                }
            }
            id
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
    /// As the title is shown.
    Title,
    /// By `<sorttitle>` where there is one, like A–Z elsewhere.
    SortTitle,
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
    fn parse(bytes: &[u8], stem: &str) -> Result<Self, Skipped> {
        // No DOCTYPE, no entities but the five of XML, and every tag closed.
        let root = parse_xml(bytes).map_err(|_| Skipped::Xml)?;
        if root.local_name != "smartplaylist" {
            return Err(Skipped::Root);
        }
        no_text(&root)?;
        let shows = match word(root.attr("type")).as_str() {
            "movies" => false,
            "tvshows" => true,
            _ => return Err(Skipped::Type),
        };
        let mut rules = Vec::new();
        let (mut name, mut combine, mut order, mut limit) = (None, None, None, None);
        for child in &root.children {
            let slot = match child.local_name.as_str() {
                "rule" => {
                    rules.push(Rule::parse(child)?);
                    continue;
                }
                // How Kodi spells a playlist that isn't grouped. Rules nested in a
                // group would go unnoticed.
                "group" if matches!(word(Some(scalar(child)?)).as_str(), "" | "none") => continue,
                "name" => &mut name,
                "match" => &mut combine,
                "order" => &mut order,
                "limit" => &mut limit,
                _ => return Err(Skipped::Element),
            };
            scalar(child)?;
            if slot.replace(child).is_some() {
                return Err(Skipped::Repeated);
            }
        }
        let any = match combine.map(|node| word(Some(&node.text))).as_deref() {
            None | Some("all") => false,
            Some("one") => true,
            Some(_) => return Err(Skipped::Match),
        };
        let limit = match limit.map(|node| node.trimmed_text().parse::<u32>()) {
            // 0 is Kodi's "no limit".
            None | Some(Ok(0)) => None,
            Some(Ok(limit)) => Some(limit as usize),
            Some(Err(_)) => return Err(Skipped::Limit),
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

    /// Whether anime need the score they are shown with.
    pub(super) fn needs_scores(&self) -> bool {
        matches!(self.order, Some((Order::Rating, _)))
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
            Order::Title | Order::SortTitle => 0,
            Order::Year => year(title),
            Order::Added => title.added_epoch,
            Order::Rating => (title.card.rating.unwrap_or(0.) * 1000.) as i64,
            Order::PlayCount => play_count(title),
            Order::Random => shuffled(id, title, now),
        };
        if order == Order::Title {
            titles.sort_by_cached_key(|title| {
                let card = &title.card;
                (
                    card.title.to_lowercase(),
                    Reverse(card.year),
                    card.id.clone(),
                )
            });
        }
        if matches!(order, Order::Title | Order::SortTitle) {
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
    fn parse(node: &XmlNode) -> Result<Self, Skipped> {
        let field = word(node.attr("field"));
        let operator = word(node.attr("operator"));
        no_text(node)?;
        if node.children.iter().any(|c| c.local_name != "value") {
            return Err(Skipped::Element);
        }
        let values: Vec<&str> = (node.children.iter())
            .map(|value| Ok(scalar(value)?.trim()))
            .collect::<Result<_, Skipped>>()?;
        // An empty text is part of every other one.
        if values.is_empty() || values.contains(&"") {
            return Err(Skipped::NoValue);
        }
        let (positive, negated) = match operator.as_str() {
            "isnot" => ("is", true),
            "doesnotcontain" => ("contains", true),
            "notinthelast" => ("inthelast", true),
            // What Kodi calls them for dates.
            "after" if field == "dateadded" => ("greaterthan", false),
            "before" if field == "dateadded" => ("lessthan", false),
            other => (other, false),
        };
        let compare = || match positive {
            "is" => Ok(Ordering::Equal),
            "greaterthan" => Ok(Ordering::Greater),
            "lessthan" => Ok(Ordering::Less),
            _ => Err(Skipped::Operator),
        };
        let text = |field: TextField| {
            let op = match positive {
                "is" => TextOp::Is,
                "contains" => TextOp::Contains,
                "startswith" => TextOp::StartsWith,
                "endswith" => TextOp::EndsWith,
                _ => return Err(Skipped::Operator),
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
            let parse = |raw: &&str| raw.parse::<u32>().map(i64::from);
            let values = values.iter().map(parse).collect::<Result<_, _>>();
            let values = values.map_err(|_| Skipped::Number)?;
            Ok::<_, Skipped>(Test::Number { field, op, values })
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
                let periods: Option<_> = values.iter().map(|raw| Period::parse(raw)).collect();
                Test::AddedInTheLast(periods.ok_or(Skipped::Period)?)
            }
            "dateadded" => {
                let op = compare()?;
                let dates: Option<_> = values.iter().map(|raw| parse_date(raw)).collect();
                let values = dates.ok_or(Skipped::Date)?;
                Test::AddedOn { op, values }
            }
            _ => return Err(Skipped::Field),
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
            // Nobody knows where it is, so no rule about that can say it fits.
            Test::Text {
                field: TextField::Path,
                ..
            } if title.paths.is_empty() => return false,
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

fn parse_order(node: &XmlNode) -> Result<(Order, bool), Skipped> {
    let order = match word(Some(&node.text)).as_str() {
        "title" => Order::Title,
        "sorttitle" => Order::SortTitle,
        "year" => Order::Year,
        "dateadded" => Order::Added,
        "rating" => Order::Rating,
        "playcount" => Order::PlayCount,
        "random" => Order::Random,
        _ => return Err(Skipped::Order),
    };
    match word(node.attr("direction")).as_str() {
        "" | "ascending" => Ok((order, false)),
        "descending" => Ok((order, true)),
        _ => Err(Skipped::Direction),
    }
}

/// A keyword as Kodi compares them, in any case.
fn word(raw: Option<&str>) -> String {
    raw.unwrap_or_default().trim().to_lowercase()
}

/// The text of an element that holds nothing else.
fn scalar(node: &XmlNode) -> Result<&str, Skipped> {
    if node.children.is_empty() {
        return Ok(&node.text);
    }
    Err(Skipped::Element)
}

fn no_text(node: &XmlNode) -> Result<(), Skipped> {
    if node.trimmed_text().is_empty() {
        return Ok(());
    }
    Err(Skipped::StrayText)
}

#[cfg(test)]
mod tests;
