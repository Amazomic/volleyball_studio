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

pub(crate) mod ground_stage;

const MAX_INPUT_BYTES: u64 = 64 * 1024 * 1024 * 1024;
const MAX_MANIFEST_BYTES: u64 = 16384;
const CHUNK: usize = 240;
const HALO: usize = 96;
const OUTPUT_FILE: &str = "touch_candidates.jsonl";
const BALL_TRAJECTORY_FILE: &str = "trajectory.jsonl";
const BALL_TRAJECTORY_SCHEMA: &str = "volley-native-stabilized-ball-trajectory/1";

#[cfg(test)]
fn pose_frames(root: &Path, fusion: &str, frames: &[TouchFrame]) -> Result<Vec<PoseFrame>, String> {
    pose_frames_policy(root, fusion, frames, None, &BTreeMap::new())
}

fn pose_frames_policy(
    root: &Path,
    fusion: &str,
    frames: &[TouchFrame],
    interpolation: Option<bool>,
    refined: &BTreeMap<u64, Vec<PosePlayer>>,
) -> Result<Vec<PoseFrame>, String> {
    let Some(first) = frames.first() else {
        return Ok(Vec::new());
    };
    let Some(last) = frames.last() else {
        return Ok(Vec::new());
    };
    let mut values: Vec<Value> = frames
        .iter()
        .map(|frame| {
            json!({
                "frame":frame.frame_index,
                "players":frame.players.iter().map(|player| {
                    let mut row = json!({"id":player.track_id,"box":player.bbox_xyxy_norm});
                    if let Some(poses) = refined.get(&frame.frame_index) {
                        if let Some(pose) = poses.iter().find(|pose| pose.track_id == player.track_id) {
                            row["pose"] = json!(pose.keypoints);
                            row["pose_source"] = json!(crate::cpu_retrack::POSE_REFINEMENT_POLICY);
                        } else {
                            row["visible_regions"] = json!([]);
                        }
                    }
                    row
                }).collect::<Vec<_>>()
            })
        })
        .collect();
    if !native_preview_pose::enrich_continuous_policy(
        root,
        fusion,
        first.frame_index,
        last.frame_index + 1,
        &mut values,
        interpolation,
    )? && refined.is_empty()
    {
        return Err("Для выбранного режима необходим сохранённый анализ позы".into());
    }
    Ok(values
        .into_iter()
        .filter_map(|frame| {
            let frame_index = frame["frame"].as_u64()?;
            let players: Vec<PosePlayer> = frame["players"]
                .as_array()?
                .iter()
                .filter_map(|player| {
                    Some(PosePlayer {
                        track_id: player["id"].as_u64()?,
                        keypoints: serde_json::from_value(player.get("pose")?.clone()).ok()?,
                        interpolated: player["pose_interpolated"] == true,
                    })
                })
                .collect();
            (!players.is_empty()).then_some(PoseFrame {
                frame_index,
                players,
            })
        })
        .collect())
}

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

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CanonicalBallFrame {
    pub frame: u64,
    pub ball: Option<[f64; 2]>,
    pub interpolated: bool,
    pub rejected: bool,
}

impl CanonicalBallFrame {
    pub(crate) fn validate(&self, expected: u64) -> Result<(), String> {
        if self.frame != expected
            || self.ball.is_some_and(|[x, y]| {
                !x.is_finite()
                    || !y.is_finite()
                    || !(0.0..=1.0).contains(&x)
                    || y > 1.0
                    || (y < 0.0 && !self.interpolated)
            })
            || (self.interpolated && self.ball.is_none())
        {
            return Err("Invalid canonical Ball Stabilizer trajectory frame".into());
        }
        Ok(())
    }
}

pub(crate) struct StabilizedReplay {
    pub source_sha256: String,
    pub motion: volley_core::ball_interpolation::StabilizedBallMotion,
    pub settings: volley_core::ball_interpolation::BallStabilizerSettings,
    pub artifact_id: String,
    pub trajectory_sha256: String,
    pub frames: u64,
    pub project_root: PathBuf,
    pub replay_id: String,
    pub continuity: Option<volley_core::ball_interpolation::RallyContinuityStats>,
}

impl StabilizedReplay {
    pub(crate) fn summary(&self) -> Value {
        json!({
            "schema":"volley-ball-stabilizer/1",
            "version":volley_core::ball_interpolation::BALL_STABILIZER_ALGORITHM_VERSION,
            "source_replay_sha256":self.source_sha256,
            "source_replay_id":self.replay_id,
            "settings":self.settings,
            "artifact_id":self.artifact_id,
            "trajectory_file":BALL_TRAJECTORY_FILE,
            "trajectory_sha256":self.trajectory_sha256,
            "frames":self.frames,
            "confidence_frames":self.motion.confidence_frames,
            "observed_frames":self.motion.observed_frames,
            "rejected_frames":self.motion.rejected_frames.len(),
            "interpolated_frames":self.motion.interpolated.iter().filter(|&&v| v).count(),
            "continuity":self.continuity
        })
    }
}

pub(crate) fn verified_ball_trajectory(
    project_root: &Path,
    summary: &Value,
    project_id: &str,
    video: &str,
    replay_id: &str,
    replay_sha256: &str,
    frames: u64,
) -> Result<(PathBuf, String), String> {
    let artifact_id = summary["artifact_id"]
        .as_str()
        .filter(|id| opaque_id(id))
        .ok_or("Missing Ball Stabilizer artifact ID")?;
    let expected_sha = summary["trajectory_sha256"]
        .as_str()
        .filter(|sha| volley_core::contracts::sha256(sha))
        .ok_or("Missing canonical ball trajectory SHA")?;
    let version = summary["version"]
        .as_str()
        .ok_or("Missing Ball Stabilizer version")?;
    if summary["schema"] != "volley-ball-stabilizer/1"
        || !matches!(
            version,
            "ball_stabilizer_v1"
                | "ball_stabilizer_v2"
                | "ball_stabilizer_v3"
                | "ball_stabilizer_v4"
                | "ball_stabilizer_v5"
                | "ball_stabilizer_v6"
                | "ball_stabilizer_v7"
                | "ball_stabilizer_v8"
                | "ball_stabilizer_v9"
                | "ball_stabilizer_v10"
                | "ball_stabilizer_v11"
                | "ball_stabilizer_v12"
                | "ball_stabilizer_v13"
                | "ball_stabilizer_v14"
                | "ball_stabilizer_v15"
                | "ball_stabilizer_v16"
                | "ball_stabilizer_v17"
                | "ball_stabilizer_v18"
                | "ball_stabilizer_v19"
                | "ball_stabilizer_v20"
                | "ball_stabilizer_v21"
                | "ball_stabilizer_v22"
                | "ball_stabilizer_v23"
                | "ball_stabilizer_v24"
                | "ball_stabilizer_v25"
                | "ball_stabilizer_v26"
                | "ball_stabilizer_v27"
                | "ball_stabilizer_v28"
                | "ball_stabilizer_v29"
        )
        || summary["source_replay_id"] != replay_id
        || summary["source_replay_sha256"] != replay_sha256
        || summary["trajectory_file"] != BALL_TRAJECTORY_FILE
        || summary["frames"].as_u64() != Some(frames)
    {
        return Err("Ball Stabilizer lineage does not match selected replay".into());
    }
    let root = project_root.join("native_cpu_ball_stabilizer");
    safe_folder(&root)?;
    let folder = root.join(artifact_id);
    safe_folder(&folder)?;
    let manifest: Value = serde_json::from_slice(
        &fs::read(safe_file(&folder, "manifest.json", MAX_MANIFEST_BYTES)?)
            .map_err(|e| format!("Read canonical ball manifest: {e}"))?,
    )
    .map_err(|e| format!("Parse canonical ball manifest: {e}"))?;
    if manifest["schema"] != BALL_TRAJECTORY_SCHEMA
        || manifest["state"] != "complete"
        || manifest["project_id"] != project_id
        || manifest["video"] != video
        || manifest["artifact_id"] != artifact_id
        || manifest["source_replay_id"] != replay_id
        || manifest["source_replay_sha256"] != replay_sha256
        || manifest["frames"].as_u64() != Some(frames)
        || (if version == "ball_stabilizer_v1" {
            !manifest["algorithm_version"].is_null()
        } else {
            manifest["algorithm_version"] != version
        })
        || manifest["settings"] != summary["settings"]
        || manifest["file"] != BALL_TRAJECTORY_FILE
        || manifest["sha256"] != expected_sha
        || manifest["confidence_frames"] != summary["confidence_frames"]
        || manifest["observed_frames"] != summary["observed_frames"]
        || manifest["rejected_frames"] != summary["rejected_frames"]
        || manifest["interpolated_frames"] != summary["interpolated_frames"]
    {
        return Err("Canonical Ball Stabilizer manifest mismatch".into());
    }
    let path = safe_file(&folder, BALL_TRAJECTORY_FILE, MAX_INPUT_BYTES)?;
    Ok((path, expected_sha.to_owned()))
}

fn read_canonical_ball_motion(
    path: &Path,
    sha256: &str,
    frames: u64,
    confidence_frames: usize,
    observed_frames: usize,
) -> Result<volley_core::ball_interpolation::StabilizedBallMotion, String> {
    let mut reader = BoundedReader::open(path)?;
    let mut points = Vec::with_capacity(frames as usize);
    let mut interpolated = Vec::with_capacity(frames as usize);
    let mut rejected_frames = Vec::new();
    for index in 0..frames {
        let line = reader
            .line()?
            .ok_or("Canonical ball trajectory truncated")?;
        let row: CanonicalBallFrame = serde_json::from_slice(&line)
            .map_err(|e| format!("Invalid canonical ball frame: {e}"))?;
        row.validate(index)?;
        points.push(row.ball);
        interpolated.push(row.interpolated);
        if row.rejected {
            rejected_frames.push(index as usize);
        }
    }
    if reader.line()?.is_some() || reader.finish() != sha256 {
        return Err("Canonical Ball Stabilizer SHA or frame count mismatch".into());
    }
    let motion = volley_core::ball_interpolation::StabilizedBallMotion {
        points,
        interpolated,
        rejected_frames,
        flight_refined_frames: Vec::new(),
        confidence_frames,
        observed_frames,
    };
    if motion.observed_frames
        != motion
            .points
            .iter()
            .zip(&motion.interpolated)
            .filter(|(point, inferred)| point.is_some() && !**inferred)
            .count()
    {
        return Err("Canonical Ball Stabilizer observed count mismatch".into());
    }
    Ok(motion)
}

const PRIMARY_TOUCH_BREAKS_FILE: &str = "touch_detector.json";
const PRIMARY_TOUCH_BREAKS_MAX_BYTES: u64 = 64 * 1024 * 1024;

pub(crate) const RALLY_TOUCH_COUNT_BASIS: &str = "confirmed_rally_contacts_v1";

fn confirmed_touch_intervals(mask: &Value) -> Option<Vec<(u64, u64)>> {
    if mask["schema"] != "volley-primary-rally-mask/1" || !mask["fallback_reason"].is_null() {
        return None;
    }
    let intervals: Vec<(u64, u64)> = serde_json::from_value(mask["merged"].clone()).ok()?;
    if intervals.iter().any(|&(start, end)| start > end)
        || intervals.windows(2).any(|pair| pair[0].1 >= pair[1].0)
    {
        return None;
    }
    Some(intervals)
}

pub(crate) fn saved_rally_touch_count(mask: &Value) -> Option<u64> {
    if mask["gameplay_contact_filter_applied"] != true
        || mask["gameplay_contact_filter_version"]
            != crate::inference_full::GAMEPLAY_CONTACT_FILTER_VERSION
    {
        return None;
    }
    let intervals = confirmed_touch_intervals(mask)?;
    let counts: Vec<(u64, u64, u64)> =
        serde_json::from_value(mask["gameplay_contact_counts"].clone()).ok()?;
    let mut by_interval = BTreeMap::new();
    for (start, end, count) in counts {
        if start > end || by_interval.insert((start, end), count).is_some() {
            return None;
        }
    }
    intervals.iter().try_fold(0_u64, |sum, interval| {
        sum.checked_add(*by_interval.get(interval)?)
    })
}

pub(crate) fn confirmed_rally_touch_count(
    mask: &Value,
    break_frames: impl Iterator<Item = i64>,
) -> Result<u64, String> {
    if let Some(count) = saved_rally_touch_count(mask) {
        return Ok(count);
    }
    if mask["gameplay_contact_filter_applied"] == true {
        return Err("Invalid retained rally gameplay contact counts".into());
    }
    let intervals = confirmed_touch_intervals(mask).ok_or("Invalid confirmed rally touch scope")?;
    Ok(break_frames
        .filter_map(|frame| u64::try_from(frame).ok())
        .filter(|&frame| {
            let index = intervals.partition_point(|&(_, end)| end < frame);
            intervals
                .get(index)
                .is_some_and(|&(start, _)| frame >= start)
        })
        .count() as u64)
}

pub(crate) fn trajectory_breaks(
    motion: &volley_core::ball_interpolation::StabilizedBallMotion,
    dimensions: (u32, u32),
    cancel: &AtomicBool,
) -> Result<Vec<volley_core::motion::TrajectoryBreak>, String> {
    trajectory_breaks_report(motion, dimensions, cancel, |_| Ok(()))
}

pub(crate) fn trajectory_breaks_report(
    motion: &volley_core::ball_interpolation::StabilizedBallMotion,
    dimensions: (u32, u32),
    cancel: &AtomicBool,
    mut report: impl FnMut(u64) -> Result<(), String>,
) -> Result<Vec<volley_core::motion::TrajectoryBreak>, String> {
    use volley_core::motion::{trajectory_direction_breaks, BallObservation, DirectionBreakConfig};

    let (width, height) = dimensions;
    if !(64..=16384).contains(&width) || !(64..=16384).contains(&height) {
        return Err("Invalid trajectory analysis video dimensions".into());
    }
    let mut breaks = Vec::new();
    report(0)?;
    for start in (0..motion.points.len()).step_by(CHUNK) {
        if cancel.load(Ordering::Acquire) {
            return Err("cancelled".into());
        }
        let end = (start + CHUNK).min(motion.points.len());
        let first = start.saturating_sub(HALO);
        let last = (end + HALO).min(motion.points.len());
        let points = motion.points[first..last]
            .iter()
            .enumerate()
            .filter_map(|(offset, point)| {
                let [x, y] = (*point)?;
                Some(BallObservation {
                    frame: (first + offset) as i64,
                    x: x * width as f64,
                    y: y * height as f64,
                })
            })
            .collect::<Vec<_>>();
        breaks.extend(
            trajectory_direction_breaks(&points, DirectionBreakConfig::default())
                .into_iter()
                .filter(|impact| (start as i64..end as i64).contains(&impact.frame)),
        );
        report(breaks.len() as u64)?;
    }
    Ok(breaks)
}

pub(crate) fn publish_primary_touch_breaks(
    folder: &Path,
    impacts: &[volley_core::motion::TrajectoryBreak],
    trajectory_sha: &str,
    dimensions: (u32, u32),
    frames: u64,
) -> Result<String, String> {
    let path = folder.join(PRIMARY_TOUCH_BREAKS_FILE);
    if path.exists() {
        return Err("Primary Touch Detector artifact already exists".into());
    }
    let artifact = json!({
        "trajectory_detector_version":volley_core::touch_pipeline::TRAJECTORY_DETECTOR_VERSION,
        "source_trajectory_sha256":trajectory_sha,
        "width":dimensions.0,"height":dimensions.1,"frames":frames,
        "breaks":impacts
    });
    storage::write_json_atomic(&path, &artifact)
        .map_err(|e| format!("Publish primary Touch Detector: {e:?}"))?;
    Ok(format!(
        "{:x}",
        Sha256::digest(fs::read(path).map_err(|e| e.to_string())?)
    ))
}

pub(crate) fn read_primary_touch_breaks(
    project: &Path,
    replay: &Value,
    width: u32,
    height: u32,
    frames: u64,
) -> Result<Vec<volley_core::motion::TrajectoryBreak>, String> {
    let (folder, evidence) = verified_primary_ball_mask(project, replay)?
        .ok_or("Missing first-phase Touch Detector source")?;
    if evidence["mask"]["ball_stabilizer"]["algorithm"]
        != volley_core::ball_interpolation::BALL_STABILIZER_ALGORITHM_VERSION
    {
        return Err("Ball Stabilizer version changed; run the first analysis phase again".into());
    }
    let checksum = &evidence["mask"]["touch_detector_sha256"];
    if !checksum
        .as_str()
        .is_some_and(volley_core::contracts::sha256)
    {
        return Err(
            "Missing first-phase Touch Detector; run the first analysis phase again".into(),
        );
    }
    let bytes = fs::read(safe_file(
        &folder,
        PRIMARY_TOUCH_BREAKS_FILE,
        PRIMARY_TOUCH_BREAKS_MAX_BYTES,
    )?)
    .map_err(|e| e.to_string())?;
    if *checksum != format!("{:x}", Sha256::digest(&bytes)) {
        return Err("Primary Touch Detector SHA mismatch".into());
    }
    let mut artifact: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if artifact["trajectory_detector_version"]
        != volley_core::touch_pipeline::TRAJECTORY_DETECTOR_VERSION
        || artifact["source_trajectory_sha256"]
            != evidence["mask"]["ball_stabilizer"]["trajectory_sha256"]
    {
        return Err(
            "Incompatible first-phase Touch Detector; run the first analysis phase again".into(),
        );
    }
    if artifact["width"] != width
        || artifact["height"] != height
        || !artifact["frames"]
            .as_u64()
            .is_some_and(|count| (frames..=frames + 8).contains(&count))
    {
        return Err("Primary Touch Detector dimensions or frame count mismatch".into());
    }
    let impacts: Vec<volley_core::motion::TrajectoryBreak> =
        serde_json::from_value(artifact["breaks"].take()).map_err(|e| e.to_string())?;
    if impacts
        .windows(2)
        .any(|pair| pair[0].frame >= pair[1].frame)
    {
        return Err("Primary Touch Detector frames out of order".into());
    }
    Ok(impacts)
}

pub(crate) fn write_ball_trajectory(
    folder: &Path,
    motion: &volley_core::ball_interpolation::StabilizedBallMotion,
    cancel: &AtomicBool,
) -> Result<String, String> {
    let part = folder.join("trajectory.jsonl.partial");
    let output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&part)
        .map_err(|e| format!("Create canonical ball trajectory: {e}"))?;
    let mut writer = BufWriter::new(output);
    let mut digest = Sha256::new();
    let rejected: std::collections::HashSet<usize> =
        motion.rejected_frames.iter().copied().collect();
    for (index, point) in motion.points.iter().enumerate() {
        if cancel.load(Ordering::Acquire) {
            return Err("cancelled".into());
        }
        let row = CanonicalBallFrame {
            frame: index as u64,
            ball: *point,
            interpolated: motion.interpolated[index],
            rejected: rejected.contains(&index),
        };
        row.validate(index as u64)?;
        let mut line = serde_json::to_vec(&row).map_err(|e| e.to_string())?;
        line.push(b'\n');
        writer
            .write_all(&line)
            .map_err(|e| format!("Write canonical ball frame: {e}"))?;
        digest.update(&line);
    }
    writer
        .flush()
        .map_err(|e| format!("Flush canonical ball trajectory: {e}"))?;
    writer
        .get_ref()
        .sync_all()
        .map_err(|e| format!("Sync canonical ball trajectory: {e}"))?;
    drop(writer);
    let checksum = format!("{:x}", digest.finalize());
    fs::rename(&part, folder.join(BALL_TRAJECTORY_FILE))
        .map_err(|e| format!("Publish canonical ball trajectory: {e}"))?;
    Ok(checksum)
}

fn persist_stabilized_replay(
    project: &Path,
    source: (&str, &str, &str),
    sha: &str,
    settings: volley_core::ball_interpolation::BallStabilizerSettings,
    motion: &volley_core::ball_interpolation::StabilizedBallMotion,
    cancel: &AtomicBool,
) -> Result<(String, String), String> {
    let (project_id, video, replay_id) = source;
    let root = project.join("native_cpu_ball_stabilizer");
    fs::create_dir_all(&root).map_err(|e| format!("Create Ball Stabilizer root: {e}"))?;
    safe_folder(&root)?;
    let artifact_id = Uuid::new_v4().simple().to_string();
    let folder = root.join(&artifact_id);
    fs::create_dir(&folder).map_err(|e| format!("Create Ball Stabilizer artifact: {e}"))?;
    let result = (|| -> Result<String, String> {
        let checksum = write_ball_trajectory(&folder, motion, cancel)?;
        let manifest = json!({
            "schema":BALL_TRAJECTORY_SCHEMA,
            "algorithm_version":volley_core::ball_interpolation::BALL_STABILIZER_ALGORITHM_VERSION,
            "state":"complete",
            "project_id":project_id,"video":video,"artifact_id":artifact_id,
            "source_replay_id":replay_id,"source_replay_sha256":sha,
            "settings":settings,"frames":motion.points.len(),
            "file":BALL_TRAJECTORY_FILE,"sha256":checksum,
            "confidence_frames":motion.confidence_frames,
            "observed_frames":motion.observed_frames,
            "rejected_frames":motion.rejected_frames.len(),
            "interpolated_frames":motion.interpolated.iter().filter(|&&v|v).count()
        });
        storage::write_json_atomic(&folder.join("manifest.json"), &manifest)
            .map_err(|e| format!("Write canonical Ball Stabilizer manifest: {e:?}"))?;
        Ok(checksum)
    })();
    match result {
        Ok(sha) => Ok((artifact_id, sha)),
        Err(error) => {
            let _ = fs::remove_dir_all(&folder);
            Err(error)
        }
    }
}

fn verified_primary_ball_mask(
    project: &Path,
    replay: &Value,
) -> Result<Option<(PathBuf, Value)>, String> {
    let Some(job) = replay["player_frame_scope_ball_job_id"].as_str() else {
        return Ok(None);
    };
    if !opaque_id(job) {
        return Err("Invalid primary Ball Stabilizer source ID".into());
    }
    let folder = project.join("native_gpu_runs").join(job);
    let mask = safe_file(&folder, "rally_mask.json", PRIMARY_TOUCH_BREAKS_MAX_BYTES)?;
    let bytes = fs::read(mask).map_err(|e| e.to_string())?;
    if replay["player_frame_scope_sha256"] != format!("{:x}", Sha256::digest(&bytes)) {
        return Err("Primary rally mask changed before Ball Stabilizer reuse".into());
    }
    let evidence: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if evidence["ball_job_id"] != job {
        return Err("Incompatible primary Ball Stabilizer artifact".into());
    }
    Ok(Some((folder, evidence)))
}

pub(crate) fn load_primary_ball_trajectory(
    project: &Path,
    replay: &Value,
    frames: u64,
) -> Result<
    (
        volley_core::ball_interpolation::StabilizedBallMotion,
        volley_core::ball_interpolation::BallStabilizerSettings,
    ),
    String,
> {
    let (folder, evidence) = verified_primary_ball_mask(project, replay)?
        .ok_or("Missing canonical Ball Stabilizer source; run the first analysis phase again")?;
    let source = &evidence["mask"]["ball_stabilizer"];
    if source["algorithm"] != volley_core::ball_interpolation::BALL_STABILIZER_ALGORITHM_VERSION {
        return Err("Ball Stabilizer version changed; run the first analysis phase again".into());
    }
    let file_sha = source["trajectory_sha256"]
        .as_str()
        .filter(|sha| volley_core::contracts::sha256(sha))
        .ok_or("Missing primary Ball Stabilizer trajectory checksum")?;
    let source_frames = evidence["mask"]["source_frame_count"]
        .as_u64()
        .filter(|count| (frames..=frames + 8).contains(count))
        .ok_or("Primary Ball Stabilizer frame count mismatch")?;
    let count = |key: &str| {
        source[key]
            .as_u64()
            .filter(|value| *value <= source_frames)
            .map(|value| value as usize)
            .ok_or("Invalid primary Ball Stabilizer frame statistics")
    };
    let settings =
        serde_json::from_value::<volley_core::ball_interpolation::BallStabilizerSettings>(
            source["settings"].clone(),
        )
        .map_err(|e| e.to_string())?;
    settings.validate()?;
    let trajectory = safe_file(&folder, BALL_TRAJECTORY_FILE, MAX_INPUT_BYTES)?;
    let mut motion = read_canonical_ball_motion(
        &trajectory,
        file_sha,
        source_frames,
        count("confidence_frames")?,
        count("observed_frames")?,
    )?;
    motion.points.truncate(frames as usize);
    motion.interpolated.truncate(frames as usize);
    motion
        .rejected_frames
        .retain(|&frame| frame < frames as usize);
    motion.observed_frames = motion
        .points
        .iter()
        .zip(&motion.interpolated)
        .filter(|(point, interpolated)| point.is_some() && !**interpolated)
        .count();
    motion.confidence_frames = motion.observed_frames + motion.rejected_frames.len();
    Ok((motion, settings))
}

pub(crate) fn load_primary_replay(
    state: &AppState,
    project_id: &str,
    video: &str,
    replay_id: &str,
    cancel: &AtomicBool,
) -> Result<StabilizedReplay, String> {
    if !state.writes_enabled {
        return Err("Ball Stabilizer needs an isolated writable runtime".into());
    }
    storage::project_id(project_id).map_err(|e| format!("{e:?}"))?;
    storage::video_name(video).map_err(|e| format!("{e:?}"))?;
    if !opaque_id(replay_id) {
        return Err("Invalid CPU replay ID".into());
    }
    if cancel.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }
    let project = projects::project_root(state).join(project_id);
    safe_folder(&project)?;
    let replay = project.join("native_cpu_replays").join(replay_id);
    safe_folder(&replay)?;
    let manifest: Value = serde_json::from_slice(
        &fs::read(safe_file(&replay, "manifest.json", MAX_MANIFEST_BYTES)?)
            .map_err(|e| format!("Read CPU replay manifest: {e}"))?,
    )
    .map_err(|e| format!("Parse CPU replay manifest: {e}"))?;
    let frames = manifest["frames"]
        .as_u64()
        .filter(|n| *n > 0 && *n <= 48 * 3600 * 30)
        .ok_or("Invalid replay frame count")?;
    let sha = manifest["sha256"]
        .as_str()
        .filter(|v| volley_core::contracts::sha256(v))
        .ok_or("Invalid replay SHA-256")?
        .to_owned();
    if manifest["schema"] != "volley-native-cpu-tracking/1"
        || manifest["state"] != "provisional_tracklets_rebuilt"
        || manifest["project_id"] != project_id
        || manifest["video"] != video
        || manifest["replay_id"] != replay_id
        || manifest["file"] != "tracked_frames.jsonl"
        || manifest["fps"] != 30
        || manifest["touches_confirmed"] != false
        || manifest["track_ids_provisional"] != true
    {
        return Err("Incompatible CPU replay for Ball Stabilizer".into());
    }
    safe_file(&replay, "tracked_frames.jsonl", MAX_INPUT_BYTES)?;
    let scope = verified_primary_ball_mask(&project, &manifest)?
        .and_then(|(_, evidence)| {
            evidence["mask"].get("merged").map(|intervals| {
                let mask = &evidence["mask"];
                let source_frames = mask["source_frame_count"]
                    .as_u64()
                    .ok_or("Missing primary rally frame count")?;
                let intervals: Vec<(u64, u64)> = serde_json::from_value(intervals.clone())
                    .map_err(|_| "Invalid primary rally continuity intervals")?;
                let intervals = align_primary_intervals(&intervals, source_frames, frames)?;
                let timeout = mask["max_without_touch_frames"].as_u64().unwrap_or(
                    volley_core::rally_reconstruction::RallySettings::default()
                        .max_without_touch_frames,
                );
                Ok::<_, String>((intervals, timeout))
            })
        })
        .transpose()?;
    let (computed, settings) = load_primary_ball_trajectory(&project, &manifest, frames)?;
    let continuity = scope
        .as_ref()
        .map(|(intervals, _)| computed.rally_continuity(intervals, settings))
        .transpose()?;
    let (artifact_id, trajectory_sha256) = persist_stabilized_replay(
        &project,
        (project_id, video, replay_id),
        &sha,
        settings,
        &computed,
        cancel,
    )?;
    let artifact_path = project
        .join("native_cpu_ball_stabilizer")
        .join(&artifact_id)
        .join(BALL_TRAJECTORY_FILE);
    let motion = read_canonical_ball_motion(
        &artifact_path,
        &trajectory_sha256,
        frames,
        computed.confidence_frames,
        computed.observed_frames,
    )?;
    Ok(StabilizedReplay {
        source_sha256: sha,
        motion,
        settings,
        artifact_id,
        trajectory_sha256,
        frames,
        project_root: project,
        replay_id: replay_id.to_owned(),
        continuity,
    })
}

/// Rewrite only the derived TouchFrame working copy. All accepted stabilized
/// positions support the motion hypothesis; the original artifact retains provenance.
fn use_stabilized_ball(
    block: &mut [TouchFrame],
    motion: &volley_core::ball_interpolation::StabilizedBallMotion,
) {
    for frame in block {
        let index = frame.frame_index as usize;
        let Some([x, y]) = motion.points.get(index).copied().flatten() else {
            frame.selected_ball = None;
            continue;
        };
        if y < 0.0 {
            frame.selected_ball = None;
            continue;
        }
        let (half_w, half_h) = frame.selected_ball.as_ref().map_or((0.005, 0.005), |ball| {
            let [x1, y1, x2, y2] = ball.bbox_xyxy_norm;
            ((x2 - x1) * 0.5, (y2 - y1) * 0.5)
        });
        frame.selected_ball = Some(TouchBall {
            source_model: volley_core::touch_pipeline::STABILIZED_BALL_SOURCE.into(),
            score: frame
                .selected_ball
                .as_ref()
                .map_or(f64::from(0.55f32), |ball| ball.score),
            bbox_xyxy_norm: [
                (x - half_w).max(0.0),
                (y - half_h).max(0.0),
                (x + half_w).min(1.0),
                (y + half_h).min(1.0),
            ],
        });
    }
}

#[cfg(test)]
mod ball_stabilizer_postprocessing_tests {
    use super::*;

    #[test]
    fn upper_frame_flight_remains_synthetic_and_not_a_visible_touch_box() {
        let row = CanonicalBallFrame {
            frame: 0,
            ball: Some([0.45, -0.12]),
            interpolated: true,
            rejected: false,
        };
        assert!(row.validate(0).is_ok());
        assert!(CanonicalBallFrame {
            interpolated: false,
            ..row.clone()
        }
        .validate(0)
        .is_err());
        for ball in [[-0.1, 0.4], [1.1, 0.4], [0.4, 1.1]] {
            assert!(CanonicalBallFrame {
                ball: Some(ball),
                ..row.clone()
            }
            .validate(0)
            .is_err());
        }
        let motion = volley_core::ball_interpolation::StabilizedBallMotion {
            points: vec![row.ball],
            interpolated: vec![true],
            rejected_frames: vec![],
            flight_refined_frames: Vec::new(),
            confidence_frames: 0,
            observed_frames: 0,
        };
        let mut frames = vec![TouchFrame {
            frame_index: 0,
            players: vec![],
            selected_ball: None,
        }];
        use_stabilized_ball(&mut frames, &motion);
        assert!(frames[0].selected_ball.is_none());
    }

    #[test]
    fn upper_frame_flight_does_not_create_stationary_interval() {
        use volley_core::ball_interpolation::{
            stabilize_ball_motion, BallStabilizerSettings, ScoredBallSample,
        };
        let samples = (0..=48)
            .filter_map(|frame| {
                let t = frame as f64 - 24.0;
                let y = 0.00065 * t * t - 0.12;
                (y >= 0.0).then_some(ScoredBallSample {
                    frame,
                    point: [0.46 - 0.001 * frame as f64, y],
                    confidence: 0.9,
                })
            })
            .collect::<Vec<_>>();
        let motion =
            stabilize_ball_motion(&samples, 49, BallStabilizerSettings::default()).unwrap();
        let intervals =
            crate::cpu_retrack::ball_track::analyze_moving_ball(&motion.points, 1.5, 4.0, 1000)
                .unwrap();
        assert!(intervals.stationary.is_empty());
        assert_eq!(intervals.detected, vec![(1, 47)]);
    }

    #[test]
    fn primary_trajectory_reuse_checks_both_hashes_and_aligns_the_replay_tail() {
        let project = std::env::temp_dir().join(format!("volley-primary-ball-{}", Uuid::new_v4()));
        let job = Uuid::new_v4().simple().to_string();
        let folder = project.join("native_gpu_runs").join(&job);
        fs::create_dir_all(&folder).unwrap();
        let motion = volley_core::ball_interpolation::StabilizedBallMotion {
            points: vec![Some([0.2, 0.5]), Some([0.3, 0.5]), Some([0.4, 0.5])],
            interpolated: vec![false, true, false],
            rejected_frames: vec![],
            flight_refined_frames: Vec::new(),
            confidence_frames: 2,
            observed_frames: 2,
        };
        let checksum = write_ball_trajectory(&folder, &motion, &AtomicBool::new(false)).unwrap();
        let evidence = serde_json::to_vec(&json!({
            "ball_job_id": job,
            "mask": {
                "source_frame_count": 3,
                "ball_stabilizer": {
                    "algorithm": volley_core::ball_interpolation::BALL_STABILIZER_ALGORITHM_VERSION,
                    "settings": volley_core::ball_interpolation::BallStabilizerSettings::default(),
                    "trajectory_sha256": checksum,
                    "confidence_frames": 2,
                    "observed_frames": 2,
                }
            },
        }))
        .unwrap();
        fs::write(folder.join("rally_mask.json"), &evidence).unwrap();
        let mut replay = json!({
            "player_frame_scope_ball_job_id": job,
            "player_frame_scope_sha256": format!("{:x}", Sha256::digest(&evidence)),
        });
        let (reused, _) = load_primary_ball_trajectory(&project, &replay, 2).unwrap();
        assert_eq!(reused.points, motion.points[..2]);
        assert_eq!(reused.interpolated, [false, true]);
        assert_eq!(reused.observed_frames, 1);
        fs::write(folder.join(BALL_TRAJECTORY_FILE), b"invalid").unwrap();
        assert!(load_primary_ball_trajectory(&project, &replay, 2).is_err());
        replay["player_frame_scope_sha256"] = json!("invalid");
        assert_eq!(
            load_primary_ball_trajectory(&project, &replay, 2).unwrap_err(),
            "Primary rally mask changed before Ball Stabilizer reuse"
        );
        fs::remove_dir_all(project).unwrap();
    }

    #[test]
    fn old_primary_ball_version_requires_primary_phase_instead_of_recomputation() {
        let project =
            std::env::temp_dir().join(format!("volley-old-primary-ball-{}", Uuid::new_v4()));
        let job = Uuid::new_v4().simple().to_string();
        let folder = project.join("native_gpu_runs").join(&job);
        fs::create_dir_all(&folder).unwrap();
        for algorithm in [
            "ball_stabilizer_v18",
            "ball_stabilizer_v19",
            "ball_stabilizer_v20",
            "ball_stabilizer_v21",
            "ball_stabilizer_v22",
            "ball_stabilizer_v23",
            "ball_stabilizer_v24",
            "ball_stabilizer_v25",
            "ball_stabilizer_v26",
        ] {
            let evidence = serde_json::to_vec(&json!({
                "ball_job_id":job,
                "mask":{
                    "ball_stabilizer":{"algorithm":algorithm},
                    "touch_detector_sha256":"a".repeat(64)
                }
            }))
            .unwrap();
            fs::write(folder.join("rally_mask.json"), &evidence).unwrap();
            let replay = json!({
                "player_frame_scope_ball_job_id":job,
                "player_frame_scope_sha256":format!("{:x}", Sha256::digest(&evidence))
            });
            assert!(
                load_primary_ball_trajectory(&project, &replay, 30).is_err(),
                "{algorithm}"
            );
            assert!(read_primary_touch_breaks(&project, &replay, 1920, 1080, 30).is_err());
        }
        fs::remove_dir_all(project).unwrap();
    }

    #[test]
    fn primary_trajectory_accepts_large_verified_rally_mask() {
        let project =
            std::env::temp_dir().join(format!("volley-large-primary-ball-{}", Uuid::new_v4()));
        let job = Uuid::new_v4().simple().to_string();
        let folder = project.join("native_gpu_runs").join(&job);
        fs::create_dir_all(&folder).unwrap();
        let frames = 6000;
        let motion = volley_core::ball_interpolation::StabilizedBallMotion {
            points: vec![Some([0.2, 0.5]); frames],
            interpolated: vec![false; frames],
            rejected_frames: vec![],
            flight_refined_frames: Vec::new(),
            confidence_frames: frames,
            observed_frames: frames,
        };
        let checksum = write_ball_trajectory(&folder, &motion, &AtomicBool::new(false)).unwrap();
        let intervals: Vec<[usize; 2]> =
            (0..2000).map(|index| [index * 3, index * 3 + 1]).collect();
        let evidence = serde_json::to_vec(&json!({
            "ball_job_id": job,
            "mask": {
                "source_frame_count": frames,
                "detected": intervals,
                "ball_stabilizer": {
                    "algorithm": volley_core::ball_interpolation::BALL_STABILIZER_ALGORITHM_VERSION,
                    "settings": volley_core::ball_interpolation::BallStabilizerSettings::default(),
                    "trajectory_sha256": checksum,
                    "confidence_frames": frames,
                    "observed_frames": frames,
                }
            },
        }))
        .unwrap();
        assert!(evidence.len() as u64 > MAX_MANIFEST_BYTES);
        fs::write(folder.join("rally_mask.json"), &evidence).unwrap();
        let replay = json!({
            "player_frame_scope_ball_job_id": job,
            "player_frame_scope_sha256": format!("{:x}", Sha256::digest(&evidence)),
        });
        let (reused, _) = load_primary_ball_trajectory(&project, &replay, frames as u64).unwrap();
        assert_eq!(reused.points, motion.points);
        fs::remove_dir_all(project).unwrap();
    }
    #[test]
    fn stabilized_cpu_replay_filters_false_ball_interpolates_gap_and_preserves_sha() {
        let root = std::env::temp_dir().join(format!("volley-stabilizer-cpu-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("tracked_frames.jsonl");
        let mut bytes = Vec::new();
        let mut block = Vec::new();
        for index in 0..63_u64 {
            let x = if index == 20 || (42..=49).contains(&index) {
                0.92
            } else {
                0.2 + index as f64 * 0.003
            };
            let score = if index == 6 { 0.49 } else { 0.93 };
            let ball = if (31..=33).contains(&index) {
                None
            } else {
                Some(json!({"source_model":"vballnet","detection":{
                    "frame_index":index,"class_name":"ball","score":score,
                    "bbox_xyxy_norm":[x-0.005,0.4,x+0.005,0.41]
                }}))
            };
            let row = json!({"frame_index":index,"tracked_players":[],
                "selected_ball":ball,"track_ids_provisional":true,
                "confirmed_athlete_identities":false,"touches_confirmed":false});
            bytes.extend(serde_json::to_vec(&row).unwrap());
            bytes.push(b'\n');
            block.push(TouchFrame {
                frame_index: index,
                players: Vec::new(),
                selected_ball: ball.map(|v| TouchBall {
                    source_model: "vballnet".into(),
                    score: v["detection"]["score"].as_f64().unwrap(),
                    bbox_xyxy_norm: serde_json::from_value(
                        v["detection"]["bbox_xyxy_norm"].clone(),
                    )
                    .unwrap(),
                }),
            });
        }
        fs::write(&path, &bytes).unwrap();
        let samples = block
            .iter()
            .filter_map(|row| {
                let ball = row.selected_ball.as_ref()?;
                let [x1, y1, x2, y2] = ball.bbox_xyxy_norm;
                Some(volley_core::ball_interpolation::ScoredBallSample {
                    frame: row.frame_index as usize,
                    point: [(x1 + x2) * 0.5, (y1 + y2) * 0.5],
                    confidence: ball.score as f32,
                })
            })
            .collect::<Vec<_>>();
        let source_folder = root.join("native_gpu_runs").join("a".repeat(32));
        fs::create_dir_all(&source_folder).unwrap();
        let original_motion = volley_core::ball_interpolation::stabilize_ball_motion(
            &samples,
            63,
            Default::default(),
        )
        .unwrap();
        let trajectory_sha =
            write_ball_trajectory(&source_folder, &original_motion, &AtomicBool::new(false))
                .unwrap();
        let evidence = serde_json::to_vec(&json!({
            "ball_job_id":"a".repeat(32),
            "mask":{"source_frame_count":63,"ball_stabilizer":{
                "algorithm":volley_core::ball_interpolation::BALL_STABILIZER_ALGORITHM_VERSION,
                "settings":volley_core::ball_interpolation::BallStabilizerSettings::default(),
                "trajectory_sha256":trajectory_sha,"confidence_frames":original_motion.confidence_frames,
                "observed_frames":original_motion.observed_frames
            }}
        })).unwrap();
        fs::write(source_folder.join("rally_mask.json"), &evidence).unwrap();
        let replay = json!({"player_frame_scope_ball_job_id":"a".repeat(32),
            "player_frame_scope_sha256":format!("{:x}",Sha256::digest(&evidence))});
        let (motion, _) = load_primary_ball_trajectory(&root, &replay, 63).unwrap();
        for (loaded, saved) in motion.points.iter().zip(&original_motion.points) {
            match (loaded, saved) {
                (Some(a), Some(b)) => assert!((a[0] - b[0]).hypot(a[1] - b[1]) < 1e-12),
                (None, None) => {}
                _ => panic!("Canonical trajectory coverage changed"),
            }
        }
        assert_eq!(motion.interpolated, original_motion.interpolated);
        assert_eq!(motion.rejected_frames, original_motion.rejected_frames);
        assert!(motion.rejected_frames.contains(&20));
        assert!(motion.interpolated[20]);
        for frame in 42..=49 {
            assert!(motion.rejected_frames.contains(&frame));
            assert!(motion.interpolated[frame]);
        }
        for i in 31..=33 {
            assert!(motion.interpolated[i]);
        }
        assert!(motion.points[6].is_some());
        assert!(!motion.interpolated[6]);
        let original = block.clone();
        let mut canonical = motion.clone();
        canonical.points[6] = Some([0.15, 0.25]);
        use_stabilized_ball(&mut block, &canonical);
        let accepted = block[6].selected_ball.as_ref().unwrap();
        let center_x = (accepted.bbox_xyxy_norm[0] + accepted.bbox_xyxy_norm[2]) * 0.5;
        assert!((center_x - 0.15).abs() < 1e-9);
        assert_eq!(
            accepted.source_model,
            volley_core::touch_pipeline::STABILIZED_BALL_SOURCE
        );
        assert!(accepted.passes_ball_score(0.67));
        assert_eq!(
            block[20].selected_ball.as_ref().unwrap().source_model,
            volley_core::touch_pipeline::STABILIZED_BALL_SOURCE
        );
        assert_eq!(
            block[32].selected_ball.as_ref().unwrap().source_model,
            volley_core::touch_pipeline::STABILIZED_BALL_SOURCE
        );
        assert_eq!(block[6].selected_ball.as_ref().unwrap().score, 0.49);
        assert!(
            (original[20].selected_ball.as_ref().unwrap().bbox_xyxy_norm[0] - 0.915).abs() < 1e-9
        );
        assert!(block[20].selected_ball.as_ref().unwrap().bbox_xyxy_norm[0] < 0.4);
        assert!(block[32].selected_ball.is_some());
        assert!(original[32].selected_ball.is_none());
        let mut reflagged = canonical.clone();
        reflagged.interpolated.fill(false);
        let mut same_points = original.clone();
        use_stabilized_ball(&mut same_points, &reflagged);
        assert_eq!(
            serde_json::to_value(&same_points).unwrap(),
            serde_json::to_value(&block).unwrap()
        );
        assert_eq!(
            original[24].selected_ball.as_ref().unwrap().score,
            block[24].selected_ball.as_ref().unwrap().score
        );
        let still_raw = fs::read(&path).unwrap();
        assert_eq!(
            still_raw, bytes,
            "ball stabilizer must not mutate the replay"
        );
        let mut changed = fs::read(source_folder.join(BALL_TRAJECTORY_FILE)).unwrap();
        changed[25] = if changed[25] == b'a' { b'b' } else { b'a' };
        fs::write(source_folder.join(BALL_TRAJECTORY_FILE), changed).unwrap();
        assert!(load_primary_ball_trajectory(&root, &replay, 63).is_err());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn canonical_trajectory_is_immutable_sha_verified_and_source_bound() {
        let root = std::env::temp_dir().join(format!("volley-canonical-ball-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let samples = (0..32usize)
            .filter(|&i| i != 11 && i != 12)
            .map(|i| volley_core::ball_interpolation::ScoredBallSample {
                frame: i,
                point: [0.3 + i as f64 * 0.002, 0.4],
                confidence: 0.95,
            })
            .collect::<Vec<_>>();
        let settings = volley_core::ball_interpolation::BallStabilizerSettings::default();
        let motion =
            volley_core::ball_interpolation::stabilize_ball_motion(&samples, 32, settings).unwrap();
        assert!(motion.interpolated[11]);
        let cancel = AtomicBool::new(false);
        let replay_sha = "a".repeat(64);
        let (id, digest) = persist_stabilized_replay(
            &root,
            ("abc123def456", "match.mp4", &"d".repeat(32)),
            &replay_sha,
            settings,
            &motion,
            &cancel,
        )
        .unwrap();
        let summary = json!({
             "schema":"volley-ball-stabilizer/1","version":volley_core::ball_interpolation::BALL_STABILIZER_ALGORITHM_VERSION,
            "source_replay_id":"d".repeat(32),"source_replay_sha256":replay_sha,
            "artifact_id":id,"trajectory_file":BALL_TRAJECTORY_FILE,
            "trajectory_sha256":digest,"frames":32,"settings":settings,
            "confidence_frames":motion.confidence_frames,"observed_frames":motion.observed_frames,
            "rejected_frames":motion.rejected_frames.len(),
            "interpolated_frames":motion.interpolated.iter().filter(|&&v|v).count()
        });
        let (path, sha) = verified_ball_trajectory(
            &root,
            &summary,
            "abc123def456",
            "match.mp4",
            &"d".repeat(32),
            &replay_sha,
            32,
        )
        .unwrap();
        let restored = read_canonical_ball_motion(
            &path,
            &sha,
            32,
            motion.confidence_frames,
            motion.observed_frames,
        )
        .unwrap();
        assert_eq!(restored.points, motion.points);
        assert_eq!(restored.interpolated, motion.interpolated);
        let manifest_path = root
            .join("native_cpu_ball_stabilizer")
            .join(&id)
            .join("manifest.json");
        let published_manifest: Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        let mut previous_manifest = published_manifest.clone();
        previous_manifest
            .as_object_mut()
            .unwrap()
            .remove("algorithm_version");
        storage::write_json_atomic(&manifest_path, &previous_manifest).unwrap();
        let mut previous_summary = summary.clone();
        previous_summary["version"] = json!("ball_stabilizer_v1");
        assert!(verified_ball_trajectory(
            &root,
            &previous_summary,
            "abc123def456",
            "match.mp4",
            &"d".repeat(32),
            &replay_sha,
            32,
        )
        .is_ok());
        assert!(verified_ball_trajectory(
            &root,
            &summary,
            "abc123def456",
            "match.mp4",
            &"d".repeat(32),
            &replay_sha,
            32,
        )
        .is_err());
        storage::write_json_atomic(&manifest_path, &published_manifest).unwrap();
        let mut v2_manifest = published_manifest.clone();
        v2_manifest["algorithm_version"] = json!("ball_stabilizer_v2");
        storage::write_json_atomic(&manifest_path, &v2_manifest).unwrap();
        let mut v2_summary = summary.clone();
        v2_summary["version"] = json!("ball_stabilizer_v2");
        assert!(verified_ball_trajectory(
            &root,
            &v2_summary,
            "abc123def456",
            "match.mp4",
            &"d".repeat(32),
            &replay_sha,
            32,
        )
        .is_ok());
        assert!(verified_ball_trajectory(
            &root,
            &summary,
            "abc123def456",
            "match.mp4",
            &"d".repeat(32),
            &replay_sha,
            32,
        )
        .is_err());
        storage::write_json_atomic(&manifest_path, &published_manifest).unwrap();
        let mut v3_manifest = published_manifest.clone();
        v3_manifest["algorithm_version"] = json!("ball_stabilizer_v3");
        storage::write_json_atomic(&manifest_path, &v3_manifest).unwrap();
        let mut v3_summary = summary.clone();
        v3_summary["version"] = json!("ball_stabilizer_v3");
        assert!(verified_ball_trajectory(
            &root,
            &v3_summary,
            "abc123def456",
            "match.mp4",
            &"d".repeat(32),
            &replay_sha,
            32,
        )
        .is_ok());
        assert!(verified_ball_trajectory(
            &root,
            &summary,
            "abc123def456",
            "match.mp4",
            &"d".repeat(32),
            &replay_sha,
            32,
        )
        .is_err());
        for version in ["ball_stabilizer_v4", "ball_stabilizer_v5"] {
            let mut older_manifest = published_manifest.clone();
            older_manifest["algorithm_version"] = json!(version);
            storage::write_json_atomic(&manifest_path, &older_manifest).unwrap();
            let mut older_summary = summary.clone();
            older_summary["version"] = json!(version);
            assert!(verified_ball_trajectory(
                &root,
                &older_summary,
                "abc123def456",
                "match.mp4",
                &"d".repeat(32),
                &replay_sha,
                32,
            )
            .is_ok());
        }
        storage::write_json_atomic(&manifest_path, &published_manifest).unwrap();
        assert!(verified_ball_trajectory(
            &root,
            &summary,
            "abc123def456",
            "other.mp4",
            &"d".repeat(32),
            &replay_sha,
            32,
        )
        .is_err());
        let original = fs::read(&path).unwrap();
        let mut tampered = original.clone();
        tampered[2] = if tampered[2] == b'a' { b'b' } else { b'a' };
        fs::write(&path, tampered).unwrap();
        assert!(read_canonical_ball_motion(
            &path,
            &sha,
            32,
            motion.confidence_frames,
            motion.observed_frames,
        )
        .is_err());
        fs::remove_dir_all(root).unwrap();
    }
}

/// Postprocessing-only confidence gate. Never changes raw GPU/replay artifacts.
fn gate_ball_confidence(frames: &mut [TouchFrame], min_score: f64) {
    for frame in frames {
        if frame
            .selected_ball
            .as_ref()
            .is_some_and(|ball| ball.source_model != "vballnet" || ball.score < min_score)
        {
            frame.selected_ball = None;
        }
    }
}

#[cfg(test)]
mod ball_confidence_tests {
    use super::*;

    #[test]
    fn postprocessing_removes_every_vballnet_observation_below_67_percent() {
        let mut frames = [0.08, 0.51, 0.66, 0.67, 0.81]
            .into_iter()
            .enumerate()
            .map(|(frame, score)| TouchFrame {
                frame_index: frame as u64,
                players: Vec::new(),
                selected_ball: Some(TouchBall {
                    source_model: "vballnet".into(),
                    score,
                    bbox_xyxy_norm: [0.3, 0.3, 0.32, 0.32],
                }),
            })
            .collect::<Vec<_>>();
        let raw_copy = frames.clone();
        gate_ball_confidence(&mut frames, 0.67);
        assert_eq!(
            frames
                .iter()
                .map(|f| f.selected_ball.is_some())
                .collect::<Vec<_>>(),
            vec![false, false, false, true, true]
        );
        assert!(raw_copy.iter().all(|f| f.selected_ball.is_some()));
    }
}

fn strong_occluded_launch(event: &PhysicalTouchCandidate) -> bool {
    event.physical_motion_supported
        && event.provisional_track_id.is_some()
        && event.ball_occluded_at_contact
        && event.inferred_body_reach_supported
        && !event.body_contact_supported
        && event.contact_landmark.is_none()
        && event.motion_frame_index == event.frame_index
        && event.probability.is_finite()
        && event.probability >= 0.65
        && event.speed_before_px_frame.is_finite()
        && (0.0..3.0).contains(&event.speed_before_px_frame)
        && event.speed_after_px_frame.is_finite()
        && (14.0..=60.0).contains(&event.speed_after_px_frame)
        && event.velocity_residual_px_frame.is_finite()
        && event.velocity_residual_px_frame >= 14.0
}

fn retain_refined_pose_candidates(events: &mut Vec<PhysicalTouchCandidate>, supported: &[bool]) {
    let mut flags = supported.iter().copied();
    events.retain(|event| flags.next().unwrap_or(false) || strong_occluded_launch(event));
}

#[cfg(test)]
fn retain_pose_confirmed_events(events: &mut Vec<PhysicalTouchCandidate>) {
    events.retain(|event| {
        event.physical_motion_supported
            && event.provisional_track_id.is_some()
            && (event.body_contact_supported && event.contact_landmark.is_some()
                || strong_occluded_launch(event))
    });
}

fn is_launch_departure_echo(
    launch: &PhysicalTouchCandidate,
    departure: &PhysicalTouchCandidate,
    separation: u64,
) -> bool {
    let elapsed = departure.frame_index.saturating_sub(launch.frame_index);
    strong_occluded_launch(launch)
        && departure.frame_index >= launch.frame_index
        && (1..=separation).contains(&elapsed)
        && departure.physical_motion_supported
        && departure.direction_change_deg.is_finite()
        && departure.direction_change_deg < 25.0
        && departure.speed_before_px_frame.is_finite()
        && departure.speed_after_px_frame.is_finite()
        && departure.speed_after_px_frame > departure.speed_before_px_frame + 8.0
        && departure.speed_before_px_frame <= launch.speed_after_px_frame
        && departure.ball_x_px.is_finite()
        && departure.ball_y_px.is_finite()
        && (departure.ball_x_px - launch.ball_x_px).hypot(departure.ball_y_px - launch.ball_y_px)
            <= 16.0 + launch.speed_after_px_frame * elapsed as f64 * 1.45
}

fn separate_ground_contacts(
    events: &mut Vec<PhysicalTouchCandidate>,
    ground: &mut Vec<volley_core::motion::GroundContact>,
) {
    ground.retain(|contact| {
        !events.iter().any(|event| {
            event.frame_index == contact.frame
                && event.body_contact_supported
                && event.contact_landmark.is_some()
                && event.provisional_track_id.is_some()
        })
    });
    events.retain(|event| {
        !ground.iter().any(|contact| {
            contact.frame == event.frame_index
                || (event.frame_index < contact.frame
                    && contact.frame - event.frame_index <= 3
                    && !event.body_contact_supported
                    && event.contact_landmark.is_none()
                    && !event.inferred_body_reach_supported)
                || (event.frame_index < contact.frame
                    && contact.frame - event.frame_index <= 10
                    && event.ball_occluded_at_contact
                    && event.provisional_track_id.is_none()
                    && !event.body_contact_supported)
                || (event.frame_index > contact.frame
                    && event.frame_index - contact.frame <= 10
                    && !event.body_contact_supported)
        })
    });
}

fn source_frame_contains_track(frames: &[TouchFrame], frame_index: u64, track_id: u64) -> bool {
    let Some(first) = frames.first() else {
        return false;
    };
    frame_index
        .checked_sub(first.frame_index)
        .and_then(|offset| usize::try_from(offset).ok())
        .and_then(|offset| frames.get(offset))
        .is_some_and(|frame| {
            frame.frame_index == frame_index
                && frame
                    .players
                    .iter()
                    .any(|player| player.track_id == track_id)
        })
}

#[cfg(test)]
mod source_track_integrity_tests {
    use super::*;

    #[test]
    fn near_hand_overrides_other_players_foot_in_pending_selection() {
        let contact =
            |joint, distance, normalized_distance| volley_core::pose_contact::BodyContact {
                joint_indices: [joint, joint],
                point_px: [320.0 + distance, 144.0],
                distance_px: distance,
                normalized_distance,
            };
        let event = |id, probability, landmark| PhysicalTouchCandidate {
            frame_index: 1086,
            provisional_track_id: Some(id),
            probability,
            ball_x_px: 320.0,
            ball_y_px: 144.0,
            motion_frame_index: 1086,
            direction_change_deg: 90.0,
            speed_before_px_frame: 10.0,
            speed_after_px_frame: 13.0,
            velocity_residual_px_frame: 25.0,
            technique: "unknown_touch",
            action_prediction: None,
            court: None,
            physical_motion_supported: true,
            body_contact_supported: true,
            contact_landmark: Some(landmark),
            contact_pose_sample_frame: None,
            ball_occluded_at_contact: false,
            inferred_body_reach_supported: false,
            athlete_identity_verified: false,
        };
        let foot = event(17, 0.90, contact(15, 1.0, 0.0));
        let hand = event(42, 0.65, contact(9, 9.0, 0.02));
        let mut pending = None;
        assert!(select_pending_touch(&mut pending, foot, 3).is_none());
        assert!(select_pending_touch(&mut pending, hand, 3).is_none());
        assert_eq!(pending.unwrap().provisional_track_id, Some(42));
    }

    fn occluded_launch(frame: u64) -> PhysicalTouchCandidate {
        PhysicalTouchCandidate {
            frame_index: frame,
            provisional_track_id: Some(12),
            probability: 0.82,
            ball_x_px: 637.5,
            ball_y_px: 377.5,
            motion_frame_index: frame,
            direction_change_deg: 0.0,
            speed_before_px_frame: 0.7,
            speed_after_px_frame: 19.2,
            velocity_residual_px_frame: 19.6,
            technique: "unknown_touch",
            action_prediction: None,
            court: None,
            physical_motion_supported: true,
            body_contact_supported: false,
            contact_landmark: None,
            contact_pose_sample_frame: None,
            ball_occluded_at_contact: true,
            inferred_body_reach_supported: true,
            athlete_identity_verified: false,
        }
    }

    #[test]
    fn occluded_rebound_with_unique_forearm_motion_is_dig() {
        let root = std::env::temp_dir().join(format!("volley-touch-pose-{}", uuid::Uuid::new_v4()));
        let mut event = occluded_launch(10);
        event.provisional_track_id = None;
        event.inferred_body_reach_supported = false;
        event.ball_x_px = 0.517 * 1920.0;
        event.ball_y_px = 0.458 * 1080.0;
        event.direction_change_deg = 160.0;
        event.speed_before_px_frame = 15.0;
        event.speed_after_px_frame = 30.0;
        event.velocity_residual_px_frame = 45.0;
        let player = TouchPlayer {
            track_id: 2,
            score: 0.9,
            touch_probability: None,
            bbox_xyxy_norm: [0.51, 0.415, 0.57, 0.585],
        };
        let pose = |frame: u64| {
            let t = (frame as f64 - 6.0) / 8.0;
            let mut k = [[0.0; 3]; 17];
            let points = [
                (0, [0.54, 0.45], [0.55, 0.42]),
                (5, [0.55, 0.48], [0.56, 0.44]),
                (6, [0.54, 0.47], [0.55, 0.43]),
                (7, [0.537, 0.50], [0.546, 0.435]),
                (8, [0.530, 0.49], [0.539, 0.425]),
                (9, [0.524, 0.52], [0.532, 0.43]),
                (10, [0.520, 0.51], [0.528, 0.42]),
                (11, [0.55, 0.52], [0.55, 0.49]),
                (12, [0.54, 0.51], [0.54, 0.49]),
            ];
            for (joint, a, b) in points {
                k[joint] = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, 0.9];
            }
            if frame == 10 {
                k[7] = [0.538, 0.458, 0.9];
                k[8] = [0.533, 0.455, 0.9];
                k[9] = [0.525, 0.458, 0.9];
                k[10] = [0.521, 0.460, 0.9];
            }
            PosePlayer {
                track_id: 2,
                keypoints: k,
                interpolated: false,
            }
        };
        let mut frames = (6..=14)
            .map(|frame_index| {
                let point = match frame_index {
                    6 => Some([0.49, 0.37]),
                    7 => Some([0.50, 0.40]),
                    8 => Some([0.51, 0.42]),
                    11 => Some([0.52, 0.415]),
                    12 => Some([0.518, 0.38]),
                    13 => Some([0.517, 0.35]),
                    14 => Some([0.516, 0.32]),
                    _ => None,
                };
                TouchFrame {
                    frame_index,
                    players: vec![player.clone()],
                    selected_ball: point.map(|[x, y]| TouchBall {
                        source_model: "vballnet".into(),
                        score: 0.9,
                        bbox_xyxy_norm: [x - 0.008, y - 0.014, x + 0.008, y + 0.014],
                    }),
                }
            })
            .collect::<Vec<_>>();
        let mut refined = (6..=14)
            .map(|f| (f, vec![pose(f)]))
            .collect::<BTreeMap<_, _>>();
        let run = |frames: &[TouchFrame], refined: &BTreeMap<u64, Vec<PosePlayer>>| {
            let mut events = vec![event.clone()];
            refine_pose_events_policy(
                &mut events,
                frames,
                (1920, 1080),
                &root,
                "00000000000000000000000000000000",
                TouchSettings::default(),
                None,
                refined,
                &BTreeMap::new(),
                None,
            )
            .unwrap();
            assert_eq!(events.len(), 1);
            events.remove(0)
        };
        let attributed = run(&frames, &refined);
        assert_eq!(attributed.frame_index, 10);
        assert_eq!(attributed.provisional_track_id, Some(2));
        assert_eq!(
            attributed.action_prediction.unwrap().kind,
            volley_core::action_prediction::ActionKind::Dig
        );
        assert!(attributed.body_contact_supported);
        assert!(attributed.ball_occluded_at_contact);
        for f in &mut frames {
            let mut other = player.clone();
            other.track_id = 3;
            f.players.push(other);
            let mut other_pose = pose(f.frame_index);
            other_pose.track_id = 3;
            refined.get_mut(&f.frame_index).unwrap().push(other_pose);
        }
        assert_eq!(run(&frames, &refined).provisional_track_id, None);
        for f in &mut frames {
            if f.frame_index > 10 {
                f.selected_ball = None;
            }
            f.players.retain(|p| p.track_id == 2);
            refined
                .get_mut(&f.frame_index)
                .unwrap()
                .retain(|p| p.track_id == 2);
        }
        assert_eq!(run(&frames, &refined).provisional_track_id, None);
    }

    #[test]
    fn overlapping_passive_player_must_not_steal_one_arm_attack() {
        let root = std::env::temp_dir().join(format!("volley-active-{}", uuid::Uuid::new_v4()));
        let mut event = occluded_launch(10);
        event.provisional_track_id = Some(7);
        event.ball_x_px = 500.0;
        event.ball_y_px = 320.0;
        event.motion_frame_index = 10;
        event.ball_occluded_at_contact = false;
        event.direction_change_deg = 130.0;
        event.velocity_residual_px_frame = 45.0;
        let frames = (0u64..=20)
            .map(|frame_index| {
                let t = (frame_index.min(12) as f64) / 12.0;
                let y = 0.32 - frame_index.abs_diff(10) as f64 * 0.015;
                TouchFrame {
                    frame_index,
                    players: vec![
                        TouchPlayer {
                            track_id: 3,
                            score: 0.9,
                            touch_probability: None,
                            bbox_xyxy_norm: [0.49, 0.40 - 0.05 * t, 0.59, 0.78 - 0.08 * t],
                        },
                        TouchPlayer {
                            track_id: 7,
                            score: 0.9,
                            touch_probability: None,
                            bbox_xyxy_norm: [0.44, 0.20, 0.52, 0.43],
                        },
                    ],
                    selected_ball: Some(TouchBall {
                        source_model: "vballnet".into(),
                        score: 0.9,
                        bbox_xyxy_norm: [0.488, y - 0.012, 0.512, y + 0.012],
                    }),
                }
            })
            .collect::<Vec<_>>();
        let refined = (0u64..=20)
            .map(|frame| {
                let t = frame.min(12) as f64 / 12.0;
                let mut active = [[0.0; 3]; 17];
                let mut still = [[0.0; 3]; 17];
                for (i, x, y0, y1) in [
                    (0, 0.54, 0.46, 0.40),
                    (5, 0.51, 0.51, 0.46),
                    (6, 0.56, 0.51, 0.46),
                    (7, 0.50, 0.49, 0.40),
                    (8, 0.57, 0.58, 0.54),
                    (9, 0.50, 0.52, 0.36),
                    (10, 0.58, 0.62, 0.60),
                ] {
                    active[i] = [x, y0 + (y1 - y0) * t, 0.9];
                }
                for (i, x, y) in [
                    (0, 0.47, 0.23),
                    (5, 0.48, 0.27),
                    (6, 0.45, 0.27),
                    (7, 0.49, 0.30),
                    (8, 0.46, 0.30),
                    (9, 0.50, 0.32),
                    (10, 0.47, 0.33),
                ] {
                    still[i] = [x, y, 0.9];
                }
                (
                    frame,
                    vec![
                        PosePlayer {
                            track_id: 3,
                            keypoints: active,
                            interpolated: false,
                        },
                        PosePlayer {
                            track_id: 7,
                            keypoints: still,
                            interpolated: false,
                        },
                    ],
                )
            })
            .collect::<BTreeMap<_, _>>();
        let run = |frames: &[TouchFrame],
                   refined: &BTreeMap<u64, Vec<PosePlayer>>,
                   eligible: &BTreeMap<u64, Vec<u64>>| {
            let mut events = vec![event.clone()];
            refine_pose_events_policy(
                &mut events,
                frames,
                (1000, 1000),
                &root,
                "00000000000000000000000000000000",
                TouchSettings::default(),
                None,
                refined,
                eligible,
                None,
            )
            .unwrap();
            events.remove(0)
        };
        let result = run(&frames, &refined, &BTreeMap::new());
        assert_eq!(result.provisional_track_id, Some(3));
        assert_eq!(
            result.action_prediction.unwrap().kind,
            volley_core::action_prediction::ActionKind::Attack
        );
        assert!(result.body_contact_supported);
        assert_eq!(
            run(&frames, &refined, &BTreeMap::from([(10, vec![7])])).provisional_track_id,
            Some(7)
        );
        // A walking bystander is not an active hitter. Preserve the same
        // contact-time overlap while translating their whole skeleton.
        let mut walking_frames = frames.clone();
        let mut walking_poses = refined.clone();
        for row in &mut walking_frames {
            let dx = (row.frame_index as f64 - 10.0) * 0.006;
            let player = row.players.iter_mut().find(|p| p.track_id == 7).unwrap();
            player.bbox_xyxy_norm[0] += dx;
            player.bbox_xyxy_norm[2] += dx;
            let pose = walking_poses
                .get_mut(&row.frame_index)
                .unwrap()
                .iter_mut()
                .find(|p| p.track_id == 7)
                .unwrap();
            for point in &mut pose.keypoints {
                if point[2] > 0.0 {
                    point[0] += dx;
                }
            }
        }
        let result = run(&walking_frames, &walking_poses, &BTreeMap::new());
        assert_eq!(
            result.provisional_track_id,
            Some(3),
            "walking passive player stole contact"
        );
        let mut frozen = refined.clone();
        let initial = frozen[&0][0].keypoints;
        for row in frozen.values_mut() {
            row[0].keypoints = initial;
        }
        assert_eq!(
            run(&frames, &frozen, &BTreeMap::new()).provisional_track_id,
            Some(7)
        );
        let mut synthetic = refined.clone();
        for row in synthetic.values_mut() {
            row[0].interpolated = true;
        }
        let synthetic_poses = synthetic
            .into_iter()
            .map(|(frame_index, players)| PoseFrame {
                frame_index,
                players,
            })
            .collect::<Vec<_>>();
        assert!(overlapping_active_contact(
            &event,
            &frames,
            &synthetic_poses,
            7,
            (1000, 1000),
            TouchSettings::default(),
            None
        )
        .is_none());
    }
    #[test]
    fn overlapping_bent_arms_must_not_steal_an_extended_forearm_receive() {
        let root = std::env::temp_dir().join(format!("volley-forearm-{}", uuid::Uuid::new_v4()));
        let mut event = occluded_launch(10);
        event.provisional_track_id = Some(7);
        event.ball_x_px = 500.0;
        event.ball_y_px = 500.0;
        event.ball_occluded_at_contact = false;
        event.direction_change_deg = 160.0;
        event.velocity_residual_px_frame = 45.0;
        let frames = (0u64..=20)
            .map(|frame_index| {
                let y = 0.50 - frame_index.abs_diff(10) as f64 * 0.015;
                TouchFrame {
                    frame_index,
                    players: vec![
                        TouchPlayer {
                            track_id: 3,
                            score: 0.9,
                            touch_probability: None,
                            bbox_xyxy_norm: [0.35, 0.34, 0.55, 0.62],
                        },
                        TouchPlayer {
                            track_id: 7,
                            score: 0.9,
                            touch_probability: None,
                            bbox_xyxy_norm: [0.48, 0.46, 0.62, 0.76],
                        },
                    ],
                    selected_ball: Some(TouchBall {
                        source_model: "vballnet".into(),
                        score: 0.9,
                        bbox_xyxy_norm: [0.488, y - 0.012, 0.512, y + 0.012],
                    }),
                }
            })
            .collect::<Vec<_>>();
        let refined = (0u64..=20)
            .map(|frame| {
                let t = (frame as f64 - 10.0) / 10.0;
                let mut active = [[0.0; 3]; 17];
                let mut other = [[0.0; 3]; 17];
                let wrist = [0.482 + t * 0.075, 0.477 - t * 0.025];
                active[5] = [0.40, 0.40, 0.9];
                active[7] = [(0.40 + wrist[0]) * 0.5, (0.40 + wrist[1]) * 0.5, 0.9];
                active[9] = [wrist[0], wrist[1], 0.9];
                for (j, x, y) in [
                    (0, 0.40, 0.37),
                    (6, 0.37, 0.40),
                    (8, 0.38, 0.45),
                    (10, 0.39, 0.50),
                    (11, 0.40, 0.53),
                    (12, 0.37, 0.53),
                ] {
                    active[j] = [x, y, 0.9];
                }
                for (j, x, y) in [
                    (0, 0.54, 0.47),
                    (5, 0.50, 0.503),
                    (6, 0.57, 0.51),
                    (7, 0.49, 0.55),
                    (8, 0.59, 0.56),
                    (9, 0.53 + t * 0.065, 0.53 + t * 0.045),
                    (10, 0.55 - t * 0.070, 0.54),
                    (11, 0.52, 0.63),
                    (12, 0.57, 0.63),
                ] {
                    other[j] = [x, y, 0.9];
                }
                (
                    frame,
                    vec![
                        PosePlayer {
                            track_id: 3,
                            keypoints: active,
                            interpolated: false,
                        },
                        PosePlayer {
                            track_id: 7,
                            keypoints: other,
                            interpolated: false,
                        },
                    ],
                )
            })
            .collect::<BTreeMap<_, _>>();
        let run = |refined: &BTreeMap<u64, Vec<PosePlayer>>, eligible: &BTreeMap<u64, Vec<u64>>| {
            let mut events = vec![event.clone()];
            refine_pose_events_policy(
                &mut events,
                &frames,
                (1000, 1000),
                &root,
                "00000000000000000000000000000000",
                TouchSettings::default(),
                None,
                refined,
                eligible,
                None,
            )
            .unwrap();
            events.remove(0)
        };
        let result = run(&refined, &BTreeMap::new());
        assert_eq!(result.provisional_track_id, Some(3));
        assert_eq!(
            result.action_prediction.unwrap().kind,
            volley_core::action_prediction::ActionKind::Dig
        );
        assert!(result
            .contact_landmark
            .unwrap()
            .joint_indices
            .iter()
            .all(|&j| j == 7 || j == 9));
        let mut sparse = frames.clone();
        for row in &mut sparse {
            if row.frame_index == 10 {
                row.selected_ball.as_mut().unwrap().score = 0.13;
            } else {
                row.selected_ball = None;
            }
        }
        let mut events = vec![event.clone()];
        refine_pose_events_policy(
            &mut events,
            &sparse,
            (1000, 1000),
            &root,
            "00000000000000000000000000000000",
            TouchSettings::default(),
            None,
            &refined,
            &BTreeMap::new(),
            None,
        )
        .unwrap();
        assert_eq!(events[0].provisional_track_id, Some(3));
        assert_eq!(
            events[0].action_prediction.as_ref().unwrap().kind,
            volley_core::action_prediction::ActionKind::Dig
        );
        let frozen = refined
            .iter()
            .map(|(&at, row)| {
                let mut row = row.clone();
                row[0].keypoints = refined[&10][0].keypoints;
                (at, row)
            })
            .collect::<BTreeMap<_, _>>();
        assert_eq!(run(&frozen, &BTreeMap::new()).provisional_track_id, Some(7));
        assert_eq!(
            run(&refined, &BTreeMap::from([(10, vec![7])])).provisional_track_id,
            Some(7)
        );
    }

    #[test]
    fn overlapping_passive_player_must_not_steal_bilateral_set() {
        let root = std::env::temp_dir().join(format!("volley-overlap-{}", uuid::Uuid::new_v4()));
        let mut event = occluded_launch(10);
        event.provisional_track_id = Some(7);
        event.ball_x_px = 500.0;
        event.ball_y_px = 320.0;
        event.motion_frame_index = 10;
        event.ball_occluded_at_contact = false;
        event.inferred_body_reach_supported = false;
        event.direction_change_deg = 125.0;
        event.velocity_residual_px_frame = 45.0;
        let setter = TouchPlayer {
            track_id: 3,
            score: 0.9,
            touch_probability: None,
            bbox_xyxy_norm: [0.44, 0.30, 0.56, 0.70],
        };
        let passive = TouchPlayer {
            track_id: 7,
            score: 0.9,
            touch_probability: None,
            bbox_xyxy_norm: [0.43, 0.20, 0.52, 0.43],
        };
        let frames = (6u64..=14)
            .map(|frame_index| {
                let y = 0.32 - (frame_index.abs_diff(10) as f64) * 0.025;
                TouchFrame {
                    frame_index,
                    players: vec![setter.clone(), passive.clone()],
                    selected_ball: Some(TouchBall {
                        source_model: "vballnet".into(),
                        score: 0.9,
                        bbox_xyxy_norm: [0.488, y - 0.012, 0.512, y + 0.012],
                    }),
                }
            })
            .collect::<Vec<_>>();
        let mut refined = (6..=14)
            .map(|frame: u64| {
                let t = (frame as f64 - 6.0) / 8.0;
                let mut active = [[0.0; 3]; 17];
                let mut still = [[0.0; 3]; 17];
                for (i, x, y0, y1) in [
                    (0, 0.50, 0.365, 0.35),
                    (5, 0.47, 0.42, 0.405),
                    (6, 0.53, 0.42, 0.405),
                    (7, 0.48, 0.41, 0.32),
                    (8, 0.54, 0.44, 0.33),
                    (9, 0.50, 0.39, 0.29),
                    (10, 0.525, 0.42, 0.30),
                ] {
                    active[i] = [x, y0 + (y1 - y0) * t, 0.9];
                }
                for (i, x, y) in [
                    (0, 0.47, 0.23),
                    (5, 0.48, 0.27),
                    (6, 0.45, 0.27),
                    (7, 0.49, 0.30),
                    (8, 0.46, 0.30),
                    (9, 0.50, 0.32),
                    (10, 0.47, 0.33),
                ] {
                    still[i] = [x, y, 0.9];
                }
                (
                    frame,
                    vec![
                        PosePlayer {
                            track_id: 3,
                            keypoints: active,
                            interpolated: false,
                        },
                        PosePlayer {
                            track_id: 7,
                            keypoints: still,
                            interpolated: false,
                        },
                    ],
                )
            })
            .collect::<BTreeMap<_, _>>();
        let run = |frames: &[TouchFrame],
                   refined: &BTreeMap<u64, Vec<PosePlayer>>,
                   eligible: &BTreeMap<u64, Vec<u64>>| {
            let mut events = vec![event.clone()];
            refine_pose_events_policy(
                &mut events,
                frames,
                (1000, 1000),
                &root,
                "00000000000000000000000000000000",
                TouchSettings::default(),
                None,
                refined,
                eligible,
                None,
            )
            .unwrap();
            events.remove(0)
        };
        let result = run(&frames, &refined, &BTreeMap::new());
        assert_eq!(result.provisional_track_id, Some(3));
        assert_eq!(
            result.action_prediction.unwrap().kind,
            volley_core::action_prediction::ActionKind::OverheadPass
        );
        assert!(result.body_contact_supported);
        assert_eq!(
            run(&frames, &refined, &BTreeMap::from([(10, vec![7])])).provisional_track_id,
            Some(7)
        );
        let mut ambiguous_frames = frames.clone();
        let mut ambiguous_poses = refined.clone();
        for row in &mut ambiguous_frames {
            let mut other = setter.clone();
            other.track_id = 8;
            row.players.push(other);
            let poses = ambiguous_poses.get_mut(&row.frame_index).unwrap();
            let mut other_pose = poses[0].clone();
            other_pose.track_id = 8;
            poses.push(other_pose);
        }
        assert_eq!(
            run(&ambiguous_frames, &ambiguous_poses, &BTreeMap::new()).provisional_track_id,
            Some(7)
        );
        let mut unmeasured = refined.clone();
        unmeasured.get_mut(&10).unwrap()[0].interpolated = true;
        let unmeasured_poses = unmeasured
            .into_iter()
            .map(|(frame_index, players)| PoseFrame {
                frame_index,
                players,
            })
            .collect::<Vec<_>>();
        assert!(overlapping_overhead_release(
            &event,
            &frames,
            &unmeasured_poses,
            7,
            (1000, 1000),
            TouchSettings::default(),
            None
        )
        .is_none());
        let frozen = refined[&10][0].keypoints;
        for row in refined.values_mut() {
            row[0].keypoints = frozen;
        }
        assert_eq!(
            run(&frames, &refined, &BTreeMap::new()).provisional_track_id,
            Some(7)
        );
    }

    #[test]
    fn measured_pose_rejects_distant_geometry_assignment() {
        let root = std::env::temp_dir().join(format!("volley-touch-pose-{}", uuid::Uuid::new_v4()));
        let mut event = occluded_launch(10);
        event.provisional_track_id = Some(18);
        event.ball_x_px = 960.0;
        event.ball_y_px = 450.0;
        event.ball_occluded_at_contact = false;
        event.inferred_body_reach_supported = false;
        event.direction_change_deg = 172.0;
        event.velocity_residual_px_frame = 32.0;
        let player = TouchPlayer {
            track_id: 18,
            score: 0.9,
            touch_probability: None,
            bbox_xyxy_norm: [0.50, 0.48, 0.54, 0.67],
        };
        let mut frame = TouchFrame {
            frame_index: 10,
            players: vec![player],
            selected_ball: Some(TouchBall {
                source_model: "vballnet".into(),
                score: 0.9,
                bbox_xyxy_norm: [0.495, 445.0 / 1080.0, 0.505, 455.0 / 1080.0],
            }),
        };
        let points = std::array::from_fn(|i| [0.52, 0.49 + i as f64 * 0.01, 0.95]);
        let mut refined = BTreeMap::from([(
            10,
            vec![PosePlayer {
                track_id: 18,
                keypoints: points,
                interpolated: false,
            }],
        )]);
        let mut events = vec![event.clone()];
        refine_pose_events_policy(
            &mut events,
            std::slice::from_ref(&frame),
            (1920, 1080),
            &root,
            "00000000000000000000000000000000",
            TouchSettings::default(),
            None,
            &refined,
            &BTreeMap::new(),
            None,
        )
        .unwrap();
        assert_eq!(events.len(), 1);
        assert!(events[0].physical_motion_supported);
        assert_eq!(events[0].provisional_track_id, None);
        frame.players.push(TouchPlayer {
            track_id: 21,
            score: 0.8,
            touch_probability: None,
            bbox_xyxy_norm: [0.485, 0.40, 0.515, 0.55],
        });
        let mut near = [[0.50, 0.48, 0.95]; 17];
        near[9] = [0.50, 450.0 / 1080.0, 0.95];
        refined.get_mut(&10).unwrap().push(PosePlayer {
            track_id: 21,
            keypoints: near,
            interpolated: false,
        });
        let mut events = vec![event];
        refine_pose_events_policy(
            &mut events,
            &[frame],
            (1920, 1080),
            &root,
            "00000000000000000000000000000000",
            TouchSettings::default(),
            None,
            &refined,
            &BTreeMap::new(),
            None,
        )
        .unwrap();
        assert_eq!(events[0].provisional_track_id, Some(21));
        assert!(events[0].body_contact_supported);
    }
    #[test]
    fn pose_refinement_keeps_only_pose_support_or_strong_occluded_impact() {
        let launch = occluded_launch(651);
        let mut weak = occluded_launch(652);
        weak.ball_occluded_at_contact = false;
        let mut supported = occluded_launch(660);
        supported.ball_occluded_at_contact = false;
        supported.inferred_body_reach_supported = false;
        supported.body_contact_supported = true;
        supported.contact_landmark = Some(volley_core::pose_contact::BodyContact {
            joint_indices: [9, 9],
            point_px: [637.5, 322.5],
            distance_px: 5.0,
            normalized_distance: 0.04,
        });
        let mut events = vec![launch, weak, supported];
        retain_refined_pose_candidates(&mut events, &[false, false, true]);
        assert_eq!(
            events
                .iter()
                .map(|event| event.frame_index)
                .collect::<Vec<_>>(),
            vec![651, 660]
        );
    }

    #[test]
    fn inferred_impact_with_real_stable_launch_survives_pose_requirement() {
        let launch = occluded_launch(651);
        let mut events = vec![launch.clone()];
        retain_pose_confirmed_events(&mut events);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].frame_index, 651);
        assert!(!events[0].body_contact_supported);
        for change in 0..7 {
            let mut weaker = launch.clone();
            match change {
                0 => weaker.ball_occluded_at_contact = false,
                1 => weaker.inferred_body_reach_supported = false,
                2 => weaker.speed_before_px_frame = 4.0,
                3 => weaker.speed_after_px_frame = 8.0,
                4 => weaker.velocity_residual_px_frame = 5.0,
                5 => weaker.provisional_track_id = None,
                _ => weaker.physical_motion_supported = false,
            }
            let mut results = vec![weaker];
            retain_pose_confirmed_events(&mut results);
            assert!(results.is_empty(), "invalid launch variant {change}");
        }
    }

    #[test]
    fn next_frame_pose_departure_does_not_replace_occluded_launch_time() {
        let launch = occluded_launch(651);
        let mut departure = occluded_launch(654);
        departure.ball_y_px = 322.5;
        departure.ball_occluded_at_contact = false;
        departure.inferred_body_reach_supported = false;
        departure.body_contact_supported = true;
        departure.contact_landmark = Some(volley_core::pose_contact::BodyContact {
            joint_indices: [9, 9],
            point_px: [637.5, 322.5],
            distance_px: 5.0,
            normalized_distance: 0.04,
        });
        departure.direction_change_deg = 7.8;
        departure.speed_before_px_frame = 8.5;
        departure.speed_after_px_frame = 31.1;
        departure.velocity_residual_px_frame = 31.3;
        departure.probability = 0.77;
        let mut pending = None;
        assert!(select_pending_touch(&mut pending, launch, 3).is_none());
        assert!(select_pending_touch(&mut pending, departure, 3).is_none());
        assert_eq!(pending.as_ref().unwrap().frame_index, 651);
        let independent = occluded_launch(660);
        assert_eq!(
            select_pending_touch(&mut pending, independent, 3)
                .unwrap()
                .frame_index,
            651
        );
    }

    #[test]
    fn reconstructed_player_does_not_authorize_missing_source_track() {
        let mut original = (100..103)
            .map(|frame_index| TouchFrame {
                frame_index,
                players: Vec::new(),
                selected_ball: None,
            })
            .collect::<Vec<_>>();
        let player = TouchPlayer {
            track_id: 17,
            score: 0.9,
            bbox_xyxy_norm: [0.30, 0.20, 0.40, 0.70],
            touch_probability: None,
        };
        original[0].players.push(player.clone());
        original[2].players.push(player);
        let interpolated = reconstruct_track_gaps(&original);
        assert!(interpolated[1].players.iter().any(|p| p.track_id == 17));
        assert!(source_frame_contains_track(&original, 100, 17));
        assert!(source_frame_contains_track(&original, 102, 17));
        assert!(!source_frame_contains_track(&original, 101, 17));
        assert!(!source_frame_contains_track(&original, 100, 18));
        assert!(!source_frame_contains_track(&original, 99, 17));
        assert!(!source_frame_contains_track(&original, 103, 17));
    }
}

fn previous_touch_side(
    previous: Option<(u64, Option<volley_core::court_geometry::CourtSide>)>,
    current: u64,
    windows: &[(u64, u64)],
    rally_starts: &[u64],
    ground_contacts: &[volley_core::motion::GroundContact],
) -> Option<volley_core::court_geometry::CourtSide> {
    previous.and_then(|(frame, side)| {
        let between = |boundary: u64| frame < boundary && boundary <= current;
        (frame < current
            && windows
                .iter()
                .any(|&(first, last)| first <= frame && current <= last)
            && !rally_starts.iter().copied().any(between)
            && !ground_contacts.iter().any(|ground| between(ground.frame)))
        .then_some(side)
        .flatten()
    })
}

#[cfg(test)]
#[test]
fn block_context_never_crosses_rally_or_ground_boundaries() {
    use volley_core::{court_geometry::CourtSide, motion::GroundContact};
    let prior = Some((10, Some(CourtSide::Near)));
    let windows = [(0, 40)];
    assert_eq!(
        previous_touch_side(prior, 30, &windows, &[0], &[]),
        Some(CourtSide::Near)
    );
    assert_eq!(
        previous_touch_side(prior, 30, &[(0, 20), (25, 40)], &[], &[]),
        None
    );
    assert_eq!(previous_touch_side(prior, 30, &windows, &[20], &[]), None);
    let ground = GroundContact {
        frame: 20,
        position: [0.5, 0.5],
        landing: "out".into(),
    };
    assert_eq!(
        previous_touch_side(prior, 30, &windows, &[], &[ground]),
        None
    );
    assert_eq!(
        previous_touch_side(Some((10, None)), 30, &windows, &[], &[]),
        None
    );
}

#[expect(clippy::too_many_arguments)]
fn emit_contextual_touch(
    writer: &mut BufWriter<std::fs::File>,
    hash: &mut Sha256,
    mut event: PhysicalTouchCandidate,
    previous: &mut Option<(u64, Option<volley_core::court_geometry::CourtSide>)>,
    windows: &[(u64, u64)],
    rally_starts: &[u64],
    ground_contacts: &[volley_core::motion::GroundContact],
    court: Option<&CourtTransform>,
    net: Option<[[f64; 2]; 2]>,
    dimensions: (u32, u32),
) -> Result<bool, String> {
    let prior_side = previous_touch_side(
        *previous,
        event.frame_index,
        windows,
        rally_starts,
        ground_contacts,
    );
    let ball_point = [
        event.ball_x_px / f64::from(dimensions.0),
        event.ball_y_px / f64::from(dimensions.1),
    ];
    let net_contact = court.is_some_and(|c| c.supports_net_contact(ball_point))
        && volley_core::court_geometry::observed_net_contact(net, ball_point);
    court_touch::reconcile_block_origin(&mut event, prior_side, net_contact);
    *previous = Some((event.frame_index, event.court.map(|c| c.side)));
    emit_record(writer, hash, &event)?;
    Ok(event.action_prediction.is_some())
}

fn emit_record(
    writer: &mut BufWriter<std::fs::File>,
    hash: &mut Sha256,
    event: &PhysicalTouchCandidate,
) -> Result<(), String> {
    let mut bytes =
        serde_json::to_vec(event).map_err(|e| format!("Serialize motion-backed touch: {e}"))?;
    bytes.push(b'\n');
    writer
        .write_all(&bytes)
        .map_err(|e| format!("Write CPU touch: {e}"))?;
    hash.update(&bytes);
    Ok(())
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct InitialServeProposal {
    rally_start_frame: u64,
    trajectory_start_frame: Option<u64>,
    #[serde(skip)]
    first_crossing_frame: Option<u64>,
    #[serde(skip)]
    opening_reception: Option<volley_core::motion::TrajectoryBreak>,
    provisional_track_id: Option<u64>,
    kind: &'static str,
    identity_verified: bool,
    source: &'static str,
}

pub(crate) const INITIAL_SERVE_ATTRIBUTION_VERSION: &str = "calibrated_consistent_opening_v15";
pub(crate) const INITIAL_SERVE_SEARCH_FRAMES: u64 = 50;
pub(crate) const INITIAL_SERVE_FLIGHT_FRAMES: u64 = 120;
pub(crate) const INITIAL_SERVE_CONTACT_FRAMES: u64 = 5;

fn unique_post_serve_entry(
    frames: &[TouchFrame],
    rally_start: u64,
    launch_frame: u64,
    matches_origin: impl Fn(u64) -> bool,
    allow_interior_entry: bool,
) -> Option<u64> {
    let mut tracks = BTreeMap::<u64, Vec<(u64, [f64; 4])>>::new();
    for frame in frames.iter().filter(|frame| {
        frame.frame_index >= rally_start
            && (allow_interior_entry || frame.frame_index < launch_frame.saturating_add(90))
    }) {
        for player in &frame.players {
            tracks
                .entry(player.track_id)
                .or_default()
                .push((frame.frame_index, player.bbox_xyxy_norm));
        }
    }
    let mut candidates = tracks.into_iter().filter_map(|(id, samples)| {
        if !matches_origin(id) {
            return None;
        }
        let first_visible = samples.first()?.0;
        let &(first_frame, first) = samples.iter().find(|(frame, _)| *frame >= launch_frame)?;
        let new_entry = first_visible > launch_frame;
        let edge = first[0] <= 0.02 || first[2] >= 0.98 || first[1] <= 0.02 || first[3] >= 0.98;
        if !edge && !(new_entry && allow_interior_entry) {
            return None;
        }
        let center = |bbox: [f64; 4]| [(bbox[0] + bbox[2]) * 0.5, (bbox[1] + bbox[3]) * 0.5];
        let initial = center(first);
        let mut observations = 0;
        let mut last_frame = first_frame;
        let mut entered = false;
        for &(frame, bbox) in samples
            .iter()
            .skip_while(|(frame, _)| *frame < first_frame)
            .take_while(|(frame, _)| *frame <= first_frame.saturating_add(30))
        {
            observations += 1;
            last_frame = frame;
            let current = center(bbox);
            entered |= (first[0] <= 0.02 && current[0] - initial[0] >= 0.05)
                || (first[2] >= 0.98 && initial[0] - current[0] >= 0.05)
                || (first[1] <= 0.02 && current[1] - initial[1] >= 0.05)
                || (first[3] >= 0.98 && initial[1] - current[1] >= 0.05);
        }
        ((allow_interior_entry && new_entry)
            || (observations >= 8 && last_frame.saturating_sub(first_frame) >= 10 && entered))
            .then_some((id, first_frame, entered))
    });
    if allow_interior_entry {
        return candidates
            .min_by_key(|&(id, frame, entered)| (!entered, frame, id))
            .map(|(id, _, _)| id);
    }
    let (id, _, _) = candidates.next()?;
    candidates.next().is_none().then_some(id)
}
fn visible_serve_strikers(
    frames: &[TouchFrame],
    poses: &[PoseFrame],
    launch: u64,
    dimensions: (u32, u32),
    settings: TouchSettings,
) -> BTreeSet<u64> {
    let (width, height) = dimensions;
    let (w, h) = (f64::from(width), f64::from(height));
    let mut strikers = BTreeSet::new();
    for current in frames.iter().filter(|f| {
        (launch..launch.saturating_add(INITIAL_SERVE_CONTACT_FRAMES)).contains(&f.frame_index)
            && f.selected_ball
                .as_ref()
                .is_some_and(|b| b.is_trajectory_point())
    }) {
        for player in &current.players {
            let id = player.track_id;
            let Some((_, contact, _)) = pose_contact_from_nearby_sample(
                frames, poses, current, id, width, height, settings,
            ) else {
                continue;
            };
            let Some(wrist) = [9usize, 10]
                .into_iter()
                .find(|&joint| contact.joint_indices.contains(&(joint as u8)))
            else {
                continue;
            };
            let shoulder = wrist - 4;
            let arm = |pose: &PosePlayer| {
                let a = pose.keypoints[wrist];
                let b = pose.keypoints[shoulder];
                (a.iter()
                    .chain(b.iter())
                    .all(|v| v.is_finite() && (0.0..=1.0).contains(v))
                    && a[2].min(b[2]) >= settings.pose_min_confidence)
                    .then_some([(a[0] - b[0]) * w, (a[1] - b[1]) * h])
            };
            let sample = |row: &PoseFrame| {
                row.players
                    .iter()
                    .find(|p| p.track_id == id && !p.interpolated)
                    .and_then(arm)
            };
            let before = poses.iter().rev().find_map(|row| {
                (row.frame_index <= current.frame_index
                    && current.frame_index - row.frame_index <= 12)
                    .then(|| sample(row))
                    .flatten()
            });
            let after = poses.iter().find_map(|row| {
                (row.frame_index > current.frame_index
                    && row.frame_index - current.frame_index <= 12)
                    .then(|| sample(row))
                    .flatten()
            });
            let Some((before, after)) = before.zip(after) else {
                continue;
            };
            let height_px = (player.bbox_xyxy_norm[3] - player.bbox_xyxy_norm[1]) * h;
            if (after[0] - before[0]).hypot(after[1] - before[1]) < height_px * 0.06 {
                continue;
            }
            let departing = frames
                .iter()
                .filter(|f| {
                    f.frame_index > current.frame_index.saturating_add(1)
                        && f.frame_index <= current.frame_index.saturating_add(8)
                })
                .filter_map(|f| f.selected_ball.as_ref())
                .filter(|b| b.passes_ball_score(settings.min_ball_score))
                .any(|b| {
                    let [x1, y1, x2, y2] = b.bbox_xyxy_norm;
                    let distance = ((x1 + x2) * 0.5 * w - contact.point_px[0])
                        .hypot((y1 + y2) * 0.5 * h - contact.point_px[1]);
                    distance > contact.distance_px + height_px * 0.10
                });
            if departing {
                strikers.insert(id);
            }
        }
    }
    strikers
}

#[cfg(test)]
fn calibrated_serve_origin(
    frames: &[TouchFrame],
    rally_start: u64,
    court: &CourtTransform,
    min_score: f64,
) -> Option<(u64, CourtSide)> {
    calibrated_serve_flight(frames, rally_start, court, min_score)
        .map(|(launch, side, _)| (launch, side))
}

fn calibrated_serve_flight(
    frames: &[TouchFrame],
    rally_start: u64,
    court: &CourtTransform,
    min_score: f64,
) -> Option<(u64, CourtSide, u64)> {
    use volley_core::{
        ball_interpolation::StabilizedBallMotion,
        rally_reconstruction::serve_flight::ServeFlightDetector,
    };
    let end = frames.last()?.frame_index.checked_sub(rally_start)?;
    if end >= INITIAL_SERVE_FLIGHT_FRAMES {
        return None;
    }
    let mut points = vec![None; end as usize + 1];
    let mut interpolated = vec![false; points.len()];
    let mut observed = 0;
    for frame in frames {
        let index = frame.frame_index.checked_sub(rally_start)? as usize;
        let Some(ball) = frame.selected_ball.as_ref() else {
            continue;
        };
        let synthetic = ball.source_model == volley_core::touch_pipeline::INTERPOLATED_BALL_SOURCE;
        if !ball.passes_ball_score(min_score) {
            continue;
        }
        let [x1, y1, x2, y2] = ball.bbox_xyxy_norm;
        points[index] = Some([(x1 + x2) * 0.5, (y1 + y2) * 0.5]);
        interpolated[index] = synthetic;
        observed += usize::from(!synthetic);
    }
    let motion = StabilizedBallMotion {
        points,
        interpolated,
        rejected_frames: Vec::new(),
        flight_refined_frames: Vec::new(),
        confidence_frames: observed,
        observed_frames: observed,
    };
    let (launch, side, crossing) =
        ServeFlightDetector::new(court)?.opening_flight(&motion, (0, end), 0)?;
    Some((rally_start + launch, side, rally_start + crossing))
}

fn serve_attribution_origin(
    frames: &[TouchFrame],
    rally_start: u64,
    court: &CourtTransform,
    min_score: f64,
    flight: Option<(u64, CourtSide, u64)>,
) -> Option<(u64, CourtSide, Option<u64>)> {
    let flight_origin = flight.map(|(launch, side, crossing)| (launch, side, Some(crossing)));
    let mut depths = frames
        .iter()
        .filter(|frame| {
            (rally_start..rally_start.saturating_add(INITIAL_SERVE_SEARCH_FRAMES))
                .contains(&frame.frame_index)
        })
        .filter_map(|frame| {
            let ball = frame
                .selected_ball
                .as_ref()
                .filter(|ball| ball.passes_ball_score(min_score))?;
            let [x1, y1, x2, y2] = ball.bbox_xyxy_norm;
            let [depth, _] = court.to_court([(x1 + x2) * 0.5, (y1 + y2) * 0.5])?;
            Some((frame.frame_index, depth))
        });
    let Some((first_frame, first_depth)) = depths.next() else {
        return flight_origin;
    };
    if flight.is_some_and(|(launch, _, _)| {
        launch <= first_frame.saturating_add(INITIAL_SERVE_CONTACT_FRAMES)
    }) {
        return flight_origin;
    }
    let limit = flight.map_or(
        first_frame.saturating_add(INITIAL_SERVE_CONTACT_FRAMES),
        |(launch, _, _)| launch,
    );
    let initial_side = if first_depth < 0.0 {
        CourtSide::Near
    } else {
        CourtSide::Far
    };
    let mut last_depth = first_depth;
    for (frame, depth) in depths.take_while(|(frame, _)| *frame <= limit) {
        last_depth = depth;
        if first_depth * depth < 0.0 {
            return Some((first_frame, initial_side, Some(frame)));
        }
    }
    if flight_origin.is_some() {
        return flight_origin;
    }
    let delta = last_depth - first_depth;
    (delta.abs() > volley_core::court_geometry::SERVE_ZONE_MARGIN_M).then_some((
        first_frame,
        if delta > 0.0 {
            CourtSide::Near
        } else {
            CourtSide::Far
        },
        None,
    ))
}
/// Recheck the missing reception only when the fitted flight is a return
/// following the observed incoming flight. Evaluate the same motion detector
/// in reference-resolution coordinates so quantized 4K samples do not fail
/// its pixel tolerance. Keep the original frame and coordinates on output.
fn opening_reception_break(
    frames: &[TouchFrame],
    dimensions: (u32, u32),
    crossing: u64,
    return_launch: u64,
    min_score: f64,
) -> Option<volley_core::motion::TrajectoryBreak> {
    use volley_core::motion::{trajectory_direction_breaks, BallObservation, DirectionBreakConfig};
    let (width, height) = dimensions;
    let scale = (1080.0 / f64::from(height)).min(1.0);
    let points = frames
        .iter()
        .filter(|row| row.frame_index <= return_launch.saturating_add(12))
        .filter_map(|row| {
            let ball = row
                .selected_ball
                .as_ref()
                .filter(|b| b.passes_ball_score(min_score))?;
            let [a, b, c, d] = ball.bbox_xyxy_norm;
            Some(BallObservation {
                frame: row.frame_index as i64,
                x: (a + c) * 0.5 * f64::from(width) * scale,
                y: (b + d) * 0.5 * f64::from(height) * scale,
            })
        })
        .collect::<Vec<_>>();
    let mut impact = trajectory_direction_breaks(&points, DirectionBreakConfig::default())
        .into_iter()
        .filter(|event| {
            event.contact_observed
                && (crossing..=return_launch.saturating_add(INITIAL_SERVE_CONTACT_FRAMES - 1))
                    .contains(&(event.frame as u64))
        })
        .min_by_key(|event| (event.frame as u64).abs_diff(return_launch))?;
    impact.position = impact.position.map(|p| p / scale);
    impact.motion.speed_before /= scale;
    impact.motion.speed_after /= scale;
    impact.motion.residual /= scale;
    impact.fit_error /= scale;
    Some(impact)
}

fn serve_track_on_origin_side(
    frames: &[TouchFrame],
    id: u64,
    court: &CourtTransform,
    side: CourtSide,
) -> bool {
    let mut votes = TeamSideVotes::default();
    for player in frames
        .iter()
        .flat_map(|frame| &frame.players)
        .filter(|p| p.track_id == id)
    {
        votes.observe(court, player.bbox_xyxy_norm);
    }
    votes.side() == Some(side)
}

fn serve_zone_tracks(
    frames: &[TouchFrame],
    rally_start: u64,
    launch: u64,
    court: &CourtTransform,
    side: CourtSide,
) -> Vec<u64> {
    let mut depths = BTreeMap::<u64, Vec<f64>>::new();
    for frame in frames.iter().filter(|frame| {
        (rally_start..launch.saturating_add(INITIAL_SERVE_CONTACT_FRAMES))
            .contains(&frame.frame_index)
    }) {
        for player in &frame.players {
            if player.score > 0.0
                && player
                    .bbox_xyxy_norm
                    .iter()
                    .all(|v| v.is_finite() && (0.0..=1.0).contains(v))
                && player.bbox_xyxy_norm[0] < player.bbox_xyxy_norm[2]
                && player.bbox_xyxy_norm[1] < player.bbox_xyxy_norm[3]
            {
                if let Some(evidence) = court
                    .player_evidence(player.bbox_xyxy_norm)
                    .filter(|e| e.side == side && e.in_serve_zone)
                {
                    depths
                        .entry(player.track_id)
                        .or_default()
                        .push(evidence.x_m);
                }
            }
        }
    }
    let mut candidates = depths
        .into_iter()
        .filter_map(|(id, mut x)| {
            if !serve_track_on_origin_side(frames, id, court, side) {
                return None;
            }
            x.sort_by(f64::total_cmp);
            let middle = x.len() / 2;
            let median = if x.len() % 2 == 0 {
                (x[middle - 1] + x[middle]) * 0.5
            } else {
                x[middle]
            };
            Some((id, median.abs(), x.len()))
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| b.2.cmp(&a.2)));
    candidates.into_iter().map(|(id, _, _)| id).collect()
}

fn visible_launch_players(
    frames: &[TouchFrame],
    launch: u64,
    min_score: f64,
    matches_origin: impl Fn(u64) -> bool,
) -> Vec<(u64, f64)> {
    let mut candidates = BTreeMap::<u64, f64>::new();
    for frame in frames.iter().filter(|frame| {
        (launch.saturating_sub(8)..launch.saturating_add(INITIAL_SERVE_CONTACT_FRAMES))
            .contains(&frame.frame_index)
    }) {
        let Some(ball) = frame
            .selected_ball
            .as_ref()
            .filter(|ball| ball.passes_ball_score(min_score))
        else {
            continue;
        };
        let [a, b, c, d] = ball.bbox_xyxy_norm;
        let (x, y) = ((a + c) * 0.5, (b + d) * 0.5);
        for player in &frame.players {
            if !matches_origin(player.track_id) {
                continue;
            }
            let [x1, y1, x2, y2] = player.bbox_xyxy_norm;
            let (width, height) = (x2 - x1, y2 - y1);
            if width <= 0.0 || height <= 0.0 {
                continue;
            }
            let dx = (x - (x1 + x2) * 0.5).abs() / width;
            let dy = (y - (y1 + height * 0.20)).abs() / height;
            let clipped = x1 <= 0.02 || x2 >= 0.98 || y1 <= 0.02 || y2 >= 0.98;
            if frame.frame_index < launch && !clipped {
                continue;
            }
            let max_dy = if clipped { 1.0 } else { 0.70 };
            if dx <= 0.85 && dy <= max_dy {
                let score = dx.hypot(dy) + launch.saturating_sub(frame.frame_index) as f64 * 0.03;
                candidates
                    .entry(player.track_id)
                    .and_modify(|previous| *previous = previous.min(score))
                    .or_insert(score);
            }
        }
    }
    let mut ranked = candidates.into_iter().collect::<Vec<_>>();
    ranked.sort_by(|a, b| a.1.total_cmp(&b.1));
    ranked
}

pub(crate) fn initial_serve_proposal(
    frames: &[TouchFrame],
    poses: &[PoseFrame],
    rally_start: u64,
    dimensions: (u32, u32),
    settings: TouchSettings,
    court: Option<&CourtTransform>,
) -> InitialServeProposal {
    let first_ball = frames.iter().find(|frame| {
        frame.frame_index >= rally_start
            && frame.frame_index < rally_start.saturating_add(INITIAL_SERVE_SEARCH_FRAMES)
            && frame
                .selected_ball
                .as_ref()
                .is_some_and(|ball| ball.passes_ball_score(settings.min_ball_score))
    });
    let opening = &frames[..frames.partition_point(|frame| {
        frame.frame_index < rally_start.saturating_add(INITIAL_SERVE_FLIGHT_FRAMES)
    })];
    let origin = court.and_then(|court| {
        calibrated_serve_flight(opening, rally_start, court, settings.min_ball_score)
    });
    // Keep launch, direction and crossing from the same opening flight.
    // A fitted return arc cannot supply the timing of an earlier incoming serve.
    let attribution = court.and_then(|court| {
        serve_attribution_origin(opening, rally_start, court, settings.min_ball_score, origin)
    });
    let launch = match court {
        Some(_) => attribution.map(|(frame, _, _)| frame),
        None => first_ball.map(|frame| frame.frame_index),
    };
    let candidate = if let Some(court) = court {
        attribution.and_then(|(first_motion, side, _)| {
            let matches_origin = |id| serve_track_on_origin_side(frames, id, court, side);
            let zone = serve_zone_tracks(frames, rally_start, first_motion, court, side);
            let visible =
                visible_launch_players(frames, first_motion, settings.min_ball_score, |id| {
                    zone.contains(&id)
                });
            visible
                .first()
                .map(|(id, _)| *id)
                .or_else(|| zone.first().copied())
                .or_else(|| {
                    unique_post_serve_entry(frames, rally_start, rally_start, matches_origin, true)
                })
        })
    } else {
        launch.and_then(|launch| {
            let strikers = visible_serve_strikers(frames, poses, launch, dimensions, settings);
            match strikers.len() {
                1 => strikers.first().copied(),
                0 => unique_post_serve_entry(frames, rally_start, launch, |_| true, false),
                _ => None,
            }
        })
    };
    let opening_reception = attribution
        .zip(origin)
        .and_then(|((_, side, crossing), (return_launch, return_side, _))| {
            let crossing = crossing?;
            (side != return_side && crossing < return_launch).then_some((crossing, return_launch))
        })
        .and_then(|(crossing, return_launch)| {
            opening_reception_break(
                opening,
                dimensions,
                crossing,
                return_launch,
                settings.min_ball_score,
            )
        });
    InitialServeProposal {
        rally_start_frame: rally_start,
        trajectory_start_frame: launch.or_else(|| candidate.map(|_| rally_start)),
        first_crossing_frame: attribution.and_then(|(_, _, crossing)| crossing),
        opening_reception,
        provisional_track_id: candidate,
        kind: "serve",
        identity_verified: false,
        source: "rally_trajectory_start_v1",
    }
}
fn classify_opening_serve(
    event: &mut PhysicalTouchCandidate,
    proposal: &InitialServeProposal,
    frames: &[TouchFrame],
    dimensions: (u32, u32),
) {
    use volley_core::action_prediction::{ActionKind, ActionPrediction, PredictionMethod};

    let Some((launch, id)) = proposal
        .trajectory_start_frame
        .zip(proposal.provisional_track_id)
    else {
        return;
    };
    if event.provisional_track_id != Some(id)
        || event.frame_index < proposal.rally_start_frame
        || event.frame_index
            >= proposal
                .rally_start_frame
                .saturating_add(INITIAL_SERVE_SEARCH_FRAMES)
        || event.frame_index.abs_diff(launch) >= INITIAL_SERVE_CONTACT_FRAMES
        || !event.physical_motion_supported
        || !event.body_contact_supported
        || event.ball_occluded_at_contact
        || event.court.is_none()
        || event.speed_after_px_frame < 1.2 * event.speed_before_px_frame.max(0.1)
    {
        return;
    }
    let Some(contact) = event
        .contact_landmark
        .filter(|contact| contact.is_arm_contact())
    else {
        return;
    };
    let Some(player) = frames
        .iter()
        .find(|row| row.frame_index == event.frame_index)
        .and_then(|row| row.players.iter().find(|player| player.track_id == id))
    else {
        return;
    };
    let [x1, y1, x2, y2] = player.bbox_xyxy_norm;
    let height = (y2 - y1) * f64::from(dimensions.1);
    if height <= 0.0 {
        return;
    }
    let prediction = ActionPrediction {
        kind: ActionKind::Serve,
        method: PredictionMethod::CourtPoseMotionV1,
        evidence_score: (event.probability * (1.0 - contact.normalized_distance)).clamp(0.0, 1.0),
        depth_ratio: ((event.ball_y_px - y1 * f64::from(dimensions.1)) / height).clamp(-2.0, 3.0),
        posture_ratio: ((x2 - x1) * f64::from(dimensions.0) / height).clamp(0.0, 4.0),
    };
    if prediction.valid() {
        event.action_prediction = Some(prediction);
    }
}

fn retain_serve_sequence_event(
    event: &mut PhysicalTouchCandidate,
    proposal: &InitialServeProposal,
) -> bool {
    use volley_core::action_prediction::ActionKind;
    let is_serve = event
        .action_prediction
        .as_ref()
        .is_some_and(|p| p.kind == ActionKind::Serve);
    let at_launch = proposal
        .trajectory_start_frame
        .is_some_and(|launch| launch.abs_diff(event.frame_index) < INITIAL_SERVE_CONTACT_FRAMES);
    let matching_serve = is_serve
        && at_launch
        && proposal.provisional_track_id.is_some()
        && proposal.provisional_track_id == event.provisional_track_id;
    if proposal
        .first_crossing_frame
        .is_some_and(|crossing| event.frame_index < crossing)
        || at_launch
    {
        return matching_serve;
    }
    if is_serve && proposal.first_crossing_frame.is_some() {
        event.action_prediction = None;
    }
    true
}

fn snap_initial_serve(proposals: &mut [InitialServeProposal], event: &PhysicalTouchCandidate) {
    use volley_core::action_prediction::ActionKind;
    if !event
        .action_prediction
        .as_ref()
        .is_some_and(|p| p.kind == ActionKind::Serve)
    {
        return;
    }
    let index = proposals.partition_point(|p| p.rally_start_frame <= event.frame_index);
    if let Some(proposal) = index.checked_sub(1).and_then(|i| proposals.get_mut(i)) {
        if proposal.provisional_track_id == event.provisional_track_id
            && proposal.trajectory_start_frame.is_some_and(|launch| {
                launch.abs_diff(event.frame_index) < INITIAL_SERVE_CONTACT_FRAMES
            })
            && event.frame_index
                < proposal
                    .rally_start_frame
                    .saturating_add(INITIAL_SERVE_SEARCH_FRAMES)
        {
            proposal.trajectory_start_frame = Some(event.frame_index);
        }
    }
}

fn select_pending_touch(
    pending: &mut Option<PhysicalTouchCandidate>,
    event: PhysicalTouchCandidate,
    separation: u64,
) -> Option<PhysicalTouchCandidate> {
    if let Some(last) = pending {
        if event.is_motion_echo_of(last) {
            return None;
        }
        if last.is_motion_echo_of(&event) {
            *pending = Some(event);
            return None;
        }
        if is_launch_departure_echo(last, &event, separation) {
            return None;
        }
        let same_serve = event.provisional_track_id.is_some()
            && event.provisional_track_id == last.provisional_track_id
            && [&event, &*last].iter().all(|candidate| {
                candidate
                    .action_prediction
                    .as_ref()
                    .is_some_and(|p| p.kind == volley_core::action_prediction::ActionKind::Serve)
            })
            && event.frame_index.saturating_sub(last.frame_index)
                <= 2 * (INITIAL_SERVE_CONTACT_FRAMES - 1);
        if same_serve || event.frame_index.saturating_sub(last.frame_index) <= separation {
            let better = match (event.contact_landmark, last.contact_landmark) {
                (Some(next), Some(previous))
                    if event.body_contact_supported && last.body_contact_supported =>
                {
                    next.priority_distance() < previous.priority_distance()
                        || (next.priority_distance() == previous.priority_distance()
                            && event.probability > last.probability)
                }
                _ => {
                    (event.body_contact_supported, event.probability)
                        > (last.body_contact_supported, last.probability)
                }
            };
            if better {
                *pending = Some(event);
            }
            return None;
        }
    }
    pending.replace(event)
}

/// RTMPose is read from the same saved GPU fusion as the selected CPU replay.
/// A single-frame pose overlap cannot promote a candidate to a real Touch:
/// require same-Track-ID body intersection before/at/after a motion-gated hit.
#[cfg(test)]
fn refine_pose_events(
    events: &mut Vec<PhysicalTouchCandidate>,
    frames: &[TouchFrame],
    video_width: u32,
    video_height: u32,
    project_root: &Path,
    fusion_id: &str,
    settings: TouchSettings,
) -> Result<(), String> {
    refine_pose_events_policy(
        events,
        frames,
        (video_width, video_height),
        project_root,
        fusion_id,
        settings,
        None,
        &BTreeMap::new(),
        &BTreeMap::new(),
        None,
    )
}

fn overhead_contact_contradicted(
    pose: &PosePlayer,
    ball_y: f64,
    radius: f64,
    height: f64,
    confidence: f64,
) -> bool {
    if pose.interpolated || height <= 0.0 {
        return false;
    }
    let p = &pose.keypoints;
    [0, 5, 6, 7, 8, 9, 10].iter().all(|&i| {
        p[i].iter()
            .all(|v| v.is_finite() && (0.0..=1.0).contains(v))
            && p[i][2] >= confidence
    }) && ball_y + radius < p[0][1] - height * 0.08
        && p[7][1] >= p[5][1]
        && p[9][1] >= p[5][1]
        && p[8][1] >= p[6][1]
        && p[10][1] >= p[6][1]
}

#[derive(Clone)]
struct OccludedTouchTrack {
    track_id: u64,
    full: [f64; 4],
    visible: Vec<[f64; 4]>,
    fronts: Vec<u64>,
}

type OccludedTouchFrames = BTreeMap<u64, Vec<OccludedTouchTrack>>;

#[expect(clippy::too_many_arguments)]
fn visible_rear_contact(
    event: &PhysicalTouchCandidate,
    frame: &TouchFrame,
    pose_frames: &BTreeMap<u64, Vec<PosePlayer>>,
    occluded: &OccludedTouchFrames,
    dimensions: (u32, u32),
    radius: f64,
    confidence: f64,
    eligible: Option<&[u64]>,
) -> Option<u64> {
    let front_id = event.provisional_track_id?;
    let front = frame.players.iter().find(|p| p.track_id == front_id)?;
    let measured = pose_frames.get(&event.frame_index)?;
    let front_pose = measured.iter().find(|p| p.track_id == front_id)?;
    let (w, h) = (f64::from(dimensions.0), f64::from(dimensions.1));
    let front_height = front.bbox_xyxy_norm[3] - front.bbox_xyxy_norm[1];
    if !overhead_contact_contradicted(
        front_pose,
        event.ball_y_px / h,
        radius / h,
        front_height,
        confidence,
    ) {
        return None;
    }
    let head_y = front_pose.keypoints[0][1];
    let mut candidates = occluded.get(&event.frame_index)?.iter().filter(|rear| {
        if !rear.fronts.contains(&front_id)
            || eligible.is_some_and(|ids| !ids.contains(&rear.track_id))
            || !frame.players.iter().any(|p| p.track_id == rear.track_id)
        {
            return false;
        }
        let full = rear.full;
        let height = (full[3] - full[1]) * h;
        if !full
            .iter()
            .all(|v| v.is_finite() && (0.0..=1.0).contains(v))
            || height < 26.0
            || radius <= 0.0
            || radius > height * 0.20
        {
            return false;
        }
        let exposed_near_ball = rear.visible.iter().any(|r| {
            let dx = (r[0] * w - event.ball_x_px)
                .max(event.ball_x_px - r[2] * w)
                .max(0.0);
            let dy = (r[1] * h - event.ball_y_px)
                .max(event.ball_y_px - r[3] * h)
                .max(0.0);
            r[1] < head_y - 0.08 * front_height
                && (r[3] - r[1]) * h >= 0.15 * height
                && dx.hypot(dy) <= radius + 0.30 * height
                && event.ball_y_px <= r[3] * h
        });
        if !exposed_near_ball {
            return false;
        }
        let nearby_pose = |before: bool| {
            let at = event.frame_index;
            pose_frames
                .range(at.saturating_sub(3)..=at.saturating_add(3))
                .any(|(&f, poses)| {
                    (if before { f < at } else { f > at })
                        && poses.iter().any(|p| {
                            p.track_id == rear.track_id
                                && !p.interpolated
                                && p.keypoints[..7]
                                    .iter()
                                    .filter(|k| {
                                        k.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v))
                                            && k[2] >= confidence
                                            && k[1] < head_y - 0.08 * front_height
                                            && k[0] >= full[0] - 0.01
                                            && k[0] <= full[2] + 0.01
                                    })
                                    .count()
                                    >= 2
                        })
                })
        };
        nearby_pose(true) && nearby_pose(false)
    });
    let selected = candidates.next()?.track_id;
    candidates.next().is_none().then_some(selected)
}

fn nearby_event_ball_radius(
    event: &PhysicalTouchCandidate,
    frames: &[TouchFrame],
    dimensions: (u32, u32),
    settings: TouchSettings,
) -> Option<f64> {
    let (w, h) = (f64::from(dimensions.0), f64::from(dimensions.1));
    frames
        .iter()
        .filter(|f| f.frame_index.abs_diff(event.frame_index) <= 2)
        .filter_map(|f| {
            let b = f
                .selected_ball
                .as_ref()
                .filter(|b| b.passes_ball_score(settings.min_ball_score))?;
            let [x1, y1, x2, y2] = b.bbox_xyxy_norm;
            let radius = ((x2 - x1) * w + (y2 - y1) * h) * 0.25;
            let d = ((x1 + x2) * w * 0.5 - event.ball_x_px)
                .hypot((y1 + y2) * h * 0.5 - event.ball_y_px);
            (radius > 0.0
                && d <= radius + 2.0 * event.speed_before_px_frame.max(event.speed_after_px_frame))
            .then_some((d, radius))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|v| v.1)
}

fn resolve_overhead_occlusion(
    events: &mut [PhysicalTouchCandidate],
    frames: &[TouchFrame],
    refined: &BTreeMap<u64, Vec<PosePlayer>>,
    occluded: &OccludedTouchFrames,
    dimensions: (u32, u32),
    settings: TouchSettings,
    eligible: &BTreeMap<u64, Vec<u64>>,
) {
    let h = f64::from(dimensions.1);
    for event in events {
        if !event.physical_motion_supported
            || event.body_contact_supported
            || event.inferred_body_reach_supported
            || event.ball_occluded_at_contact
        {
            continue;
        }
        let Some(id) = event.provisional_track_id else {
            continue;
        };
        let Some(frame) = frames.iter().find(|f| f.frame_index == event.frame_index) else {
            continue;
        };
        let Some(front) = frame.players.iter().find(|p| p.track_id == id) else {
            continue;
        };
        let Some(pose) = refined
            .get(&event.frame_index)
            .and_then(|poses| poses.iter().find(|p| p.track_id == id))
        else {
            continue;
        };
        let Some(radius) = nearby_event_ball_radius(event, frames, dimensions, settings) else {
            continue;
        };
        if !overhead_contact_contradicted(
            pose,
            event.ball_y_px / h,
            radius / h,
            front.bbox_xyxy_norm[3] - front.bbox_xyxy_norm[1],
            settings.pose_min_confidence,
        ) {
            continue;
        }
        let selected = visible_rear_contact(
            event,
            frame,
            refined,
            occluded,
            dimensions,
            radius,
            settings.pose_min_confidence,
            eligible.get(&event.frame_index).map(Vec::as_slice),
        );
        event.provisional_track_id = selected;
        event.action_prediction = None;
        event.court = None;
        event.contact_landmark = None;
        event.contact_pose_sample_frame = None;
    }
}

fn refine_motion_linked_overhead(
    events: &mut [PhysicalTouchCandidate],
    frames: &[TouchFrame],
    refined: &BTreeMap<u64, Vec<PosePlayer>>,
    dimensions: (u32, u32),
    settings: TouchSettings,
) {
    let (w, h) = (f64::from(dimensions.0), f64::from(dimensions.1));
    let poses = refined
        .iter()
        .map(|(&frame_index, players)| PoseFrame {
            frame_index,
            players: players.clone(),
        })
        .collect::<Vec<_>>();
    for event in events {
        if !event.physical_motion_supported
            || event.ball_occluded_at_contact
            || event.direction_change_deg < 45.0
            || event.velocity_residual_px_frame < 12.0
        {
            continue;
        }
        let Some(id) = event.provisional_track_id else {
            continue;
        };
        let Some(frame) = frames.iter().find(|f| f.frame_index == event.frame_index) else {
            continue;
        };
        let Some(player) = frame.players.iter().find(|p| p.track_id == id) else {
            continue;
        };
        let Some(pose) = refined
            .get(&event.frame_index)
            .and_then(|ps| ps.iter().find(|p| p.track_id == id && !p.interpolated))
        else {
            continue;
        };
        let Some(radius) = nearby_event_ball_radius(event, frames, dimensions, settings) else {
            continue;
        };
        let bbox = player.bbox_xyxy_norm;
        let geometry = event.action_prediction.clone().or_else(|| {
            volley_core::action_prediction::predict(
                volley_core::action_prediction::PositionEvidence {
                    ball_y_px: event.ball_y_px,
                    ball_radius_px: radius,
                    player_bbox_px: [bbox[0] * w, bbox[1] * h, bbox[2] * w, bbox[3] * h],
                    standing_height_px: (bbox[3] - bbox[1]) * h,
                    touch_score: event.probability,
                    track_score: player.score,
                    context: volley_core::action_prediction::CourtContext::Unavailable,
                },
            )
        });
        let Some(geometry) = geometry else {
            continue;
        };
        let evidence = volley_core::pose_classification::PoseEvidence {
            keypoints: pose.keypoints,
            ball_x_norm: event.ball_x_px / w,
            ball_y_norm: event.ball_y_px / h,
            video_width: w,
            video_height: h,
            player_bbox_norm: bbox,
        };
        if let Some(prediction) =
            refine_observed_overhead_motion(&poses, event.frame_index, id, &evidence, &geometry)
        {
            event.action_prediction = Some(prediction);
        }
    }
}

fn resolve_nearest_occluded_track(
    events: &mut [PhysicalTouchCandidate],
    frames: &[TouchFrame],
    refined: &BTreeMap<u64, Vec<PosePlayer>>,
    occluded: &OccludedTouchFrames,
    dimensions: (u32, u32),
    settings: TouchSettings,
    eligible: &BTreeMap<u64, Vec<u64>>,
) {
    let (w, h) = (f64::from(dimensions.0), f64::from(dimensions.1));
    for event in events {
        if !event.physical_motion_supported
            || event.body_contact_supported
            || event.inferred_body_reach_supported
            || event.ball_occluded_at_contact
            || event.direction_change_deg < 75.0
            || event.velocity_residual_px_frame < 18.0
        {
            continue;
        }
        let Some(frame) = frames.iter().find(|f| f.frame_index == event.frame_index) else {
            continue;
        };
        let Some(rears) = occluded.get(&event.frame_index) else {
            continue;
        };
        let Some(radius) = nearby_event_ball_radius(event, frames, dimensions, settings) else {
            continue;
        };
        let point = [event.ball_x_px, event.ball_y_px];
        let gap = |bbox: [f64; 4]| {
            (bbox[0] * w - point[0])
                .max(point[0] - bbox[2] * w)
                .max(0.0)
        };
        let plausible = |bbox: [f64; 4]| {
            let height = (bbox[3] - bbox[1]) * h;
            height >= 26.0
                && radius > 0.0
                && radius <= height * 0.20
                && point[1] <= bbox[1] * h + 0.25 * height
                && bbox[1] * h - point[1] <= radius + 0.45 * height
        };
        let measured = refined.get(&event.frame_index);
        let mut candidates = rears.iter().filter(|rear| {
            if event
                .provisional_track_id
                .is_some_and(|id| id != rear.track_id && !rear.fronts.contains(&id))
                || eligible
                    .get(&event.frame_index)
                    .is_some_and(|ids| !ids.contains(&rear.track_id))
                || !frame.players.iter().any(|p| p.track_id == rear.track_id)
                || !plausible(rear.full)
                || gap(rear.full) > radius
            {
                return false;
            }
            let at = event.frame_index;
            let support = |before: bool| {
                refined
                    .range(at.saturating_sub(15)..=at.saturating_add(15))
                    .any(|(&f, poses)| {
                        (if before { f < at } else { f > at })
                            && poses.iter().any(|p| {
                                p.track_id == rear.track_id
                                    && !p.interpolated
                                    && p.keypoints[..7]
                                        .iter()
                                        .filter(|q| {
                                            q[2] >= settings.pose_min_confidence
                                                && q.iter().all(|v| {
                                                    v.is_finite() && (0.0..=1.0).contains(v)
                                                })
                                                && q[0] >= rear.full[0] - 0.02
                                                && q[0] <= rear.full[2] + 0.02
                                        })
                                        .count()
                                        >= 2
                            })
                    })
            };
            if !support(true) || !support(false) {
                return false;
            }
            !frame
                .players
                .iter()
                .filter(|p| p.track_id != rear.track_id)
                .any(|other| {
                    let bbox = other.bbox_xyxy_norm;
                    let height = (bbox[3] - bbox[1]) * h;
                    let direct = measured
                        .and_then(|ps| {
                            ps.iter()
                                .find(|p| p.track_id == other.track_id && !p.interpolated)
                        })
                        .and_then(|p| {
                            volley_core::pose_contact::sampled_body_contact(
                                p.keypoints,
                                point,
                                (w, h),
                                height,
                                radius,
                                settings.pose_min_confidence,
                                settings.pose_max_distance,
                            )
                        })
                        .is_some();
                    direct || (plausible(bbox) && gap(bbox) <= gap(rear.full) + 0.5 * radius)
                })
        });
        let Some(candidate) = candidates.next() else {
            continue;
        };
        if candidates.next().is_some() || event.provisional_track_id == Some(candidate.track_id) {
            continue;
        }
        event.provisional_track_id = Some(candidate.track_id);
        event.action_prediction = None;
        event.court = None;
        event.contact_landmark = None;
        event.contact_pose_sample_frame = None;
    }
}

#[expect(clippy::too_many_arguments)]
fn refine_pose_events_policy(
    events: &mut Vec<PhysicalTouchCandidate>,
    frames: &[TouchFrame],
    dimensions: (u32, u32),
    project_root: &Path,
    fusion_id: &str,
    settings: TouchSettings,
    interpolation: Option<bool>,
    refined: &BTreeMap<u64, Vec<PosePlayer>>,
    eligible_tracks: &BTreeMap<u64, Vec<u64>>,
    court: Option<&CourtTransform>,
) -> Result<(), String> {
    let (video_width, video_height) = dimensions;
    if events.is_empty() || frames.is_empty() {
        return Ok(());
    }
    if refined.is_empty() && native_preview_pose::source_info(project_root, fusion_id)?.is_none() {
        if settings.require_pose {
            return Err("Для выбранного режима необходим сохранённый анализ позы".into());
        }
        return Ok(());
    }
    let poses = pose_frames_policy(project_root, fusion_id, frames, interpolation, refined)?;
    let first = frames[0].frame_index;
    let mut supported = vec![false; events.len()];
    for (index, event) in events.iter_mut().enumerate() {
        if !event.physical_motion_supported {
            continue;
        }
        let original_track_id = event.provisional_track_id;
        let Some(frame) = event
            .frame_index
            .checked_sub(first)
            .and_then(|offset| frames.get(usize::try_from(offset).ok()?))
            .filter(|frame| frame.frame_index == event.frame_index)
        else {
            continue;
        };
        if event.ball_occluded_at_contact && event.provisional_track_id.is_none() {
            if let Some(radius) = nearby_event_ball_radius(event, frames, dimensions, settings) {
                supported[index] = volley_core::touch_pipeline::refine_occluded_touch(
                    event,
                    frames,
                    &poses,
                    dimensions,
                    settings,
                    eligible_tracks.get(&frame.frame_index).map(Vec::as_slice),
                    radius,
                );
            }
            continue;
        }
        let Some(ball) = frame
            .selected_ball
            .as_ref()
            .filter(|ball| ball.is_trajectory_point())
        else {
            continue;
        };
        let w = video_width as f64;
        let h = video_height as f64;
        let [x1, y1, x2, y2] = ball.bbox_xyxy_norm;
        let center = [(x1 + x2) * 0.5 * w, (y1 + y2) * 0.5 * h];
        let radius = ((x2 - x1) * w + (y2 - y1) * h) * 0.25;
        // A stored event may not borrow a different ball's location.
        let inside_observed_box = (x1 * w..=x2 * w).contains(&event.ball_x_px)
            && (y1 * h..=y2 * h).contains(&event.ball_y_px);
        if !inside_observed_box
            && (event.ball_x_px - center[0]).hypot(event.ball_y_px - center[1]) > radius.max(2.0)
        {
            continue;
        }
        let contact = frame
            .players
            .iter()
            .filter(|player| {
                eligible_tracks
                    .get(&event.frame_index)
                    .is_none_or(|ids| ids.contains(&player.track_id))
            })
            .filter_map(|player| {
                let id = player.track_id;
                pose_contact_at_frame(
                    frames,
                    &poses,
                    frame,
                    id,
                    video_width,
                    video_height,
                    settings,
                )
                .map(|(evidence, point)| (id, evidence, point, None))
                .or_else(|| {
                    if event.ball_occluded_at_contact
                        || event.direction_change_deg < 75.0
                        || event.velocity_residual_px_frame < 18.0
                        || event.motion_frame_index.abs_diff(event.frame_index) > 3
                    {
                        return None;
                    }
                    pose_contact_from_nearby_sample(
                        frames,
                        &poses,
                        frame,
                        id,
                        video_width,
                        video_height,
                        settings,
                    )
                    .map(|(evidence, point, sample_frame)| {
                        (id, evidence, point, Some(sample_frame))
                    })
                })
            })
            .min_by(|a, b| a.2.priority_distance().total_cmp(&b.2.priority_distance()));
        let Some((mut selected_track, evidence, mut point, mut sample_frame)) = contact else {
            let eligible = eligible_tracks.get(&event.frame_index).map(Vec::as_slice);
            if let Some((track, point, sample, prediction)) = original_track_id
                .filter(|id| eligible.is_none_or(|ids| ids.contains(id)))
                .and_then(|id| {
                    volley_core::touch_pipeline::overlapping_forearm_receive(
                        event, frames, &poses, id, dimensions, settings, eligible,
                    )
                })
            {
                supported[index] = true;
                event.provisional_track_id = Some(track);
                event.body_contact_supported = true;
                event.contact_landmark = Some(point);
                event.contact_pose_sample_frame = Some(sample);
                event.inferred_body_reach_supported = false;
                event.action_prediction = None;
                attach_touch_source_evidence(
                    std::slice::from_mut(event),
                    frames,
                    video_width,
                    video_height,
                    settings.max_reach_ratio,
                    |_, id| id == track,
                );
                event.action_prediction = prediction;
                continue;
            }
            if let Some(id) = original_track_id {
                let measured = poses
                    .iter()
                    .find(|p| p.frame_index == event.frame_index)
                    .and_then(|p| {
                        p.players
                            .iter()
                            .find(|p| p.track_id == id && !p.interpolated)
                    });
                let height = frame
                    .players
                    .iter()
                    .find(|p| p.track_id == id)
                    .map(|p| (p.bbox_xyxy_norm[3] - p.bbox_xyxy_norm[1]) * h);
                if measured.zip(height).is_some_and(|(pose, height)| {
                    height >= 26.0
                        && radius > 0.0
                        && radius <= height * 0.2
                        && [0, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]
                            .iter()
                            .all(|&i| {
                                let [x, y, c] = pose.keypoints[i];
                                (0.0..=1.0).contains(&x)
                                    && (0.0..=1.0).contains(&y)
                                    && (settings.pose_min_confidence..=1.0).contains(&c)
                            })
                        && volley_core::pose_contact::sampled_body_contact(
                            pose.keypoints,
                            center,
                            (w, h),
                            height,
                            radius,
                            settings.pose_min_confidence,
                            settings.pose_max_distance,
                        )
                        .is_none()
                }) {
                    event.provisional_track_id = None;
                    event.action_prediction = None;
                    event.court = None;
                    event.body_contact_supported = false;
                    event.contact_landmark = None;
                    event.contact_pose_sample_frame = None;
                    event.inferred_body_reach_supported = false;
                }
            }
            continue;
        };
        let mut override_prediction = None;
        let overhead = overlapping_overhead_release(
            event,
            frames,
            &poses,
            selected_track,
            dimensions,
            settings,
            eligible_tracks.get(&event.frame_index).map(Vec::as_slice),
        )
        .map(|(track, contact, prediction)| {
            selected_track = track;
            point = contact;
            sample_frame = Some(frame.frame_index);
            prediction
        });
        if overhead.is_none() {
            if let Some((track, contact, sample, prediction)) = overlapping_active_contact(
                event,
                frames,
                &poses,
                selected_track,
                dimensions,
                settings,
                eligible_tracks.get(&event.frame_index).map(Vec::as_slice),
            ) {
                selected_track = track;
                point = contact;
                sample_frame = Some(sample);
                override_prediction = Some(prediction);
            }
        }
        supported[index] = true;
        event.provisional_track_id = Some(selected_track);
        event.body_contact_supported = true;
        event.contact_landmark = Some(point);
        event.contact_pose_sample_frame = sample_frame;
        if Some(selected_track) != original_track_id || event.action_prediction.is_none() {
            event.action_prediction = None;
            attach_touch_source_evidence(
                std::slice::from_mut(event),
                frames,
                video_width,
                video_height,
                settings.max_reach_ratio,
                |_, id| id == selected_track,
            );
        }
        event.action_prediction = override_prediction.unwrap_or_else(|| {
            overhead.or_else(|| {
                event.action_prediction.as_ref().and_then(|geometry| {
                    refine_observed_pose_motion(
                        &poses,
                        event.frame_index,
                        selected_track,
                        &evidence,
                        geometry,
                    )
                })
            })
        });
    }
    if let Some(court) = court {
        for (index, event) in events.iter_mut().enumerate() {
            if court_touch::recognize_jump_block(
                event,
                frames,
                &poses,
                court,
                dimensions,
                settings,
                eligible_tracks.get(&event.frame_index).map(Vec::as_slice),
            ) {
                supported[index] = true;
            }
        }
    }
    if settings.require_pose {
        retain_refined_pose_candidates(events, &supported);
    }
    Ok(())
}

/// Match manually named motions only after independent same-Track-ID ball/body
/// evidence. Training cannot create touches or invent athlete identities.
#[expect(clippy::too_many_arguments)]
fn apply_training(
    events: &mut [PhysicalTouchCandidate],
    frames: &[TouchFrame],
    pose_source: Option<(&Path, &str, bool)>,
    width: u32,
    height: u32,
    settings: TouchSettings,
    training: &[training_samples::Example],
    refined: &BTreeMap<u64, Vec<PosePlayer>>,
) -> Result<(), String> {
    if events.is_empty() || training.is_empty() {
        return Ok(());
    }
    let Some((root, fusion, interpolation)) = pose_source else {
        return Ok(());
    };
    let poses = pose_frames_policy(root, fusion, frames, Some(interpolation), refined)?;
    let Some(first) = frames.first().map(|f| f.frame_index) else {
        return Ok(());
    };
    for event in events {
        if !event.physical_motion_supported
            || !event.body_contact_supported
            || event.action_prediction.as_ref().is_some_and(|p| {
                p.kind == volley_core::action_prediction::ActionKind::Block
                    && p.method
                        == volley_core::action_prediction::PredictionMethod::CourtPoseMotionV1
            })
        {
            continue;
        }
        let Some(track_id) = event.provisional_track_id else {
            continue;
        };
        let Some(frame) = event
            .frame_index
            .checked_sub(first)
            .and_then(|n| frames.get(n as usize))
            .filter(|f| f.frame_index == event.frame_index)
        else {
            continue;
        };
        let Some((evidence, _)) =
            pose_contact_at_frame(frames, &poses, frame, track_id, width, height, settings)
        else {
            continue;
        };
        let Some(geometry) = event.action_prediction.as_ref() else {
            continue;
        };
        let movement = poses
            .iter()
            .filter_map(|sample| {
                if sample.frame_index.abs_diff(event.frame_index) > 6 {
                    return None;
                }
                let pose = sample.players.iter().find(|p| p.track_id == track_id)?;
                let current = sample
                    .frame_index
                    .checked_sub(first)
                    .and_then(|index| frames.get(index as usize))?;
                let player = current.players.iter().find(|p| p.track_id == track_id)?;
                let ball = current
                    .selected_ball
                    .as_ref()
                    .filter(|b| b.is_trajectory_point())
                    .map(|b| {
                        let bb = b.bbox_xyxy_norm;
                        [(bb[0] + bb[2]) * 0.5, (bb[1] + bb[3]) * 0.5]
                    });
                Some(training_samples::MotionSample {
                    offset: (sample.frame_index as i64 - event.frame_index as i64) as i16,
                    keypoints: pose.keypoints,
                    bbox: player.bbox_xyxy_norm,
                    ball,
                })
            })
            .collect::<Vec<_>>();
        if let Some(prediction) =
            training_samples::predict(&evidence, geometry, training, &movement)
        {
            event.action_prediction = Some(prediction);
        }
    }
    Ok(())
}

/// Bounded 240-frame chunk, 40-frame halos for 5-frame smoothing, motion
/// window and time-cluster NMS. A single pending event deduplicates across
/// chunk seams. Source is hashed in the same pass. Whole matches never
/// require their frame records or raw player boxes to be resident in memory.
#[cfg(test)]
pub(crate) fn detect_stream(
    source: &Path,
    output: &Path,
    expected_sha: &str,
    count: u64,
    width: u32,
    height: u32,
    settings: TouchSettings,
) -> Result<(String, u64, u64), String> {
    detect_stream_with_pose(
        None,
        source,
        output,
        expected_sha,
        count,
        width,
        height,
        settings,
        true,
        None,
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
}

#[cfg(test)]
fn touch_confidence_passes(probability: f64, threshold: f64) -> bool {
    probability.is_finite() && probability >= threshold
}

type TouchProgress<'a> = dyn FnMut(u64, u64, u64) -> Result<(), String> + 'a;

#[expect(clippy::too_many_arguments)]
fn detect_stream_with_pose(
    _tcn: Option<&mut TrajectoryTcn>,
    source: &Path,
    output: &Path,
    expected_sha: &str,
    count: u64,
    width: u32,
    height: u32,
    settings: TouchSettings,
    interpolate_players: bool,
    pose_source: Option<(&Path, &str, bool)>,
    court: Option<&CourtTransform>,
    net: Option<[[f64; 2]; 2]>,
    training: &[training_samples::Example],
    ball_mask: Option<&crate::cpu_retrack::ball_track::BallTrackMask>,
    stabilized: Option<&StabilizedReplay>,
    ground_stage: Option<&ground_stage::PrimaryTouchDetection>,
    rally_starts: &[u64],
    preliminary_intervals: Option<&[(u64, u64)]>,
    mut on_progress: Option<&mut TouchProgress<'_>>,
    cancel: Option<&AtomicBool>,
) -> Result<(String, u64, u64), String> {
    if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
        return Err("cancelled".into());
    }
    settings.validate()?;
    if preliminary_intervals.is_some_and(|intervals| {
        intervals
            .iter()
            .any(|(start, end)| start > end || *end >= count)
            || intervals.windows(2).any(|pair| pair[0].1 >= pair[1].0)
    }) {
        return Err("Invalid preliminary rally intervals".into());
    }
    if count == 0 || count > 48 * 3600 * 30 {
        return Err("Touch source frame count exceeds limit".into());
    }
    let local_cancel = AtomicBool::new(false);
    let canonical_breaks = if ground_stage.is_none() {
        stabilized
            .map(|value| {
                trajectory_breaks(
                    &value.motion,
                    (width, height),
                    cancel.unwrap_or(&local_cancel),
                )
            })
            .transpose()?
    } else {
        None
    };
    let primary_breaks = ground_stage
        .map(|stage| stage.breaks.as_slice())
        .or(canonical_breaks.as_deref());
    let full_range = [(0, count - 1)];
    let windows = preliminary_intervals.unwrap_or(&full_range);
    let scoped_frames: u64 = windows.iter().map(|(start, end)| end - start + 1).sum();
    let mut reader = BoundedReader::open(source)?;
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)
        .map_err(|e| format!("Create isolated touch output: {e}"))?;
    let mut writer = BufWriter::new(file);
    let mut output_hash = Sha256::new();
    let mut buffer: VecDeque<TouchFrame> = VecDeque::new();
    let mut refined = BTreeMap::<u64, Vec<PosePlayer>>::new();
    let mut hidden = BTreeMap::<u64, BTreeSet<u64>>::new();
    let mut occluded = OccludedTouchFrames::new();
    let mut next_emit = windows.first().map(|(start, _)| *start).unwrap_or(count);
    let mut window_index = 0;
    let mut completed_frames = 0;
    let mut emitted: u64 = 0;
    let classified = std::cell::Cell::new(0_u64);
    let mut motion_candidates: u64 = 0;
    let mut pending: Option<PhysicalTouchCandidate> = None;
    let mut previous_touch = None;
    let mut emitted_touch_frames = Vec::new();
    let mut initial_serves = Vec::<InitialServeProposal>::new();
    let mut ground_contacts = Vec::<volley_core::motion::GroundContact>::new();
    let mut net_contacts = Vec::<volley_core::motion::NetContact>::new();
    let separation = (settings.min_interval_sec * 30.0).round().max(1.0) as u64;
    let mut process_block = |start: u64,
                             end: u64,
                             input: &VecDeque<TouchFrame>,
                             refined: &BTreeMap<u64, Vec<PosePlayer>>,
                             hidden: &BTreeMap<u64, BTreeSet<u64>>,
                             occluded: &OccludedTouchFrames,
                             window: (u64, u64)|
     -> Result<(), String> {
        let region_start = start.saturating_sub(HALO as u64).max(window.0);
        let region_end = (end + HALO as u64).min(window.1 + 1);
        let first = input
            .front()
            .ok_or("Touch frame buffer is empty")?
            .frame_index;
        if region_start < first
            || region_end
                > input
                    .back()
                    .ok_or("Touch frame buffer truncated")?
                    .frame_index
                    + 1
        {
            return Err("Touch segment missing lookbehind or lookahead".into());
        }
        let offset = (region_start - first) as usize;
        let n = (region_end - region_start) as usize;
        let mut block = input
            .iter()
            .skip(offset)
            .take(n)
            .cloned()
            .collect::<Vec<_>>();
        // Consume the completed postprocessing Ball Stabilizer pass, if present.
        // Raw GPU/replay evidence remains immutable and SHA-verified.
        if let Some(stabilized) = stabilized {
            use_stabilized_ball(&mut block, &stabilized.motion);
        } else {
            gate_ball_confidence(&mut block, settings.min_ball_score);
        }
        let clean = if stabilized.is_some() {
            block
        } else if let Some(mask) = ball_mask {
            for frame in &mut block {
                if !mask.accepted[frame.frame_index as usize] {
                    frame.selected_ball = None;
                }
            }
            block
        } else {
            exclude_ball_teleports(&block, width, height)
        };
        if start == window.0 {
            let serve_frames = &clean[..clean.len().min(INITIAL_SERVE_FLIGHT_FRAMES as usize)];
            let poses = if let Some((root, fusion, interpolation)) = pose_source {
                pose_frames_policy(root, fusion, serve_frames, Some(interpolation), refined)?
            } else {
                refined
                    .range(window.0..window.0.saturating_add(INITIAL_SERVE_FLIGHT_FRAMES))
                    .map(|(&frame_index, players)| PoseFrame {
                        frame_index,
                        players: players.clone(),
                    })
                    .collect()
            };
            let mut proposal =
                initial_serve_proposal(&clean, &poses, window.0, (width, height), settings, court);
            if court.is_some() && proposal.provisional_track_id.is_none() {
                let mut context = clean.clone();
                let next = context.last().map_or(window.0, |row| row.frame_index + 1);
                if next <= window.1 {
                    let mut samples = BTreeMap::<u64, usize>::new();
                    for player in context.iter().flat_map(|row| &row.players) {
                        *samples.entry(player.track_id).or_default() += 1;
                    }
                    crate::native_preview_overlay::for_each_verified_scoped_frame(
                        source,
                        expected_sha,
                        count,
                        &[(next, window.1)],
                        |row| {
                            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                                return Err("cancelled".into());
                            }
                            if let Some((frame, bytes)) = row {
                                let raw: TrackedFrame = serde_json::from_slice(bytes)
                                    .map_err(|e| format!("Invalid serve track source: {e}"))?;
                                let mut row = transform_frame(raw, frame)?;
                                row.selected_ball = None;
                                row.players.retain(|player| {
                                    let n = samples.entry(player.track_id).or_default();
                                    *n += 1;
                                    *n <= 30
                                });
                                if !row.players.is_empty() {
                                    context.push(row);
                                }
                            }
                            Ok(())
                        },
                    )?;
                    proposal = initial_serve_proposal(
                        &context,
                        &poses,
                        window.0,
                        (width, height),
                        settings,
                        court,
                    );
                }
            }
            initial_serves.push(proposal);
        }
        // Reconstruct bounded positions of existing tracked skeletons only.
        // The immutable replay and original GPU player detections remain unchanged.
        let mut continuous = if interpolate_players {
            reconstruct_track_gaps(&clean)
        } else {
            clean
        };
        for frame in &mut continuous {
            if let Some(ids) = hidden.get(&frame.frame_index) {
                frame.players.retain(|p| !ids.contains(&p.track_id));
            }
        }
        let filtered = if let Some(calibration) = court {
            court_touch::filter_on_court(&continuous, calibration)
        } else {
            continuous
        };
        for range in volley_core::touch_pipeline::rally_frame_ranges(&filtered, rally_starts)? {
            let evidence_frames: &[TouchFrame] = &filtered[range];
            let start = start.max(evidence_frames[0].frame_index);
            let end = end.min(evidence_frames.last().unwrap().frame_index + 1);
            if start >= end {
                continue;
            }
            let mut possible_ground = ground_stage
                .map(|stage| {
                    let first = stage.contacts.partition_point(|c| c.frame < start);
                    let last = stage.contacts.partition_point(|c| c.frame < end);
                    stage.contacts[first..last].to_vec()
                })
                .unwrap_or_default();
            let mut events = detect_ball_trajectory_touches(
                evidence_frames,
                width,
                height,
                start,
                end,
                settings,
                if ground_stage.is_some() {
                    None
                } else {
                    court.map(|court| (court, window.1))
                },
                primary_breaks.map(|events| {
                    let first = events.partition_point(|event| event.frame < start as i64);
                    let last = events.partition_point(|event| event.frame < end as i64);
                    &events[first..last]
                }),
                &mut possible_ground,
            )?;
            if let Some(impact) = initial_serves
                .last()
                .filter(|serve| serve.rally_start_frame == window.0)
                .and_then(|serve| serve.opening_reception.as_ref())
                .filter(|impact| {
                    (start..end).contains(&(impact.frame as u64))
                        && !events
                            .iter()
                            .any(|event| event.frame_index.abs_diff(impact.frame as u64) <= 6)
                })
            {
                let recovered = detect_ball_trajectory_touches(
                    evidence_frames,
                    width,
                    height,
                    start,
                    end,
                    settings,
                    court.map(|court| (court, window.1)),
                    Some(std::slice::from_ref(impact)),
                    &mut possible_ground,
                )?;
                events.extend(recovered);
                events.sort_by_key(|event| event.frame_index);
            }
            let eligible_tracks = court
                .zip(
                    initial_serves
                        .last()
                        .filter(|serve| serve.rally_start_frame == window.0),
                )
                .and_then(|(court, serve)| {
                    Some((
                        court,
                        serve.trajectory_start_frame?,
                        serve.provisional_track_id?,
                    ))
                })
                .map(|(court, launch, server)| {
                    court_touch::pre_crossing_tracks(
                        &events,
                        evidence_frames,
                        court,
                        launch,
                        server,
                    )
                })
                .unwrap_or_default();
            attach_touch_source_evidence(
                &mut events,
                evidence_frames,
                width,
                height,
                settings.max_reach_ratio,
                |frame, track| {
                    eligible_tracks
                        .get(&frame)
                        .is_none_or(|ids| ids.contains(&track))
                },
            );
            if let Some((root, fusion, interpolation)) = pose_source {
                let mut classification_settings = settings;
                classification_settings.require_pose = false;
                refine_pose_events_policy(
                    &mut events,
                    evidence_frames,
                    (width, height),
                    root,
                    fusion,
                    classification_settings,
                    Some(interpolation),
                    refined,
                    &eligible_tracks,
                    court,
                )?;
            }
            resolve_overhead_occlusion(
                &mut events,
                evidence_frames,
                refined,
                occluded,
                (width, height),
                settings,
                &eligible_tracks,
            );
            resolve_nearest_occluded_track(
                &mut events,
                evidence_frames,
                refined,
                occluded,
                (width, height),
                settings,
                &eligible_tracks,
            );
            refine_motion_linked_overhead(
                &mut events,
                evidence_frames,
                refined,
                (width, height),
                settings,
            );
            apply_training(
                &mut events,
                evidence_frames,
                pose_source,
                width,
                height,
                settings,
                training,
                refined,
            )?;
            if let Some(intervals) = preliminary_intervals {
                events.retain(|event| {
                    intervals.iter().any(|(first, last)| {
                        event.frame_index >= *first && event.frame_index <= *last
                    })
                });
            }
            if let Some(calibration) = court {
                court_touch::annotate(&mut events, evidence_frames, calibration);
            }
            if net.is_some() {
                for event in &mut events {
                    if event.action_prediction.as_ref().is_some_and(|p| {
                        p.kind == volley_core::action_prediction::ActionKind::Block
                    }) && !volley_core::court_geometry::observed_net_contact(
                        net,
                        [
                            event.ball_x_px / width as f64,
                            event.ball_y_px / height as f64,
                        ],
                    ) {
                        event.action_prediction = None;
                    }
                }
            }

            for event in &mut events {
                if let Some(track_id) = event.provisional_track_id {
                    let (first_slice, second_slice) = input.as_slices();
                    if !source_frame_contains_track(first_slice, event.frame_index, track_id)
                        && !source_frame_contains_track(second_slice, event.frame_index, track_id)
                    {
                        event.provisional_track_id = None;
                        event.body_contact_supported = false;
                        event.contact_landmark = None;
                        event.contact_pose_sample_frame = None;
                        event.action_prediction = None;
                        event.court = None;
                    }
                }
            }
            if let (Some(stabilized), Some(court), Some(breaks)) =
                (stabilized, court, primary_breaks)
            {
                events.retain(|event| {
                    if event.provisional_track_id.is_some()
                        || event.body_contact_supported
                        || possible_ground
                            .iter()
                            .chain(&ground_contacts)
                            .any(|contact| contact.frame == event.frame_index)
                        || event.motion_frame_index != event.frame_index
                    {
                        return true;
                    }
                    let Ok(index) = breaks
                        .binary_search_by_key(&(event.frame_index as i64), |impact| impact.frame)
                    else {
                        return true;
                    };
                    let Some(contact) = ground_stage::net_contact(
                        &stabilized.motion,
                        &breaks[index],
                        court,
                        width,
                        height,
                    ) else {
                        return true;
                    };
                    net_contacts.push(contact);
                    false
                });
                if net_contacts.len() + ground_contacts.len() + possible_ground.len() > 30_000 {
                    return Err("Net contact count exceeds limit".into());
                }
            }
            separate_ground_contacts(&mut events, &mut possible_ground);
            if let Some(calibration) = court {
                court_touch::attach_occluded_followups(
                    &mut events,
                    evidence_frames,
                    calibration,
                    (width, height),
                    pending.as_ref(),
                );
                for event in events
                    .iter_mut()
                    .filter(|e| e.inferred_body_reach_supported)
                {
                    let (first_slice, second_slice) = input.as_slices();
                    if event.provisional_track_id.is_some_and(|id| {
                        !source_frame_contains_track(first_slice, event.frame_index, id)
                            && !source_frame_contains_track(second_slice, event.frame_index, id)
                    }) {
                        event.provisional_track_id = None;
                        event.inferred_body_reach_supported = false;
                        event.action_prediction = None;
                        event.court = None;
                    }
                }
                if events
                    .iter()
                    .any(|e| e.inferred_body_reach_supported && e.action_prediction.is_some())
                {
                    if let Some((root, fusion, interpolation)) = pose_source {
                        let poses = pose_frames_policy(
                            root,
                            fusion,
                            evidence_frames,
                            Some(interpolation),
                            refined,
                        )?;
                        for event in events
                            .iter_mut()
                            .filter(|e| e.inferred_body_reach_supported)
                        {
                            let Some((id, geometry)) = event
                                .provisional_track_id
                                .zip(event.action_prediction.as_ref())
                            else {
                                continue;
                            };
                            let Some(player) = evidence_frames
                                .iter()
                                .find(|row| row.frame_index == event.frame_index)
                                .and_then(|row| row.players.iter().find(|p| p.track_id == id))
                            else {
                                continue;
                            };
                            let Some(pose) = poses
                                .iter()
                                .find(|row| row.frame_index == event.frame_index)
                                .and_then(|row| {
                                    row.players
                                        .iter()
                                        .find(|p| p.track_id == id && !p.interpolated)
                                })
                            else {
                                continue;
                            };
                            let evidence = volley_core::pose_classification::PoseEvidence {
                                keypoints: pose.keypoints,
                                ball_x_norm: event.ball_x_px / f64::from(width),
                                ball_y_norm: event.ball_y_px / f64::from(height),
                                video_width: f64::from(width),
                                video_height: f64::from(height),
                                player_bbox_norm: player.bbox_xyxy_norm,
                            };
                            if let Some(prediction) = refine_observed_pose_motion(
                                &poses,
                                event.frame_index,
                                id,
                                &evidence,
                                geometry,
                            ) {
                                event.action_prediction = Some(prediction);
                            }
                        }
                    }
                }
            }
            if ground_contacts.len() + possible_ground.len() + net_contacts.len() > 30_000 {
                return Err("Ground contact count exceeds limit".into());
            }
            ground_contacts.extend(possible_ground);
            for mut event in events {
                let at = event.frame_index;
                if settings.algorithm == TouchAlgorithm::BallTrajectory
                    && event.provisional_track_id.is_none()
                    && !ground_contacts
                        .iter()
                        .any(|contact| contact.frame.abs_diff(at) <= 10)
                    && !net_contacts
                        .iter()
                        .any(|contact| contact.frame.abs_diff(at) <= 3)
                {
                    let source_frame = at
                        .checked_sub(first)
                        .and_then(|offset| input.get(offset as usize));
                    if source_frame.is_some_and(|source| {
                        volley_core::touch_pipeline::attribute_unique_rebound_without_pose(
                            &mut event,
                            evidence_frames,
                            source,
                            refined.get(&at).map(Vec::as_slice).unwrap_or_default(),
                            (width, height),
                            settings,
                            eligible_tracks.get(&at).map(Vec::as_slice),
                        )
                    }) {
                        if let Some(calibration) = court {
                            court_touch::annotate(
                                std::slice::from_mut(&mut event),
                                evidence_frames,
                                calibration,
                            );
                        }
                    }
                }
                if let Some(proposal) = initial_serves
                    .last()
                    .filter(|p| preliminary_intervals.is_some() && p.rally_start_frame == window.0)
                {
                    classify_opening_serve(&mut event, proposal, evidence_frames, (width, height));
                    if !retain_serve_sequence_event(&mut event, proposal) {
                        continue;
                    }
                }
                if let (Some(calibration), Some(poses), Some(row)) = (
                    court,
                    refined.get(&event.frame_index),
                    evidence_frames
                        .iter()
                        .find(|row| row.frame_index == event.frame_index),
                ) {
                    let prior = pending
                        .as_ref()
                        .map(|p| (p.frame_index, p.court.map(|c| c.side)))
                        .or(previous_touch);
                    let side = previous_touch_side(
                        prior.filter(|(frame, _)| {
                            event.frame_index.saturating_sub(*frame) > separation
                        }),
                        event.frame_index,
                        windows,
                        rally_starts,
                        &ground_contacts,
                    );
                    let (first_slice, second_slice) = input.as_slices();
                    let eligible_poses = poses
                        .iter()
                        .filter(|pose| {
                            (source_frame_contains_track(
                                first_slice,
                                event.frame_index,
                                pose.track_id,
                            ) || source_frame_contains_track(
                                second_slice,
                                event.frame_index,
                                pose.track_id,
                            )) && eligible_tracks
                                .get(&event.frame_index)
                                .is_none_or(|ids| ids.contains(&pose.track_id))
                        })
                        .cloned()
                        .collect::<Vec<_>>();
                    court_touch::prefer_teammate_underhand(
                        &mut event,
                        row,
                        &eligible_poses,
                        calibration,
                        side,
                        (width, height),
                        settings,
                    );
                }
                motion_candidates += 1;

                if let Some(last) = select_pending_touch(&mut pending, event, separation) {
                    snap_initial_serve(&mut initial_serves, &last);
                    emitted_touch_frames.push(last.frame_index);
                    let typed = emit_contextual_touch(
                        &mut writer,
                        &mut output_hash,
                        last,
                        &mut previous_touch,
                        windows,
                        rally_starts,
                        &ground_contacts,
                        court,
                        net,
                        (width, height),
                    )?;
                    classified.set(classified.get() + u64::from(typed));
                    emitted += 1;
                }
            }
        }
        Ok(())
    };
    for index in 0..count {
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err("cancelled".into());
        }
        let bytes = reader.line()?.ok_or("CPU tracked frame JSONL truncated")?;
        let Some(&(window_start, window_end)) = windows.get(window_index) else {
            continue;
        };
        if index < window_start {
            continue;
        }
        let raw: TrackedFrame = serde_json::from_slice(&bytes)
            .map_err(|e| format!("Invalid CPU tracked frame: {e}"))?;
        let measured = measured_track_poses(&raw);
        let visible_rear = raw
            .tracked_players
            .iter()
            .filter_map(|p| {
                let visible = p
                    .visible_regions
                    .as_ref()
                    .filter(|r| !r.is_empty() || p.pose.is_some())?;
                let full = p.full_track_box?;
                if p.occluding_track_ids.is_empty() {
                    return None;
                }
                Some(OccludedTouchTrack {
                    track_id: p.track_id,
                    full,
                    visible: visible.clone(),
                    fronts: p.occluding_track_ids.clone(),
                })
            })
            .collect::<Vec<_>>();
        if !visible_rear.is_empty() {
            occluded.insert(index, visible_rear);
        }
        let has_visibility = raw
            .tracked_players
            .iter()
            .any(|p| p.visible_regions.is_some());
        if has_visibility {
            let ids = raw
                .tracked_players
                .iter()
                .filter(|p| {
                    p.visible_regions.as_ref().is_some_and(Vec::is_empty) && p.pose.is_none()
                })
                .map(|p| p.track_id)
                .collect::<BTreeSet<_>>();
            if !ids.is_empty() {
                hidden.insert(index, ids);
            }
        }
        if !measured.is_empty() || has_visibility {
            refined.insert(index, measured);
        }
        buffer.push_back(transform_frame(raw, index)?);
        while next_emit + (CHUNK + HALO) as u64 <= index + 1 {
            let end = next_emit + CHUNK as u64;
            process_block(
                next_emit,
                end,
                &buffer,
                &refined,
                &hidden,
                &occluded,
                (window_start, window_end),
            )?;
            completed_frames += end - next_emit;
            next_emit = end;
            if let Some(report) = on_progress.as_deref_mut() {
                report(completed_frames, scoped_frames, classified.get())?;
            }
            while buffer
                .front()
                .is_some_and(|row| row.frame_index < next_emit.saturating_sub(HALO as u64))
            {
                buffer.pop_front();
            }
            refined.retain(|frame, _| *frame >= next_emit.saturating_sub(HALO as u64));
            hidden.retain(|frame, _| *frame >= next_emit.saturating_sub(HALO as u64));
            occluded.retain(|frame, _| *frame >= next_emit.saturating_sub(HALO as u64));
        }
        if index == window_end {
            while next_emit <= window_end {
                let end = (next_emit + CHUNK as u64).min(window_end + 1);
                process_block(
                    next_emit,
                    end,
                    &buffer,
                    &refined,
                    &hidden,
                    &occluded,
                    (window_start, window_end),
                )?;
                completed_frames += end - next_emit;
                next_emit = end;
                if let Some(report) = on_progress.as_deref_mut() {
                    report(completed_frames, scoped_frames, classified.get())?;
                }
                while buffer
                    .front()
                    .is_some_and(|row| row.frame_index < next_emit.saturating_sub(HALO as u64))
                {
                    buffer.pop_front();
                }
            }
            buffer.clear();
            refined.clear();
            hidden.clear();
            occluded.clear();
            window_index += 1;
            next_emit = windows
                .get(window_index)
                .map(|(start, _)| *start)
                .unwrap_or(count);
        }
    }
    if reader.line()?.is_some() {
        return Err("CPU replay has extra undeclared frames".into());
    }
    if reader.finish() != expected_sha {
        return Err("CPU replay SHA-256 changed while reading Touch input".into());
    }
    if let Some(last) = pending {
        snap_initial_serve(&mut initial_serves, &last);
        emitted_touch_frames.push(last.frame_index);
        let typed = emit_contextual_touch(
            &mut writer,
            &mut output_hash,
            last,
            &mut previous_touch,
            windows,
            rally_starts,
            &ground_contacts,
            court,
            net,
            (width, height),
        )?;
        classified.set(classified.get() + u64::from(typed));
        emitted += 1;
    }
    if let (Some(report), Some(_)) = (on_progress, primary_breaks) {
        report(completed_frames, scoped_frames, classified.get())?;
    }
    writer
        .flush()
        .map_err(|e| format!("Flush physical touch candidates: {e}"))?;
    writer
        .get_ref()
        .sync_all()
        .map_err(|e| format!("Sync physical touch candidates: {e}"))?;
    if let Some(intervals) = preliminary_intervals {
        if let (Some(stabilized), Some(court)) = (stabilized, court) {
            ground_stage::reconcile_terminal_net_returns(
                &stabilized.motion,
                court,
                intervals,
                &emitted_touch_frames,
                &mut ground_contacts,
                &mut net_contacts,
            )?;
        }
        let path = output.with_file_name("initial_serve_proposals.partial.json");
        fs::write(
            &path,
            serde_json::to_vec(&json!({"initial_serve_proposals":initial_serves,"ground_contacts":ground_contacts,"net_contacts":net_contacts})).map_err(|e| e.to_string())?,
        )
        .map_err(|e| format!("Save initial serve proposals: {e}"))?;
    }
    Ok((
        format!("{:x}", output_hash.finalize()),
        emitted,
        motion_candidates,
    ))
}

fn published_touch_settings(requested: Option<TouchSettings>) -> Result<TouchSettings, String> {
    let mut settings = requested.unwrap_or_default().validate()?;
    settings.algorithm = TouchAlgorithm::BallTrajectory;
    settings.require_pose = false;
    Ok(settings)
}

pub(crate) fn process(state: &AppState, req: &TouchRequest) -> Result<Value, ApiError> {
    process_with_ball_scope_and_rally_settings(
        state,
        req,
        &[],
        volley_core::rally_reconstruction::RallySettings::default(),
    )
}

pub(crate) fn process_with_ball_scope_and_rally_settings(
    state: &AppState,
    req: &TouchRequest,
    rally_starts: &[u64],
    rally_settings: volley_core::rally_reconstruction::RallySettings,
) -> Result<Value, ApiError> {
    process_with_ball_scope_and_rally_settings_report(
        state,
        req,
        rally_starts,
        rally_settings,
        None,
        None,
        None,
        None,
        None,
    )
}

#[expect(clippy::too_many_arguments)]
pub(crate) fn attribute_primary_with_progress_cancel(
    state: &AppState,
    req: &TouchRequest,
    rally_settings: volley_core::rally_reconstruction::RallySettings,
    scope: &PrimaryRallyScope,
    stabilized: &StabilizedReplay,
    ground: &ground_stage::PrimaryTouchDetection,
    report: &mut TouchProgress<'_>,
    cancel: &AtomicBool,
) -> Result<Value, ApiError> {
    process_with_ball_scope_and_rally_settings_report(
        state,
        req,
        &[],
        rally_settings,
        Some(scope),
        Some(stabilized),
        Some(ground),
        Some(report),
        Some(cancel),
    )
}

#[expect(clippy::too_many_arguments)]
fn process_with_ball_scope_and_rally_settings_report(
    state: &AppState,
    req: &TouchRequest,
    rally_starts: &[u64],
    rally_settings: volley_core::rally_reconstruction::RallySettings,
    primary_scope: Option<&PrimaryRallyScope>,
    stabilized: Option<&StabilizedReplay>,
    ground: Option<&ground_stage::PrimaryTouchDetection>,
    mut report: Option<&mut TouchProgress<'_>>,
    cancel: Option<&AtomicBool>,
) -> Result<Value, ApiError> {
    if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
        return Err(storage::conflict("cancelled"));
    }
    if !state.writes_enabled {
        return Err(storage::conflict(
            "Touch recalculation requires an isolated working directory",
        ));
    }
    storage::project_id(&req.project_id)?;
    storage::video_name(&req.video)?;
    if !opaque_id(&req.replay_id) {
        return Err(storage::bad_request("Invalid CPU track replay ID"));
    }
    let settings = published_touch_settings(req.settings).map_err(storage::bad_request)?;
    let rally_settings = rally_settings.validate().map_err(storage::bad_request)?;
    // Fail before creating run artifacts if no trained checkpoint exists.
    // Model bytes never replace or mutate saved VBallNet inference evidence.
    let mut tcn = if settings.algorithm == TouchAlgorithm::TrajectoryTcn {
        Some(
            TrajectoryTcn::load(&state.repository_root.join("models").join(MODEL_FILENAME))
                .map_err(storage::bad_request)?,
        )
    } else {
        None
    };
    let tcn_sha = tcn.as_ref().map(|network| network.sha256().to_owned());
    let _guard = project_guard::write_guard(state, &req.project_id)?;
    let project = projects::existing_project(state, &req.project_id)?;
    if !project["videos"]
        .as_array()
        .is_some_and(|v| v.iter().any(|name| name.as_str() == Some(&req.video)))
    {
        return Err(storage::bad_request("Video not present in project"));
    }
    let plan = preparation::plan_for_run(
        state,
        &req.project_id,
        &req.video,
        "native_cpu_replays",
        &req.replay_id,
    )?;
    let prepared = plan
        .ready_path()
        .ok_or_else(|| storage::bad_request("Prepared video unavailable"))?;
    let (size, mtime) = inference_stream::source_stamp(prepared).map_err(storage::bad_request)?;
    let dimensions = volley_media::probe(prepared).map_err(storage::bad_request)?;
    if !(64..=16384).contains(&dimensions.width)
        || !(64..=16384).contains(&dimensions.height)
        || plan.identity.fps != 30
    {
        return Err(storage::bad_request(
            "CPU Touch requires 30-fps prepared media dimensions",
        ));
    }
    let court_calibration = video_edits::court_snapshot(state, &req.project_id, &req.video)?;
    let training_examples = training_samples::touch_examples(state)?;
    let project_dir = projects::project_root(state).join(&req.project_id);
    safe_folder(&project_dir).map_err(storage::bad_request)?;
    let replay_root = project_dir.join("native_cpu_replays");
    safe_folder(&replay_root).map_err(storage::bad_request)?;
    let replay_dir = replay_root.join(&req.replay_id);
    safe_folder(&replay_dir).map_err(storage::bad_request)?;
    let manifest_file = safe_file(&replay_dir, "manifest.json", MAX_MANIFEST_BYTES)
        .map_err(storage::bad_request)?;
    let manifest: Value = serde_json::from_slice(
        &fs::read(manifest_file)
            .map_err(|e| storage::internal(format!("Read CPU tracking manifest: {e}")))?,
    )
    .map_err(|e| storage::bad_request(format!("Invalid tracking manifest: {e}")))?;
    volley_media::preparation::verify_source_provenance(&plan.source, &manifest["original_source"])
        .map_err(storage::conflict)?;
    if manifest["schema"] != "volley-native-cpu-tracking/1"
        || manifest["state"] != "provisional_tracklets_rebuilt"
        || manifest["project_id"].as_str() != Some(&req.project_id)
        || manifest["replay_id"].as_str() != Some(&req.replay_id)
        || manifest["video"].as_str() != Some(&req.video)
        || manifest["fps"] != 30
        || manifest["file"] != "tracked_frames.jsonl"
        || manifest["track_ids_provisional"] != true
        || manifest["athlete_identities_confirmed"] != false
        || manifest["touches_confirmed"] != false
        || manifest["cpu_processing_complete"] != false
        || manifest["source_identity"] != json!({"bytes":size,"mtime_ns":mtime})
    {
        return Err(storage::bad_request(
            "CPU tracked frames are incompatible with source video",
        ));
    }
    let frames = manifest["frames"]
        .as_u64()
        .filter(|n| *n > 0 && *n <= 48 * 3600 * 30)
        .ok_or_else(|| storage::bad_request("Invalid CPU tracked frame count"))?;
    let primary_intervals = primary_scope
        .map(|scope| align_primary_intervals(&scope.intervals, scope.source_frames, frames))
        .transpose()
        .map_err(storage::bad_request)?;
    let mut primary_starts = vec![0];
    if let Some(intervals) = &primary_intervals {
        primary_starts.extend(intervals.iter().map(|(start, _)| *start).filter(|v| *v > 0));
    }
    let rally_starts = if primary_scope.is_some() {
        primary_starts.as_slice()
    } else {
        rally_starts
    };
    if let Some(update) = report.as_deref_mut() {
        let scoped_frames = primary_intervals
            .as_deref()
            .map(|intervals| intervals.iter().map(|(start, end)| end - start + 1).sum())
            .unwrap_or(frames);
        update(0, scoped_frames, 0).map_err(storage::internal)?;
    }
    let sha = manifest["sha256"]
        .as_str()
        .filter(|s| {
            s.len() == 64
                && s.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
        .ok_or_else(|| storage::bad_request("Tracked-frame checksum missing"))?
        .to_owned();
    let source = safe_file(&replay_dir, "tracked_frames.jsonl", MAX_INPUT_BYTES)
        .map_err(storage::bad_request)?;
    let local_cancel = AtomicBool::new(false);
    let owned_stabilized;
    let stabilized = match stabilized {
        Some(value) => value,
        None => {
            owned_stabilized = load_primary_replay(
                state,
                &req.project_id,
                &req.video,
                &req.replay_id,
                cancel.unwrap_or(&local_cancel),
            )
            .map_err(storage::bad_request)?;
            &owned_stabilized
        }
    };
    {
        if stabilized.source_sha256 != sha
            || stabilized.motion.points.len() as u64 != frames
            || stabilized.replay_id != req.replay_id
            || stabilized.project_root != project_dir
        {
            return Err(storage::conflict(
                "Ball Stabilizer does not match this CPU replay",
            ));
        }
    }
    let fusion_id = manifest["source_fusion_id"]
        .as_str()
        .filter(|id| opaque_id(id))
        .ok_or_else(|| storage::bad_request("Touch replay has no valid GPU fusion lineage"))?
        .to_owned();
    let output_root = project_dir.join("native_cpu_touch_runs");
    match fs::symlink_metadata(&output_root) {
        Ok(meta) if !meta.is_dir() || meta.file_type().is_symlink() => {
            return Err(storage::bad_request("Unsafe native touch run root"))
        }
        Ok(_) => (),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => fs::create_dir(&output_root)
            .map_err(|e| storage::internal(format!("Create native Touch runs folder: {e}")))?,
        Err(e) => {
            return Err(storage::internal(format!(
                "Check native Touch runs root: {e}"
            )))
        }
    }
    let touch_id = Uuid::new_v4().simple().to_string();
    let folder = output_root.join(&touch_id);
    fs::create_dir(&folder)
        .map_err(|e| storage::internal(format!("Create Touch run folder: {e}")))?;
    let result = (|| -> Result<Value, String> {
        let part = folder.join("touch_candidates.jsonl.partial");
        let pose_requested = req.pose_classification
            || settings.require_pose
            || settings.algorithm == TouchAlgorithm::PoseMotion
            || native_preview_pose::source_info(&project_dir, &fusion_id)?.is_some();
        let training_sha = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&training_examples).map_err(|e| e.to_string())?)
        );
        let pose_info = if pose_requested {
            native_preview_pose::source_info(&project_dir, &fusion_id)?
        } else {
            None
        };
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err("cancelled".into());
        }
        let preliminary = if let Some(intervals) = &primary_intervals {
            intervals.clone()
        } else {
            let continuous = crate::cpu_retrack::ball_track::continuous_intervals_from_positions(
                &stabilized.motion.points,
                crate::cpu_retrack::ball_track::CONTINUOUS_MIN_SECONDS,
            )?;
            crate::cpu_retrack::ball_track::filter_short_rallies(
                crate::cpu_retrack::ball_track::merge_continuous_intervals(
                    &continuous,
                    crate::cpu_retrack::ball_track::CONTINUOUS_MERGE_SECONDS,
                )?,
            )
        };
        let preliminary_scope_applied = true;
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err("cancelled".into());
        }
        let mut checked_progress = |done, total, classified| {
            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                return Err("cancelled".into());
            }
            if let Some(report) = report.as_deref_mut() {
                report(done, total, classified)?;
            }
            Ok(())
        };
        let persisted = {
            let (path, file_sha) = verified_ball_trajectory(
                &project_dir,
                &stabilized.summary(),
                &req.project_id,
                &req.video,
                &req.replay_id,
                &sha,
                frames,
            )?;
            let motion = read_canonical_ball_motion(
                &path,
                &file_sha,
                frames,
                stabilized.motion.confidence_frames,
                stabilized.motion.observed_frames,
            )?;
            StabilizedReplay {
                motion,
                source_sha256: sha.clone(),
                settings: stabilized.settings,
                artifact_id: stabilized.artifact_id.clone(),
                trajectory_sha256: file_sha,
                frames,
                project_root: project_dir.clone(),
                replay_id: req.replay_id.clone(),
                continuity: stabilized.continuity,
            }
        };
        if let Some(stage) = ground {
            if stage.summary["source_trajectory_sha256"] != stabilized.trajectory_sha256
                || stage.summary["court_revision"]
                    != json!(court_calibration.as_ref().map(|c| c.revision.as_str()))
                || stage.summary["width"] != dimensions.width
                || stage.summary["height"] != dimensions.height
            {
                return Err("Ground Detector input changed before Touch refinement".into());
            }
        }
        let (digest, events, raw) = detect_stream_with_pose(
            tcn.as_mut(),
            &source,
            &part,
            &sha,
            frames,
            dimensions.width,
            dimensions.height,
            settings,
            manifest["interpolate_players"].as_bool().unwrap_or(true),
            pose_requested.then_some((
                project_dir.as_path(),
                fusion_id.as_str(),
                manifest["interpolate_pose"].as_bool().unwrap_or(true),
            )),
            court_calibration
                .as_ref()
                .and_then(|value| value.transform.as_ref()),
            court_calibration.as_ref().and_then(|value| value.net),
            &training_examples,
            None,
            Some(&persisted),
            ground,
            rally_starts,
            preliminary_scope_applied.then_some(preliminary.as_slice()),
            Some(&mut checked_progress),
            cancel,
        )?;
        if inference_stream::source_stamp(prepared)? != (size, mtime) {
            return Err("Prepared source changed during CPU Touch replay".into());
        }
        if pose_requested
            && native_preview_pose::source_info(&project_dir, &fusion_id)? != pose_info
        {
            return Err("Pose evidence changed during CPU Touch replay".into());
        }
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err("cancelled".into());
        }
        fs::rename(part, folder.join(OUTPUT_FILE))
            .map_err(|e| format!("Publish motion-gated Touch events: {e}"))?;
        let mut record = json!({
            "schema":"volley-native-cpu-touch-proposals/1",
            "state":"motion_gated_touch_proposals",
            "project_id":req.project_id,
            "video":req.video,
            "touch_id":touch_id,
            "source_replay_id":req.replay_id,
            "source_replay_sha256":sha,
            "source_identity":{"bytes":size,"mtime_ns":mtime},
            "original_source":manifest["original_source"],
            "analysis_range":manifest["analysis_range"],
            "width":dimensions.width,"height":dimensions.height,"fps":30,
            "frames":frames,
            "settings":settings,
            "ball_tracking_policy":if primary_scope.is_some() || rally_starts.is_empty() {
                crate::cpu_retrack::ball_track::LOCAL_POLICY
            } else {
                crate::cpu_retrack::ball_track::POLICY
            },
            "leading_ball_rally_starts":if primary_scope.is_some() {json!([])} else {json!(rally_starts)},
            "leading_ball_min_score":settings.min_ball_score,
            "interpolate_players":manifest["interpolate_players"].as_bool().unwrap_or(true),
            "court_revision":court_calibration.as_ref().map(|c| &c.revision),
            "court_context_enabled":court_calibration.is_some(),
            "motion_supported_proposals_before_dedup":raw,
            "touch_candidates":events,
            "method":match settings.algorithm {
                TouchAlgorithm::PoseMotion => "vballnet_trajectory_body_contact_v12",
                TouchAlgorithm::Legacy => "vballnet_gravity_player_geometry_pose_contact_v11",
                TouchAlgorithm::TrajectoryTcn => "vballnet_volley3d_tcn_v1",
                TouchAlgorithm::BallTrajectory => "vballnet_touch_detector_v10",
            },
            "tcn_model_sha256":tcn_sha,
            "trajectory_detector_version":volley_core::touch_pipeline::TRAJECTORY_DETECTOR_VERSION,
            "pose_classification_requested":pose_requested,
            "human_training_example_count":training_examples.len(),
            "human_training_touch_sha256":training_sha,
            "pose_source_fusion_id": if pose_requested {json!(fusion_id)} else {Value::Null},
            "pose_source":pose_info.as_ref().map(|(id, sha, stride)| json!({"pose_run_id":id,"sha256":sha,"stride":stride})),
            "body_trajectory_intersection_required":settings.require_pose,
            "ball_source_switch_guard":true,
            "file":OUTPUT_FILE,
            "sha256":digest,
            "contacts_authoritatively_confirmed":false,
            "athlete_identities_verified":false,
            "action_technique_classification_complete":false,
            "automatic_action_predictions_enabled":true,
            "automatic_action_prediction_method":if pose_requested {
                volley_core::pose_classification::ACTION_PREDICTION_POLICY_VERSION
            } else { "unknown_touch_no_pose" },
            "cpu_processing_complete":false,
        });
        record["primary_touch_detector_reused"] =
            json!(ground.is_some_and(|stage| stage.summary["primary_breaks_reused"] == true));
        if let Some(stage) = ground {
            record["ground_detector"] = stage.summary.clone();
        }
        record["ball_stabilizer"] = stabilized.summary();
        let serve_proposals_file = folder.join("initial_serve_proposals.partial.json");
        let mut surface_data: Value = serde_json::from_slice(
            &fs::read(&serve_proposals_file)
                .map_err(|e| format!("Read initial serve proposals: {e}"))?,
        )
        .map_err(|e| format!("Invalid initial serve proposals: {e}"))?;
        fs::remove_file(&serve_proposals_file)
            .map_err(|e| format!("Remove temporary serve proposals: {e}"))?;
        let serve_proposals = surface_data["initial_serve_proposals"].take();
        let ground_contacts = surface_data["ground_contacts"].take();
        let net_contacts = surface_data["net_contacts"].take();
        record["initial_serve_attribution_version"] = json!(INITIAL_SERVE_ATTRIBUTION_VERSION);
        record["touch_side_attribution_version"] =
            json!(court_touch::TOUCH_SIDE_ATTRIBUTION_VERSION);
        record["ground_detector_version"] = json!(volley_core::motion::GROUND_DETECTOR_VERSION);
        record["terminal_net_return_version"] =
            json!(volley_core::motion::TERMINAL_NET_RETURN_VERSION);
        record["ground_contact_count"] = json!(ground_contacts.as_array().map_or(0, Vec::len));
        record["net_contact_count"] = json!(net_contacts.as_array().map_or(0, Vec::len));
        record["initial_serve_proposal_count"] =
            json!(serve_proposals.as_array().map_or(0, Vec::len));
        let preliminary_data = json!({
            "initial_serve_proposals":serve_proposals,
            "ground_contacts":ground_contacts,
            "net_contacts":net_contacts,
            "schema":"volley-native-preliminary-continuous-rallies/1",
            "source_replay_id":req.replay_id,
            "source_replay_sha256":sha,
            "frames":frames,
            "settings":rally_settings,
            "min_ball_score":settings.min_ball_score,
            "min_trajectory_seconds":crate::cpu_retrack::ball_track::CONTINUOUS_MIN_SECONDS,
            "merge_gap_seconds":crate::cpu_retrack::ball_track::CONTINUOUS_MERGE_SECONDS,
            "rally_intervals":preliminary,
            "primary_ball_job_id":primary_scope.map(|scope| scope.ball_job_id.as_str()),
            "primary_rally_mask_sha256":primary_scope.map(|scope| scope.sha256.as_str()),
            "primary_source_frames":primary_scope.map(|scope| scope.source_frames),
        });
        storage::write_json_atomic(&folder.join("preliminary_rallies.json"), &preliminary_data)
            .map_err(|e| format!("Save preliminary ball-only gameplay: {e:?}"))?;
        let preliminary_bytes = fs::read(folder.join("preliminary_rallies.json"))
            .map_err(|e| format!("Read preliminary gameplay checksum: {e}"))?;
        record["preliminary_rally_scope_version"] = json!(if primary_scope.is_some() {
            "primary_gpu_rally_mask_v1"
        } else {
            "coherent_vballnet_motion_v2"
        });
        record["primary_ball_job_id"] =
            json!(primary_scope.map(|scope| scope.ball_job_id.as_str()));
        record["primary_rally_mask_sha256"] =
            json!(primary_scope.map(|scope| scope.sha256.as_str()));
        record["preliminary_rally_scope_applied"] = json!(preliminary_scope_applied);
        record["preliminary_rally_settings"] = json!(rally_settings);
        record["preliminary_rally_file"] = json!("preliminary_rallies.json");
        record["preliminary_rally_sha256"] =
            json!(format!("{:x}", Sha256::digest(&preliminary_bytes)));
        record["preliminary_rally_interval_count"] = json!(preliminary_data["rally_intervals"]
            .as_array()
            .unwrap()
            .len());
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err("cancelled".into());
        }
        storage::write_json_atomic(&folder.join("manifest.json"), &record)
            .map_err(|e| format!("Save native Touch manifest: {e:?}"))?;
        Ok(record)
    })();
    match result {
        Ok(value) => Ok(value),
        Err(error) => {
            let _ = fs::remove_dir_all(&folder);
            Err(storage::bad_request(error))
        }
    }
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
mod tests {
    #[test]
    fn overhead_motion_uses_unique_visible_rear_and_rejects_arms_down_front() {
        use super::*;
        let event = PhysicalTouchCandidate {
            frame_index: 50,
            provisional_track_id: Some(4),
            probability: 0.8,
            ball_x_px: 470.0,
            ball_y_px: 380.0,
            motion_frame_index: 50,
            direction_change_deg: 100.0,
            speed_before_px_frame: 8.0,
            speed_after_px_frame: 20.0,
            velocity_residual_px_frame: 23.0,
            technique: "unknown_touch",
            action_prediction: None,
            court: None,
            physical_motion_supported: true,
            body_contact_supported: false,
            contact_landmark: None,
            contact_pose_sample_frame: None,
            ball_occluded_at_contact: false,
            inferred_body_reach_supported: false,
            athlete_identity_verified: false,
        };
        let mut front_pose = PosePlayer {
            track_id: 4,
            keypoints: [[0.0; 3]; 17],
            interpolated: false,
        };
        for (i, y) in [
            (0, 0.47),
            (5, 0.49),
            (6, 0.49),
            (7, 0.51),
            (8, 0.51),
            (9, 0.54),
            (10, 0.54),
        ] {
            front_pose.keypoints[i] = [0.47, y, 0.8];
        }
        let mut rear_pose = PosePlayer {
            track_id: 7,
            keypoints: [[0.0; 3]; 17],
            interpolated: false,
        };
        rear_pose.keypoints[0] = [0.47, 0.42, 0.6];
        rear_pose.keypoints[1] = [0.47, 0.415, 0.6];
        let player = |id, bbox| TouchPlayer {
            track_id: id,
            score: 0.8,
            touch_probability: None,
            bbox_xyxy_norm: bbox,
        };
        let frames = vec![TouchFrame {
            frame_index: 50,
            players: vec![
                player(4, [0.44, 0.45, 0.49, 0.60]),
                player(7, [0.46, 0.41, 0.49, 0.45]),
            ],
            selected_ball: Some(TouchBall {
                source_model: "vballnet".into(),
                score: 0.8,
                bbox_xyxy_norm: [0.47, 0.39, 0.49, 0.41],
            }),
        }];
        let refined = BTreeMap::from([
            (48, vec![rear_pose.clone()]),
            (50, vec![front_pose]),
            (52, vec![rear_pose]),
        ]);
        let rear = OccludedTouchTrack {
            track_id: 7,
            full: [0.45, 0.41, 0.5, 0.52],
            visible: vec![[0.46, 0.41, 0.49, 0.45]],
            fronts: vec![4],
        };
        let occluded = BTreeMap::from([(50, vec![rear.clone()])]);
        let mut events = vec![event.clone()];
        resolve_overhead_occlusion(
            &mut events,
            &frames,
            &refined,
            &occluded,
            (1000, 1000),
            TouchSettings::default(),
            &BTreeMap::new(),
        );
        assert_eq!(events[0].provisional_track_id, Some(7));
        assert!(!events[0].body_contact_supported);
        let mut events = vec![event.clone()];
        resolve_overhead_occlusion(
            &mut events,
            &frames,
            &refined,
            &BTreeMap::new(),
            (1000, 1000),
            TouchSettings::default(),
            &BTreeMap::new(),
        );
        assert_eq!(events[0].provisional_track_id, None);
        let mut other = rear;
        other.track_id = 8;
        let mut ambiguous_frames = frames.clone();
        ambiguous_frames[0]
            .players
            .push(player(8, [0.46, 0.41, 0.49, 0.45]));
        let mut ambiguous_poses = refined.clone();
        for f in [48, 52] {
            let mut p = ambiguous_poses[&f][0].clone();
            p.track_id = 8;
            ambiguous_poses.get_mut(&f).unwrap().push(p);
        }
        let mut ambiguous = occluded;
        ambiguous.get_mut(&50).unwrap().push(other);
        let mut events = vec![event];
        resolve_overhead_occlusion(
            &mut events,
            &ambiguous_frames,
            &ambiguous_poses,
            &ambiguous,
            (1000, 1000),
            TouchSettings::default(),
            &BTreeMap::new(),
        );
        assert_eq!(events[0].provisional_track_id, None);
    }
    #[test]
    fn unassigned_turn_can_use_bracketed_rear_geometry_without_claiming_body_contact() {
        use super::*;
        let event = PhysicalTouchCandidate {
            frame_index: 50,
            provisional_track_id: None,
            probability: 0.8,
            ball_x_px: 425.0,
            ball_y_px: 380.0,
            motion_frame_index: 50,
            direction_change_deg: 160.0,
            speed_before_px_frame: 18.0,
            speed_after_px_frame: 10.0,
            velocity_residual_px_frame: 27.0,
            technique: "unknown_touch",
            action_prediction: None,
            court: None,
            physical_motion_supported: true,
            body_contact_supported: false,
            contact_landmark: None,
            contact_pose_sample_frame: None,
            ball_occluded_at_contact: false,
            inferred_body_reach_supported: false,
            athlete_identity_verified: false,
        };
        let rear = OccludedTouchTrack {
            track_id: 7,
            full: [0.42, 0.42, 0.45, 0.56],
            visible: vec![],
            fronts: vec![4],
        };
        let player = |id, score, bbox| TouchPlayer {
            track_id: id,
            score,
            bbox_xyxy_norm: bbox,
            touch_probability: None,
        };
        let frame = TouchFrame {
            frame_index: 50,
            players: vec![
                player(7, 0.0, rear.full),
                player(4, 0.9, [0.455, 0.41, 0.50, 0.65]),
            ],
            selected_ball: Some(TouchBall {
                source_model: "vballnet".into(),
                score: 0.9,
                bbox_xyxy_norm: [0.415, 0.37, 0.435, 0.39],
            }),
        };
        let mut pose = PosePlayer {
            track_id: 7,
            keypoints: [[0.0; 3]; 17],
            interpolated: false,
        };
        pose.keypoints[0] = [0.435, 0.43, 0.7];
        pose.keypoints[1] = [0.432, 0.429, 0.7];
        let poses = BTreeMap::from([(46, vec![pose.clone()]), (55, vec![pose])]);
        let occluded = BTreeMap::from([(50, vec![rear])]);
        let mut events = vec![event.clone()];
        resolve_nearest_occluded_track(
            &mut events,
            std::slice::from_ref(&frame),
            &poses,
            &occluded,
            (1000, 1000),
            TouchSettings::default(),
            &BTreeMap::new(),
        );
        assert_eq!(events[0].provisional_track_id, Some(7));
        assert!(!events[0].body_contact_supported);
        let mut ambiguous = frame;
        ambiguous
            .players
            .push(player(8, 0.9, [0.42, 0.42, 0.45, 0.56]));
        let mut events = vec![event];
        resolve_nearest_occluded_track(
            &mut events,
            &[ambiguous],
            &poses,
            &occluded,
            (1000, 1000),
            TouchSettings::default(),
            &BTreeMap::new(),
        );
        assert_eq!(events[0].provisional_track_id, None);
    }

    #[test]
    fn overhead_ball_cannot_be_assigned_to_player_with_both_arms_down() {
        let mut pose = super::PosePlayer {
            track_id: 4,
            keypoints: [[0.0; 3]; 17],
            interpolated: false,
        };
        for (i, y) in [
            (0, 0.46),
            (5, 0.48),
            (6, 0.48),
            (7, 0.51),
            (8, 0.51),
            (9, 0.54),
            (10, 0.53),
        ] {
            pose.keypoints[i] = [0.48, y, 0.8];
        }
        assert!(super::overhead_contact_contradicted(
            &pose, 0.38, 0.008, 0.15, 0.28
        ));
        pose.keypoints[10][1] = 0.40;
        assert!(!super::overhead_contact_contradicted(
            &pose, 0.38, 0.008, 0.15, 0.28
        ));
        pose.keypoints[10][1] = 0.53;
        pose.keypoints[10][2] = 0.1;
        assert!(!super::overhead_contact_contradicted(
            &pose, 0.38, 0.008, 0.15, 0.28
        ));
    }
    #[test]
    fn occlusion_visibility_keeps_hidden_tracks_out_of_touch_geometry() {
        let player = |id, score, regions: serde_json::Value| {
            serde_json::json!({
                "track_id":id,"is_verified_athlete":false,
                "detection":{"frame_index":0,"class_name":"player","query_index":0,
                    "score":score,"bbox_xyxy_norm":[0.2,0.2,0.4,0.6]},
                "visible_regions":regions
            })
        };
        let source: super::TrackedFrame = serde_json::from_value(serde_json::json!({
            "frame_index":0,"tracked_players":[
                player(7,0.0,serde_json::json!([])),
                player(4,0.8,serde_json::json!([[0.2,0.2,0.4,0.3]]))
            ],"track_ids_provisional":true,
            "confirmed_athlete_identities":false,"touches_confirmed":false
        }))
        .unwrap();
        let frame = super::transform_frame(source, 0).unwrap();
        assert_eq!(frame.players.len(), 1);
        assert_eq!(frame.players[0].track_id, 4);
        assert_eq!(frame.players[0].bbox_xyxy_norm, [0.2, 0.2, 0.4, 0.3]);
    }

    fn serve_entry_fixture(start: u64, delay: u64) -> Vec<TouchFrame> {
        (start..start + 90)
            .map(|frame_index| {
                let offset = frame_index - start;
                let mut players = vec![TouchPlayer {
                    track_id: 7,
                    score: 0.9,
                    bbox_xyxy_norm: [0.45, 0.43, 0.48, 0.55],
                    touch_probability: None,
                }];
                if offset >= delay {
                    let movement = ((offset - delay) as f64 * 0.004).min(0.15);
                    players.push(TouchPlayer {
                        track_id: 42,
                        score: 0.9,
                        bbox_xyxy_norm: [0.50, 0.94 - movement, 0.54, 1.0 - movement],
                        touch_probability: None,
                    });
                }
                TouchFrame {
                    frame_index,
                    players,
                    selected_ball: Some(TouchBall {
                        source_model: "vballnet".into(),
                        score: 0.9,
                        bbox_xyxy_norm: [0.41, 0.30, 0.43, 0.32],
                    }),
                }
            })
            .collect()
    }

    #[test]
    fn serve_roster_regression_visible_launch_without_pose_and_late_interior() {
        let mut frames = serve_entry_fixture(100, 24);
        for frame in &mut frames {
            frame.players[0].bbox_xyxy_norm = [0.40, 0.30, 0.45, 0.50];
        }
        let visible = visible_launch_players(&frames, 100, 0.35, |id| id == 7);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].0, 7);
        for frame in &mut frames[24..] {
            frame.players[1].bbox_xyxy_norm = [0.60, 0.60, 0.65, 0.80];
        }
        assert_eq!(
            unique_post_serve_entry(&frames, 100, 100, |id| id == 42, true),
            Some(42)
        );
        assert_eq!(
            unique_post_serve_entry(&frames, 100, 100, |id| id == 42, false),
            None
        );
    }

    #[test]
    fn serve_roster_regression_clipped_server_at_flight_start() {
        let mut frames = serve_entry_fixture(100, 0);
        for frame in &mut frames {
            frame.players.retain(|p| p.track_id == 42);
            for player in &mut frame.players {
                player.bbox_xyxy_norm = [0.66, 0.80, 0.90, 1.0];
            }
            frame.selected_ball.as_mut().unwrap().bbox_xyxy_norm = [0.73, 0.67, 0.75, 0.69];
        }
        let visible = visible_launch_players(&frames, 104, 0.35, |_| true);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].0, 42);
    }

    #[test]
    fn serve_roster_regression_partially_visible_entry() {
        let frames = serve_entry_fixture(100, 0);
        let proposal = initial_serve_proposal(
            &frames,
            &[],
            100,
            (1920, 1080),
            TouchSettings::default(),
            None,
        );
        assert_eq!(proposal.provisional_track_id, Some(42));
    }

    #[test]
    fn offscreen_serve_links_unique_stable_edge_entry() {
        for delay in [24, 50] {
            let frames = serve_entry_fixture(100, delay);
            let proposal = initial_serve_proposal(
                &frames,
                &[],
                100,
                (1920, 1080),
                TouchSettings::default(),
                None,
            );
            assert_eq!(proposal.provisional_track_id, Some(42));
            assert!(!proposal.identity_verified);
        }
    }

    #[test]
    fn nearby_box_without_strike_does_not_steal_offscreen_serve() {
        let mut frames = serve_entry_fixture(100, 50);
        for frame in &mut frames {
            frame.players[0].bbox_xyxy_norm = [0.40, 0.30, 0.45, 0.50];
        }
        assert_eq!(
            initial_serve_proposal(
                &frames,
                &[],
                100,
                (1920, 1080),
                TouchSettings::default(),
                None
            )
            .provisional_track_id,
            Some(42)
        );
    }
    fn visible_serve_fixture(ids: &[u64], moving: bool) -> (Vec<TouchFrame>, Vec<PoseFrame>) {
        let mut frames = serve_entry_fixture(100, 24);
        for frame in &mut frames {
            frame.players[0].bbox_xyxy_norm = [0.40, 0.25, 0.45, 0.50];
            for &id in ids.iter().filter(|&&id| id != 7) {
                let mut another = frame.players[0].clone();
                another.track_id = id;
                frame.players.push(another);
            }
            if frame.frame_index > 100 {
                let dy = ((frame.frame_index - 100) as f64 * 0.015).min(0.2);
                frame.selected_ball.as_mut().unwrap().bbox_xyxy_norm =
                    [0.41, 0.30 - dy, 0.43, 0.32 - dy];
            }
        }
        let poses = [100, 104]
            .into_iter()
            .map(|frame_index| {
                let players = ids
                    .iter()
                    .map(|&track_id| {
                        let mut keypoints = [[0.0; 3]; 17];
                        keypoints[5] = [0.42, 0.42, 0.9];
                        keypoints[7] = [0.42, 0.36, 0.9];
                        keypoints[9] = [
                            0.42,
                            if moving && frame_index == 104 {
                                0.27
                            } else {
                                0.31
                            },
                            0.9,
                        ];
                        PosePlayer {
                            track_id,
                            keypoints,
                            interpolated: false,
                        }
                    })
                    .collect();
                PoseFrame {
                    frame_index,
                    players,
                }
            })
            .collect();
        (frames, poses)
    }

    #[test]
    fn opening_serve_classifies_observed_strike_not_opponent_reception() {
        use volley_core::action_prediction::ActionKind;
        let mut frames = serve_entry_fixture(100, 24);
        frames[46].players[0].track_id = 6;
        let mut proposal = InitialServeProposal {
            rally_start_frame: 100,
            trajectory_start_frame: Some(145),
            first_crossing_frame: Some(170),
            opening_reception: None,
            provisional_track_id: Some(6),
            kind: "serve",
            identity_verified: false,
            source: "rally_trajectory_start_v1",
        };
        let [mut event, _] = recorded_rebound_and_departure(146);
        event.ball_occluded_at_contact = false;
        event.speed_after_px_frame = 32.0;
        event.contact_landmark = Some(volley_core::pose_contact::BodyContact {
            joint_indices: [8, 10],
            point_px: [496.0, 350.0],
            distance_px: 0.25,
            normalized_distance: 0.0,
        });
        event.court = Some(volley_core::court_geometry::CourtContactEvidence {
            x_m: 9.5,
            y_m: 0.0,
            side: CourtSide::Far,
            near_net: false,
            in_serve_zone: true,
        });
        let mut other = event.clone();
        other.provisional_track_id = Some(42);
        classify_opening_serve(&mut other, &proposal, &frames, (1280, 720));
        assert!(other.action_prediction.is_none());
        let mut reception = event.clone();
        reception.frame_index = 180;
        classify_opening_serve(&mut reception, &proposal, &frames, (1280, 720));
        assert!(reception.action_prediction.is_none());
        classify_opening_serve(&mut event, &proposal, &frames, (1280, 720));
        assert_eq!(
            event.action_prediction.as_ref().map(|p| p.kind),
            Some(ActionKind::Serve)
        );
        snap_initial_serve(std::slice::from_mut(&mut proposal), &event);
        assert_eq!(proposal.trajectory_start_frame, Some(146));
        assert!(retain_serve_sequence_event(&mut event, &proposal));
        let mut duplicate = event.clone();
        duplicate.frame_index = 150;
        duplicate.motion_frame_index = 150;
        duplicate.direction_change_deg = 90.0;
        duplicate.probability = 0.99;
        let mut pending = Some(event.clone());
        assert!(select_pending_touch(&mut pending, duplicate, 3).is_none());
        let mut same_track_echo = event.clone();
        same_track_echo.frame_index = 149;
        same_track_echo.action_prediction = None;
        assert!(!retain_serve_sequence_event(
            &mut same_track_echo,
            &proposal
        ));
        assert!(!retain_serve_sequence_event(&mut other, &proposal));
        let mut echo = reception.clone();
        echo.frame_index = 169;
        assert!(!retain_serve_sequence_event(&mut echo, &proposal));
        assert!(retain_serve_sequence_event(&mut reception, &proposal));
        let mut late_serve = event.clone();
        late_serve.frame_index = 180;
        assert!(retain_serve_sequence_event(&mut late_serve, &proposal));
        assert!(late_serve.action_prediction.is_none());
        proposal.provisional_track_id = None;
        assert!(!retain_serve_sequence_event(&mut event, &proposal));
    }

    #[test]
    fn delayed_high_serve_uses_return_after_the_initial_player_window() {
        let project = |[x, y, z]: [f64; 3]| {
            let d = 1.0 + 0.05 * x;
            [
                (0.5 + 0.03 * x + 0.04 * y) / d,
                (0.5 - 0.01 * x - 0.09 * z) / d,
            ]
        };
        let court = CourtTransform::new(
            [
                [-9., -4.5, 0.],
                [9., -4.5, 0.],
                [9., 4.5, 0.],
                [-9., 4.5, 0.],
            ]
            .map(project),
        )
        .unwrap()
        .with_net(Some([[0., -4.5, 2.43], [0., 4.5, 2.43]].map(project)))
        .unwrap();
        let launch = 45;
        let frames = (0..120)
            .map(|frame_index| {
                let t = (frame_index as f64 - launch as f64) / 30.;
                let [x, y] = project([9. - 10. * t, 0., 2.2 + 9.8 * t - 4.905 * t * t]);
                TouchFrame {
                    frame_index,
                    players: vec![],
                    selected_ball: (frame_index >= launch && t <= 2.4 && y >= 0.).then_some(
                        TouchBall {
                            source_model: "vballnet".into(),
                            score: 0.9,
                            bbox_xyxy_norm: [x - 0.003, y - 0.003, x + 0.003, y + 0.003],
                        },
                    ),
                }
            })
            .collect::<Vec<_>>();
        let settings = TouchSettings::default();
        assert_eq!(
            calibrated_serve_origin(&frames[..90], 0, &court, settings.min_ball_score),
            None
        );
        assert_eq!(
            calibrated_serve_origin(&frames, 0, &court, settings.min_ball_score),
            Some((launch, CourtSide::Far))
        );
    }

    #[test]
    fn far_serve_uses_deepest_opening_track_without_pose() {
        let project = |[x, y, z]: [f64; 3]| {
            let d = 1.0 + 0.05 * x;
            [
                (0.5 + 0.03 * x + 0.04 * y) / d,
                (0.5 - 0.01 * x - 0.09 * z) / d,
            ]
        };
        let court = CourtTransform::new(
            [
                [-9., -4.5, 0.],
                [9., -4.5, 0.],
                [9., 4.5, 0.],
                [-9., 4.5, 0.],
            ]
            .map(project),
        )
        .unwrap()
        .with_net(Some([[0., -4.5, 2.43], [0., 4.5, 2.43]].map(project)))
        .unwrap();
        let mut frames = (0..40)
            .map(|frame_index| {
                let t = frame_index as f64 / 30.;
                let [x, y] = project([9. - 12. * t, t, 2.2 + 5.5 * t - 4.905 * t * t]);
                let players = [
                    (7, 9., 0., 1.8),
                    (8, 4., 1., 1.8),
                    (9, -5., -1., 1.8),
                    (10, 9., 15., 3.),
                ]
                .into_iter()
                .map(|(track_id, x, y, height)| {
                    let [cx, bottom] = project([x, y, 0.]);
                    let top = project([x, y, height])[1];
                    TouchPlayer {
                        track_id,
                        score: 0.9,
                        bbox_xyxy_norm: [cx - 0.01, top, cx + 0.01, bottom],
                        touch_probability: None,
                    }
                })
                .collect();
                TouchFrame {
                    frame_index,
                    players,
                    selected_ball: Some(TouchBall {
                        source_model: "vballnet".into(),
                        score: 0.9,
                        bbox_xyxy_norm: [x - 0.003, y - 0.003, x + 0.003, y + 0.003],
                    }),
                }
            })
            .collect::<Vec<_>>();
        let settings = TouchSettings::default();
        assert_eq!(
            calibrated_serve_origin(&frames, 0, &court, settings.min_ball_score),
            Some((0, CourtSide::Far))
        );
        let proposal =
            initial_serve_proposal(&frames, &[], 0, (1920, 1080), settings, Some(&court));
        assert_eq!(proposal.provisional_track_id, Some(7));
        assert_eq!(proposal.trajectory_start_frame, Some(0));
        assert!(!proposal.identity_verified);

        frames[0].players[1].bbox_xyxy_norm = frames[0].players[0].bbox_xyxy_norm;
        for frame in &mut frames {
            frame.players[2].bbox_xyxy_norm[1] = 0.01;
        }
        let mut late = frames[0].players[0].clone();
        late.track_id = 11;
        late.bbox_xyxy_norm[1] = 0.01;
        for frame in &mut frames[6..] {
            frame.players.push(late.clone());
        }
        assert_eq!(
            initial_serve_proposal(&frames, &[], 0, (1920, 1080), settings, Some(&court))
                .provisional_track_id,
            Some(7)
        );
    }

    #[test]
    fn side_camera_serve_uses_court_depth_not_image_height() {
        for (direction, diagonal) in [(-1.0, 0.0), (1.0, 0.0), (-1.0, 0.02), (1.0, 0.02)] {
            let project = |[x, y, z]: [f64; 3]| {
                let lateral = direction * y;
                let d = 1.0 + 0.035 * lateral + diagonal * x;
                [
                    0.5 + direction * 0.035 * x / d,
                    (0.5 - 0.025 * lateral - diagonal * 0.5 * x - 0.09 * z) / d,
                ]
            };
            let court = CourtTransform::new(
                [
                    [-9., -4.5, 0.],
                    [9., -4.5, 0.],
                    [9., 4.5, 0.],
                    [-9., 4.5, 0.],
                ]
                .map(project),
            )
            .unwrap()
            .with_net(Some([[0., -4.5, 2.43], [0., 4.5, 2.43]].map(project)))
            .unwrap();
            let frames = (0..40)
                .map(|frame_index| {
                    let t = frame_index as f64 / 30.;
                    let [x, y] = project([
                        9. - 12. * t,
                        direction * (-2. + t),
                        2.2 + 5.5 * t - 4.905 * t * t,
                    ]);
                    let players = [(7, 9.5, -2.), (8, 5., 3.), (9, -9., 3.)]
                        .into_iter()
                        .map(|(track_id, x, y)| {
                            let [cx, bottom] = project([x, direction * y, 0.]);
                            let top = project([x, direction * y, 1.8])[1];
                            TouchPlayer {
                                track_id,
                                score: 0.9,
                                bbox_xyxy_norm: [cx - 0.01, top, cx + 0.01, bottom],
                                touch_probability: None,
                            }
                        })
                        .collect();
                    TouchFrame {
                        frame_index,
                        players,
                        selected_ball: Some(TouchBall {
                            source_model: "vballnet".into(),
                            score: 0.9,
                            bbox_xyxy_norm: [x - 0.003, y - 0.003, x + 0.003, y + 0.003],
                        }),
                    }
                })
                .collect::<Vec<_>>();
            let settings = TouchSettings::default();
            assert!(
                frames[0].players[1].bbox_xyxy_norm[1] < frames[0].players[0].bbox_xyxy_norm[1]
            );
            assert_eq!(
                calibrated_serve_origin(&frames, 0, &court, settings.min_ball_score),
                Some((0, CourtSide::Far))
            );
            assert_eq!(
                initial_serve_proposal(&frames, &[], 0, (1920, 1080), settings, Some(&court))
                    .provisional_track_id,
                Some(7)
            );
        }
    }

    #[test]
    fn calibrated_serve_does_not_promote_unverified_arm_motion() {
        let (frames, poses) = visible_serve_fixture(&[7], true);
        let court = CourtTransform::new([[0.1, 0.2], [0.9, 0.2], [0.9, 0.8], [0.1, 0.8]])
            .unwrap()
            .with_net(Some([[0.5, 0.05], [0.5, 0.65]]))
            .unwrap();
        let result = initial_serve_proposal(
            &frames,
            &poses,
            100,
            (1920, 1080),
            TouchSettings::default(),
            Some(&court),
        );
        assert_eq!(result.provisional_track_id, None);
        assert_eq!(result.trajectory_start_frame, None);
    }

    #[test]
    fn opening_incoming_trajectory_keeps_server_on_original_side() {
        let project = |[x, y, z]: [f64; 3]| {
            let d = 1.0 + 0.035 * y;
            [0.5 + 0.035 * x / d, (0.5 - 0.025 * y - 0.09 * z) / d]
        };
        let court = CourtTransform::new(
            [
                [-9., -4.5, 0.],
                [9., -4.5, 0.],
                [9., 4.5, 0.],
                [-9., 4.5, 0.],
            ]
            .map(project),
        )
        .unwrap()
        .with_net(Some([[0., -4.5, 2.43], [0., 4.5, 2.43]].map(project)))
        .unwrap();
        for direction in [-1., 1.] {
            for delay in [0, 16, 95, 160] {
                let frames = (0..210)
                    .map(|frame_index| {
                        let t = (frame_index as f64 - 12.) / 30.;
                        let ball = if frame_index < 12 {
                            project([direction * (-4. - 20. * t), 0., 1.8 - 3. * t])
                        } else {
                            project([
                                direction * (-4. + 12. * t),
                                0.,
                                1.8 + 5.5 * t - 4.905 * t * t,
                            ])
                        };
                        let mut players = vec![];
                        for (id, x, y) in [(7, 9.5, 0.), (8, 3., 1.), (9, -4., 0.)] {
                            if id == 7 && frame_index < delay {
                                continue;
                            }
                            let x = if id == 7 && delay > 0 { 7. } else { x };
                            let [cx, bottom] = project([direction * x, y, 0.]);
                            let top = project([direction * x, y, 1.8])[1];
                            players.push(TouchPlayer {
                                track_id: id,
                                score: 0.9,
                                bbox_xyxy_norm: [cx - 0.01, top, cx + 0.01, bottom],
                                touch_probability: None,
                            });
                        }
                        TouchFrame {
                            frame_index,
                            players,
                            selected_ball: Some(TouchBall {
                                source_model: "vballnet".into(),
                                score: 0.9,
                                bbox_xyxy_norm: [
                                    ball[0] - 0.003,
                                    ball[1] - 0.003,
                                    ball[0] + 0.003,
                                    ball[1] + 0.003,
                                ],
                            }),
                        }
                    })
                    .collect::<Vec<_>>();
                let proposal = initial_serve_proposal(
                    &frames,
                    &[],
                    0,
                    (1920, 1080),
                    TouchSettings::default(),
                    Some(&court),
                );
                assert_eq!(
                    proposal.provisional_track_id,
                    Some(7),
                    "direction={direction}, delay={delay}"
                );
                assert_eq!(proposal.trajectory_start_frame, Some(0));
                assert!(proposal
                    .first_crossing_frame
                    .is_some_and(|frame| frame < 12));
                let [mut reception, _] = recorded_rebound_and_departure(12);
                reception.provisional_track_id = Some(9);
                assert!(retain_serve_sequence_event(&mut reception, &proposal));
            }
        }
    }
    #[test]
    fn quantized_opening_reception_survives_4k_pixel_tolerance() {
        let coords = [
            (202., 107.),
            (203., 112.),
            (203., 115.),
            (205., 119.),
            (203., 128.),
            (207., 132.),
            (210., 142.),
            (203., 152.),
            (208., 148.),
            (209., 149.),
            (211., 149.),
            (214., 139.),
            (218., 131.),
            (224., 128.),
            (227., 119.),
            (230., 112.),
            (233., 104.),
            (237., 97.),
            (240., 92.),
        ];
        let frames = coords
            .iter()
            .enumerate()
            .map(|(i, &(x, y))| TouchFrame {
                frame_index: i as u64,
                players: vec![],
                selected_ball: Some(TouchBall {
                    source_model: "vballnet".into(),
                    score: 0.9,
                    bbox_xyxy_norm: [
                        x / 512.0 - 0.003,
                        y / 288.0 - 0.003,
                        x / 512.0 + 0.003,
                        y / 288.0 + 0.003,
                    ],
                }),
            })
            .collect::<Vec<_>>();
        let impact = opening_reception_break(&frames, (2160, 3840), 6, 9, 0.35).unwrap();
        assert_eq!(impact.frame, 7);
        assert!(impact.motion.angle > 150.0);
        assert!((impact.position[1] - 152.0 / 288.0 * 3840.0).abs() < 0.01);
    }

    #[test]
    fn serve_track_must_be_on_ballistic_origin_side() {
        let court = CourtTransform::new([[0.1, 0.2], [0.9, 0.2], [0.9, 0.8], [0.1, 0.8]]).unwrap();
        let mut frames = serve_entry_fixture(100, 24);
        for frame in &mut frames {
            frame.players[0].bbox_xyxy_norm = [0.65, 0.25, 0.75, 0.65];
        }
        assert!(!serve_track_on_origin_side(
            &frames,
            7,
            &court,
            CourtSide::Near
        ));
        assert!(serve_track_on_origin_side(
            &frames,
            7,
            &court,
            CourtSide::Far
        ));
    }

    #[test]
    fn visible_serve_takes_precedence_over_late_entry() {
        let (frames, poses) = visible_serve_fixture(&[7], true);
        assert_eq!(
            initial_serve_proposal(
                &frames,
                &poses,
                100,
                (1920, 1080),
                TouchSettings::default(),
                None
            )
            .provisional_track_id,
            Some(7)
        );
    }

    #[test]
    fn stationary_arm_does_not_claim_serve() {
        let (frames, poses) = visible_serve_fixture(&[7], false);
        assert_eq!(
            initial_serve_proposal(
                &frames,
                &poses,
                100,
                (1920, 1080),
                TouchSettings::default(),
                None
            )
            .provisional_track_id,
            Some(42)
        );
    }

    #[test]
    fn ambiguous_visible_contact_blocks_offscreen_fallback() {
        let (frames, poses) = visible_serve_fixture(&[7, 8], true);
        assert_eq!(
            initial_serve_proposal(
                &frames,
                &poses,
                100,
                (1920, 1080),
                TouchSettings::default(),
                None
            )
            .provisional_track_id,
            None
        );
    }

    #[test]
    fn offscreen_serve_rejects_ambiguous_entries_and_interior_reappearance() {
        let mut frames = serve_entry_fixture(100, 24);
        for frame in &mut frames[24..] {
            let mut another = frame.players[1].clone();
            another.track_id = 43;
            frame.players.push(another);
        }
        assert_eq!(
            initial_serve_proposal(
                &frames,
                &[],
                100,
                (1920, 1080),
                TouchSettings::default(),
                None
            )
            .provisional_track_id,
            None
        );
        let mut frames = serve_entry_fixture(100, 24);
        for frame in &mut frames[24..] {
            frame.players[1].bbox_xyxy_norm = [0.60, 0.60, 0.65, 0.80];
        }
        assert_eq!(
            initial_serve_proposal(
                &frames,
                &[],
                100,
                (1920, 1080),
                TouchSettings::default(),
                None
            )
            .provisional_track_id,
            None
        );
    }

    #[test]
    fn initial_serve_rejects_single_interior_detection_after_launch() {
        let mut frames = (100..200)
            .map(|frame_index| TouchFrame {
                frame_index,
                players: Vec::new(),
                selected_ball: (frame_index < 110).then_some(TouchBall {
                    source_model: "vballnet".into(),
                    score: 0.9,
                    bbox_xyxy_norm: [0.49, 0.49, 0.51, 0.51],
                }),
            })
            .collect::<Vec<_>>();
        frames[60].players.push(TouchPlayer {
            track_id: 42,
            score: 0.9,
            bbox_xyxy_norm: [0.44, 0.3, 0.56, 0.75],
            touch_probability: None,
        });
        let proposal = initial_serve_proposal(
            &frames,
            &[],
            100,
            (1920, 1080),
            TouchSettings::default(),
            None,
        );
        assert_eq!(proposal.rally_start_frame, 100);
        assert_eq!(proposal.trajectory_start_frame, Some(100));
        assert_eq!(proposal.provisional_track_id, None);
        assert!(!proposal.identity_verified);
    }

    #[test]
    fn initial_serve_does_not_guess_between_ambiguous_players() {
        let frames = vec![TouchFrame {
            frame_index: 200,
            selected_ball: Some(TouchBall {
                source_model: "vballnet".into(),
                score: 0.9,
                bbox_xyxy_norm: [0.49, 0.49, 0.51, 0.51],
            }),
            players: [7, 8]
                .map(|track_id| TouchPlayer {
                    track_id,
                    score: 0.9,
                    bbox_xyxy_norm: [0.44, 0.3, 0.56, 0.75],
                    touch_probability: None,
                })
                .to_vec(),
        }];
        let proposal = initial_serve_proposal(
            &frames,
            &[],
            200,
            (1920, 1080),
            TouchSettings::default(),
            None,
        );
        assert_eq!(proposal.provisional_track_id, None);
    }
    #[test]
    fn minimum_contact_confidence_applies_to_all_pose_motion_candidates() {
        let scores = [0.29, 0.48, 0.64, 0.83];
        let enabled = |threshold| {
            scores
                .iter()
                .copied()
                .filter(|score| touch_confidence_passes(*score, threshold))
                .collect::<Vec<_>>()
        };
        assert_eq!(enabled(0.48), vec![0.48, 0.64, 0.83]);
        assert_eq!(enabled(0.80), vec![0.83]);
        assert_eq!(enabled(0.99), Vec::<f64>::new());
        assert!(!touch_confidence_passes(f64::NAN, 0.48));
    }

    use super::*;
    use std::path::PathBuf;

    #[test]
    fn cancelled_touch_scan_does_not_open_source_or_publish_files() {
        let cancelled = AtomicBool::new(true);
        let missing = std::env::temp_dir().join(format!("no-touch-source-{}", Uuid::new_v4()));
        let output = missing.with_extension("jsonl");
        let result = detect_stream_with_pose(
            None,
            &missing,
            &output,
            "no-sha",
            9,
            640,
            360,
            TouchSettings::default(),
            true,
            None,
            None,
            None,
            &[],
            None,
            None,
            None,
            &[],
            None,
            None,
            Some(&cancelled),
        );
        assert_eq!(result.unwrap_err(), "cancelled");
        assert!(!output.exists());
    }

    fn recorded_rebound_and_departure(frame: u64) -> [PhysicalTouchCandidate; 2] {
        let impact = PhysicalTouchCandidate {
            frame_index: frame,
            provisional_track_id: Some(6),
            probability: 0.73045,
            ball_x_px: 496.25,
            ball_y_px: 350.0,
            motion_frame_index: frame,
            direction_change_deg: 164.05,
            speed_before_px_frame: 15.0,
            speed_after_px_frame: 18.20,
            velocity_residual_px_frame: 32.88,
            technique: "unknown_touch",
            action_prediction: None,
            court: None,
            physical_motion_supported: true,
            body_contact_supported: true,
            contact_landmark: None,
            contact_pose_sample_frame: None,
            ball_occluded_at_contact: true,
            inferred_body_reach_supported: false,
            athlete_identity_verified: false,
        };
        let departure = PhysicalTouchCandidate {
            frame_index: frame + 4,
            provisional_track_id: Some(4),
            probability: 0.62499,
            ball_x_px: 515.0,
            ball_y_px: 282.5,
            motion_frame_index: frame + 4,
            direction_change_deg: 6.71,
            speed_before_px_frame: 7.40,
            speed_after_px_frame: 16.93,
            velocity_residual_px_frame: 14.36,
            body_contact_supported: false,
            ball_occluded_at_contact: false,
            ..impact.clone()
        };
        [impact, departure]
    }

    #[test]
    fn attribution_counts_only_final_known_techniques() {
        use volley_core::action_prediction::{ActionKind, ActionPrediction, PredictionMethod};
        let root = std::env::temp_dir().join(format!("touch-type-count-{}", Uuid::new_v4()));
        let mut writer = BufWriter::new(fs::File::create(&root).unwrap());
        let mut hash = Sha256::new();
        let mut previous = None;
        let [unknown, mut typed] = recorded_rebound_and_departure(235);
        typed.action_prediction = Some(ActionPrediction {
            kind: ActionKind::Attack,
            evidence_score: 0.87,
            method: PredictionMethod::ContactGeometryV1,
            depth_ratio: -0.1,
            posture_ratio: 0.4,
        });
        let mut rejected_block = typed.clone();
        rejected_block.frame_index += 4;
        rejected_block.action_prediction.as_mut().unwrap().kind = ActionKind::Block;
        let classified: Vec<bool> = [unknown, typed, rejected_block]
            .into_iter()
            .map(|event| {
                emit_contextual_touch(
                    &mut writer,
                    &mut hash,
                    event,
                    &mut previous,
                    &[(0, 300)],
                    &[],
                    &[],
                    None,
                    None,
                    (640, 360),
                )
                .unwrap()
            })
            .collect();
        assert_eq!(classified, vec![false, true, false]);
        writer.flush().unwrap();
        drop(writer);
        fs::remove_file(root).unwrap();
    }

    #[test]
    fn published_settings_do_not_require_identity_or_pose_for_detection() {
        let default = published_touch_settings(None).unwrap();
        assert!(!default.require_pose);
        assert_eq!(default.algorithm, TouchAlgorithm::BallTrajectory);
        let optional = TouchSettings {
            require_pose: true,
            algorithm: TouchAlgorithm::PoseMotion,
            ..TouchSettings::default()
        };
        let normalized = published_touch_settings(Some(optional)).unwrap();
        assert!(!normalized.require_pose);
        assert_eq!(normalized.algorithm, TouchAlgorithm::BallTrajectory);
    }

    #[test]
    fn regression_0286_unattributed_occluded_motion_before_floor_is_not_player_touch() {
        let [mut attack, mut echo] = recorded_rebound_and_departure(100);
        attack.contact_landmark = Some(volley_core::pose_contact::BodyContact {
            joint_indices: [9, 9],
            point_px: [496.25, 350.0],
            distance_px: 0.0,
            normalized_distance: 0.0,
        });
        attack.ball_occluded_at_contact = false;
        echo.frame_index = 111;
        echo.provisional_track_id = None;
        echo.ball_occluded_at_contact = true;
        let mut impact = echo.clone();
        impact.frame_index = 120;
        let mut touches = vec![attack, echo, impact];
        let mut ground = vec![volley_core::motion::GroundContact {
            frame: 120,
            position: [0.4, 0.6],
            landing: "near_half".into(),
        }];
        separate_ground_contacts(&mut touches, &mut ground);
        assert_eq!(
            touches.iter().map(|e| e.frame_index).collect::<Vec<_>>(),
            vec![100]
        );
        assert_eq!(ground.len(), 1);
    }

    #[test]
    fn nearest_player_before_floor_is_not_a_confirmed_touch() {
        let [mut attack, mut nearest] = recorded_rebound_and_departure(100);
        attack.contact_landmark = Some(volley_core::pose_contact::BodyContact {
            joint_indices: [9, 9],
            point_px: [496.25, 350.0],
            distance_px: 0.0,
            normalized_distance: 0.0,
        });
        nearest.frame_index = 119;
        nearest.motion_frame_index = 119;
        let mut touches = vec![attack, nearest];
        let mut ground = vec![volley_core::motion::GroundContact {
            frame: 120,
            position: [0.4, 0.6],
            landing: "out".into(),
        }];
        separate_ground_contacts(&mut touches, &mut ground);
        assert_eq!(
            touches.iter().map(|e| e.frame_index).collect::<Vec<_>>(),
            vec![100]
        );
        assert_eq!(ground.len(), 1);
    }

    #[test]
    fn floor_contacts_do_not_remove_body_confirmed_player_contacts() {
        let [mut player, floor] = recorded_rebound_and_departure(235);
        player.contact_landmark = Some(volley_core::pose_contact::BodyContact {
            joint_indices: [9, 9],
            point_px: [496.25, 350.0],
            distance_px: 0.0,
            normalized_distance: 0.0,
        });
        let mut echo = floor.clone();
        echo.frame_index += 7;
        let mut touches = vec![player, floor, echo];
        let mut ground = vec![
            volley_core::motion::GroundContact {
                frame: 235,
                position: [0.3, 0.6],
                landing: "line_uncertain".into(),
            },
            volley_core::motion::GroundContact {
                frame: 239,
                position: [0.2, 0.7],
                landing: "out".into(),
            },
        ];
        separate_ground_contacts(&mut touches, &mut ground);
        assert_eq!(touches.len(), 1);
        assert_eq!(touches[0].frame_index, 235);
        assert_eq!(ground.len(), 1);
        assert_eq!(ground[0].frame, 239);
        assert_eq!(ground[0].landing, "out");
    }

    #[test]
    fn only_pose_confirmed_motion_events_are_saved_as_touches() {
        let [mut candidate, geometry_only] = recorded_rebound_and_departure(235);
        let no_landmark = candidate.clone();
        candidate.contact_landmark = Some(volley_core::pose_contact::BodyContact {
            joint_indices: [9, 9],
            point_px: [496.25, 350.0],
            distance_px: 0.0,
            normalized_distance: 0.0,
        });
        let mut touches = vec![geometry_only, no_landmark, candidate];
        retain_pose_confirmed_events(&mut touches);
        assert_eq!(touches.len(), 1);
        assert_eq!(touches[0].technique, "unknown_touch");
        assert!(touches[0].action_prediction.is_none());
        assert!(touches[0].contact_landmark.is_some());
    }

    #[test]
    fn stream_selector_discards_departure_echo_from_different_track() {
        let [impact, departure] = recorded_rebound_and_departure(235);
        let mut pending = Some(impact);
        assert!(select_pending_touch(&mut pending, departure, 3).is_none());
        assert_eq!(pending.unwrap().frame_index, 235);
    }

    #[test]
    fn stream_selector_discards_departure_echo_across_block_boundary() {
        let [impact, departure] = recorded_rebound_and_departure(CHUNK as u64 - 1);
        let mut pending = Some(impact);
        assert!(select_pending_touch(&mut pending, departure, 3).is_none());
        assert_eq!(pending.unwrap().frame_index, CHUNK as u64 - 1);
    }

    #[test]
    fn stream_selector_replaces_approach_echo_with_later_rebound() {
        let [mut impact, mut approach] = recorded_rebound_and_departure(235);
        impact.frame_index = 243;
        impact.motion_frame_index = 243;
        approach.frame_index = 239;
        approach.motion_frame_index = 239;
        let mut pending = Some(approach);
        assert!(select_pending_touch(&mut pending, impact, 3).is_none());
        assert_eq!(pending.unwrap().frame_index, 243);
    }

    #[test]
    fn stream_selector_keeps_independent_body_contact_after_rebound() {
        let [impact, mut second] = recorded_rebound_and_departure(235);
        second.body_contact_supported = true;
        let mut pending = Some(impact);
        let emitted = select_pending_touch(&mut pending, second, 3).unwrap();
        assert_eq!(
            (emitted.frame_index, pending.unwrap().frame_index),
            (235, 239)
        );
    }

    #[test]
    fn stream_selector_keeps_separate_turn_after_rebound() {
        let [impact, mut second] = recorded_rebound_and_departure(235);
        second.direction_change_deg = 80.0;
        let mut pending = Some(impact);
        let emitted = select_pending_touch(&mut pending, second, 3).unwrap();
        assert_eq!(
            (emitted.frame_index, pending.unwrap().frame_index),
            (235, 239)
        );
    }

    /// Optional read-only quality gate for the 25-second new2 pilot replay.
    #[test]
    #[ignore = "requires VOLLEY_NEW2_TRACKED_FRAMES pointing at a local 756-frame replay"]
    fn new2_physics_priority_does_not_duplicate_7s_or_17s_touches() {
        let input = PathBuf::from(
            std::env::var("VOLLEY_NEW2_TRACKED_FRAMES").expect("pilot replay path required"),
        );
        let manifest: Value = serde_json::from_slice(
            &fs::read(input.parent().unwrap().join("manifest.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest["frames"], 756);
        let sha = manifest["sha256"].as_str().unwrap();
        {
            let output =
                std::env::temp_dir().join(format!("volley-new2-physics-{}.jsonl", Uuid::new_v4()));
            let settings = TouchSettings::default();
            let run = detect_stream(&input, &output, sha, 756, 1280, 720, settings).unwrap();
            let events: Vec<Value> = fs::read_to_string(&output)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            fs::remove_file(&output).unwrap();
            assert_eq!(run.1 as usize, events.len());
            for (start, end) in [(210, 240), (520, 570), (390, 420)] {
                let near: Vec<_> = events
                    .iter()
                    .filter(|row| (start..end).contains(&row["frame_index"].as_u64().unwrap()))
                    .collect();
                assert_eq!(
                    near.len(),
                    1,
                    "pilot: expected one real contact in frames {start}..{end}; actual={near:?}"
                );
            }
        }
    }

    #[test]
    fn unsupported_ball_is_not_touch_evidence() {
        let (bytes, _) = sample_frames(true, 320);
        let first = bytes.split(|byte| *byte == b'\n').next().unwrap();
        let mut raw: Value = serde_json::from_slice(first).unwrap();
        raw["selected_ball"]["source_model"] = json!("unsupported");
        let frame: TrackedFrame = serde_json::from_value(raw).unwrap();
        assert!(transform_frame(frame, 0).is_err());
    }
    #[test]
    fn saved_pose_refines_motion_touch_without_rerunning_gpu() {
        use volley_core::action_prediction::{ActionKind, ActionPrediction, PredictionMethod};
        let root = std::env::temp_dir().join(format!("touch-pose-{}", Uuid::new_v4()));
        let fusion = "a".repeat(32);
        let pose_id = "b".repeat(32);
        let fusion_dir = root.join("native_gpu_fusions").join(&fusion);
        let pose_dir = root.join("native_gpu_pose_runs").join(&pose_id);
        fs::create_dir_all(&fusion_dir).unwrap();
        fs::create_dir_all(&pose_dir).unwrap();
        let source_sha = "e".repeat(64);
        let identity = json!({"bytes":1234,"mtime_ns":4321});
        fs::write(
            fusion_dir.join("manifest.json"),
            serde_json::to_vec(&json!({
                "schema":"volley-native-gpu-fusion/1","fusion_id":fusion,
                "project_id":"abc123def456","video":"video.mp4","sha256":source_sha,
                "source_identity":identity,
            }))
            .unwrap(),
        )
        .unwrap();
        let mut points = [[0.5, 0.5, 0.0]; 17];
        points[5] = [0.43, 0.44, 0.95];
        points[6] = [0.57, 0.44, 0.95];
        points[7] = [0.41, 0.31, 0.96];
        points[8] = [0.59, 0.31, 0.96];
        points[9] = [0.49, 0.22, 0.96];
        points[10] = [0.52, 0.22, 0.96];
        let row = [24, 30, 36, 234, 240, 246]
            .into_iter()
            .map(|frame| {
                let mut sample_points = points;
                if frame >= 234 {
                    sample_points[9] = [0.47 + (frame - 234) as f64 / 150.0, 0.375, 0.95];
                } else if frame == 36 {
                    sample_points[9][1] = 0.35;
                }
                let bbox = if frame >= 234 {
                    [0.27, 0.15, 0.47, 0.65]
                } else {
                    [0.35, 0.17, 0.65, 0.90]
                };
                format!(
                    "{}\n",
                    json!({"frame":frame,
                    "players":[{"box":bbox,"keypoints":sample_points}]})
                )
            })
            .collect::<String>();
        fs::write(pose_dir.join("poses.jsonl"), &row).unwrap();
        let digest = format!("{:x}", Sha256::digest(row.as_bytes()));
        fs::write(
            pose_dir.join("manifest.json"),
            serde_json::to_vec(&json!({
                "schema":"volley-native-gpu-pose/1","state":"pose_evidence_complete",
                "pose_run_id":pose_id,"fusion_id":fusion,"project_id":"abc123def456",
                "video":"video.mp4","model_sha256":volley_inference::pose::MODEL_SHA256,
                "source_fusion_sha256":source_sha,"source_identity":identity,
                "file":"poses.jsonl","sha256":digest,"stride":6
            }))
            .unwrap(),
        )
        .unwrap();
        let tracked = TouchFrame {
            frame_index: 31,
            players: vec![TouchPlayer {
                track_id: 8,
                score: 0.90,
                touch_probability: Some(0.94),
                bbox_xyxy_norm: [0.35, 0.17, 0.65, 0.90],
            }],
            selected_ball: None,
        };
        let block: Vec<TouchFrame> = (24..=36)
            .map(|frame_index| {
                let mut frame = tracked.clone();
                frame.frame_index = frame_index;
                let ball_x = if frame_index <= 31 {
                    0.43 + (frame_index - 24) as f64 * 0.01
                } else {
                    0.50 - (frame_index - 31) as f64 * 0.01
                };
                frame.selected_ball = Some(TouchBall {
                    source_model: "vballnet".into(),
                    score: 0.97,
                    bbox_xyxy_norm: [ball_x - 0.01, 0.19, ball_x + 0.01, 0.21],
                });
                frame
            })
            .collect();
        let samples = pose_frames(&root, &fusion, &block).unwrap();
        assert_eq!(
            samples
                .iter()
                .map(|frame| frame.frame_index)
                .collect::<Vec<_>>(),
            (24..=36).collect::<Vec<_>>()
        );
        for sample in &samples {
            assert_eq!(sample.players[0].track_id, 8);
            assert_eq!(
                sample.players[0].interpolated,
                ![24, 30, 36].contains(&sample.frame_index),
            );
        }
        assert!(samples[7].players[0].keypoints[9][1] > 0.22);
        assert!(samples[7].players[0].keypoints[9][1] < 0.26);
        let mut events = vec![PhysicalTouchCandidate {
            frame_index: 31,
            provisional_track_id: Some(8),
            probability: 0.94,
            ball_x_px: 326.0,
            ball_y_px: 75.0,
            motion_frame_index: 31,
            direction_change_deg: 80.0,
            speed_before_px_frame: 7.0,
            speed_after_px_frame: 13.0,
            velocity_residual_px_frame: 12.0,
            technique: "unknown_touch",
            court: None,
            action_prediction: Some(ActionPrediction {
                kind: ActionKind::Attack,
                evidence_score: 0.87,
                method: PredictionMethod::ContactGeometryV1,
                depth_ratio: -0.1,
                posture_ratio: 0.4,
            }),
            physical_motion_supported: true,
            body_contact_supported: false,
            contact_landmark: None,
            contact_pose_sample_frame: None,
            ball_occluded_at_contact: false,
            inferred_body_reach_supported: false,
            athlete_identity_verified: false,
        }];
        let unconfirmed_motion = events[0].clone();
        refine_pose_events(
            &mut events,
            &block,
            640,
            360,
            &root,
            &fusion,
            TouchSettings::default(),
        )
        .unwrap();
        let changed = events[0].action_prediction.as_ref().unwrap();
        assert_eq!(changed.kind, ActionKind::OverheadPass);
        assert_eq!(changed.method, PredictionMethod::PoseKeypointsMotionV1);
        let mut reassigned = vec![unconfirmed_motion.clone()];
        reassigned[0].provisional_track_id = Some(9);
        let mut other_player_block = block.clone();
        for row in &mut other_player_block {
            row.players.push(TouchPlayer {
                track_id: 9,
                score: 0.9,
                touch_probability: None,
                bbox_xyxy_norm: [0.70, 0.17, 0.90, 0.90],
            });
        }
        refine_pose_events(
            &mut reassigned,
            &other_player_block,
            640,
            360,
            &root,
            &fusion,
            TouchSettings::default(),
        )
        .unwrap();
        assert_eq!(reassigned[0].provisional_track_id, Some(8));
        assert!(reassigned[0].body_contact_supported);
        assert_eq!(
            reassigned[0].action_prediction.as_ref().map(|p| p.kind),
            Some(ActionKind::OverheadPass)
        );
        let mut pose_optional = vec![unconfirmed_motion];
        pose_optional[0].ball_x_px = 620.0;
        refine_pose_events(
            &mut pose_optional,
            &block,
            640,
            360,
            &root,
            &fusion,
            TouchSettings {
                algorithm: TouchAlgorithm::PoseMotion,
                require_pose: false,
                ..TouchSettings::default()
            },
        )
        .unwrap();
        assert_eq!(
            pose_optional.len(),
            1,
            "motion evidence must survive missing pose"
        );
        assert!(!pose_optional[0].body_contact_supported);
        let mut distant = events.clone();
        distant[0].ball_x_px = 620.0;
        refine_pose_events(
            &mut distant,
            &block,
            640,
            360,
            &root,
            &fusion,
            TouchSettings {
                require_pose: true,
                ..TouchSettings::default()
            },
        )
        .unwrap();
        assert!(distant.is_empty());
        let mut close = events.clone();
        refine_pose_events(
            &mut close,
            &block,
            640,
            360,
            &root,
            &fusion,
            TouchSettings {
                require_pose: true,
                ..TouchSettings::default()
            },
        )
        .unwrap();
        assert_eq!(close.len(), 1);
        // A different fusion cannot borrow the saved pose from this one.
        refine_pose_events(
            &mut events,
            &[tracked],
            640,
            360,
            &root,
            &"c".repeat(32),
            TouchSettings::default(),
        )
        .unwrap();
        assert_eq!(
            events[0].action_prediction.as_ref().unwrap().method,
            PredictionMethod::PoseKeypointsMotionV1
        );
        let (source_bytes, source_sha) = sample_frames(true, 240);
        let source = root.join("tracked.jsonl");
        fs::write(&source, source_bytes).unwrap();
        let (_, count, _) = detect_stream_with_pose(
            None,
            &source,
            &root.join("pose-contacts.jsonl"),
            &source_sha,
            630,
            640,
            360,
            TouchSettings {
                algorithm: TouchAlgorithm::PoseMotion,
                ..TouchSettings::default()
            },
            true,
            Some((&root, &fusion, true)),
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
        assert_eq!(count, 1);
        for algorithm in [TouchAlgorithm::Legacy, TouchAlgorithm::PoseMotion] {
            let output = root.join(format!("rally-cut-{algorithm:?}.jsonl"));
            detect_stream_with_pose(
                None,
                &source,
                &output,
                &source_sha,
                630,
                640,
                360,
                TouchSettings {
                    algorithm,
                    ..TouchSettings::default()
                },
                true,
                Some((&root, &fusion, true)),
                None,
                None,
                &[],
                None,
                None,
                None,
                &[240],
                None,
                None,
                None,
            )
            .unwrap();
            let near: Vec<Value> = fs::read_to_string(output)
                .unwrap()
                .lines()
                .map(|s| serde_json::from_str::<Value>(s).unwrap())
                .filter(|v| v["frame_index"].as_u64().unwrap().abs_diff(240) <= 5)
                .collect();
            assert!(
                near.is_empty(),
                "rally boundary cannot become {algorithm:?} touch: {near:?}"
            );
        }
        let _ = fs::remove_dir_all(root);
    }

    fn sample_frames(curve: bool, impact: u64) -> (Vec<u8>, String) {
        let mut bytes = Vec::new();
        for i in 0..630_u64 {
            let x = if i < impact - 40 {
                0.20
            } else if curve && i >= impact {
                0.50 - (i - impact).min(40) as f64 * 0.0075
            } else {
                0.20 + (i - (impact - 40)).min(80) as f64 * 0.0075
            };
            let y = 0.36;
            let candidate = Candidate {
                frame_index: i,
                class_name: "player".into(),
                score: 0.95,
                bbox_xyxy_norm: [0.27, 0.15, 0.47, 0.65],
                query_index: Some(0),
                touch_probability: Some(if (impact - 3..=impact + 3).contains(&i) {
                    0.97
                } else {
                    0.01
                }),
                head_point_norm: None,
            };
            let ball = Candidate {
                frame_index: i,
                class_name: "ball".into(),
                score: 0.92,
                bbox_xyxy_norm: [x, y, x + 0.02, y + 0.03],
                query_index: None,
                touch_probability: None,
                head_point_norm: None,
            };
            let row = json!({
                "frame_index":i,
                "tracked_players":[{"track_id":1,"detection":candidate,"is_verified_athlete":false}],
                "selected_ball":{"source_model":"vballnet","detection":ball},
                "track_ids_provisional":true,"confirmed_athlete_identities":false,
                "touches_confirmed":false,
            });
            bytes.extend(serde_json::to_vec(&row).unwrap());
            bytes.push(b'\n');
        }
        let sha = format!("{:x}", Sha256::digest(&bytes));
        (bytes, sha)
    }
    #[test]
    fn scoped_touch_replay_only_processes_primary_rally_frames() {
        let root = std::env::temp_dir().join(format!("touch-primary-scope-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("source.jsonl");
        let (bytes, sha) = sample_frames(true, 320);
        fs::write(&source, bytes).unwrap();
        let mut progress = Vec::new();
        let (_, emitted, _) = detect_stream_with_pose(
            None,
            &source,
            &root.join("inside.jsonl"),
            &sha,
            630,
            640,
            360,
            TouchSettings::default(),
            true,
            None,
            None,
            None,
            &[],
            None,
            None,
            None,
            &[],
            Some(&[(10, 90), (285, 365)]),
            Some(&mut |done, total, _classified| {
                progress.push((done, total));
                Ok(())
            }),
            None,
        )
        .unwrap();
        assert_eq!(progress, vec![(81, 162), (162, 162)]);
        assert!(emitted > 0);
        for row in fs::read_to_string(root.join("inside.jsonl"))
            .unwrap()
            .lines()
        {
            let event: Value = serde_json::from_str(row).unwrap();
            let index = event["frame_index"].as_u64().unwrap();
            assert!((10..=90).contains(&index) || (285..=365).contains(&index));
        }
        let mut outside_progress = Vec::new();
        let (_, outside, _) = detect_stream_with_pose(
            None,
            &source,
            &root.join("outside.jsonl"),
            &sha,
            630,
            640,
            360,
            TouchSettings::default(),
            true,
            None,
            None,
            None,
            &[],
            None,
            None,
            None,
            &[],
            Some(&[(0, 80), (450, 530)]),
            Some(&mut |done, total, _classified| {
                outside_progress.push((done, total));
                Ok(())
            }),
            None,
        )
        .unwrap();
        assert_eq!(outside_progress, vec![(81, 162), (162, 162)]);
        assert_eq!(outside, 0);
        let mut empty_progress = Vec::new();
        let (_, empty, _) = detect_stream_with_pose(
            None,
            &source,
            &root.join("empty.jsonl"),
            &sha,
            630,
            640,
            360,
            TouchSettings::default(),
            true,
            None,
            None,
            None,
            &[],
            None,
            None,
            None,
            &[],
            Some(&[]),
            Some(&mut |done, total, _classified| {
                empty_progress.push((done, total));
                Ok(())
            }),
            None,
        )
        .unwrap();
        assert_eq!(empty, 0);
        assert!(empty_progress.is_empty());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn chunked_replay_verifies_sha_and_does_not_invent_straight_flight_touch() {
        let root = std::env::temp_dir().join(format!("touch-replay-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("source.jsonl");
        let (bytes, sha) = sample_frames(true, 320);
        fs::write(&source, bytes).unwrap();
        let (result_sha, events, raw) = detect_stream(
            &source,
            &root.join("out.jsonl"),
            &sha,
            630,
            640,
            360,
            TouchSettings::default(),
        )
        .unwrap();
        assert!(events <= raw);
        assert!(events >= 1, "Expected synthetic reversal candidate");
        let written = fs::read(root.join("out.jsonl")).unwrap();
        assert_eq!(result_sha, format!("{:x}", Sha256::digest(&written)));
        let (straight, straight_hash) = sample_frames(false, 320);
        fs::write(&source, straight).unwrap();
        let (_digest, straight_events, _) = detect_stream(
            &source,
            &root.join("straight.jsonl"),
            &straight_hash,
            630,
            640,
            360,
            TouchSettings::default(),
        )
        .unwrap();
        assert_eq!(straight_events, 0);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn touch_crosses_chunk_boundaries_once_and_cpu_threshold_replays() {
        let root = std::env::temp_dir().join(format!("touch-seams-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        // The seam check must use a physically reachable trajectory reversal,
        // not a confidence-only peak rejected by motion-first detection.
        let reference = TouchSettings {
            min_gap: 10,
            max_reach_ratio: 0.70,
            min_interval_sec: 0.35,
            ..TouchSettings::default()
        };
        for impact in [240_u64, 479_u64] {
            let (bytes, sha) = sample_frames(true, impact);
            let source = root.join(format!("source-{impact}.jsonl"));
            fs::write(&source, bytes).unwrap();
            let path = root.join(format!("default-{impact}.jsonl"));
            let (_, events, _) =
                detect_stream(&source, &path, &sha, 630, 640, 360, reference).unwrap();
            assert_eq!(
                events, 1,
                "Touch should appear exactly once near chunk border {impact}"
            );
            let rows = fs::read_to_string(path).unwrap();
            let parsed = rows
                .lines()
                .map(|s| serde_json::from_str::<Value>(s).unwrap())
                .collect::<Vec<_>>();
            assert_eq!(parsed.len(), 1);
            assert!(parsed[0]["frame_index"].as_u64().unwrap().abs_diff(impact) <= 4);
            let strict = TouchSettings {
                threshold: 0.99,
                ..reference
            };
            let (_, strict_events, _) = detect_stream(
                &source,
                &root.join(format!("strict-{impact}.jsonl")),
                &sha,
                630,
                640,
                360,
                strict,
            )
            .unwrap();
            assert_eq!(
                strict_events, 0,
                "A CPU threshold rerun must not reuse outdated contact decisions"
            );
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn source_checksum_or_truncated_rows_rejected() {
        let root = std::env::temp_dir().join(format!("touch-bad-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let (bytes, sha) = sample_frames(true, 320);
        let source = root.join("raw.jsonl");
        fs::write(&source, &bytes).unwrap();
        let err = detect_stream(
            &source,
            &root.join("bad.jsonl"),
            &"0".repeat(64),
            630,
            640,
            360,
            TouchSettings::default(),
        )
        .unwrap_err();
        assert!(err.contains("SHA-256"));
        fs::write(&source, &bytes[..bytes.len() / 2]).unwrap();
        assert!(detect_stream(
            &source,
            &root.join("truncated.jsonl"),
            &sha,
            630,
            640,
            360,
            TouchSettings::default()
        )
        .is_err());
        fs::remove_dir_all(root).unwrap();
    }
}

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
