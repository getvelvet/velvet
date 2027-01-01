//! Local, aggregate evidence for choosing a default. No new provider reads,
//! outbound analytics, event log or titles. This is a snapshot of current
//! monitors, never a retrospective estimate of successful playback.
use super::*;
use serde::Serialize;
use velvet_proto::radar::Confidence;

/// Partial inventory can still supply a playable copy. It cannot establish
/// what each matching policy would have found in the full set of sources.
pub(super) fn sample(
    active: &Assessment,
    policies: [Assessment; 3],
    local_only: bool,
    deferred: bool,
) -> Option<[Confidence; 3]> {
    (!local_only && !deferred && active.total > 0).then(|| policies.map(|p| p.confidence))
}

#[derive(Default, Serialize)]
struct Bucket {
    confirmed: u32,
    likely: u32,
    not_ready: u32,
}

#[derive(Default, Serialize)]
struct Comparison {
    evaluated: u32,
    all_units_found: u32,
    exact: Bucket,
    balanced: Bucket,
    flexible: Bucket,
    additional_confirmed_with_balanced: u32,
    additional_confirmed_with_flexible: u32,
}

impl Comparison {
    fn record(&mut self, complete: bool, [exact, balanced, flexible]: [Confidence; 3]) {
        use Confidence::{Confirmed, Likely, Unknown};
        self.evaluated += 1;
        self.all_units_found += u32::from(complete);
        for (bucket, confidence) in [
            (&mut self.exact, exact),
            (&mut self.balanced, balanced),
            (&mut self.flexible, flexible),
        ] {
            match confidence {
                Confirmed => bucket.confirmed += 1,
                Likely => bucket.likely += 1,
                Unknown => bucket.not_ready += 1,
            }
        }
        self.additional_confirmed_with_balanced +=
            u32::from(exact != Confirmed && balanced == Confirmed);
        self.additional_confirmed_with_flexible +=
            u32::from(balanced != Confirmed && flexible == Confirmed);
    }
}

#[derive(Default, Serialize)]
pub(super) struct Report {
    movies: Comparison,
    episodes: Comparison,
    seasons: Comparison,
}

pub(super) async fn report(State(state): State<Arc<BrainState>>) -> Result<Json<Report>, ApiError> {
    let mut result = Report::default();
    let id = viewer::current();
    let Some(screen) = current_device().filter(|_| id == EVERYONE || id.starts_with("profile:"))
    else {
        return Ok(Json(result));
    };
    let (profile, dialogue_optional) = criteria(&state, &id).await.map_err(storage)?;
    let samples = state
        .db
        .radar_samples(
            &screen,
            &policy(&state, &profile, &screen, dialogue_optional),
        )
        .await
        .map_err(storage)?;
    let now = Utc::now().timestamp();
    for sample in samples {
        if !(0..=worker::FRESH).contains(&now.saturating_sub(sample.checked_at)) {
            continue;
        }
        let bucket = if sample.movie {
            &mut result.movies
        } else if sample.whole_season {
            &mut result.seasons
        } else {
            &mut result.episodes
        };
        bucket.record(sample.complete, sample.matching);
    }
    Ok(Json(result))
}

#[test]
fn only_conclusive_full_checks_measure_a_miss() {
    let active = Assessment {
        total: 1,
        ..Default::default()
    };
    let policies = std::array::from_fn(|_| active.clone());
    assert!(sample(&active, policies.clone(), false, true).is_none());
    assert!(sample(&active, policies.clone(), true, false).is_none());
    assert!(sample(&Assessment::default(), policies.clone(), false, false).is_none());
    assert_eq!(
        sample(&active, policies, false, false),
        Some([Confidence::Unknown; 3])
    );
}

#[test]
fn admitted_evidence_counts_only_confirmed_gains() {
    use Confidence::{Confirmed, Likely, Unknown};
    let mut bucket = Comparison::default();
    bucket.record(true, [Unknown, Likely, Confirmed]);
    bucket.record(true, [Likely, Confirmed, Confirmed]);
    bucket.record(false, [Unknown, Unknown, Unknown]);
    assert_eq!(bucket.evaluated, 3);
    assert_eq!(bucket.all_units_found, 2);
    assert_eq!(bucket.balanced.likely, 1);
    assert_eq!(bucket.additional_confirmed_with_balanced, 1);
    assert_eq!(bucket.additional_confirmed_with_flexible, 1);
}
