use crate::{runtime, AppState};
use axum::{extract::State, http::StatusCode, Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

const GRACE: Duration = Duration::from_secs(15);
const MAX_SESSIONS: usize = 8192;

#[derive(Default)]
pub(crate) struct BrowserSessions {
    state: Mutex<Sessions>,
}

#[derive(Default)]
struct Sessions {
    pages: HashMap<Uuid, bool>,
    empty_since: Option<Instant>,
    committed: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Event {
    Open,
    Close,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BrowserEvent {
    id: String,
    event: Event,
}

impl Sessions {
    fn record(&mut self, id: Uuid, event: Event, now: Instant) -> Result<usize, StatusCode> {
        if self.committed {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        if !self.pages.contains_key(&id) && self.pages.len() >= MAX_SESSIONS {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        match event {
            Event::Open => {
                if *self.pages.entry(id).or_insert(true) {
                    self.empty_since = None;
                }
            }
            Event::Close => {
                if self.pages.insert(id, false) == Some(true)
                    && !self.pages.values().any(|open| *open)
                {
                    self.empty_since = Some(now);
                }
            }
        }
        Ok(self.pages.values().filter(|open| **open).count())
    }

    fn due(&self, now: Instant) -> bool {
        !self.committed
            && self
                .empty_since
                .is_some_and(|since| now.saturating_duration_since(since) >= GRACE)
            && !self.pages.values().any(|open| *open)
    }
}

impl BrowserSessions {
    fn try_commit(&self, now: Instant, gate: &runtime::ShutdownGate) -> bool {
        let mut sessions = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !sessions.due(now) || !gate.begin_browser_shutdown() {
            return false;
        }
        sessions.committed = true;
        true
    }
}

pub(crate) async fn record(
    State(state): State<Arc<AppState>>,
    Extension(gate): Extension<Arc<runtime::ShutdownGate>>,
    Json(request): Json<BrowserEvent>,
) -> Result<Json<Value>, StatusCode> {
    let id = Uuid::parse_str(&request.id).map_err(|_| StatusCode::BAD_REQUEST)?;
    let closing = matches!(request.event, Event::Close);
    let tabs = gate
        .browser_sessions
        .state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record(id, request.event, Instant::now())?;
    let jobs = if closing {
        Vec::new()
    } else {
        runtime::active_job_types(&state).await
    };
    Ok(Json(json!({"tabs":tabs,"active_jobs":jobs})))
}

async fn cancel_active(state: &AppState) {
    crate::studio_pipeline::cancel_for_shutdown().await;
    state.full_inference.cancel_for_shutdown().await;
    state.quick_reel.cancel_for_shutdown().await;
    state.montage.cancel_for_shutdown().await;
    state.preparation.cancel_for_shutdown().await;
    crate::preparation::primary_preview::cancel_for_shutdown(state);
}

pub(crate) async fn watch(
    state: Arc<AppState>,
    gate: Arc<runtime::ShutdownGate>,
    notify: Arc<tokio::sync::Notify>,
) {
    loop {
        tokio::time::sleep(Duration::from_millis(250)).await;
        if gate.browser_sessions.try_commit(Instant::now(), &gate) {
            break;
        }
    }
    loop {
        cancel_active(&state).await;
        if gate.inflight() == 0 && runtime::active_job_types(&state).await.is_empty() {
            notify.notify_one();
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_confirmed_last_close_starts_grace_and_reload_revokes_it() {
        let now = Instant::now();
        let mut s = Sessions::default();
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        let reload = Uuid::new_v4();
        assert!(!s.due(now + GRACE));
        assert_eq!(s.record(first, Event::Open, now), Ok(1));
        assert!(!s.due(now + GRACE * 10));
        assert_eq!(s.record(second, Event::Open, now), Ok(2));
        assert_eq!(s.record(first, Event::Close, now), Ok(1));
        assert!(!s.due(now + GRACE));
        assert_eq!(s.record(second, Event::Close, now), Ok(0));
        assert!(!s.due(now + GRACE - Duration::from_millis(1)));
        assert_eq!(s.record(second, Event::Open, now), Ok(0));
        assert!(s.due(now + GRACE));
        assert_eq!(s.record(reload, Event::Open, now + GRACE), Ok(1));
        assert!(!s.due(now + GRACE * 2));
        assert_eq!(s.record(reload, Event::Close, now + GRACE), Ok(0));
        assert!(s.due(now + GRACE * 2));
    }

    #[test]
    fn close_before_open_and_duplicate_close_do_not_resurrect_or_stop_untracked_server() {
        let now = Instant::now();
        let id = Uuid::new_v4();
        let mut s = Sessions::default();
        assert_eq!(s.record(id, Event::Close, now), Ok(0));
        assert_eq!(s.record(id, Event::Open, now), Ok(0));
        assert!(!s.due(now + GRACE * 10));
        let live = Uuid::new_v4();
        assert_eq!(s.record(live, Event::Open, now), Ok(1));
        assert_eq!(s.record(live, Event::Close, now), Ok(0));
        assert_eq!(s.record(live, Event::Close, now + GRACE), Ok(0));
        assert!(s.due(now + GRACE));
    }

    #[test]
    fn committing_closes_admission_even_with_existing_request_and_refuses_new_tabs() {
        let gate = Arc::new(runtime::ShutdownGate::default());
        let now = Instant::now();
        let id = Uuid::new_v4();
        {
            let mut s = gate.browser_sessions.state.lock().unwrap();
            s.record(id, Event::Open, now).unwrap();
            s.record(id, Event::Close, now).unwrap();
        }
        let hold = gate.enter().unwrap();
        assert!(!gate.browser_sessions.try_commit(now, &gate));
        assert!(gate.browser_sessions.try_commit(now + GRACE, &gate));
        assert!(gate.enter().is_none());
        assert_eq!(gate.inflight(), 1);
        assert_eq!(
            gate.browser_sessions
                .state
                .lock()
                .unwrap()
                .record(Uuid::new_v4(), Event::Open, now),
            Err(StatusCode::SERVICE_UNAVAILABLE)
        );
        drop(hold);
        assert_eq!(gate.inflight(), 0);
    }
}
