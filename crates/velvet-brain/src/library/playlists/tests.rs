use std::fs;
use std::path::PathBuf;

use serde_json::{Value, json};
use tempfile::TempDir;
use velvet_db::adapters::{AdapterItem, AdapterItemUpdate, AdapterScope};
use velvet_plugins::{AdapterSecret, SecretConfig};
use velvet_proto::profiles::{MaturityCeiling, Profile, UnratedPolicy};
use velvet_proto::{AdapterKind, AdaptivePalette, LibraryDiscoverySummary, LibrarySourceFacet};

use super::super::tests::*;
use super::super::{LibraryFilter, discovery_summary, fetch_library_feed_page};
use super::*;
use crate::local::{LocalLibraryConfig, LocalLibraryKind};

fn xsp(kind: &str, body: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\" ?>\n\
         <smartplaylist type=\"{kind}\">{body}</smartplaylist>"
    )
}

fn rule(field: &str, operator: &str, values: &[&str]) -> String {
    let values: String = values
        .iter()
        .map(|value| format!("<value>{value}</value>"))
        .collect();
    format!("<rule field=\"{field}\" operator=\"{operator}\">{values}</rule>")
}

fn parse(text: &str) -> Result<Playlist, String> {
    Playlist::parse(text.as_bytes(), "File name")
}

fn day(raw: &str) -> NaiveDate {
    parse_date(raw).unwrap()
}

fn now() -> Now {
    Now {
        today: day("2026-12-31"),
        viewer: "household".into(),
    }
}

/// A film called `title`, added at noon.
fn film(title: &str, year: i64, added: &str) -> BrowseEntry {
    let item = AdapterItem {
        item_uid: title.to_lowercase().replace(' ', "-"),
        title: title.into(),
        year: (year > 0).then_some(year),
        tmdb_id: None,
        ..jellyfin_item()
    };
    let card = crate::adapters::media_item_from_adapter(&item, AdaptivePalette::default());
    let source = LibrarySourceFacet {
        id: "local:films".into(),
        label: "Films".into(),
    };
    let noon = day(added).and_hms_opt(12, 0, 0).unwrap().and_utc();
    BrowseEntry::new(card, noon.timestamp(), Arc::new(source))
}

fn words(list: &[&str]) -> Vec<String> {
    list.iter().map(|&word| word.to_owned()).collect()
}

fn shelf_films() -> Vec<BrowseEntry> {
    let mut alien = film("Alien", 1979, "2026-12-30");
    alien.tags = words(&["Criterion", "Date Night"]);
    alien.genres = words(&["Horror", "Science Fiction"]);
    alien.countries = words(&["USA", "United Kingdom"]);
    alien.paths = vec![path_key(r"Classics\Alien (1979)\Alien.mkv")];
    alien.watch.units = 1;
    alien.watch.watched = 1;
    alien.card.rating = Some(8.5);
    let mut amelie = film("Amélie", 2001, "2026-12-01");
    amelie.tags = words(&["criterion collection"]);
    amelie.genres = words(&["Comedy"]);
    amelie.countries = words(&["France"]);
    amelie.paths = vec![
        path_key("World/Amélie.mkv"),
        path_key("Classics/Amélie (2001).mkv"),
    ];
    amelie.watch.units = 1;
    amelie.watch.paused = true;
    amelie.card.rating = Some(8.3);
    let mut clip = film("Zero", 0, "2024-02-29");
    clip.watch.units = 1;
    vec![alien, amelie, clip]
}

fn names(titles: &[BrowseEntry]) -> Vec<&str> {
    titles.iter().map(|t| t.card.title.as_str()).collect()
}

/// What a playlist with this body has, by title.
fn picked(body: &str) -> Vec<String> {
    let playlist = parse(&xsp("movies", body)).unwrap_or_else(|why| panic!("{body}: {why}"));
    let mut found = playlist.select("x", shelf_films(), &now());
    found.sort_by_key(|t| t.card.title.clone());
    words(&names(&found))
}

#[test]
fn a_playlist_written_by_kodi_is_read_whole() {
    let playlist = parse(&xsp(
        "movies",
        "\n  <!-- mine -->\n  <name> Date &amp;\n Night </name>\n  <match>ONE</match>\n  \
         <rule field=\"Tag\" operator=\"Is\">\n <value>Date Night</value>\n </rule>\n  \
         <rule field=\"playcount\" operator=\"is\"><value>0</value></rule>\n  \
         <group>none</group><limit>25</limit>\n  <order direction=\"descending\">rating</order>\n",
    ))
    .unwrap();
    assert_eq!(playlist.label, "Date & Night");
    assert!(playlist.any && !playlist.shows);
    assert_eq!((playlist.rules.len(), playlist.limit), (2, Some(25)));
    assert!(playlist.order == Some((Order::Rating, true)));
    assert!(playlist.needs_watch_state() && !playlist.needs_paths());

    let bare = parse("<smartplaylist type='tvshows'><name> </name></smartplaylist>").unwrap();
    assert_eq!(bare.label, "File name");
    assert!(bare.shows && !bare.any && bare.rules.is_empty());
    assert!(bare.order.is_none() && bare.limit.is_none());
    assert!(!bare.needs_watch_state());
    let none = parse(&xsp("movies", "<limit>0</limit>")).unwrap();
    assert_eq!(none.limit, None, "Kodi writes no limit as 0");
}

/// A rule that is left out would show more than the playlist asks for.
#[test]
fn whatever_is_not_understood_skips_the_playlist() {
    let bomb = "<!DOCTYPE smartplaylist [<!ENTITY a SYSTEM \"file:///etc/passwd\">]>\
                <smartplaylist type=\"movies\"><name>&a;</name></smartplaylist>";
    let good = rule("tag", "is", &["a"]);
    let cases = [
        (bomb.to_owned(), "DOCTYPE"),
        (xsp("movies", "<name>&a;</name>"), "entity"),
        (xsp("movies", "<name>a"), "mismatched"),
        (String::new(), "empty"),
        ("<playlist type=\"movies\"/>".into(), "smartplaylist"),
        (xsp("episodes", &good), "\"episodes\""),
        (xsp("mixed", &good), "\"mixed\""),
        ("<smartplaylist/>".into(), "type \"\""),
        (xsp("movies", &rule("actor", "is", &["a"])), "\"actor\""),
        (xsp("movies", &rule("", "is", &["a"])), "field \"\""),
        (
            xsp("movies", &rule("tag", "between", &["a"])),
            "\"between\"",
        ),
        (
            xsp("movies", &rule("tag", "greaterthan", &["a"])),
            "\"greaterthan\"",
        ),
        (xsp("movies", &rule("tag", "", &["a"])), "operator \"\""),
        (
            xsp("movies", &rule("year", "contains", &["19"])),
            "\"contains\"",
        ),
        (
            xsp("movies", &rule("year", "inthelast", &["2"])),
            "\"inthelast\"",
        ),
        (
            xsp("movies", &rule("playcount", "startswith", &["1"])),
            "\"startswith\"",
        ),
        (
            xsp("movies", &rule("dateadded", "contains", &["2026"])),
            "\"contains\"",
        ),
        (xsp("movies", &rule("year", "is", &["soon"])), "\"soon\""),
        (xsp("movies", &rule("playcount", "is", &["-1"])), "\"-1\""),
        (
            xsp("movies", &rule("dateadded", "is", &["2026-02-30"])),
            "\"2026-02-30\"",
        ),
        (
            xsp("movies", &rule("dateadded", "inthelast", &["2 moons"])),
            "\"2 moons\"",
        ),
        (
            xsp("movies", &rule("dateadded", "inthelast", &["days"])),
            "\"days\"",
        ),
        // An empty text is in every title.
        (
            xsp("movies", &rule("tag", "contains", &["a", " "])),
            "no <value>",
        ),
        (xsp("movies", &rule("tag", "contains", &[])), "no <value>"),
        (
            xsp("movies", "<rule field=\"tag\" operator=\"is\">a</rule>"),
            "text",
        ),
        (
            xsp("movies", "<rule field=\"tag\" operator=\"is\"><or/></rule>"),
            "<or>",
        ),
        (xsp("movies", "<match>any</match>"), "\"any\""),
        (xsp("movies", "<match></match>"), "<match>"),
        (
            xsp("movies", "<match>all</match><match>one</match>"),
            "more than one <match>",
        ),
        (xsp("movies", "<rules></rules>"), "<rules>"),
        (xsp("movies", "<group>sets</group>"), "<group>"),
        (xsp("movies", "tag is a"), "text"),
        (xsp("movies", "<limit>ten</limit>"), "\"ten\""),
        (xsp("movies", "<order>votes</order>"), "\"votes\""),
        (
            xsp("movies", "<order direction=\"up\">year</order>"),
            "\"up\"",
        ),
    ];
    for (text, why) in cases {
        let error = parse(&text).err().unwrap_or_else(|| panic!("read: {text}"));
        assert!(error.contains(why), "{text}: {error}");
    }
}

#[test]
fn text_rules_compare_every_label_in_any_case() {
    let all = ["Alien", "Amélie", "Zero"];
    for (field, operator, values, want) in [
        ("tag", "is", &["CRITERION"][..], &["Alien"][..]),
        (
            "tag",
            "is",
            &["criterion", "criterion collection"],
            &["Alien", "Amélie"],
        ),
        ("tag", "contains", &["criterion"], &["Alien", "Amélie"]),
        ("tag", "startswith", &["date"], &["Alien"]),
        ("tag", "endswith", &["COLLECTION"], &["Amélie"]),
        ("tag", "is", &["night"], &[]),
        // Not one of the labels may be it, and none of several values.
        ("tag", "isnot", &["Date Night"], &["Amélie", "Zero"]),
        ("tag", "doesnotcontain", &["criterion"], &["Zero"]),
        (
            "tag",
            "isnot",
            &["Date Night", "criterion collection"],
            &["Zero"],
        ),
        ("genre", "is", &["science fiction"], &["Alien"]),
        ("genre", "isnot", &["Comedy"], &["Alien", "Zero"]),
        ("country", "is", &["france", "usa"], &["Alien", "Amélie"]),
        ("country", "startswith", &["united"], &["Alien"]),
        ("title", "is", &["AMÉLIE"], &["Amélie"]),
        ("title", "startswith", &["a"], &["Alien", "Amélie"]),
        ("title", "endswith", &["o"], &["Zero"]),
        ("title", "isnot", &["zero"], &["Alien", "Amélie"]),
        ("path", "startswith", &["Classics/"], &["Alien", "Amélie"]),
        ("path", "startswith", &["/classics\\alien"], &["Alien"]),
        ("path", "contains", &["/Classics/"], &["Alien", "Amélie"]),
        ("path", "contains", &["(1979)\\"], &["Alien"]),
        ("path", "is", &["world/amélie.mkv"], &["Amélie"]),
        ("path", "endswith", &["alien.MKV"], &["Alien"]),
        ("path", "doesnotcontain", &["World"], &["Alien", "Zero"]),
    ] {
        assert_eq!(
            picked(&rule(field, operator, values)),
            want,
            "{field} {operator} {values:?}"
        );
    }
    assert_eq!(picked(""), all, "no rules leave nothing out");
}

#[test]
fn number_and_date_rules_compare_values() {
    for (field, operator, values, want) in [
        (
            "year",
            "is",
            &["1979", "2001"][..],
            &["Alien", "Amélie"][..],
        ),
        ("year", "isnot", &["1979", "2001"], &["Zero"]),
        ("year", "greaterthan", &["1979"], &["Amélie"]),
        ("year", "lessthan", &["2001"], &["Alien", "Zero"]),
        ("year", "is", &["0"], &["Zero"]),
        // A film that was stopped halfway is not watched.
        ("playcount", "is", &["0"], &["Amélie", "Zero"]),
        ("playcount", "isnot", &["0"], &["Alien"]),
        ("playcount", "greaterthan", &["0"], &["Alien"]),
        ("playcount", "lessthan", &["1"], &["Amélie", "Zero"]),
        ("dateadded", "is", &["2026-12-01"], &["Amélie"]),
        ("dateadded", "isnot", &["2026-12-01"], &["Alien", "Zero"]),
        ("dateadded", "greaterthan", &["2026-12-01"], &["Alien"]),
        ("dateadded", "lessthan", &["2026-12-01"], &["Zero"]),
        ("dateadded", "is", &["2026-12-30T23:30:00-02:00"], &[]),
        ("dateadded", "inthelast", &["1"], &["Alien"]),
        ("dateadded", "inthelast", &["30 days"], &["Alien", "Amélie"]),
        ("dateadded", "inthelast", &["29 Days"], &["Alien"]),
        ("dateadded", "inthelast", &["4 weeks"], &["Alien"]),
        ("dateadded", "inthelast", &["1 month"], &["Alien", "Amélie"]),
        ("dateadded", "inthelast", &["2 years"], &["Alien", "Amélie"]),
        (
            "dateadded",
            "inthelast",
            &["3years"],
            &["Alien", "Amélie", "Zero"],
        ),
        (
            "dateadded",
            "inthelast",
            &["4000000000 days"],
            &["Alien", "Amélie", "Zero"],
        ),
        ("dateadded", "notinthelast", &["30 days"], &["Zero"]),
        (
            "dateadded",
            "notinthelast",
            &["1 day", "30 days"],
            &["Zero"],
        ),
    ] {
        assert_eq!(
            picked(&rule(field, operator, values)),
            want,
            "{field} {operator} {values:?}"
        );
    }
}

#[test]
fn rules_combine_and_a_type_never_mixes() {
    let rules = rule("year", "greaterthan", &["1990"]) + &rule("tag", "is", &["Criterion"]);
    assert!(picked(&rules).is_empty(), "every rule by default");
    assert!(picked(&format!("<match>all</match>{rules}")).is_empty());
    assert_eq!(
        picked(&format!("<match>one</match>{rules}")),
        ["Alien", "Amélie"]
    );
    assert_eq!(picked("<match>one</match>").len(), 3);

    let mut titles = shelf_films();
    titles[0].card.kind = MediaKind::Series;
    titles[1].card.kind = MediaKind::Anime;
    let of = |kind: &str| {
        let playlist = parse(&xsp(kind, "")).unwrap();
        words(&names(&playlist.select("x", titles.clone(), &now())))
    };
    assert_eq!(of("tvshows"), ["Alien", "Amélie"]);
    assert_eq!(of("movies"), ["Zero"]);
}

#[test]
fn a_shelf_has_its_own_order_and_is_cut_in_it() {
    let mut titles = shelf_films();
    titles[2].sort_title = Some("Aaa".into());
    let listed = |body: &str| {
        let playlist = parse(&xsp("movies", body)).unwrap();
        words(&names(&playlist.select("x", titles.clone(), &now())))
    };
    let by = |order: &str, direction: &str| {
        listed(&format!("<order direction=\"{direction}\">{order}</order>"))
    };
    for (order, up) in [
        ("title", ["Zero", "Alien", "Amélie"]),
        ("sorttitle", ["Zero", "Alien", "Amélie"]),
        ("Year", ["Zero", "Alien", "Amélie"]),
        ("dateadded", ["Zero", "Amélie", "Alien"]),
        ("rating", ["Zero", "Amélie", "Alien"]),
    ] {
        // Zero has no rating of its own.
        titles_are(by(order, "ascending"), up, order);
        let mut down = up;
        down.reverse();
        titles_are(by(order, "descending"), down, order);
    }
    // Ties are alphabetical both ways.
    titles_are(
        by("playcount", ""),
        ["Zero", "Amélie", "Alien"],
        "playcount",
    );
    titles_are(
        by("playcount", "descending"),
        ["Alien", "Zero", "Amélie"],
        "playcount",
    );
    titles_are(listed(""), ["Alien", "Amélie", "Zero"], "newest first");
    let newest = "<limit>1</limit><order direction=\"descending\">dateadded</order>";
    assert_eq!(listed(newest), ["Alien"]);
}

fn titles_are(found: Vec<String>, want: [&str; 3], what: &str) {
    assert_eq!(found, want, "{what}");
}

#[test]
fn a_random_order_lasts_a_day_and_is_the_viewers_own() {
    let titles: Vec<_> = (0..40)
        .map(|n| film(&format!("Film {n:02}"), 2000, "2026-01-01"))
        .collect();
    let playlist = parse(&xsp("movies", "<order>random</order>")).unwrap();
    let order = |id: &str, titles: &[BrowseEntry], now: &Now| {
        words(&names(&playlist.select(id, titles.to_vec(), now)))
    };
    let first = order("a", &titles, &now());
    assert_eq!(first, order("a", &titles, &now()));
    let mut reversed = titles.clone();
    reversed.reverse();
    assert_eq!(first, order("a", &reversed, &now()));
    let sorted = {
        let mut sorted = first.clone();
        sorted.sort();
        sorted
    };
    assert_ne!(first, sorted);
    assert_eq!(sorted.len(), 40);
    let other = Now {
        viewer: "profile:kid".into(),
        ..now()
    };
    let tomorrow = Now {
        today: day("2027-01-01"),
        ..now()
    };
    assert_ne!(first, order("b", &titles, &now()));
    assert_ne!(first, order("a", &titles, &other));
    assert_ne!(first, order("a", &titles, &tomorrow));
    // One title less moves no other.
    let gone = first[7].clone();
    let rest: Vec<_> = titles
        .iter()
        .filter(|t| t.card.title != gone)
        .cloned()
        .collect();
    let mut want = first.clone();
    want.remove(7);
    assert_eq!(order("a", &rest, &now()), want);
}

#[test]
fn ids_come_from_file_names_and_never_clash() {
    let names = words(&[
        "Date Night.xsp",
        "date_night.xsp",
        "Kids & Co..xsp",
        "映画.xsp",
        "音楽.xsp",
        "az.xsp",
    ]);
    let found = ids(&names);
    assert_eq!(found[0], "date-night");
    assert!(found[1].starts_with("date-night-"), "{}", found[1]);
    assert_eq!(found[2], "kids-co");
    assert_eq!(found[3], "playlist");
    assert!(found[4].starts_with("playlist-"));
    assert_eq!(found[5], "az");
    assert_eq!(found, ids(&names));
    let distinct: HashSet<_> = found.iter().collect();
    assert_eq!(distinct.len(), names.len());
    let safe = |id: &String| {
        id.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    assert!(found.iter().all(safe), "{found:?}");
}

struct Folder {
    dir: TempDir,
    playlists: Playlists,
}

impl Folder {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join(FOLDER)).unwrap();
        Self {
            dir,
            playlists: Playlists::default(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(FOLDER).join(name)
    }

    fn write(&self, name: &str, text: impl AsRef<[u8]>) {
        fs::write(self.path(name), text).unwrap();
    }

    fn read(&self) -> Vec<Shelf> {
        self.playlists.read(&self.dir.path().join(FOLDER))
    }

    fn labels(&self) -> Vec<String> {
        self.read()
            .iter()
            .map(|shelf| shelf.playlist.label.clone())
            .collect()
    }
}

fn named(name: &str) -> String {
    xsp("movies", &format!("<name>{name}</name>"))
}

#[test]
fn edits_to_the_folder_count_at_once_and_nothing_is_read_twice() {
    let folder = Folder::new();
    assert!(folder.read().is_empty());
    let missing = Playlists::default();
    assert!(missing.read(&folder.path("nowhere")).is_empty());
    assert!(missing.0.lock().unwrap().problem.is_none());

    folder.write("b.xsp", named("Bbb"));
    folder.write("A.XSP", named("Aaa"));
    folder.write("c.xsp", "<smartplaylist");
    folder.write("notes.txt", named("Notes"));
    folder.write("._b.xsp", named("Litter"));
    let first = folder.read();
    assert_eq!(
        folder.labels(),
        ["Aaa", "Bbb"],
        "in the order of the file names"
    );
    assert_eq!(first[0].id, "a");
    let again = folder.read();
    assert!(Arc::ptr_eq(&first[1].playlist, &again[1].playlist));

    // Of the same length, so only the time tells.
    std::thread::sleep(std::time::Duration::from_millis(20));
    folder.write("b.xsp", named("New"));
    folder.write("c.xsp", named("Mended"));
    assert_eq!(folder.labels(), ["Aaa", "New", "Mended"]);
    assert!(Arc::ptr_eq(&first[0].playlist, &folder.read()[0].playlist));
    fs::remove_file(folder.path("b.xsp")).unwrap();
    folder.write("c.xsp", xsp("songs", ""));
    assert_eq!(folder.labels(), ["Aaa"]);
    assert_eq!(folder.playlists.0.lock().unwrap().files.len(), 2);
    fs::remove_dir_all(folder.dir.path().join(FOLDER)).unwrap();
    assert!(folder.read().is_empty());
}

#[test]
fn only_small_regular_files_are_read_and_not_too_many() {
    let folder = Folder::new();
    fs::create_dir(folder.path("folder.xsp")).unwrap();
    let padding = |bytes: usize| {
        let text = named("Big");
        format!("{text}{}", " ".repeat(bytes - text.len()))
    };
    folder.write("big.xsp", padding(MAX_BYTES as usize + 1));
    folder.write("full.xsp", padding(MAX_BYTES as usize));
    assert_eq!(folder.labels(), ["Big"]);
    assert_eq!(folder.read()[0].id, "full");

    let crowded = Folder::new();
    for n in 0..MAX_FILES + 3 {
        crowded.write(&format!("{n:03}.xsp"), named(&format!("{n:03}")));
    }
    let labels = crowded.labels();
    assert_eq!(labels.len(), MAX_FILES);
    assert_eq!(labels.last().unwrap(), "063");
}

#[cfg(unix)]
#[test]
fn links_are_not_followed() {
    use std::os::unix::fs::symlink;
    let folder = Folder::new();
    let outside = folder.dir.path().join("secret.xsp");
    fs::write(&outside, named("Secret")).unwrap();
    symlink(&outside, folder.path("out.xsp")).unwrap();
    folder.write("in.xsp", named("In"));
    symlink(folder.path("in.xsp"), folder.path("link.xsp")).unwrap();
    assert_eq!(folder.labels(), ["In"]);
    // Nor by a file that becomes a link after it was looked at.
    assert!(read_file(&folder.path("out.xsp")).is_err());

    let linked = folder.dir.path().join("linked");
    symlink(folder.dir.path().join(FOLDER), &linked).unwrap();
    assert!(Playlists::default().read(&linked).is_empty());
}

/* ---------- On a Brain ---------- */

struct Cinema {
    _root: TempDir,
    base: String,
    state: Arc<BrainState>,
    dir: PathBuf,
}

impl Drop for Cinema {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Cinema {
    async fn open(
        libraries: &[(&str, LocalLibraryKind)],
        files: Vec<velvet_db::local::LocalFileUpdate>,
    ) -> Self {
        let root = library_scratch();
        let configs: Vec<LocalLibraryConfig> = libraries
            .iter()
            .map(|(id, kind)| LocalLibraryConfig {
                own_tab: *id == "tab",
                ..make_local_cfg(root.path(), id, *kind)
            })
            .collect();
        let online: Vec<_> = configs.iter().map(online_lib).collect();
        let (base, state, dir) = test_server(configs, SecretConfig::default()).await;
        state
            .db
            .apply_local_scan(&online, &files, &[])
            .await
            .unwrap();
        Self {
            _root: root,
            base,
            state,
            dir,
        }
    }

    fn shelf(&self, name: &str, kind: &str, body: &str) {
        let folder = self.dir.join(FOLDER);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join(format!("{name}.xsp")), xsp(kind, body)).unwrap();
    }

    async fn library(&self) -> Value {
        get_json(&self.base, "discovery").await["library"].clone()
    }

    async fn titles(&self, feed: &str) -> Vec<String> {
        titles(&self.base, feed).await
    }

    async fn summary(&self, profile: &Profile) -> LibraryDiscoverySummary {
        let summary = discovery_summary(&self.state, profile);
        let found = velvet_db::viewer::scope(profile.id.clone(), summary).await;
        found.unwrap()
    }

    async fn page(&self, profile: &Profile, feed: &str) -> velvet_proto::FeedPageResponse {
        let filter = LibraryFilter::default();
        let page = fetch_library_feed_page(&self.state, feed, 1, None, None, &filter);
        velvet_db::viewer::scope(profile.id.clone(), page)
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn a_library_without_playlists_says_nothing_about_shelves() {
    let file = local_file("a", "films", "movie", "Alien", None, Some(1), 100);
    let cinema = Cinema::open(
        &[("films", LocalLibraryKind::Movies)],
        vec![update(file, &[])],
    )
    .await;
    let before = cinema.library().await;
    assert!(before.get("shelves").is_none(), "{before}");
    fs::create_dir(cinema.dir.join(FOLDER)).unwrap();
    assert_eq!(cinema.library().await, before);
    cinema.shelf("broken", "movies", "<rule/>");
    cinema.shelf("empty", "tvshows", "");
    assert_eq!(cinema.library().await, before);
}

#[tokio::test]
async fn shelves_are_feeds_with_an_order_a_limit_and_pages() {
    let files = (1..=40)
        .map(|n| {
            let id = format!("f{n:02}");
            let mut file = local_file(&id, "films", "movie", &id, Some(1980 + n), Some(n), 100 * n);
            file.nfo.tags = words(if n % 2 == 0 { &["Even"] } else { &["Odd"] });
            file.nfo.countries = words(if n <= 3 { &["France"] } else { &["USA"] });
            file.rel_path = format!("Secret Folder/{id}.mkv");
            update(file, &[])
        })
        .collect();
    let cinema = Cinema::open(&[("films", LocalLibraryKind::Movies)], files).await;
    let oldest = "<order direction=\"ascending\">year</order>";
    cinema.shelf("2 French", "movies", &rule("country", "is", &["france"]));
    cinema.shelf(
        "1 Best",
        "movies",
        &format!("<name>The best</name><limit>35</limit>{oldest}"),
    );
    cinema.shelf("3 Shows", "tvshows", "");
    let library = cinema.library().await;
    assert_eq!(
        library["shelves"],
        json!([
            { "id": "1-best", "label": "The best", "feed": "library:shelf:1-best" },
            { "id": "2-french", "label": "2 French", "feed": "library:shelf:2-french" },
        ]),
        "a shelf without titles is left out"
    );

    let page = get_json(&cinema.base, "feed/library:shelf:1-best").await;
    assert_eq!(page["title"], "The best");
    assert_eq!(page["section"], "shelf");
    assert_eq!(page["total_results"], 35);
    assert_eq!(page["has_more"], true);
    assert_eq!(page["items"].as_array().unwrap().len(), 30);
    assert_eq!(page["items"][0]["title"], "f01");
    assert!(!page.to_string().contains("Secret Folder"));
    let last = get_json(&cinema.base, "feed/library:shelf:1-best?page=2").await;
    assert_eq!(last["items"].as_array().unwrap().len(), 5);
    assert_eq!(
        (&last["has_more"], &last["total_results"]),
        (&json!(false), &json!(35))
    );
    let other = get_json(&cinema.base, "feed/library:movies").await;
    assert!(other.get("total_results").is_none());

    // Another order of the same 35 titles, and a filter on top of them.
    let newest = cinema.titles("shelf:1-best:recent?page_size=2").await;
    assert_eq!(newest, ["f35", "f34"]);
    assert_eq!(
        cinema.titles("shelf:1-best?sort=recent&page_size=2").await,
        newest
    );
    assert_eq!(cinema.titles("shelf:1-best:az?page_size=1").await, ["f01"]);
    let even = get_json(
        &cinema.base,
        "feed/library:shelf:1-best?tag=even&page_size=100",
    )
    .await;
    assert_eq!(even["total_results"], 17);
    assert_eq!(cinema.titles("movies?page_size=0").await.len(), 1);
    assert_eq!(cinema.titles("movies?page_size=4000").await.len(), 40);
    let facets = get_json(&cinema.base, "library/facets?section=shelf:2-french").await;
    assert_eq!(facets["section"], "shelf:2-french");
    assert_eq!(facets["tags"], json!(["Even", "Odd"]));

    // Pages of a random order fit together.
    cinema.shelf("4 Any", "movies", "<limit>33</limit><order>random</order>");
    let mut seen = Vec::new();
    for page in 1..=5 {
        seen.extend(
            cinema
                .titles(&format!("shelf:4-any?page_size=7&page={page}"))
                .await,
        );
    }
    assert_eq!(seen.len(), 33);
    assert_eq!(seen.iter().collect::<HashSet<_>>().len(), 33);

    // The next request has an edit already.
    cinema.shelf("2 French", "movies", &rule("year", "is", &["2020"]));
    assert_eq!(cinema.titles("shelf:2-french").await, ["f40"]);
    fs::remove_file(cinema.dir.join(FOLDER).join("2 French.xsp")).unwrap();
    let answer = |feed: &'static str| {
        let url = format!("{}/api/v1/feed/{feed}", cinema.base);
        async move { reqwest::get(url).await.unwrap() }
    };
    let gone = answer("library:shelf:2-french").await;
    assert_eq!(gone.status(), 200);
    assert_eq!(gone.headers()["cache-control"], "private, no-store");
    let gone: Value = gone.json().await.unwrap();
    assert_eq!(gone["items"], json!([]));
    assert_eq!(gone["title"], "Library");
    for feed in ["library:shelf:", "library:shelf", "library:shelf:a:b"] {
        let url = format!("{}/api/v1/feed/{feed}", cinema.base);
        assert_eq!(reqwest::get(url).await.unwrap().status(), 400, "{feed}");
    }
}

/// Shelves pick from every film and show, wherever else they are shown, but not
/// from home videos or folders of loose files.
#[tokio::test]
async fn shelves_reach_into_tabs_and_leave_videos_out() {
    let film = |id: &str, library: &str, tmdb: Option<i64>, tag: &str, path: &str| {
        let mut file = labelled(
            local_file(id, library, "movie", id, None, tmdb, 100),
            &[tag],
            &[],
        );
        file.rel_path = path.into();
        update(file, &[])
    };
    let loose = |id: &str| {
        let mut file = local_file(id, "shows", "series", id, None, None, 50);
        file.rel_path = format!("Clips/{id}.mkv");
        update(file, &[])
    };
    let mut video = film("clip", "videos", None, "Mine", "Kids/clip.mkv");
    video.file.media_kind = velvet_db::local::VIDEO_KIND.into();
    let show = local_file("show", "shows", "series", "Show", None, Some(9), 100);
    let files = vec![
        film("common", "films", Some(1), "Mine", "Kids/Common.mkv"),
        film("common-copy", "tab", Some(1), "Yours", "More/Common.mkv"),
        film("apart", "tab", Some(2), "Mine", "Kids/Apart.mkv"),
        video,
        update(show, &[(1, 1)]),
        loose("one"),
        loose("two"),
    ];
    let cinema = Cinema::open(
        &[
            ("films", LocalLibraryKind::Movies),
            ("tab", LocalLibraryKind::Movies),
            ("videos", LocalLibraryKind::Videos),
            ("shows", LocalLibraryKind::Series),
        ],
        files,
    )
    .await;
    cinema.shelf("mine", "movies", &rule("tag", "is", &["mine"]));
    cinema.shelf("yours", "movies", &rule("tag", "is", &["yours"]));
    cinema.shelf("kids", "movies", &rule("path", "startswith", &["kids/"]));
    cinema.shelf("more", "movies", &rule("path", "startswith", &["more"]));
    cinema.shelf("shows", "tvshows", "");
    let count = async |feed: &str| cinema.titles(feed).await.len();
    assert_eq!(count("movies").await, 1);
    assert_eq!(count("custom:tab").await, 2);
    assert_eq!(count("collections").await, 1);
    assert_eq!(cinema.titles("tv:az").await, ["Clips", "Show"]);

    let apart_first = cinema.titles("shelf:mine:az").await;
    assert_eq!(apart_first.len(), 2, "{apart_first:?}");
    assert_eq!(apart_first[0], "apart");
    // One film, with the tags and the paths of both copies.
    assert_eq!(count("shelf:yours").await, 1);
    assert_eq!(count("shelf:more").await, 1);
    assert_eq!(count("shelf:kids").await, 2);
    assert_eq!(cinema.titles("shelf:shows").await, ["Show"]);
}

/// Neither a shelf nor its name tells a viewer about anything they may not see.
#[tokio::test]
async fn shelves_hide_what_the_viewer_may_not_see() {
    let film = |id: &str, library: &str, tmdb: i64, cert: Option<&str>, tags: &[&str]| {
        let mut file = local_file(id, library, "movie", id, None, Some(tmdb), tmdb);
        file.certification = cert.map(Into::into);
        update(labelled(file, tags, &[]), &[])
    };
    let files = vec![
        film("cartoon", "films", 1, Some("G"), &["Shared"]),
        film("gore", "films", 2, Some("R"), &["Shared", "Night"]),
        film("unrated", "films", 3, None, &["Shared", "Night"]),
        film("elsewhere", "adults", 4, Some("G"), &["Shared", "Night"]),
        // The copy in the other library has a tag of its own.
        film("both", "films", 5, Some("PG"), &[]),
        film("both-adults", "adults", 5, Some("PG"), &["Night"]),
    ];
    let cinema = Cinema::open(
        &[
            ("films", LocalLibraryKind::Movies),
            ("adults", LocalLibraryKind::Movies),
        ],
        files,
    )
    .await;
    let named = |name: &str, rules: &str| format!("<name>{name}</name>{rules}");
    let shared = rule("tag", "is", &["Shared"]);
    cinema.shelf("shared", "movies", &named("Together", &shared));
    let night = rule("tag", "is", &["Night"]);
    cinema.shelf("night", "movies", &named("After dark", &night));
    // The newest film is blocked, and must not use up the limit.
    let one = "<limit>1</limit><order direction=\"descending\">dateadded</order>";
    cinema.shelf("newest", "movies", &named("Newest", &(shared + one)));
    let not = rule("tag", "isnot", &["Night"]);
    cinema.shelf("tame", "movies", &named("Tame", &not));

    let mut kid = Profile::everyone();
    kid.id = "profile:kid".into();
    kid.max_maturity = Some(MaturityCeiling::Pg);
    kid.unrated_policy = UnratedPolicy::Block;
    kid.source_policy.allowed_local_libraries = Some(vec!["films".into()]);
    save_profile(&cinema.state, &kid).await;
    let parent = Profile::everyone();

    let labels = async |profile: &Profile| -> Vec<String> {
        let summary = cinema.summary(profile).await;
        summary.shelves.into_iter().map(|s| s.label).collect()
    };
    assert_eq!(
        labels(&parent).await,
        ["Newest", "After dark", "Together", "Tame"]
    );
    assert_eq!(labels(&kid).await, ["Newest", "Together", "Tame"]);

    let seen = async |profile: &Profile, id: &str| -> Vec<String> {
        let page = cinema
            .page(profile, &format!("library:shelf:{id}:az"))
            .await;
        assert_eq!(page.total_results, Some(page.items.len() as u32));
        page.items.into_iter().map(|item| item.title).collect()
    };
    assert_eq!(seen(&parent, "shared").await.len(), 4);
    assert_eq!(seen(&parent, "night").await.len(), 4);
    assert_eq!(seen(&parent, "newest").await, ["elsewhere"]);
    assert_eq!(seen(&kid, "shared").await, ["cartoon"]);
    assert_eq!(seen(&kid, "newest").await, ["cartoon"]);
    assert_eq!(seen(&kid, "tame").await, ["both", "cartoon"]);

    // A shelf that is there for others answers like one that isn't there at all.
    let hidden = cinema.page(&kid, "library:shelf:night").await;
    let mut unknown = cinema.page(&kid, "library:shelf:nothing").await;
    unknown.feed.clone_from(&hidden.feed);
    let wire = |page| serde_json::to_value::<velvet_proto::FeedPageResponse>(page).unwrap();
    let hidden = wire(hidden);
    assert!(!hidden.to_string().contains("dark"), "{hidden}");
    assert_eq!(hidden, wire(unknown));
}

/// `playcount` is the viewer's own, and a show counts once all of it is watched.
#[tokio::test]
async fn play_counts_follow_each_viewer() {
    let film = |n: i64| {
        let id = format!("film {n}");
        let file = local_file(&id, "mixed", "movie", &id, None, Some(n), 100 - n);
        update(file, &[])
    };
    let episode = |show: i64, e: i64| {
        let title = format!("show {show}");
        let id = format!("{title} {e}");
        let file = local_file(&id, "mixed", "series", &title, None, Some(show), 100 - show);
        update(file, &[(1, e)])
    };
    let files = vec![
        film(1),
        film(2),
        episode(11, 1),
        episode(11, 2),
        episode(12, 1),
        episode(12, 2),
    ];
    let cinema = Cinema::open(&[("mixed", LocalLibraryKind::Mixed)], files).await;
    for (kind, name) in [("movies", "films"), ("tvshows", "shows")] {
        let fresh = rule("playcount", "is", &["0"]);
        cinema.shelf(&format!("new {name}"), kind, &fresh);
        let seen = rule("playcount", "greaterthan", &["0"]);
        cinema.shelf(&format!("seen {name}"), kind, &seen);
    }
    let parent = Profile::everyone();
    let mut kid = Profile::everyone();
    kid.id = "profile:kid".into();
    save_profile(&cinema.state, &kid).await;
    let rows = vec![
        play("movie:1", None, 100.),
        play("movie:2", None, 40.),
        play("series:11", Some((1, 1)), 100.),
        play("series:11", Some((1, 2)), 100.),
        play("series:12", Some((1, 1)), 100.),
    ];
    velvet_db::viewer::scope(parent.id.clone(), async {
        cinema.state.db.upsert_watch_progress_batch(&rows).await
    })
    .await
    .unwrap();

    let seen = async |profile: &Profile, id: &str| -> Vec<String> {
        let page = cinema
            .page(profile, &format!("library:shelf:{id}:az"))
            .await;
        page.items.into_iter().map(|item| item.title).collect()
    };
    assert_eq!(seen(&parent, "new-films").await, ["film 2"]);
    assert_eq!(seen(&parent, "seen-films").await, ["film 1"]);
    assert_eq!(seen(&parent, "new-shows").await, ["show 12"]);
    assert_eq!(seen(&parent, "seen-shows").await, ["show 11"]);
    assert_eq!(cinema.summary(&parent).await.shelves.len(), 4);

    assert_eq!(seen(&kid, "new-films").await, ["film 1", "film 2"]);
    assert_eq!(seen(&kid, "new-shows").await, ["show 11", "show 12"]);
    let shelves = cinema.summary(&kid).await.shelves;
    let ids: Vec<_> = shelves.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, ["new-films", "new-shows"], "nothing was watched yet");
}

/// A WebDAV server says where its files are. The others don't, so a title of theirs
/// is at no path.
#[tokio::test]
async fn titles_of_media_servers_are_on_shelves_too() {
    let (base, state, dir) = test_server(vec![], SecretConfig::default()).await;
    let cinema = Cinema {
        _root: tempfile::tempdir().unwrap(),
        base,
        state,
        dir,
    };
    let server = |kind: AdapterKind| AdapterSecret {
        kind,
        url: format!("https://{}.invalid", kind.as_str()),
        enabled: true,
        ..Default::default()
    };
    let servers = [
        ("nas", server(AdapterKind::Webdav), "Kids/Bambi.mkv", 1),
        ("jf", server(AdapterKind::Jellyfin), "kids", 2),
    ];
    let configs = servers
        .iter()
        .map(|(id, s, ..)| ((*id).to_owned(), s.clone()));
    cinema.state.adapters.replace_configs(&configs.collect());
    for (id, config, upstream, tmdb) in servers {
        let scope = AdapterScope {
            adapter_id: id.into(),
            kind: config.kind.as_str().into(),
            scope_key: crate::adapters::compute_scope_key(&config),
            ..jellyfin_scope()
        };
        let uid = format!("adp:{id}:0");
        let item = AdapterItem {
            item_uid: uid.clone(),
            adapter_id: id.into(),
            upstream_id: upstream.into(),
            title: format!("On {id}"),
            tmdb_id: Some(tmdb),
            ..jellyfin_item()
        };
        let items = [AdapterItemUpdate {
            item,
            units: vec![],
            variants: vec![],
        }];
        cinema
            .state
            .db
            .publish_adapter_sync(&scope, &items, &[uid].into(), &HashSet::new(), true)
            .await
            .unwrap();
    }
    cinema.shelf("all", "movies", &rule("genre", "is", &["sci-fi"]));
    cinema.shelf("kids", "movies", &rule("path", "contains", &["kids"]));
    cinema.shelf("rest", "movies", &rule("path", "doesnotcontain", &["kids"]));
    assert_eq!(cinema.titles("shelf:all:az").await, ["On jf", "On nas"]);
    assert_eq!(cinema.titles("shelf:kids").await, ["On nas"]);
    assert_eq!(cinema.titles("shelf:rest").await, ["On jf"]);
}
