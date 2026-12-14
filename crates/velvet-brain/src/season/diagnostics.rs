//! Read an existing decision without launching a single gather, inspection
//! or play. Only summary fields and opaque revisions are exposed.
use super::*;

use axum::{Json, Router, extract::State, routing::get};
use serde_json::{Value, json};

pub(crate) fn routes() -> Router<Arc<BrainState>> {
    Router::new().route("/api/v1/season-plans", get(diagnostics))
}

impl BrainState {
    /// Return only the observation made for these coordinates, this screen
    /// and its requested languages. No scraping, probing or provider I/O.
    pub async fn cached_season_plan(&self, request: &StreamResolveRequest) -> Option<SeasonPlan> {
        let mut query = ResolveKey::from_request(request, None);
        query.policy_rev = self.content_profile().await.ok()?.policy_rev;
        let snapshot = self
            .seasons
            .recent
            .lock()
            .unwrap()
            .iter()
            .find(|s| s.query == query)
            .cloned()?;
        self.current_plan(snapshot, query.policy_rev).await
    }

    async fn current_plan(&self, s: Recent, policy_rev: u64) -> Option<SeasonPlan> {
        if s.query.policy_rev != policy_rev
            || s.until <= Instant::now()
            || s.generation != self.plugins.provider_generation()
            || !s.ctx.current(self).await
        {
            return None;
        }
        if let Some(work) = s.plan.work_id
            && self
                .db
                .print_choice(work, WatchCut::Default)
                .await
                .ok()?
                .epoch
                != s.epoch
        {
            return None;
        }
        Some(s.plan)
    }

    /// Reusable for other read-only surfaces. Expired observations and
    /// superseded pin revisions cannot be reported as current decisions.
    pub async fn recent_season_plans(&self) -> Vec<SeasonPlan> {
        let Ok(profile) = self.content_profile().await else {
            return Vec::new();
        };
        let snapshots = self.seasons.recent.lock().unwrap().clone();
        let mut plans: Vec<SeasonPlan> = Vec::new();
        for s in snapshots {
            // The public diagnostics card has no device identifiers. Show
            // only the most recent decision for each work and season.
            if let Some(plan) = self.current_plan(s, profile.policy_rev).await
                && !plans
                    .iter()
                    .any(|p| (p.work_id, p.season) == (plan.work_id, plan.season))
            {
                plans.push(plan);
            }
        }
        plans
    }
}

async fn diagnostics(
    State(brain): State<Arc<BrainState>>,
) -> Result<Json<Value>, crate::http::ApiError> {
    let remembered: Vec<_> = brain
        .db
        .recent_print_choices(WatchCut::Default)
        .await
        .map_err(|_| {
            crate::http::api_error(
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "Print history unavailable",
            )
        })?
        .into_iter()
        .map(|(id, rev)| json!({"work_id": id, "expected": rev}))
        .collect();
    Ok(Json(
        json!({ "plans": brain.recent_season_plans().await, "remembered": remembered }),
    ))
}
