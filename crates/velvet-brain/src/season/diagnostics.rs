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
        let query = ResolveKey::from_request(request, None);
        let snapshot = self
            .seasons
            .recent
            .lock()
            .unwrap()
            .iter()
            .find(|s| s.query == query)
            .cloned()?;
        self.current_plan(snapshot).await
    }

    async fn current_plan(&self, s: Recent) -> Option<SeasonPlan> {
        if s.until <= Instant::now()
            || s.generation != self.plugins.credential_generation()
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
        let snapshots = self.seasons.recent.lock().unwrap().clone();
        let mut plans: Vec<SeasonPlan> = Vec::new();
        for s in snapshots {
            // The public diagnostics card has no device identifiers. Show
            // only the most recent decision for each work and season.
            if let Some(plan) = self.current_plan(s).await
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
