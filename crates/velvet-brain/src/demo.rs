use std::path::Path;

use anyhow::Result;
use velvet_artwork::{DemoArtworkSet, write_demo_artwork_set};
use velvet_db::VelvetDb;
use velvet_proto::{AdaptivePalette, CardStyle, ExternalIds, HomeRail, MediaItem, MediaKind};

struct DemoSeed {
    id: &'static str,
    tmdb: u64,
    kind: MediaKind,
    title: &'static str,
    year: u16,
    overview: &'static str,
    rating: f32,
    runtime: Option<u16>,
    genres: &'static [&'static str],
    hue: f32,
}

const DEMO_LIBRARY: &[DemoSeed] = &[
    DemoSeed {
        id: "movie:693134",
        tmdb: 693134,
        kind: MediaKind::Movie,
        title: "Dune: Part Two",
        year: 2024,
        overview: "Paul Atreides unites with the Fremen and walks toward a war that will decide the future of Arrakis.",
        rating: 8.2,
        runtime: Some(166),
        genres: &["Sci-Fi", "Adventure"],
        hue: 34.0,
    },
    DemoSeed {
        id: "movie:414906",
        tmdb: 414906,
        kind: MediaKind::Movie,
        title: "The Batman",
        year: 2022,
        overview: "Batman follows the Riddler's trail through Gotham's corruption in a rain-soaked noir investigation.",
        rating: 7.7,
        runtime: Some(176),
        genres: &["Crime", "Mystery"],
        hue: 356.0,
    },
    DemoSeed {
        id: "movie:945961",
        tmdb: 945961,
        kind: MediaKind::Movie,
        title: "Alien: Romulus",
        year: 2024,
        overview: "Young scavengers board a derelict station and wake the deadliest organism in deep space.",
        rating: 7.2,
        runtime: Some(119),
        genres: &["Horror", "Sci-Fi"],
        hue: 166.0,
    },
    DemoSeed {
        id: "series:83867",
        tmdb: 83867,
        kind: MediaKind::Series,
        title: "Andor",
        year: 2022,
        overview: "Cassian Andor's radicalization becomes a ground-level story of rebellion, sacrifice, and escape.",
        rating: 8.5,
        runtime: None,
        genres: &["Sci-Fi", "Drama"],
        hue: 214.0,
    },
    DemoSeed {
        id: "series:95396",
        tmdb: 95396,
        kind: MediaKind::Series,
        title: "Severance",
        year: 2022,
        overview: "Office workers split work and memory into separate lives, then begin pulling at the seams.",
        rating: 8.4,
        runtime: None,
        genres: &["Drama", "Mystery"],
        hue: 188.0,
    },
    DemoSeed {
        id: "series:100088",
        tmdb: 100088,
        kind: MediaKind::Series,
        title: "The Last of Us",
        year: 2023,
        overview: "A hardened survivor escorts a teenager across a brutal post-pandemic America.",
        rating: 8.6,
        runtime: None,
        genres: &["Drama", "Action"],
        hue: 96.0,
    },
    DemoSeed {
        id: "anime:209867",
        tmdb: 209867,
        kind: MediaKind::Anime,
        title: "Frieren: Beyond Journey's End",
        year: 2023,
        overview: "An elven mage outlives her heroic party and retraces their journey through a quieter, bittersweet world.",
        rating: 8.9,
        runtime: None,
        genres: &["Anime", "Fantasy"],
        hue: 262.0,
    },
    DemoSeed {
        id: "anime:207784",
        tmdb: 207784,
        kind: MediaKind::Anime,
        title: "Delicious in Dungeon",
        year: 2024,
        overview: "A dungeon rescue party survives by cooking the monsters they were supposed to fear.",
        rating: 8.2,
        runtime: None,
        genres: &["Anime", "Fantasy", "Comedy"],
        hue: 48.0,
    },
    DemoSeed {
        id: "anime:1712",
        tmdb: 1712,
        kind: MediaKind::Anime,
        title: "Cowboy Bebop",
        year: 1998,
        overview: "Bounty hunters drift through the solar system with jazz, regret, and unfinished business in tow.",
        rating: 8.7,
        runtime: None,
        genres: &["Anime", "Noir", "Sci-Fi"],
        hue: 232.0,
    },
];

pub async fn install_demo_catalog(db: &VelvetDb, data_dir: &Path) -> Result<()> {
    let mut handles = Vec::new();
    for seed in DEMO_LIBRARY {
        let dir = data_dir.to_path_buf();
        handles.push(tokio::task::spawn_blocking(move || {
            write_demo_artwork_set(&dir, seed.id, seed.hue)
        }));
    }
    let mut artwork = Vec::new();
    for handle in handles {
        artwork.push(handle.await??);
    }

    let mut movies = Vec::new();
    let mut series = Vec::new();
    let mut anime = Vec::new();
    for (index, seed) in DEMO_LIBRARY.iter().enumerate() {
        let item = demo_item(seed, &artwork[index]);
        match seed.kind {
            MediaKind::Movie => movies.push(item),
            MediaKind::Series => series.push(item),
            MediaKind::Anime => anime.push(item),
        }
    }

    db.upsert_home_rail(
        &HomeRail {
            id: "demo-movies".into(),
            section: "movies".into(),
            title: "Movies".into(),
            card_style: CardStyle::Poster,
            items: movies,
        },
        0,
    )
    .await?;
    db.upsert_home_rail(
        &HomeRail {
            id: "demo-tv".into(),
            section: "tv".into(),
            title: "TV Shows".into(),
            card_style: CardStyle::Poster,
            items: series,
        },
        1,
    )
    .await?;
    db.upsert_home_rail(
        &HomeRail {
            id: "demo-anime".into(),
            section: "anime".into(),
            title: "Anime".into(),
            card_style: CardStyle::Poster,
            items: anime,
        },
        2,
    )
    .await?;
    Ok(())
}

fn demo_item(seed: &DemoSeed, artwork: &DemoArtworkSet) -> MediaItem {
    let paths = artwork.paths();
    MediaItem {
        id: seed.id.into(),
        ids: ExternalIds {
            tmdb: Some(seed.tmdb),
            imdb: None,
            trakt: None,
        },
        kind: seed.kind,
        title: seed.title.into(),
        year: Some(seed.year),
        premiered: Some(format!("{}-01-01", seed.year)),
        overview: seed.overview.into(),
        rating: Some(seed.rating),
        rating_source: None,
        mdblist_score: Some((seed.rating * 10.0) as u8),
        runtime_mins: seed.runtime,
        certification: Some("PG-13".into()),
        director: None,
        genres: seed.genres.iter().map(|genre| (*genre).into()).collect(),
        poster_path: Some(paths.poster_path),
        landscape_path: Some(paths.landscape_path),
        backdrop_path: Some(paths.backdrop_path),
        clearlogo_path: Some(paths.clearlogo_path),
        trailer_youtube_key: None,
        original_language: Some(
            if seed.kind == MediaKind::Anime {
                "ja"
            } else {
                "en"
            }
            .into(),
        ),
        palette: palette_for_hue(seed.hue),
        progress: None,
        up_next: None,
        work_id: None,
        airing: None,
        poster_has_title: true,
        backdrop_is_composed: false,
        connections: Vec::new(),
        run: None,
        print_ready: None,
        owned: None,
        ended: None,
        saved: false,
        watched: false,
    }
}

fn palette_for_hue(hue: f32) -> AdaptivePalette {
    let hue = hue.rem_euclid(360.0);
    if (20.0..90.0).contains(&hue) {
        AdaptivePalette {
            focus_rgb: [232, 155, 79],
            ambient_rgb: [47, 26, 18],
            on_focus_rgb: [6, 5, 12],
        }
    } else if (160.0..230.0).contains(&hue) {
        AdaptivePalette {
            focus_rgb: [73, 190, 180],
            ambient_rgb: [15, 42, 43],
            on_focus_rgb: [6, 5, 12],
        }
    } else {
        AdaptivePalette::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[tokio::test]
    async fn demo_catalog_installs_three_populated_rails() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("velvet-demo-test-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = VelvetDb::open(dir.join("velvet.db")).await.unwrap();
        install_demo_catalog(&db, &dir).await.unwrap();
        let snapshot = db.build_home_snapshot("test").await.unwrap();
        let movies = snapshot
            .rails
            .iter()
            .find(|r| r.section == "movies" && !r.id.starts_with("continue-"))
            .unwrap();
        let tv = snapshot
            .rails
            .iter()
            .find(|r| r.section == "tv" && !r.id.starts_with("continue-"))
            .unwrap();
        let anime = snapshot
            .rails
            .iter()
            .find(|r| r.section == "anime" && !r.id.starts_with("continue-"))
            .unwrap();
        assert_eq!(movies.items.len(), 3);
        assert_eq!(tv.items.len(), 3);
        assert_eq!(anime.items.len(), 3);
        assert!(movies.items[0].poster_path.is_some());
        let _ = std::fs::remove_dir_all(dir);
    }
}
