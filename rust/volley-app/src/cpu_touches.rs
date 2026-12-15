//! Re-evaluate motion-supported Touch candidates exclusively from immutable
//! native CPU Track IDs and selected-ball proposals, never rerunning ONNX.
//! These events are not yet authoritative game/rally/athlete statistics.
use crate::{
    court_touch,
    cpu_retrack::opaque_id,
    inference_stream, native_preview_pose, preparation, project_guard, projects,
    storage::{self, safe_file, safe_folder, ApiError, ApiResult, BoundedReader},
    training_samples, video_edits, AppState,
};
use axum::{
    extract::{Query, State},
    http::HeaderMap,
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::{self, OpenOptions},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use uuid::Uuid;
#[cfg(test)]
use volley_core::touch_pipeline::evaluate_block;
use volley_core::{
    court_geometry::{CourtSide, CourtTransform, TeamSideVotes},
    fusion::Candidate,
    touch_pipeline::{
        attach_touch_source_evidence, detect_ball_trajectory_touches, exclude_ball_teleports,
        overlapping_active_contact, overlapping_overhead_release, pose_contact_at_frame,
        pose_contact_from_nearby_sample, reconstruct_track_gaps, refine_observed_overhead_motion,
        refine_observed_pose_motion, PhysicalTouchCandidate, PoseFrame, PosePlayer, TouchAlgorithm,
        TouchBall, TouchFrame, TouchPlayer, TouchSettings,
    },
};
use volley_inference::trajectory_tcn::{TrajectoryTcn, MODEL_FILENAME};

mod ball_replay;
pub(crate) mod ground_stage;
use ball_replay::*;
pub(crate) use ball_replay::{
    load_primary_ball_trajectory, load_primary_replay, verified_ball_trajectory,
    write_ball_trajectory, CanonicalBallFrame, StabilizedReplay,
};
mod primary_contacts;
#[cfg(test)]
pub(crate) use primary_contacts::trajectory_breaks_report;
use primary_contacts::*;
pub(crate) use primary_contacts::{
    confirmed_rally_touch_count, publish_primary_touch_breaks, read_primary_touch_breaks,
    saved_rally_touch_count, trajectory_breaks, RALLY_TOUCH_COUNT_BASIS,
};
mod contact_sequence;
use contact_sequence::*;
mod serve;
use serve::*;
pub(crate) use serve::{
    initial_serve_proposal, InitialServeProposal, INITIAL_SERVE_ATTRIBUTION_VERSION,
    INITIAL_SERVE_CONTACT_FRAMES, INITIAL_SERVE_FLIGHT_FRAMES, INITIAL_SERVE_SEARCH_FRAMES,
};
mod pose_attribution;
use pose_attribution::*;
mod stream;
#[cfg(test)]
pub(crate) use stream::detect_stream;
use stream::*;
mod publication;
#[cfg(test)]
use publication::*;
pub(crate) use publication::{attribute_primary_with_progress_cancel, process};
#[cfg(test)]
mod ball_confidence_tests;
#[cfg(test)]
mod ball_stabilizer_postprocessing_tests;
#[cfg(test)]
mod source_track_integrity_tests;

const MAX_INPUT_BYTES: u64 = 64 * 1024 * 1024 * 1024;
const MAX_MANIFEST_BYTES: u64 = 16384;
const CHUNK: usize = 240;
const HALO: usize = 96;
const OUTPUT_FILE: &str = "touch_candidates.jsonl";
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TouchRequest {
    pub(crate) project_id: String,
    pub(crate) video: String,
    pub(crate) replay_id: String,
    #[serde(default)]
    pub(crate) settings: Option<TouchSettings>,
    #[serde(default)]
    pub(crate) pose_classification: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct PrimaryRallyScope {
    pub intervals: Vec<(u64, u64)>,
    pub source_frames: u64,
    pub ball_job_id: String,
    pub sha256: String,
}

pub(crate) fn align_primary_intervals(
    intervals: &[(u64, u64)],
    source_frames: u64,
    replay_frames: u64,
) -> Result<Vec<(u64, u64)>, String> {
    if replay_frames == 0
        || !replay_frames.is_multiple_of(9)
        || source_frames < replay_frames
        || source_frames > replay_frames + 8
        || intervals
            .iter()
            .any(|&(start, end)| start > end || end >= source_frames)
        || intervals.windows(2).any(|pair| pair[0].1 >= pair[1].0)
    {
        return Err("Primary GPU rally intervals do not match the CPU replay timeline".into());
    }
    Ok(intervals
        .iter()
        .filter(|&&(start, _)| start < replay_frames)
        .map(|&(start, end)| (start, end.min(replay_frames - 1)))
        .collect())
}

#[derive(Debug, Deserialize)]
pub struct TouchQuery {
    project_id: String,
    touch_id: String,
}

#[derive(Deserialize)]
struct TrackedCandidate {
    track_id: u64,
    detection: Candidate,
    is_verified_athlete: bool,
    pose: Option<[[f64; 3]; 17]>,
    pose_source: Option<String>,
    visible_regions: Option<Vec<[f64; 4]>>,
    full_track_box: Option<[f64; 4]>,
    #[serde(default)]
    occluding_track_ids: Vec<u64>,
}
#[derive(Deserialize)]
struct SelectedBall {
    source_model: String,
    detection: Candidate,
}
#[derive(Deserialize)]
pub(crate) struct TrackedFrame {
    frame_index: u64,
    tracked_players: Vec<TrackedCandidate>,
    selected_ball: Option<SelectedBall>,
    track_ids_provisional: bool,
    confirmed_athlete_identities: bool,
    touches_confirmed: bool,
}

pub(crate) fn measured_track_poses(raw: &TrackedFrame) -> Vec<PosePlayer> {
    raw.tracked_players
        .iter()
        .filter_map(|player| {
            matches!(
                player.pose_source.as_deref(),
                Some(
                    crate::cpu_retrack::POSE_REFINEMENT_POLICY
                        | crate::cpu_retrack::LEGACY_POSE_REFINEMENT_POLICY
                        | crate::cpu_retrack::PREVIOUS_POSE_REFINEMENT_POLICY
                        | crate::cpu_retrack::PREVIOUS_STABLE_TRACK_POSE_REFINEMENT_POLICY
                        | crate::cpu_retrack::PREVIOUS_RGB_STABLE_TRACK_POSE_REFINEMENT_POLICY
                        | crate::cpu_retrack::PRIOR_CROP_REFINEMENT_POLICY
                        | crate::cpu_retrack::PREVIOUS_TRACKED_CROP_REFINEMENT_POLICY
                )
            )
            .then_some(PosePlayer {
                track_id: player.track_id,
                keypoints: player.pose?,
                interpolated: false,
            })
        })
        .collect::<Vec<_>>()
}

pub(crate) fn transform_frame(item: TrackedFrame, expected: u64) -> Result<TouchFrame, String> {
    if item.frame_index != expected
        || !item.track_ids_provisional
        || item.confirmed_athlete_identities
        || item.touches_confirmed
        || item.tracked_players.len() > 128
    {
        return Err("CPU source has incorrect frame index or verified status".into());
    }
    let mut players = Vec::with_capacity(item.tracked_players.len());
    for player in item.tracked_players {
        let sample = &player.detection;
        if player.is_verified_athlete
            || player.track_id == 0
            || sample.frame_index != expected
            || sample.class_name != "player"
            || sample.query_index.is_none()
            || (sample.score <= 0.0 && !player.visible_regions.as_ref().is_some_and(Vec::is_empty))
        {
            return Err("CPU source contains fabricated athlete identity or invalid track".into());
        }
        sample.validate(expected - (expected % 9), "players")?;
        let bbox = if let Some(regions) = player.visible_regions {
            if regions.is_empty() && player.pose.is_none() {
                continue;
            }
            if regions.len() > 64
                || regions.iter().any(|r| {
                    !r.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v))
                        || r[0] >= r[2]
                        || r[1] >= r[3]
                })
            {
                return Err("Invalid visible track regions".into());
            }
            if let Some(full) = player.full_track_box.filter(|r| {
                player.pose.is_some()
                    && r.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v))
                    && r[0] < r[2]
                    && r[1] < r[3]
            }) {
                full
            } else {
                regions
                    .into_iter()
                    .max_by(|a, b| {
                        ((a[2] - a[0]) * (a[3] - a[1])).total_cmp(&((b[2] - b[0]) * (b[3] - b[1])))
                    })
                    .ok_or("Missing visible track region")?
            }
        } else {
            sample.bbox_xyxy_norm
        };
        players.push(TouchPlayer {
            track_id: player.track_id,
            score: sample.score,
            bbox_xyxy_norm: bbox,
            touch_probability: sample.touch_probability,
        });
    }
    let selected_ball = item
        .selected_ball
        .map(|ball| -> Result<TouchBall, String> {
            if ball.source_model != "vballnet"
                || ball.detection.frame_index != expected
                || ball.detection.class_name != "ball"
            {
                return Err("Invalid source for selected ball".into());
            }
            ball.detection.validate(expected - (expected % 9), "ball")?;
            Ok(TouchBall {
                source_model: ball.source_model,
                score: ball.detection.score,
                bbox_xyxy_norm: ball.detection.bbox_xyxy_norm,
            })
        })
        .transpose()?;
    Ok(TouchFrame {
        frame_index: expected,
        players,
        selected_ball,
    })
}

pub async fn run(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<TouchRequest>,
) -> ApiResult<Value> {
    storage::validate_origin(&headers)?;
    let result = tokio::task::spawn_blocking(move || process(&state, &request))
        .await
        .map_err(|e| storage::internal(format!("CPU Touch task failed: {e}")))??;
    Ok(Json(result))
}
pub async fn status(
    State(state): State<Arc<AppState>>,
    Query(query): Query<TouchQuery>,
) -> ApiResult<Value> {
    storage::project_id(&query.project_id)?;
    if !opaque_id(&query.touch_id) {
        return Err(storage::bad_request("Invalid Touch ID"));
    }
    projects::existing_project(&state, &query.project_id)?;
    let project = projects::project_root(&state).join(&query.project_id);
    safe_folder(&project).map_err(storage::bad_request)?;
    let root = project.join("native_cpu_touch_runs");
    safe_folder(&root).map_err(storage::bad_request)?;
    let folder = root.join(&query.touch_id);
    safe_folder(&folder).map_err(storage::bad_request)?;
    let data = fs::read(
        safe_file(&folder, "manifest.json", MAX_MANIFEST_BYTES).map_err(storage::bad_request)?,
    )
    .map_err(|e| storage::internal(format!("Read native Touch metadata: {e}")))?;
    let value: Value = serde_json::from_slice(&data)
        .map_err(|e| storage::bad_request(format!("Corrupt native Touch metadata: {e}")))?;
    if value["schema"] != "volley-native-cpu-touch-proposals/1"
        || value["touch_id"].as_str() != Some(&query.touch_id)
        || value["project_id"].as_str() != Some(&query.project_id)
    {
        return Err(storage::bad_request(
            "Touch manifest belongs to different project",
        ));
    }
    Ok(Json(value))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod local_tuning_diagnostic {
    use super::*;

    #[test]
    #[ignore = "requires VOLLEY_TOUCH_ECHO_FIXTURE with isolated replay and pose evidence"]
    fn recorded_rebound_at_7_8s_has_no_departure_echo() {
        let root = std::path::PathBuf::from(std::env::var("VOLLEY_TOUCH_ECHO_FIXTURE").unwrap());
        let source = root.join("tracked_frames.jsonl");
        let manifest: Value =
            serde_json::from_slice(&fs::read(root.join("touch_manifest.json")).unwrap()).unwrap();
        let settings: TouchSettings = serde_json::from_value(manifest["settings"].clone()).unwrap();
        let fusion = manifest["pose_source_fusion_id"].as_str().unwrap();
        let output = root.join(format!("touches-{}.jsonl", Uuid::new_v4()));
        detect_stream_with_pose(
            None,
            &source,
            &output,
            manifest["source_replay_sha256"].as_str().unwrap(),
            manifest["frames"].as_u64().unwrap(),
            1280,
            720,
            settings,
            true,
            Some((&root, fusion, true)),
            None,
            None,
            &[],
            None,
            None,
            None,
            &[],
            None,
            None,
            None,
        )
        .unwrap();
        let events: Vec<Value> = fs::read_to_string(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .filter(|event: &Value| (232..=242).contains(&event["frame_index"].as_u64().unwrap()))
            .collect();
        assert_eq!(
            events.len(),
            1,
            "one recorded rebound must produce one event: {events:?}"
        );
        assert_eq!(events[0]["frame_index"], 235);
    }

    #[test]
    #[ignore = "Use VOLLEY_TOUCH_REPLAY for isolated analysis; never writes production"]
    fn inspect_real_motion_candidates() {
        let path = std::env::var("VOLLEY_TOUCH_REPLAY").unwrap();
        let file = std::fs::read_to_string(path).unwrap();
        let frames = file
            .lines()
            .enumerate()
            .map(|(i, line)| {
                transform_frame(
                    serde_json::from_str::<TrackedFrame>(line).unwrap(),
                    i as u64,
                )
                .unwrap()
            })
            .collect::<Vec<_>>();
        let clean = reconstruct_track_gaps(&exclude_ball_teleports(&frames, 1280, 720));
        for (gap, interval, reach) in [(5, 0.2, 0.75), (5, 0.2, 0.90), (5, 0.2, 1.00)] {
            let settings = TouchSettings {
                min_gap: gap,
                min_interval_sec: interval,
                threshold: 0.48,
                max_reach_ratio: reach,
                ..TouchSettings::default()
            };
            let events =
                evaluate_block(&clean, 1280, 720, 0, clean.len() as u64, settings).unwrap();
            println!(
                "TUNING gap={gap} interval={interval} reach={reach}, count={} => {:?}",
                events.len(),
                events
                    .iter()
                    .map(|e| (
                        e.frame_index,
                        e.provisional_track_id,
                        (e.probability * 100.0).round() as i64,
                    ))
                    .collect::<Vec<_>>()
            );
        }
    }
}
