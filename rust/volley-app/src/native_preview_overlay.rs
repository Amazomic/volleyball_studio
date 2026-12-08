//! Bounded, source-bound frame overlays from the immutable CPU replay.
//! Indexed byte offsets make seeking inexpensive even in long source videos.
#[cfg(test)]
use crate::native_player_tracks::NativeReviewedOwners;
use crate::{
    cpu_touches, inference_stream,
    native_player_tracks::{self},
    native_preview_pose, native_rally_evidence, preparation, projects,
    storage::{self, safe_file, safe_folder, ApiResult},
    AppState,
};
use axum::{
    extract::{Query, State},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::SystemTime,
};

const MAX_MANIFEST_BYTES: u64 = 16 * 1024;
mod continuity;
pub(crate) mod team_sides;
const MAX_REPLAY_BYTES: u64 = 64 * 1024 * 1024 * 1024;
const MAX_LINE_BYTES: u64 = 512 * 1024 + 1;
const MAX_WINDOW: u64 = 180;
const SPATIAL_FLIGHT_CONTEXT: u64 = 60;
const STRIDE: u64 = 90;
const MAX_OFFSET_INDEX_BYTES: u64 = 4 * 1024 * 1024;
const OFFSET_INDEX_SCHEMA: &str = "volley-verified-overlay-offsets/1";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverlayQuery {
    project_id: String,
    rally_run_id: String,
    start_frame: u64,
    count: u64,
    raw: Option<bool>,
    pose: Option<bool>,
    team_sides: Option<bool>,
    spatial: Option<bool>,
    ball_confidence: Option<u8>,
    player_confidence: Option<u8>,
    touch_confidence: Option<u8>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverlayPlayerLabelsQuery {
    project_id: String,
    rally_run_id: String,
}

/// A small, independent roster snapshot keeps a player rename or a reviewed
/// Track ID edit from invalidating immutable frame-window caches.
#[cfg(test)]
fn reviewed_player_names(
    reviewed: &native_player_tracks::NativeReviewedOwners,
) -> std::collections::BTreeMap<String, String> {
    reviewed
        .owners
        .iter()
        .filter_map(|(track, owner)| {
            let name = reviewed.roster.get(owner)?.trim();
            (!name.is_empty()).then(|| (track.to_string(), name.to_owned()))
        })
        .collect()
}

pub async fn player_labels(
    State(state): State<Arc<AppState>>,
    Query(query): Query<OverlayPlayerLabelsQuery>,
) -> ApiResult<Value> {
    let result = tokio::task::spawn_blocking(move || {
        let run =
            native_rally_evidence::inspect_project(&state, &query.project_id, &query.rally_run_id)?;
        let (source_sha, assignment_revision, names, manual_track_ids) =
            native_player_tracks::display_player_names(
                &state,
                &run.project_id,
                &run.video,
                &run.replay_id,
            )?;
        if source_sha != run.replay_sha {
            return Err(storage::bad_request(
                "Player links do not belong to the selected CPU replay",
            ));
        }
        Ok::<_, storage::ApiError>(json!({
            "schema":"volley-native-preview-player-labels/1",
            "project_id":run.project_id,
            "video":run.video,
            "rally_run_id":run.run_id,
            "replay_id":run.replay_id,
            "source_replay_sha256":run.replay_sha,
            "assignment_revision":assignment_revision,
            "names":names,
            "manual_track_ids":manual_track_ids,
            "identity_source":"manual_and_automatic"
        }))
    })
    .await
    .map_err(|error| storage::internal(format!("Player labels task failure: {error}")))??;
    Ok(Json(result))
}

fn mark_identity_conflicts(frames: &mut [Value], owners: &std::collections::BTreeMap<u64, String>) {
    for frame in frames {
        if let Some(players) = frame["players"].as_array_mut() {
            let conflicts = native_player_tracks::conflicting_frame_tracks(
                owners,
                players.iter().filter_map(|player| player["id"].as_u64()),
            );
            for player in players {
                player["identity_conflict"] = json!(player["id"]
                    .as_u64()
                    .is_some_and(|id| conflicts.contains(&id)));
            }
        }
    }
}

#[derive(Clone)]
struct ReplayIndex {
    path: PathBuf,
    sha: String,
    size: u64,
    modified: Option<SystemTime>,
    change: Option<(u64, u64, i64, i64)>,
    offsets: Arc<Vec<u64>>,
    frames: u64,
}
static INDICES: OnceLock<Mutex<Vec<ReplayIndex>>> = OnceLock::new();

/// A persistent *derived* offset table: the replay SHA was checked while the
/// table was created. It is reusable only for the exact unchanged source file,
/// verified by a reliable kernel change stamp (ctime+inode / NTFS USN).
/// Never reuse on filesystems that cannot provide such a stamp.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct VerifiedOffsetIndex {
    schema: String,
    replay_sha256: String,
    source_bytes: u64,
    modified_ns: u64,
    source_change: (u64, u64, i64, i64),
    frames: u64,
    offsets_sha256: String,
    offsets: Vec<u64>,
}
fn offset_index_path(path: &Path) -> PathBuf {
    path.with_file_name(".overlay-verified-offsets-v1.json")
}
fn unix_modified_ns(modified: Option<SystemTime>) -> Option<u64> {
    use std::time::UNIX_EPOCH;
    u64::try_from(modified?.duration_since(UNIX_EPOCH).ok()?.as_nanos()).ok()
}
fn offsets_digest(offsets: &[u64]) -> String {
    let mut digest = Sha256::new();
    for offset in offsets {
        digest.update(offset.to_le_bytes());
    }
    format!("{:x}", digest.finalize())
}
fn valid_offsets(offsets: &[u64], frames: u64, bytes: u64) -> bool {
    frames > 0
        && offsets.len() == frames.div_ceil(STRIDE) as usize
        && offsets.first() == Some(&0)
        && offsets.iter().all(|value| *value < bytes)
        && offsets.windows(2).all(|pair| pair[0] < pair[1])
}
fn saved_offset_index(
    path: &Path,
    sha: &str,
    frames: u64,
    meta: &fs::Metadata,
    modified: Option<SystemTime>,
    change: Option<(u64, u64, i64, i64)>,
) -> Option<ReplayIndex> {
    let stamp = change?;
    let modified_ns = unix_modified_ns(modified)?;
    let cache_path = offset_index_path(path);
    let cache_meta = fs::symlink_metadata(&cache_path).ok()?;
    if !cache_meta.is_file()
        || cache_meta.file_type().is_symlink()
        || cache_meta.len() > MAX_OFFSET_INDEX_BYTES
    {
        return None;
    }
    let value: VerifiedOffsetIndex = serde_json::from_slice(&fs::read(cache_path).ok()?).ok()?;
    if value.schema != OFFSET_INDEX_SCHEMA
        || value.replay_sha256 != sha
        || value.source_bytes != meta.len()
        || value.modified_ns != modified_ns
        || value.source_change != stamp
        || value.frames != frames
        || !valid_offsets(&value.offsets, frames, meta.len())
        || value.offsets_sha256 != offsets_digest(&value.offsets)
    {
        return None;
    }
    Some(ReplayIndex {
        path: path.to_owned(),
        sha: sha.to_owned(),
        size: meta.len(),
        modified,
        change,
        offsets: Arc::new(value.offsets),
        frames,
    })
}
fn save_offset_index(entry: &ReplayIndex) {
    let (Some(change), Some(modified_ns)) = (entry.change, unix_modified_ns(entry.modified)) else {
        return;
    };
    if !valid_offsets(&entry.offsets, entry.frames, entry.size) {
        return;
    }
    let cache = VerifiedOffsetIndex {
        schema: OFFSET_INDEX_SCHEMA.into(),
        replay_sha256: entry.sha.clone(),
        source_bytes: entry.size,
        modified_ns,
        source_change: change,
        frames: entry.frames,
        offsets_sha256: offsets_digest(&entry.offsets),
        offsets: entry.offsets.as_ref().clone(),
    };
    // A stale derived sidecar is disposable; on Windows rename() cannot
    // overwrite an existing file. Remove only a regular, non-symlink cache.
    // An unwritable cache must never prevent drawing verified source frames.
    let cache_path = offset_index_path(&entry.path);
    if let Ok(meta) = fs::symlink_metadata(&cache_path) {
        if !meta.is_file() || meta.file_type().is_symlink() {
            return;
        }
        if fs::remove_file(&cache_path).is_err() {
            return;
        }
    }
    if let Ok(value) = serde_json::to_value(cache) {
        let _ = storage::write_json_atomic(&cache_path, &value);
    }
}

fn bounded_line(reader: &mut BufReader<File>) -> Result<Option<Vec<u8>>, String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    let len = reader
        .take(MAX_LINE_BYTES)
        .read_until(b'\n', &mut bytes)
        .map_err(|e| format!("Read overlay row: {e}"))?;
    if len == 0 {
        return Ok(None);
    }
    if bytes.last() != Some(&b'\n') {
        return Err("Oversized or unfinished overlay row".into());
    }
    Ok(Some(bytes))
}

fn index_for(path: &Path, sha: &str, frames: u64) -> Result<ReplayIndex, String> {
    let store = INDICES.get_or_init(|| Mutex::new(Vec::new()));
    let mut cache = store.lock().map_err(|_| "Overlay index lock is poisoned")?;
    let meta = fs::metadata(path).map_err(|e| format!("Overlay metadata: {e}"))?;
    if meta.len() > MAX_REPLAY_BYTES {
        return Err("Overlay replay exceeds size limit".into());
    }
    let modified = meta.modified().ok();
    // mtime alone is unsafe on Windows (clock-tick granularity); the platform
    // change stamp detects same-size edits. Without it, never trust the cache.
    let change = volley_media::preparation::file_change_stamp(path, &meta);
    if change.is_some() {
        if let Some(hit) = cache
            .iter()
            .find(|item| {
                item.path == path
                    && item.sha == sha
                    && item.frames == frames
                    && item.size == meta.len()
                    && item.modified == modified
                    && item.change == change
            })
            .cloned()
        {
            return Ok(hit);
        }
    }
    if let Some(hit) = saved_offset_index(path, sha, frames, &meta, modified, change) {
        cache.retain(|row| row.path != path);
        cache.push(hit.clone());
        if cache.len() > 6 {
            cache.remove(0);
        }
        return Ok(hit);
    }
    // First access validates the entire immutable replay once and stores
    // sparse byte offsets. A new mtime/size/sha/change-stamp invalidates it.
    let mut reader = BufReader::new(File::open(path).map_err(|e| format!("Open replay: {e}"))?);
    let mut digest = Sha256::new();
    let mut offsets = Vec::new();
    let mut byte_offset = 0u64;
    for index in 0..frames {
        if index % STRIDE == 0 {
            offsets.push(byte_offset);
        }
        let row = bounded_line(&mut reader)?.ok_or("Replay has fewer rows than its manifest")?;
        byte_offset += row.len() as u64;
        digest.update(&row);
    }
    if bounded_line(&mut reader)?.is_some() {
        return Err("Replay has extra rows".into());
    }
    if format!("{:x}", digest.finalize()) != sha {
        return Err("Replay SHA-256 does not match selected CPU version".into());
    }
    // Do not publish a verified table if the source changed during hashing.
    let after = fs::metadata(path).map_err(|e| format!("Overlay metadata changed: {e}"))?;
    if after.len() != meta.len()
        || after.modified().ok() != modified
        || volley_media::preparation::file_change_stamp(path, &after) != change
        || byte_offset != meta.len()
    {
        return Err("CPU replay changed during overlay index verification".into());
    }
    let entry = ReplayIndex {
        path: path.to_owned(),
        sha: sha.to_owned(),
        size: meta.len(),
        modified,
        change,
        offsets: Arc::new(offsets),
        frames,
    };
    if change.is_some() {
        cache.retain(|row| row.path != path);
        cache.push(entry.clone());
        if cache.len() > 6 {
            cache.remove(0);
        }
        save_offset_index(&entry);
    }
    Ok(entry)
}

pub(crate) fn for_each_verified_scoped_frame<F>(
    path: &Path,
    sha: &str,
    frames: u64,
    scope: &[(u64, u64)],
    mut visit: F,
) -> Result<usize, String>
where
    F: FnMut(Option<(u64, &[u8])>) -> Result<(), String>,
{
    if scope
        .iter()
        .any(|&(start, end)| start > end || end >= frames)
        || scope.windows(2).any(|pair| pair[0].1 >= pair[1].0)
    {
        return Err("Invalid verified source search intervals".into());
    }
    if scope.is_empty() {
        return Ok(0);
    }
    let index = index_for(path, sha, frames)?;
    let mut reader =
        BufReader::new(File::open(path).map_err(|e| format!("Open scoped source: {e}"))?);
    let mut source_rows_read = 0usize;
    for &(start, end) in scope {
        let anchor = start / STRIDE * STRIDE;
        reader
            .seek(SeekFrom::Start(index.offsets[(start / STRIDE) as usize]))
            .map_err(|e| format!("Seek scoped source: {e}"))?;
        for frame in anchor..=end {
            let line = bounded_line(&mut reader)?.ok_or("Scoped source is truncated")?;
            source_rows_read += 1;
            if frame >= start {
                visit(Some((frame, &line)))?;
            }
        }
        visit(None)?;
    }
    let after = fs::metadata(path).map_err(|e| format!("Scoped source metadata: {e}"))?;
    if after.len() != index.size
        || after.modified().ok() != index.modified
        || volley_media::preparation::file_change_stamp(path, &after) != index.change
    {
        return Err("Scoped source changed after index verification".into());
    }
    if index.change.is_none() {
        index_for(path, sha, frames)?;
    }
    Ok(source_rows_read)
}
fn box_norm(value: &Value) -> Option<[f64; 4]> {
    let array = value.as_array()?;
    if array.len() != 4 {
        return None;
    }
    let bb = [
        array[0].as_f64()?,
        array[1].as_f64()?,
        array[2].as_f64()?,
        array[3].as_f64()?,
    ];
    if bb
        .iter()
        .any(|v| !v.is_finite() || !(0.0..=1.0).contains(v))
        || bb[2] <= bb[0]
        || bb[3] <= bb[1]
    {
        return None;
    }
    Some(bb)
}

// Rendering must never show a visual-only interpolated ID over a measured
// player. Photo/identity review deliberately excludes interpolated evidence,
// so drawing a competing inferred ID creates apparent identity swaps in video.
fn boxes_clash(a: [f64; 4], b: [f64; 4]) -> bool {
    let intersection =
        (a[2].min(b[2]) - a[0].max(b[0])).max(0.0) * (a[3].min(b[3]) - a[1].max(b[1])).max(0.0);
    let area = |v: [f64; 4]| (v[2] - v[0]) * (v[3] - v[1]);
    let iou = intersection / (area(a) + area(b) - intersection).max(1e-12);
    let center_distance = (((a[0] + a[2] - b[0] - b[2]) * 0.5).powi(2)
        + ((a[1] + a[3] - b[1] - b[3]) * 0.5).powi(2))
    .sqrt();
    iou > 0.20 || center_distance < 0.045
}

fn overlay_players(frame: &Value) -> Vec<Value> {
    let inferred = frame["interpolated_track_ids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_u64)
        .collect::<std::collections::BTreeSet<_>>();
    let players = frame["tracked_players"].as_array();
    let observed_boxes = players
        .into_iter()
        .flatten()
        .filter(|p| {
            p["track_id"]
                .as_u64()
                .is_some_and(|id| !inferred.contains(&id))
        })
        .filter_map(|p| {
            Some((
                p["track_id"].as_u64()?,
                box_norm(&p["detection"]["bbox_xyxy_norm"])?,
            ))
        })
        .collect::<Vec<_>>();
    players
        .into_iter()
        .flatten()
        .take(128)
        .filter_map(|p| {
            let id = p["track_id"].as_u64().filter(|id| *id > 0)?;
            if p["is_verified_athlete"] != false {
                return None;
            }
            let bb = box_norm(
                p.get("full_track_box")
                    .unwrap_or(&p["detection"]["bbox_xyxy_norm"]),
            )?;
            let occluder = p["occluding_track_id"].as_u64();
            let occluders = p["occluding_track_ids"].as_array();
            let occluded_by = |other: u64| {
                Some(other) == occluder
                    || occluders.is_some_and(|ids| ids.iter().any(|id| id.as_u64() == Some(other)))
            };
            if inferred.contains(&id)
                && observed_boxes
                    .iter()
                    .any(|(other, measured)| !occluded_by(*other) && boxes_clash(bb, *measured))
            {
                return None;
            }
            let mut player = json!({"id":id,"box":bb,"interpolated":inferred.contains(&id)});
            if p["visible_regions"].is_array() {
                player["visible_regions"] = p["visible_regions"].clone();
                player["occluding_track_ids"] = p["occluding_track_ids"].clone();
            }
            if let Some(occluder) = occluder {
                player["occluding_track_id"] = json!(occluder);
            }
            if p["pose"]
                .as_array()
                .is_some_and(|points| points.len() == 17)
            {
                player["pose"] = p["pose"].clone();
                player["pose_interpolated"] = json!(p["pose_interpolated"] == true);
                if p["pose_interpolation_frames"].is_array() {
                    player["pose_interpolation_frames"] = p["pose_interpolation_frames"].clone();
                }
                if p["pose_source"].is_string() {
                    player["pose_source"] = p["pose_source"].clone();
                }
                if !inferred.contains(&id) && p["pose_interpolated"] != true {
                    if let Some(point) = serde_json::from_value(p["pose"].clone())
                        .ok()
                        .map(|joints| volley_core::tracker::PoseEvidence { joints })
                        .filter(volley_core::tracker::PoseEvidence::valid)
                        .and_then(|pose| pose.torso())
                    {
                        player["torso_point"] = json!(point);
                    }
                }
            }
            Some(player)
        })
        .collect()
}

fn raw_frame(
    frame: &Value,
    ball_threshold: u8,
    player_threshold: u8,
    touch_threshold: u8,
) -> Value {
    let above = |value: &Value, threshold: u8| {
        value.as_f64().is_some_and(|score| {
            score.is_finite()
                && (0.0..=1.0).contains(&score)
                && score >= f64::from(threshold) / 100.0
        })
    };
    let balls = frame["ball_candidates"]
        .as_array()
        .into_iter()
        .flatten()
        .take(2)
        .filter_map(|item| {
            let detection = &item["detection"];
            let source = item["source_model"].as_str()?;
            if source != "vballnet"
                || !above(&detection["score"], ball_threshold)
            {
                return None;
            }
            let b = box_norm(&detection["bbox_xyxy_norm"])?;
            Some(json!({"point":[(b[0]+b[2])*0.5,(b[1]+b[3])*0.5],"source":source,"score":detection["score"]}))
        })
        .collect::<Vec<_>>();
    let mut players = Vec::new();
    let mut touches = Vec::new();
    for item in frame
        .get("player_candidates")
        .unwrap_or(&frame["raw_player_candidates"])
        .as_array()
        .into_iter()
        .flatten()
        .take(128)
    {
        let Some(b) = box_norm(&item["bbox_xyxy_norm"]) else {
            continue;
        };
        if above(&item["score"], player_threshold) {
            players.push(json!({"box":b,"score":item["score"],"touch_probability":item["touch_probability"],"query_index":item["query_index"]}));
        }
        if above(&item["touch_probability"], touch_threshold) {
            touches.push(json!({"box":b}));
        }
    }
    json!({"balls":balls,"players":players,"touches":touches,
        "rally_roster_window":frame["rally_roster_window"],
        "filtered_track_diagnostics":frame["filtered_track_diagnostics"]})
}

#[cfg(test)]
fn repaired_ball_observations(
    samples: &[Option<(&str, [f64; 2])>],
    width: u32,
    height: u32,
    player_boxes: &[Vec<[f64; 4]>],
) -> (Vec<Option<[f64; 2]>>, Vec<bool>) {
    let vballnet = samples
        .iter()
        .map(|sample| {
            sample
                .filter(|(source, _)| *source == "vballnet")
                .map(|(_, point)| point)
        })
        .collect::<Vec<_>>();
    // Render-only, exactly the same false-location guard as CPU Touch.
    // No synthetic point can be used to prove a ball/player contact.
    volley_core::touch_pipeline::repair_vballnet_trajectory_with_players(
        &vballnet,
        player_boxes,
        width,
        height,
    )
}

#[cfg(test)]
fn gated_ball_observations(samples: &[Option<(&str, [f64; 2])>]) -> Vec<Option<[f64; 2]>> {
    repaired_ball_observations(samples, 1280, 720, &vec![Vec::new(); samples.len()]).0
}

type OverlayFrameFilters<'a> = (Option<(u8, u8, u8)>, Option<(&'a [u64], f64)>);

fn extract_frames(
    source: (&Path, &str, u64),
    window: (u64, u64),
    scope: &native_rally_evidence::RallyWindows,
    _dimensions: (u32, u32),
    _min_ball_score: f64,
    filters: OverlayFrameFilters<'_>,
    canonical_ball: Option<&[cpu_touches::CanonicalBallFrame]>,
) -> Result<Vec<Value>, String> {
    let (raw_thresholds, _) = filters;
    let (path, sha, total) = source;
    let (start, end) = window;
    let index = index_for(path, sha, total)?;
    let read_start = start.saturating_sub(30);
    let read_end = end.saturating_add(30).min(total);
    if canonical_ball.is_some_and(|rows| rows.len() != (read_end - read_start) as usize) {
        return Err("Canonical ball trajectory window does not match replay".into());
    }
    let anchor = read_start / STRIDE * STRIDE;
    let offset = index.offsets[(read_start / STRIDE) as usize];
    let mut file = File::open(path).map_err(|e| format!("Open indexed replay: {e}"))?;
    file.seek(SeekFrom::Start(offset))
        .map_err(|e| format!("Seek replay: {e}"))?;
    let mut reader = BufReader::new(file);
    let mut output = Vec::with_capacity((end - start) as usize);
    for i in anchor..read_end {
        let bytes = bounded_line(&mut reader)?.ok_or("Indexed replay is truncated")?;
        if i < read_start {
            continue;
        }
        let frame: Value =
            serde_json::from_slice(&bytes).map_err(|_| "Malformed indexed overlay frame")?;
        if frame["frame_index"].as_u64() != Some(i)
            || frame["track_ids_provisional"] != true
            || frame["confirmed_athlete_identities"] != false
            || frame["touches_confirmed"] != false
        {
            return Err("Overlay frame provenance mismatch".into());
        }
        let ball_before = (frame["selected_ball"]["source_model"] == "vballnet")
            .then(|| box_norm(&frame["selected_ball"]["detection"]["bbox_xyxy_norm"]))
            .flatten()
            .map(|bb| json!([(bb[0] + bb[2]) * 0.5, (bb[1] + bb[3]) * 0.5]));
        let ball = if let Some(rows) = canonical_ball {
            let row = &rows[(i - read_start) as usize];
            row.validate(i)?;
            json!(row.ball)
        } else {
            Value::Null
        };
        let in_rally = scope.contains(i);
        let players = if in_rally {
            overlay_players(&frame)
        } else {
            Vec::new()
        };
        let raw =
            raw_thresholds.map(|(ball, player, touch)| raw_frame(&frame, ball, player, touch));
        output.push(json!({
            "frame":i,"ball":ball,"ball_before":ball_before,
            "ball_source":frame["selected_ball"]["source_model"],
            "raw":raw,"in_rally":in_rally,"players":players,

        }));
    }
    if let Some(rows) = canonical_ball {
        for row in &mut output {
            let frame = row["frame"].as_u64().ok_or("Missing overlay frame")?;
            let canonical = &rows[(frame - read_start) as usize];
            row["ball_origin"] = json!(if canonical.ball.is_none() {
                None
            } else if canonical.interpolated {
                Some("vballnet_interpolated")
            } else {
                Some("vballnet")
            });
            row["ball_interpolated"] = json!(canonical.interpolated);
            row["ball_rejected"] = json!(canonical.rejected);
            row.as_object_mut().unwrap().remove("ball_source");
        }
        return Ok(output
            .into_iter()
            .filter(|row| row["frame"].as_u64().is_some_and(|f| f >= start && f < end))
            .collect());
    }
    for row in &mut output {
        row["ball_origin"] = Value::Null;
        row["ball_interpolated"] = json!(false);
        row["ball_rejected"] = json!(false);
        row.as_object_mut().unwrap().remove("ball_source");
    }
    Ok(output
        .into_iter()
        .filter(|row| {
            row["frame"]
                .as_u64()
                .is_some_and(|frame| frame >= start && frame < end)
        })
        .collect())
}

fn canonical_ball_window(
    path: &Path,
    sha: &str,
    total: u64,
    start: u64,
    end: u64,
) -> Result<Vec<cpu_touches::CanonicalBallFrame>, String> {
    let index = index_for(path, sha, total)?;
    let anchor = start / STRIDE * STRIDE;
    let offset = index.offsets[(start / STRIDE) as usize];
    let mut file = File::open(path).map_err(|e| format!("Open canonical ball trajectory: {e}"))?;
    file.seek(SeekFrom::Start(offset))
        .map_err(|e| format!("Seek canonical ball trajectory: {e}"))?;
    let mut reader = BufReader::new(file);
    let mut rows = Vec::with_capacity((end - start) as usize);
    for i in anchor..end {
        let line = bounded_line(&mut reader)?.ok_or("Canonical ball trajectory truncated")?;
        if i < start {
            continue;
        }
        let row: cpu_touches::CanonicalBallFrame = serde_json::from_slice(&line)
            .map_err(|e| format!("Invalid canonical ball trajectory: {e}"))?;
        row.validate(i)?;
        rows.push(row);
    }
    Ok(rows)
}

fn annotate_saved_team_sides(
    frames: &mut [Value],
    rallies: &[Value],
    windows: &native_rally_evidence::RallyWindows,
    include_teams: bool,
    include_spatial: bool,
) {
    if !include_teams && !include_spatial {
        return;
    }
    for row in frames {
        let Some(frame) = row["frame"].as_u64() else {
            continue;
        };
        let idx = windows
            .intervals
            .partition_point(|(start, _)| *start <= frame);
        if idx == 0 || !windows.contains(frame) {
            continue;
        }
        let metadata = &rallies[idx - 1]["metadata"];
        let side = |id: Option<u64>| {
            let member = |key: &str| {
                metadata[key]
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|value| value.as_u64() == id && id.is_some()))
            };
            if member("team_1") && !member("team_2") {
                Some("near")
            } else if member("team_2") && !member("team_1") {
                Some("far")
            } else {
                None
            }
        };
        if include_teams {
            if let Some(players) = row["players"].as_array_mut() {
                for player in players {
                    player["team_side"] = json!(side(player["id"].as_u64()));
                }
            }
        }
        if include_spatial {
            if let Some(players) = row
                .get_mut("spatial")
                .and_then(|s| s.get_mut("players"))
                .and_then(Value::as_array_mut)
            {
                for player in players {
                    player["team_side"] = json!(side(player["id"].as_u64()));
                }
            }
        }
    }
}

fn spatial_body_joints(
    court: &volley_core::court_geometry::CourtTransform,
    floor: [f64; 2],
    player: &Value,
) -> Option<[Option<[f64; 3]>; 17]> {
    let pose: [[f64; 3]; 17] = serde_json::from_value(player["pose"].clone()).ok()?;
    let projection = court.spatial_projection()?;
    let [dx, dy] = [projection[2][0], projection[2][1]];
    let norm = dx.hypot(dy);
    if norm < 1e-10 {
        return None;
    }
    let lateral = [-dy / norm, dx / norm];
    let base = projection.map(|r| r[0] * floor[0] + r[1] * floor[1] + r[3]);
    let axis = projection.map(|r| r[0] * lateral[0] + r[1] * lateral[1]);
    let joints = pose.map(|[u, v, confidence]| {
        if ![u, v, confidence]
            .iter()
            .all(|n| n.is_finite() && (0.0..=1.0).contains(n))
            || confidence < 0.32
        {
            return None;
        }
        let a = axis[0] - u * axis[2];
        let b = projection[0][2] - u * projection[2][2];
        let c = axis[1] - v * axis[2];
        let d = projection[1][2] - v * projection[2][2];
        let e = u * base[2] - base[0];
        let f = v * base[2] - base[1];
        let det = a * d - b * c;
        if det.abs() < 1e-10 {
            return None;
        }
        let l = (e * d - b * f) / det;
        let z = (a * f - e * c) / det;
        if !l.is_finite()
            || l.abs() > 1.5
            || !(-0.15..=3.5).contains(&z)
            || base[2] + l * axis[2] + z * projection[2][2] <= 0.0
        {
            return None;
        }
        Some([
            floor[0] + l * lateral[0],
            floor[1] + l * lateral[1],
            z.max(0.0),
        ])
    });
    (joints[0].is_some()
        && (joints[5].is_some() || joints[6].is_some())
        && (joints[11].is_some() || joints[12].is_some())
        && joints.iter().flatten().count() >= 5)
        .then_some(joints)
}

fn spatial_player_tracks(
    frames: &[Value],
    court: &volley_core::court_geometry::CourtTransform,
) -> Vec<Vec<Value>> {
    type SpatialPlayerPoint = (usize, [f64; 2], bool);
    let mut tracks: std::collections::BTreeMap<u64, Vec<SpatialPlayerPoint>> = Default::default();
    for (i, row) in frames.iter().enumerate() {
        for player in row["players"].as_array().into_iter().flatten() {
            let Some(id) = player["id"].as_u64() else {
                continue;
            };
            let Some(bb) = box_norm(&player["box"]) else {
                continue;
            };
            let Some([x, y]) = court.to_court([(bb[0] + bb[2]) * 0.5, bb[3]]) else {
                continue;
            };
            if x.abs() > 30.0 || y.abs() > 20.0 {
                continue;
            }
            tracks
                .entry(id)
                .or_default()
                .push((i, [x, y], player["interpolated"] == true));
        }
    }
    let mut result = vec![Vec::new(); frames.len()];
    for (id, points) in tracks {
        let mut next = 0;
        for (i, players) in result.iter_mut().enumerate() {
            while next < points.len() && points[next].0 < i {
                next += 1;
            }
            let (position, interpolated, method) = if next < points.len() && points[next].0 == i {
                (points[next].1, points[next].2, "bbox_foot_projection")
            } else if next > 0 && next < points.len() {
                let (a, pa, _) = points[next - 1];
                let (b, pb, _) = points[next];
                let u = (i - a) as f64 / (b - a) as f64;
                (
                    [pa[0] + u * (pb[0] - pa[0]), pa[1] + u * (pb[1] - pa[1])],
                    true,
                    "rally_track_interpolation",
                )
            } else {
                let anchor = if next == 0 {
                    points[0]
                } else {
                    points[points.len() - 1]
                };
                let neighbor = if next == 0 {
                    points.iter().find(|p| p.0 >= anchor.0 + 5)
                } else {
                    points.iter().rev().find(|p| p.0 + 5 <= anchor.0)
                };
                let position = neighbor.map_or(anchor.1, |p| {
                    let dt = p.0 as f64 - anchor.0 as f64;
                    let v = [(p.1[0] - anchor.1[0]) / dt, (p.1[1] - anchor.1[1]) / dt];
                    let speed = v[0].hypot(v[1]);
                    let factor = if speed > 8.0 / 30.0 {
                        (8.0 / 30.0) / speed
                    } else {
                        1.0
                    };
                    let t = (i as f64 - anchor.0 as f64).clamp(-12.0, 12.0);
                    let t = t * (1.0 - t.abs() / 24.0);
                    [
                        (anchor.1[0] + v[0] * t * factor).clamp(-30.0, 30.0),
                        (anchor.1[1] + v[1] * t * factor).clamp(-20.0, 20.0),
                    ]
                });
                (position, true, "rally_track_edge_estimate")
            };
            let source = frames[i]["players"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|p| p["id"].as_u64() == Some(id));
            let joints = source.and_then(|p| spatial_body_joints(court, position, p));
            let pose_source = if joints.is_none() {
                "schematic"
            } else if source.is_some_and(|p| p["pose_interpolated"] == true) || interpolated {
                "rtmpose_interpolated_plane_estimate"
            } else {
                "rtmpose_plane_estimate"
            };
            players.push(json!({"id":id,"floor_xy_m":position,"position_method":method,"interpolated":interpolated,
                "body_joints_xyz_m":joints,"body_pose_source":pose_source,"body_height_m":1.8}));
        }
    }
    result
}

fn smooth_spatial_series<const N: usize>(
    samples: &[[f64; N]],
    pins: &[bool],
    radius: usize,
) -> Vec<[f64; N]> {
    let n = samples.len();
    if n < 3 {
        return samples.to_vec();
    }
    let reflect = |i: isize| {
        let j = i.unsigned_abs();
        if j >= n {
            2 * (n - 1) - j
        } else {
            j
        }
    };
    let mut median = samples.to_vec();
    for i in 0..n {
        if pins[i] {
            continue;
        }
        for k in 0..N {
            let mut values = std::array::from_fn::<_, 5, _>(|j| {
                samples[reflect(i as isize + j as isize - 2)][k]
            });
            values.sort_by(f64::total_cmp);
            median[i][k] = values[2];
        }
    }
    let r = radius.min(n - 1);
    let norm = ((r + 1) * (r + 1)) as f64;
    let mut output: Vec<_> = (0..n)
        .map(|i| {
            std::array::from_fn(|k| {
                (-(r as isize)..=r as isize)
                    .map(|j| (r + 1 - j.unsigned_abs()) as f64 * median[reflect(i as isize + j)][k])
                    .sum::<f64>()
                    / norm
            })
        })
        .collect();
    let corrections: Vec<_> = pins
        .iter()
        .enumerate()
        .filter(|(_, p)| **p)
        .map(|(i, _)| {
            (
                i,
                std::array::from_fn::<_, N, _>(|k| samples[i][k] - output[i][k]),
            )
        })
        .collect();
    for (i, p) in output.iter_mut().enumerate() {
        if pins[i] {
            *p = samples[i];
            continue;
        }
        let mut delta = [0.; N];
        let mut weight = 0.0;
        for &(j, d) in &corrections {
            let dist = i.abs_diff(j);
            if dist > radius * 2 {
                continue;
            }
            let w = 0.5 * (1.0 + (std::f64::consts::PI * dist as f64 / (radius * 2) as f64).cos());
            for k in 0..N {
                delta[k] += w * d[k];
            }
            weight += w;
        }
        for k in 0..N {
            p[k] += delta[k] / weight.max(1.0);
        }
    }
    output
}

fn limit_spatial_steps<const N: usize>(points: &mut [[f64; N]], pins: &[bool], max_step: f64) {
    fn clamp<const N: usize>(a: [f64; N], b: [f64; N], step: f64) -> [f64; N] {
        let d = a
            .iter()
            .zip(b)
            .map(|(x, y)| (y - x).powi(2))
            .sum::<f64>()
            .sqrt();
        if d <= step {
            b
        } else {
            std::array::from_fn(|k| a[k] + (b[k] - a[k]) * step / d)
        }
    }
    for _ in 0..4 {
        for i in 1..points.len() {
            if !pins[i] {
                points[i] = clamp(points[i - 1], points[i], max_step);
            }
        }
        for i in (0..points.len().saturating_sub(1)).rev() {
            if !pins[i] {
                points[i] = clamp(points[i + 1], points[i], max_step);
            }
        }
    }
}

fn stabilize_spatial_players(
    players: &mut [Vec<Value>],
    events: &[SpatialEvent],
    start_frame: u64,
) {
    type Body = [Option<[f64; 3]>; 17];
    let mut tracks: std::collections::BTreeMap<u64, Vec<(usize, usize)>> = Default::default();
    for (i, row) in players.iter().enumerate() {
        for (j, p) in row.iter().enumerate() {
            if let Some(id) = p["id"].as_u64() {
                tracks.entry(id).or_default().push((i, j));
            }
        }
    }
    for (id, indices) in tracks {
        let original: Vec<[f64; 2]> = indices
            .iter()
            .filter_map(|&(i, j)| serde_json::from_value(players[i][j]["floor_xy_m"].clone()).ok())
            .collect();
        if original.len() != indices.len() || original.len() < 2 {
            continue;
        }
        let pins: Vec<bool> = indices
            .iter()
            .enumerate()
            .map(|(k, &(i, j))| {
                events.iter().any(|e| {
                    e.frame == start_frame + i as u64
                        && matches!(e.kind,SpatialEventKind::Player{track_id,..} if track_id==id)
                }) || (k > 0
                    && players[i][j]["position_method"] == "bbox_foot_projection"
                    && players[i][j]["interpolated"] == false
                    && players[indices[k - 1].0][indices[k - 1].1]["position_method"]
                        == "serve_origin_estimate")
            })
            .collect();
        let mut floor = smooth_spatial_series(&original, &pins, 6);
        limit_spatial_steps(&mut floor, &pins, 8.0 / 30.0);
        let mut bodies: Vec<Body> = indices
            .iter()
            .zip(&original)
            .map(|(&(i, j), p)| {
                let joints: Body =
                    serde_json::from_value(players[i][j]["body_joints_xyz_m"].clone())
                        .unwrap_or([None; 17]);
                joints.map(|v| v.map(|[x, y, z]| [x - p[0], y - p[1], z]))
            })
            .collect();
        let observed_bodies = bodies.clone();
        for joint in 0..17 {
            let mut series: Vec<_> = bodies.iter().map(|b| b[joint]).collect();
            let mut previous: Option<(usize, [f64; 3])> = None;
            for k in 0..series.len() {
                if let Some(b) = series[k] {
                    if let Some((a, p)) = previous {
                        let gap = k - a;
                        if gap > 1 && gap <= 13 {
                            for (i, v) in series.iter_mut().enumerate().take(k).skip(a + 1) {
                                let u = (i - a) as f64 / gap as f64;
                                *v = Some(std::array::from_fn(|axis| {
                                    p[axis] + u * (b[axis] - p[axis])
                                }));
                            }
                        }
                    }
                    previous = Some((k, b));
                }
            }
            let mut start = 0;
            while start < series.len() {
                if series[start].is_none() {
                    start += 1;
                    continue;
                }
                let mut end = start + 1;
                while end < series.len() && series[end].is_some() {
                    end += 1;
                }
                let samples: Vec<_> = series[start..end].iter().flatten().copied().collect();
                let joint_pins: Vec<_> = (start..end)
                    .map(|i| pins[i] && observed_bodies[i][joint].is_some())
                    .collect();
                let mut smoothed = smooth_spatial_series(&samples, &joint_pins, 4);
                limit_spatial_steps(&mut smoothed, &joint_pins, 15.0 / 30.0);
                for (i, p) in smoothed.into_iter().enumerate() {
                    bodies[start + i][joint] = Some(p);
                }
                start = end;
            }
        }
        for (k, &(i, j)) in indices.iter().enumerate() {
            let p = &mut players[i][j];
            let moved = (floor[k][0] - original[k][0]).hypot(floor[k][1] - original[k][1]) > 1e-8;
            if moved {
                p["floor_xy_before_stabilization_m"] = json!(original[k]);
                p["floor_xy_m"] = json!(floor[k]);
                p["position_smoothed"] = json!(true);
            }
            let body = bodies[k];
            let usable = body[0].is_some()
                && (body[5].is_some() || body[6].is_some())
                && (body[11].is_some() || body[12].is_some())
                && body.iter().flatten().count() >= 5;
            if usable {
                if p["body_joints_xyz_m"].is_null()
                    || body
                        .iter()
                        .zip(observed_bodies[k])
                        .any(|(a, b)| a.is_some() && b.is_none())
                {
                    p["body_pose_source"] = json!("rtmpose_interpolated_plane_estimate");
                }
                p["body_joints_xyz_m"] = json!(body.map(|q| q.map(|[x, y, z]| [
                    x + floor[k][0],
                    y + floor[k][1],
                    z.max(0.0)
                ])));
                p["body_smoothed"] = json!(true);
            }
        }
    }
}

fn spatial_context_bounds(
    scope: &native_rally_evidence::RallyWindows,
    start: u64,
    end: u64,
    total: u64,
) -> (u64, u64) {
    scope
        .intervals
        .iter()
        .filter(|&&(a, b)| a < end && b >= start)
        .fold((start, end), |(lo, hi), &(a, b)| {
            (lo.min(a), hi.max(b.saturating_add(1).min(total)))
        })
}

fn spatial_context_rows(
    replay: (&Path, &str, u64),
    scope: &native_rally_evidence::RallyWindows,
    bounds: (u64, u64),
) -> Result<Vec<Value>, String> {
    extract_frames(replay, bounds, scope, (0, 0), 0.0, (None, None), None)
}

#[derive(Clone, Copy, Debug, serde::Serialize)]
enum SpatialEventKind {
    Player {
        track_id: u64,
        landmark: Option<[f64; 2]>,
        serve: bool,
    },
    Floor,
    Net,
}

#[derive(Clone, Copy, Debug, serde::Serialize)]
struct SpatialEvent {
    frame: u64,
    image: Option<[f64; 2]>,
    kind: SpatialEventKind,
}

fn spatial_timeline_events(timeline: &Value, width: u32, height: u32) -> Vec<SpatialEvent> {
    let point = |value: &Value| -> Option<[f64; 2]> {
        let p: [f64; 2] = serde_json::from_value(value.clone()).ok()?;
        p.iter().all(|v| v.is_finite()).then_some(p)
    };
    let normalized = |value: &Value| -> Option<[f64; 2]> {
        let [x, y] = point(value)?;
        (width > 0 && height > 0).then_some([x / width as f64, y / height as f64])
    };
    let mut events = Vec::new();
    for row in timeline["touch_annotations"]
        .as_array()
        .into_iter()
        .flatten()
    {
        if row["touch_attributed"] != true {
            continue;
        }
        let (Some(frame), Some(track_id)) = (
            row["frame_index"].as_u64(),
            row["provisional_track_id"].as_u64(),
        ) else {
            continue;
        };
        let landmark = (row["contact_verified"] == true)
            .then(|| normalized(&row["contact_landmark"]["point_px"]))
            .flatten();
        events.push(SpatialEvent {
            frame,
            image: normalized(&row["ball_position_px"]),
            kind: SpatialEventKind::Player {
                track_id,
                landmark,
                serve: row["kind"] == "serve",
            },
        });
    }
    for row in timeline["serve_proposals"].as_array().into_iter().flatten() {
        let (Some(frame), Some(track_id)) = (
            row["trajectory_start_frame"].as_u64(),
            row["provisional_track_id"].as_u64(),
        ) else {
            continue;
        };
        if events.iter().any(|e| {
            e.frame.abs_diff(frame) <= 4
                && matches!(e.kind, SpatialEventKind::Player {track_id:id,..} if id==track_id)
        }) {
            continue;
        }
        events.push(SpatialEvent {
            frame,
            image: None,
            kind: SpatialEventKind::Player {
                track_id,
                landmark: None,
                serve: true,
            },
        });
    }
    for row in timeline["surface_contact_candidates"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let Some(frame) = row["frame_index"].as_u64() else {
            continue;
        };
        let kind = match row["surface"].as_str() {
            Some("floor") => SpatialEventKind::Floor,
            Some("net") => SpatialEventKind::Net,
            _ => continue,
        };
        events.push(SpatialEvent {
            frame,
            image: point(&row["position"]),
            kind,
        });
    }
    events.sort_by_key(|e| e.frame);
    events
}

fn annotate_spatial_touch_highlights(
    frames: &mut [Value],
    events: &[SpatialEvent],
    windows: &native_rally_evidence::RallyWindows,
) {
    const CONTACT_RADIUS: u64 = 4;
    for row in frames {
        let Some(frame) = row["frame"].as_u64() else {
            continue;
        };
        let idx = windows
            .intervals
            .partition_point(|(start, _)| *start <= frame);
        let Some(&(start, end)) = idx.checked_sub(1).and_then(|i| windows.intervals.get(i)) else {
            continue;
        };
        if frame > end {
            continue;
        }
        let lo =
            events.partition_point(|e| e.frame < start.max(frame.saturating_sub(CONTACT_RADIUS)));
        let hi =
            events.partition_point(|e| e.frame <= end.min(frame.saturating_add(CONTACT_RADIUS)));
        let candidates = &events[lo..hi];
        let nearest = candidates
            .iter()
            .filter(|e| matches!(e.kind, SpatialEventKind::Player { .. }))
            .min_by_key(|e| (e.frame.abs_diff(frame), e.frame))
            .map(|e| e.frame);
        if let Some(players) = row
            .get_mut("spatial")
            .and_then(|s| s.get_mut("players"))
            .and_then(Value::as_array_mut)
        {
            for player in players {
                let id = player["id"].as_u64();
                player["touch_highlight"] = json!(candidates.iter().any(|e| {
                    Some(e.frame) == nearest
                        && matches!(e.kind, SpatialEventKind::Player { track_id, .. } if Some(track_id) == id)
                }));
            }
        }
    }
}

fn spatial_player_floor(players: &[Value], track_id: u64) -> Option<[f64; 2]> {
    let p = players
        .iter()
        .find(|p| p["id"].as_u64() == Some(track_id))?;
    serde_json::from_value(p["floor_xy_m"].clone()).ok()
}

fn hidden_serve_observation(
    players: &[Vec<Value>],
    frame: usize,
    track_id: u64,
) -> Option<(usize, [f64; 2])> {
    let measured = |i: usize| {
        let p = players
            .get(i)?
            .iter()
            .find(|p| p["id"].as_u64() == Some(track_id) && p["interpolated"] == false)?;
        serde_json::from_value::<[f64; 2]>(p["floor_xy_m"].clone()).ok()
    };
    if (0..=frame).any(|i| measured(i).is_some()) {
        return None;
    }
    (frame + 1..players.len()).find_map(|i| measured(i).map(|p| (i, p)))
}

fn reconstruct_hidden_server(
    events: &[SpatialEvent],
    start_frame: u64,
    players: &mut [Vec<Value>],
    ball: &[Option<volley_core::ball_flight::SpatialBallSample>],
    matched_frames: &[usize],
) {
    for event in events {
        let SpatialEventKind::Player {
            track_id,
            serve: true,
            ..
        } = event.kind
        else {
            continue;
        };
        let Some(frame) = event
            .frame
            .checked_sub(start_frame)
            .and_then(|f| usize::try_from(f).ok())
        else {
            continue;
        };
        if matched_frames.binary_search(&frame).is_err() {
            continue;
        }
        let Some((observed, next)) = hidden_serve_observation(players, frame, track_id) else {
            continue;
        };
        let Some(p) = ball.get(frame).copied().flatten().map(|s| s.position) else {
            continue;
        };
        let origin = [p[0], p[1]];
        if origin[0] * next[0].signum() < 9.0 {
            continue;
        }
        for (i, row) in players.iter_mut().enumerate().take(observed) {
            let Some(player) = row
                .iter_mut()
                .find(|p| p["id"].as_u64() == Some(track_id) && p["interpolated"] == true)
            else {
                continue;
            };
            let t = i.saturating_sub(frame) as f64 / (observed - frame) as f64;
            let position = [
                origin[0] + t * (next[0] - origin[0]),
                origin[1] + t * (next[1] - origin[1]),
            ];
            player["floor_xy_m"] = json!(position);
            player["position_method"] = json!("serve_origin_estimate");
            player["body_joints_xyz_m"] = Value::Null;
            player["body_pose_source"] = json!("schematic");
        }
    }
}

fn spatial_contact_constraints(
    events: &[SpatialEvent],
    start_frame: u64,
    image: &[Option<[f64; 2]>],
    players: &[Vec<Value>],
    net_height: Option<f64>,
) -> Vec<volley_core::ball_flight::SpatialContact> {
    use volley_core::ball_flight::{SpatialContact, SpatialContactConstraint};
    events
        .iter()
        .filter_map(|event| {
            let frame = usize::try_from(event.frame.checked_sub(start_frame)?).ok()?;
            let p = event.image.or(*image.get(frame)?)?;
            let constraint = match event.kind {
                SpatialEventKind::Player {
                    track_id,
                    landmark,
                    serve,
                } => {
                    let floor = spatial_player_floor(players.get(frame)?, track_id)?;
                    if serve {
                        if let Some((observed, next_floor)) =
                            hidden_serve_observation(players, frame, track_id)
                        {
                            SpatialContactConstraint::HiddenServe {
                                next_floor,
                                frames_to_observation: observed - frame,
                            }
                        } else {
                            SpatialContactConstraint::Serve { floor, landmark }
                        }
                    } else {
                        SpatialContactConstraint::Player { floor, landmark }
                    }
                }
                SpatialEventKind::Floor => SpatialContactConstraint::Floor,
                SpatialEventKind::Net => SpatialContactConstraint::Net {
                    height: net_height?,
                },
            };
            Some(SpatialContact {
                frame,
                image: p,
                constraint,
            })
        })
        .collect()
}

fn spatial_contact_details(
    event: SpatialEvent,
    players: &[Value],
    ball: Option<[f64; 3]>,
    anchored: bool,
    net_height: Option<f64>,
) -> Value {
    let (kind, track_id, distance, geometry_ok) = match event.kind {
        SpatialEventKind::Player {
            track_id, serve, ..
        } => {
            let distance = ball
                .zip(spatial_player_floor(players, track_id))
                .map(|(ball, p)| (ball[0] - p[0]).hypot(ball[1] - p[1]));
            (
                if serve { "serve" } else { "player" },
                Some(track_id),
                distance,
                distance.is_some_and(|d| d <= 1.5),
            )
        }
        SpatialEventKind::Floor => (
            "floor",
            None,
            None,
            ball.is_some_and(|p| (p[2] - 0.105).abs() <= 0.01),
        ),
        SpatialEventKind::Net => (
            "net",
            None,
            None,
            ball.zip(net_height)
                .is_some_and(|(p, h)| p[0].abs() <= 0.35 && p[1].abs() <= 4.7 && p[2] <= h + 0.15),
        ),
    };
    json!({"kind":kind,"track_id":track_id,"horizontal_distance_m":distance,
        "matched":anchored && geometry_ok})
}

fn summarize_spatial_contacts(summary: &mut Value, frames: &[Value]) {
    let contacts = frames
        .iter()
        .flat_map(|r| r["spatial"]["contacts"].as_array().into_iter().flatten());
    let mut total = 0;
    let mut matched = 0;
    for contact in contacts {
        total += 1;
        matched += usize::from(contact["matched"] == true);
    }
    summary["contact_constraints_total"] = json!(total);
    summary["contact_constraints_matched"] = json!(matched);
}

fn spatial_clip(context: &[Value], frames: &mut [Value], mut summary: Value) -> Value {
    let first = context
        .first()
        .and_then(|r| r["frame"].as_u64())
        .unwrap_or(0);
    for row in frames.iter_mut() {
        if let Some(saved) = row["frame"]
            .as_u64()
            .and_then(|f| f.checked_sub(first))
            .and_then(|i| context.get(i as usize))
        {
            row["spatial"] = saved["spatial"].clone();
        }
    }
    summary["estimated_ball_frames"] = json!(frames
        .iter()
        .filter(|r| r["spatial"]["ball_xyz_m"].is_array())
        .count());
    summary["interpolated_ball_frames"] = json!(frames
        .iter()
        .filter(|r| r["spatial"]["ball_interpolated"] == true)
        .count());
    summary["player_frames"] = json!(frames
        .iter()
        .filter(|r| r["spatial"]["players"]
            .as_array()
            .is_some_and(|p| !p.is_empty()))
        .count());
    summarize_spatial_contacts(&mut summary, frames);
    summary
}

fn spatial_window(
    frames: &mut [Value],
    canonical: &[cpu_touches::CanonicalBallFrame],
    snapshot: &crate::video_edits::SpatialSnapshot,
    intervals: &[(u64, u64)],
    events: Option<&[SpatialEvent]>,
) -> Value {
    use volley_core::{
        ball_flight::{
            apply_spatial_contacts, complete_spatial_preview, spatial_link_supported,
            stabilize_spatial_trajectory,
        },
        motion::BallObservation,
    };
    let court = &snapshot.transform;
    let mut estimates = vec![None; frames.len()];
    let mut reconstructed_players = vec![Vec::new(); frames.len()];
    let mut reconstructed_contacts = vec![Vec::new(); frames.len()];
    let mut contact_models = vec!["preliminary"; frames.len()];
    let mut unsupported_segments = 0;
    let mut cursor = 0;
    while cursor < frames.len() {
        if frames[cursor]["in_rally"] != true {
            cursor += 1;
            continue;
        }
        let start = cursor;
        let start_frame = frames[start]["frame"].as_u64().unwrap_or(0);
        let interval = intervals.partition_point(|(a, _)| *a <= start_frame);
        let end_frame = interval
            .checked_sub(1)
            .map(|i| intervals[i].1)
            .unwrap_or(u64::MAX);
        cursor += 1;
        while cursor < frames.len()
            && frames[cursor]["in_rally"] == true
            && frames[cursor]["frame"]
                .as_u64()
                .is_some_and(|f| f <= end_frame)
        {
            cursor += 1;
        }
        let group = &frames[start..cursor];
        let last_frame = group
            .last()
            .and_then(|r| r["frame"].as_u64())
            .unwrap_or(start_frame);
        let lo = canonical
            .partition_point(|r| r.frame < start_frame.saturating_sub(SPATIAL_FLIGHT_CONTEXT));
        let hi = canonical
            .partition_point(|r| r.frame <= last_frame.saturating_add(SPATIAL_FLIGHT_CONTEXT));
        let points: Vec<_> = canonical[lo..hi]
            .iter()
            .filter(|row| !row.interpolated && !row.rejected)
            .filter_map(|row| {
                let [x, y] = row.ball?;
                Some(BallObservation {
                    frame: i64::try_from(row.frame).ok()?,
                    x,
                    y,
                })
            })
            .collect();
        let mut group_estimates = stabilize_spatial_trajectory(
            court,
            &points,
            group.iter().map(|r| r["frame"].as_i64().unwrap_or(-1)),
        );
        let image: Vec<_> = group
            .iter()
            .map(|row| {
                let frame = row["frame"].as_u64()?;
                canonical
                    .binary_search_by_key(&frame, |p| p.frame)
                    .ok()
                    .and_then(|i| canonical[i].ball)
            })
            .collect();
        complete_spatial_preview(court, &image, &mut group_estimates);
        let mut players = spatial_player_tracks(group, court);
        if let Some(events) = events {
            let lo = events.partition_point(|e| e.frame < start_frame);
            let hi = events.partition_point(|e| e.frame <= last_frame);
            let events = &events[lo..hi];
            let constraints = spatial_contact_constraints(
                events,
                start_frame,
                &image,
                &players,
                snapshot.net_height_m,
            );
            let measured_image: Vec<_> = group
                .iter()
                .map(|row| {
                    let frame = row["frame"].as_u64()?;
                    let i = canonical.binary_search_by_key(&frame, |p| p.frame).ok()?;
                    let sample = &canonical[i];
                    (!sample.interpolated && !sample.rejected)
                        .then_some(sample.ball)
                        .flatten()
                })
                .collect();
            let fit =
                apply_spatial_contacts(court, &measured_image, &constraints, &mut group_estimates);
            reconstruct_hidden_server(
                events,
                start_frame,
                &mut players,
                &group_estimates,
                &fit.matched_frames,
            );
            stabilize_spatial_players(&mut players, events, start_frame);
            unsupported_segments += fit.unsupported_segments;
            let model = if fit.matched_frames.is_empty() {
                "unconstrained"
            } else if fit.unsupported_segments > 0 || fit.matched_frames.len() < events.len() {
                "contact_uncertain"
            } else {
                "contact_ballistic"
            };
            contact_models[start..cursor].fill(model);
            for &event in events {
                let i = (event.frame - start_frame) as usize;
                if i >= group.len() {
                    continue;
                }
                let details = spatial_contact_details(
                    event,
                    &players[i],
                    group_estimates[i].map(|s| s.position),
                    fit.matched_frames.binary_search(&i).is_ok(),
                    snapshot.net_height_m,
                );
                reconstructed_contacts[start + i].push(details);
            }
        } else {
            stabilize_spatial_players(&mut players, &[], start_frame);
        }
        estimates[start..cursor].copy_from_slice(&group_estimates);
        for (target, players) in reconstructed_players[start..cursor].iter_mut().zip(players) {
            *target = players;
        }
    }
    let mut ball_frames = 0;
    let mut interpolated_frames = 0;
    let mut player_frames = 0;
    let mut previous = None;
    for ((((row, sample), players), contacts), contact_model) in frames
        .iter_mut()
        .zip(estimates)
        .zip(reconstructed_players)
        .zip(reconstructed_contacts)
        .zip(contact_models)
    {
        let ball = sample.map(|sample| sample.position);
        let interpolated = sample.is_some_and(|sample| sample.interpolated);
        if row["in_rally"] != true {
            row["spatial"] = Value::Null;
            previous = None;
            continue;
        }
        let frame = row["frame"].as_i64().unwrap_or(-1);
        if intervals
            .binary_search_by_key(&(frame as u64), |r| r.0)
            .is_ok()
        {
            previous = None;
        }
        let link = ball.is_some_and(|p| {
            previous.is_some_and(|(prev_frame, prev)| {
                frame == prev_frame + 1 && spatial_link_supported(prev, p)
            })
        });
        previous = ball.map(|p| (frame, p));
        ball_frames += usize::from(ball.is_some());
        interpolated_frames += usize::from(interpolated);
        player_frames += usize::from(!players.is_empty());
        row["spatial"] = json!({"ball_xyz_m":ball,"ball_link_previous":link,"ball_interpolated":interpolated,"players":players,"contacts":contacts,"ball_contact_model":contact_model});
    }
    let mut summary = json!({
        "stage":"Spatial Reconstruction","state":"complete","version":SPATIAL_CACHE_VERSION,
        "calibration_revision":snapshot.revision,"net_height_m":snapshot.net_height_m,
        "net_check":if !snapshot.net_marked {"unmarked"} else if snapshot.net_height_m.is_some() {"consistent"} else {"unconfirmed"},
        "court_length_m":volley_core::court_geometry::COURT_LENGTH_M,
        "court_width_m":volley_core::court_geometry::COURT_WIDTH_M,
        "vertical_calibrated":court.spatial_projection().is_some(),
        "trajectory_space_bounds_m":[20.0,10.0,10.0],
        "estimated_ball_frames":ball_frames,"interpolated_ball_frames":interpolated_frames,"player_frames":player_frames,
        "trajectory_source":"experimental_spatial_ball_stabilizer",
        "contact_source":if events.is_some() {"saved_timeline"} else {"pending_touch_detector"},
        "contact_fit_context_unsupported_segments":unsupported_segments,
        "authoritative":false
    });
    summarize_spatial_contacts(&mut summary, frames);
    summary
}

const SPATIAL_CACHE_VERSION: &str = "spatial_preview_v14_continuous_observed_flight";

fn spatial_cache_path(
    replay_dir: &Path,
    replay_sha: &str,
    canonical: &[cpu_touches::CanonicalBallFrame],
    snapshot: &crate::video_edits::SpatialSnapshot,
    start: u64,
    end: u64,
    scope: (&[(u64, u64)], Option<&str>),
) -> PathBuf {
    let identity = json!([
        SPATIAL_CACHE_VERSION,
        replay_sha,
        canonical,
        snapshot.revision,
        start,
        end,
        scope
    ]);
    let key = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&identity).unwrap_or_default())
    );
    replay_dir
        .join(".spatial-reconstruction")
        .join(format!("{key}.json"))
}

fn read_spatial_cache(path: &Path, frames: &mut [Value], revision: &str) -> Option<Value> {
    let value = storage::read_json(path).ok()??;
    let summary = value.get("summary")?;
    let payload = value["rows_json"].as_str()?;
    if value["rows_sha256"] != format!("{:x}", Sha256::digest(payload.as_bytes()))
        || value["key"].as_str()? != path.file_stem()?.to_str()?
    {
        return None;
    }
    let rows: Vec<Value> = serde_json::from_str(payload).ok()?;
    if summary["calibration_revision"] != revision
        || summary["version"] != SPATIAL_CACHE_VERSION
        || summary["state"] != "complete"
        || rows.len() != frames.len()
        || rows.iter().zip(frames.iter()).any(|(a, b)| {
            a["frame"] != b["frame"]
                || a.get("spatial").is_none()
                || (b["in_rally"] == true && a["spatial"].is_null())
        })
    {
        return None;
    }
    for (row, saved) in frames.iter_mut().zip(rows) {
        row["spatial"] = if row["in_rally"] == true {
            saved["spatial"].clone()
        } else {
            Value::Null
        };
    }
    let mut summary = summary.clone();
    summary["estimated_ball_frames"] = json!(frames
        .iter()
        .filter(|row| row["spatial"]["ball_xyz_m"].is_array())
        .count());
    summary["interpolated_ball_frames"] = json!(frames
        .iter()
        .filter(|row| row["spatial"]["ball_interpolated"] == true)
        .count());
    summary["player_frames"] = json!(frames
        .iter()
        .filter(|row| row["spatial"]["players"]
            .as_array()
            .is_some_and(|p| !p.is_empty()))
        .count());
    summarize_spatial_contacts(&mut summary, frames);
    Some(summary)
}

fn write_spatial_cache(path: &Path, frames: &[Value], summary: &Value) -> Result<(), String> {
    let rows: Vec<_> = frames
        .iter()
        .map(|row| json!({"frame":row["frame"],"spatial":row["spatial"]}))
        .collect();
    let payload = serde_json::to_string(&rows).map_err(|e| e.to_string())?;
    let key = path
        .file_stem()
        .and_then(|v| v.to_str())
        .ok_or("Invalid spatial cache key")?;
    storage::write_json_atomic(
        path,
        &json!({"summary":summary,"key":key,"rows_json":payload,"rows_sha256":format!("{:x}",Sha256::digest(payload.as_bytes()))}),
    )
    .map_err(|e| e.1 .0.to_string())
}

pub(crate) fn spatial_calibration_summary(snapshot: &crate::video_edits::SpatialSnapshot) -> Value {
    json!({"stage":"Spatial Reconstruction","state":"complete","calibration_revision":snapshot.revision,
        "coordinates_state":"waiting","vertical_calibrated":snapshot.transform.spatial_projection().is_some(),
        "net_height_m":snapshot.net_height_m,"authoritative":false})
}

pub(crate) fn populate_spatial_model(
    state: &AppState,
    source: (&str, &str, &str),
    primary: (&cpu_touches::PrimaryRallyScope, &Value),
    snapshot: &crate::video_edits::SpatialSnapshot,
    cancel: &std::sync::atomic::AtomicBool,
    report: impl FnMut(usize, usize) -> Result<(), String>,
) -> Result<Value, String> {
    let (project_id, video, replay_id) = source;
    let (primary, mask) = primary;
    let mut summary = spatial_calibration_summary(snapshot);
    if !volley_core::contracts::job_id(replay_id)
        || !volley_core::contracts::job_id(&primary.ball_job_id)
    {
        return Err("Invalid spatial source ID".into());
    }
    let project_root = projects::project_root(state).join(project_id);
    let replay_dir = project_root.join("native_cpu_replays").join(replay_id);
    safe_folder(&replay_dir)?;
    let manifest: Value = serde_json::from_slice(
        &fs::read(safe_file(&replay_dir, "manifest.json", MAX_MANIFEST_BYTES)?)
            .map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let frames = manifest["frames"]
        .as_u64()
        .ok_or("Missing spatial replay frames")?;
    let replay_sha = manifest["sha256"]
        .as_str()
        .filter(|sha| volley_core::contracts::sha256(sha))
        .ok_or("Missing spatial replay SHA")?;
    if manifest["schema"] != "volley-native-cpu-tracking/1"
        || manifest["state"] != "provisional_tracklets_rebuilt"
        || manifest["project_id"] != project_id
        || manifest["video"] != video
        || manifest["replay_id"] != replay_id
        || manifest["fps"] != 30
        || manifest["file"] != "tracked_frames.jsonl"
        || manifest["player_frame_scope_sha256"] != primary.sha256
        || manifest["player_frame_scope_ball_job_id"] != primary.ball_job_id
    {
        return Err("Spatial replay does not match primary evidence".into());
    }
    let intervals =
        cpu_touches::align_primary_intervals(&primary.intervals, primary.source_frames, frames)?;
    let Some(ball_sha) = mask["ball_stabilizer"]["trajectory_sha256"]
        .as_str()
        .filter(|sha| volley_core::contracts::sha256(sha))
    else {
        summary["coordinates_state"] = json!("legacy_preview");
        return Ok(summary);
    };
    let ball_dir = project_root
        .join("native_gpu_runs")
        .join(&primary.ball_job_id);
    let ball_path = safe_file(&ball_dir, "trajectory.jsonl", MAX_REPLAY_BYTES)?;
    let replay = safe_file(&replay_dir, "tracked_frames.jsonl", MAX_REPLAY_BYTES)?;
    summary = populate_spatial_windows(
        (&replay, replay_sha, frames),
        (&ball_path, ball_sha, primary.source_frames),
        intervals,
        snapshot,
        cancel,
        report,
    )?;
    if crate::video_edits::spatial_snapshot(state, project_id, video)
        .ok()
        .flatten()
        .is_none_or(|current| current.revision != snapshot.revision)
    {
        summary["state"] = json!("calibration_changed");
    }
    Ok(summary)
}

fn populate_spatial_windows(
    replay: (&Path, &str, u64),
    canonical_source: (&Path, &str, u64),
    intervals: Vec<(u64, u64)>,
    snapshot: &crate::video_edits::SpatialSnapshot,
    cancel: &std::sync::atomic::AtomicBool,
    mut report: impl FnMut(usize, usize) -> Result<(), String>,
) -> Result<Value, String> {
    use std::sync::atomic::Ordering;
    let (replay, replay_sha, frames) = replay;
    let (ball_path, ball_sha, source_frames) = canonical_source;
    let replay_dir = replay.parent().ok_or("Missing spatial replay directory")?;
    index_for(replay, replay_sha, frames)?;
    let mut summary = spatial_calibration_summary(snapshot);
    let scope = native_rally_evidence::RallyWindows {
        intervals,
        contexts: Default::default(),
    };
    let starts: std::collections::BTreeSet<_> = scope
        .intervals
        .iter()
        .flat_map(|&(a, b)| (a / 90..=b / 90).map(|i| (i * 90).saturating_sub(60)))
        .collect();
    let mut reused = 0;
    let mut estimated = 0_u64;
    let mut player_frames = 0_u64;
    report(0, starts.len())?;
    for (i, &start) in starts.iter().enumerate() {
        if cancel.load(Ordering::Acquire) {
            return Err("cancelled".into());
        }
        let end = (start + MAX_WINDOW).min(frames);
        let bounds = spatial_context_bounds(&scope, start, end, frames);
        let canonical = canonical_ball_window(
            ball_path,
            ball_sha,
            source_frames,
            bounds.0.saturating_sub(SPATIAL_FLIGHT_CONTEXT),
            bounds.1.saturating_add(SPATIAL_FLIGHT_CONTEXT).min(frames),
        )?;
        let path = spatial_cache_path(
            replay_dir,
            replay_sha,
            &canonical,
            snapshot,
            start,
            end,
            (&scope.intervals, None),
        );
        let mut rows: Vec<_> = (start..end)
            .map(|frame| json!({"frame":frame,"in_rally":scope.contains(frame)}))
            .collect();
        let stats = if let Some(stats) = read_spatial_cache(&path, &mut rows, &snapshot.revision) {
            reused += 1;
            stats
        } else {
            let mut context = spatial_context_rows((replay, replay_sha, frames), &scope, bounds)?;
            let summary =
                spatial_window(&mut context, &canonical, snapshot, &scope.intervals, None);
            let stats = spatial_clip(&context, &mut rows, summary);
            write_spatial_cache(&path, &rows, &stats)?;
            stats
        };
        estimated += stats["estimated_ball_frames"].as_u64().unwrap_or(0);
        player_frames += stats["player_frames"].as_u64().unwrap_or(0);
        if (i + 1) % 10 == 0 || i + 1 == starts.len() {
            report(i + 1, starts.len())?;
        }
    }
    summary["coordinates_state"] = json!("ready");
    summary["windows"] = json!(starts.len());
    summary["cached_windows"] = json!(reused);
    summary["estimated_ball_window_frames"] = json!(estimated);
    summary["player_window_frames"] = json!(player_frames);
    Ok(summary)
}

pub async fn get(
    State(state): State<Arc<AppState>>,
    Query(query): Query<OverlayQuery>,
) -> ApiResult<Value> {
    // inspect_project runs ffprobe and SHA verification; this handler is
    // polled continuously during playback, so keep it off the tokio workers.
    let inspect_state = state.clone();
    let project_id = query.project_id.clone();
    let run_id = query.rally_run_id.clone();
    let run = tokio::task::spawn_blocking(move || {
        native_rally_evidence::inspect_project(&inspect_state, &project_id, &run_id)
    })
    .await
    .map_err(|e| storage::internal(format!("Overlay inspect task: {e}")))??;
    if query.count == 0 || query.count > MAX_WINDOW || query.start_frame >= run.frames {
        return Err(storage::bad_request("Overlay frame window is out of range"));
    }
    let thresholds = (
        query.ball_confidence.unwrap_or(50),
        query.player_confidence.unwrap_or(50),
        query.touch_confidence.unwrap_or(50),
    );
    if thresholds.0 > 100 || thresholds.1 > 100 || thresholds.2 > 100 {
        return Err(storage::bad_request("Confidence must be between 0 and 100"));
    }
    let raw_thresholds = query.raw.unwrap_or(false).then_some(thresholds);
    let end = query
        .start_frame
        .saturating_add(query.count)
        .min(run.frames);
    let replay_dir = projects::project_root(&state)
        .join(&query.project_id)
        .join("native_cpu_replays")
        .join(&run.replay_id);
    safe_folder(&replay_dir).map_err(storage::bad_request)?;
    let manifest: Value = serde_json::from_slice(
        &fs::read(
            safe_file(&replay_dir, "manifest.json", MAX_MANIFEST_BYTES)
                .map_err(storage::bad_request)?,
        )
        .map_err(|e| storage::bad_request(format!("Read replay manifest: {e}")))?,
    )
    .map_err(|e| storage::bad_request(format!("Invalid replay manifest: {e}")))?;
    if manifest["schema"] != "volley-native-cpu-tracking/1"
        || manifest["state"] != "provisional_tracklets_rebuilt"
        || manifest["project_id"] != query.project_id
        || manifest["video"] != run.video
        || manifest["replay_id"] != run.replay_id
        || manifest["file"] != "tracked_frames.jsonl"
        || manifest["fps"] != 30
        || manifest["frames"].as_u64() != Some(run.frames)
        || manifest["sha256"].as_str() != Some(run.replay_sha.as_str())
        || manifest["track_ids_provisional"] != true
        || manifest["athlete_identities_confirmed"] != false
        || manifest["touches_confirmed"] != false
        || manifest["cpu_processing_complete"] != false
    {
        return Err(storage::bad_request(
            "Overlay replay does not match postprocessing",
        ));
    }
    let replay_path = safe_file(&replay_dir, "tracked_frames.jsonl", MAX_REPLAY_BYTES)
        .map_err(storage::bad_request)?;
    let touch_dir = projects::project_root(&state)
        .join(&query.project_id)
        .join("native_cpu_touch_runs")
        .join(&run.touch_id);
    safe_folder(&touch_dir).map_err(storage::bad_request)?;
    let touch_manifest: Value = serde_json::from_slice(
        &fs::read(
            safe_file(&touch_dir, "manifest.json", MAX_MANIFEST_BYTES)
                .map_err(storage::bad_request)?,
        )
        .map_err(|e| storage::bad_request(format!("Read touch source: {e}")))?,
    )
    .map_err(|e| storage::bad_request(format!("Invalid touch source: {e}")))?;
    let canonical_source = if touch_manifest.get("ball_stabilizer").is_some() {
        Some(
            cpu_touches::verified_ball_trajectory(
                &projects::project_root(&state).join(&query.project_id),
                &touch_manifest["ball_stabilizer"],
                &query.project_id,
                &run.video,
                &run.replay_id,
                &run.replay_sha,
                run.frames,
            )
            .map_err(storage::bad_request)?,
        )
    } else {
        None
    };
    let replay_sha = run.replay_sha.clone();
    let total = run.frames;
    let start = query.start_frame;
    let preview_run = run.clone();
    let include_pose = query.pose.unwrap_or(false);
    let include_teams = query.team_sides.unwrap_or(false);
    let include_spatial = query.spatial.unwrap_or(false);
    let identity_state = state.clone();
    let has_canonical_ball = canonical_source.is_some();
    let (frames, poses_available, ball_policy, spatial) = tokio::task::spawn_blocking(move || {
        let timeline = native_rally_evidence::generate_saved(
            &preview_run,
            native_rally_evidence::Choice::Timeline,
        )?
        .value;
        let rallies = timeline["rallies"]
            .as_array()
            .ok_or("Missing saved rallies")?;
        let intervals = rallies
            .iter()
            .map(|row| {
                Ok((
                    row["start_frame"].as_u64().ok_or("Invalid saved start")?,
                    row["end_frame"].as_u64().ok_or("Invalid saved end")?,
                ))
            })
            .collect::<Result<Vec<_>, String>>()?;
        let windows = native_rally_evidence::RallyWindows {
            intervals,
            contexts: Default::default(),
        };
        let rally_dir = preview_run
            .rally_file
            .parent()
            .ok_or("Missing rally directory")?;
        let saved: Value = serde_json::from_slice(
            &fs::read(safe_file(rally_dir, "manifest.json", MAX_MANIFEST_BYTES)?)
                .map_err(|e| e.to_string())?,
        )
        .map_err(|_| "Invalid rally ball policy manifest")?;
        let ball_policy = saved["ball_tracking_policy"].as_str().map_or_else(
            || json!(crate::cpu_retrack::ball_track::POLICY),
            |policy| json!(policy),
        );
        let (context_start, context_end) = (start, end);
        let read_start = context_start.saturating_sub(30);
        let read_end = context_end.saturating_add(30).min(total);
        let canonical_rows = if let Some((path, sha)) = &canonical_source {
            Some(canonical_ball_window(
                path, sha, total, read_start, read_end,
            )?)
        } else {
            None
        };
        let mut frames = extract_frames(
            (&replay_path, &replay_sha, total),
            (context_start, context_end),
            &windows,
            (preview_run.width, preview_run.height),
            preview_run.min_ball_score,
            (raw_thresholds, None),
            canonical_rows.as_deref(),
        )?;
        let (owners, _) = native_player_tracks::statistics_owners(
            &identity_state,
            &preview_run.project_id,
            &preview_run.video,
            &preview_run.replay_id,
        )
        .map_err(|_| "Player identity unavailable for overlay")?;
        mark_identity_conflicts(&mut frames, &owners.owners);
        let poses_available = include_pose
            && frames.iter().any(|row| {
                row["players"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|player| player["pose"].is_array())
            });
        if poses_available {
            continuity::append_poses(&mut frames);
        }
        let events = if include_spatial {
            spatial_timeline_events(&timeline, preview_run.width, preview_run.height)
        } else {
            Vec::new()
        };
        let spatial = if include_spatial {
            match crate::video_edits::spatial_snapshot(
                &identity_state,
                &preview_run.project_id,
                &preview_run.video,
            ) {
                Ok(Some(snapshot)) => {
                    let bounds =
                        spatial_context_bounds(&windows, context_start, context_end, total);
                    let spatial_rows = if let Some((path, sha)) = &canonical_source {
                        Some(canonical_ball_window(
                            path,
                            sha,
                            total,
                            bounds.0.saturating_sub(SPATIAL_FLIGHT_CONTEXT),
                            bounds.1.saturating_add(SPATIAL_FLIGHT_CONTEXT).min(total),
                        )?)
                    } else {
                        None
                    };
                    let event_sha = format!(
                        "{:x}",
                        Sha256::digest(serde_json::to_vec(&events).map_err(|e| e.to_string())?)
                    );
                    let cache_path = spatial_rows.as_deref().map(|canonical| {
                        spatial_cache_path(
                            &replay_dir,
                            &replay_sha,
                            canonical,
                            &snapshot,
                            start,
                            end,
                            (&windows.intervals, Some(&event_sha)),
                        )
                    });
                    let cached = cache_path
                        .as_deref()
                        .and_then(|path| read_spatial_cache(path, &mut frames, &snapshot.revision));
                    if let Some(summary) = cached {
                        summary
                    } else {
                        let mut context = spatial_context_rows(
                            (&replay_path, &replay_sha, total),
                            &windows,
                            bounds,
                        )?;
                        let summary = spatial_window(
                            &mut context,
                            spatial_rows.as_deref().unwrap_or_default(),
                            &snapshot,
                            &windows.intervals,
                            Some(&events),
                        );
                        let summary = spatial_clip(&context, &mut frames, summary);
                        if identity_state.writes_enabled {
                            if let Some(path) = cache_path.as_deref() {
                                let _ = write_spatial_cache(path, &frames, &summary);
                            }
                        }
                        summary
                    }
                }
                Ok(None) => json!({"stage":"Spatial Reconstruction","state":"calibration_missing"}),
                Err(_) => json!({"stage":"Spatial Reconstruction","state":"calibration_invalid"}),
            }
        } else {
            Value::Null
        };
        annotate_saved_team_sides(
            &mut frames,
            rallies,
            &windows,
            include_teams,
            include_spatial,
        );
        if include_spatial {
            annotate_spatial_touch_highlights(&mut frames, &events, &windows);
        }
        Ok::<_, String>((frames, poses_available, ball_policy, spatial))
    })
    .await
    .map_err(|e| storage::internal(format!("Overlay task failure: {e}")))?
    .map_err(storage::bad_request)?;
    Ok(Json(json!({
        "schema":"volley-native-preview-overlay/1",
        "continuity_policy":"saved_cpu_replay",
        "ball_policy":ball_policy,
        "ball_trajectory_source":if has_canonical_ball {"ball_stabilizer_file_v1"} else {"unavailable"},
        "expected_balls":1,
        "fps":30,
        "project_id":run.project_id,"video":run.video,
        "rally_run_id":run.run_id,"replay_sha256":run.replay_sha,
        "width":run.width,"height":run.height,
        "start_frame":start,"end_frame":end,
        "frames":frames,
        "spatial_reconstruction":spatial,
        "poses_available":poses_available,
        "touches_verified":false,"athlete_identities_verified":false,
    })))
}

/// Source-verified single frame used by the human training library.
/// Reuses the exact same index and pose provenance as the user preview.
pub(crate) async fn training_frame(
    state: Arc<AppState>,
    project_id: &str,
    rally_run_id: &str,
    frame: u64,
) -> Result<Value, storage::ApiError> {
    let Json(overlay) = get(
        State(state),
        Query(OverlayQuery {
            project_id: project_id.to_owned(),
            rally_run_id: rally_run_id.to_owned(),
            start_frame: frame.saturating_sub(6),
            count: 13,
            raw: None,
            pose: Some(true),
            team_sides: None,
            spatial: None,
            ball_confidence: None,
            player_confidence: None,
            touch_confidence: None,
        }),
    )
    .await?;
    Ok(overlay)
}

/// Independent immutable GPU view: the selected fusion is authoritative, not any CPU replay.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GpuOverlayQuery {
    project_id: String,
    video: String,
    fusion_id: String,
    start_frame: u64,
    count: u64,
    #[serde(default)]
    stabilizer: bool,
    #[serde(default)]
    stabilizer_gap: Option<usize>,
    #[serde(default)]
    stabilizer_max_step: Option<f64>,
}

fn gpu_raw_frame(frame: &Value, expected: u64) -> Result<Value, String> {
    if frame["frame_index"].as_u64() != Some(expected)
        || frame["player_track_ids_confirmed"] != false
        || frame["touches_confirmed"] != false
    {
        return Err("GPU frame index or evidence provenance mismatch".into());
    }
    let first = expected - expected % 9;
    let player_rows = frame["player_candidates"]
        .as_array()
        .ok_or("Missing GPU player candidates")?;
    let ball_rows = frame["ball_candidates"]
        .as_array()
        .ok_or("Missing GPU ball candidates")?;
    if player_rows.len() > 33 || ball_rows.len() > 2 {
        return Err("GPU frame exceeds model output bounds".into());
    }
    let mut players = Vec::new();
    for row in player_rows {
        let candidate: volley_core::fusion::Candidate =
            serde_json::from_value(row.clone()).map_err(|_| "Invalid GPU player candidate")?;
        candidate.validate(first, "players")?;
        if candidate.frame_index != expected || candidate.class_name != "player" {
            return Err("GPU player candidate is out of frame".into());
        }
        players.push(json!({"box":candidate.bbox_xyxy_norm,
            "score":candidate.score,"touch_probability":candidate.touch_probability,
            "query_index":candidate.query_index}));
    }
    let mut balls = Vec::new();
    for row in ball_rows {
        let source = row["source_model"]
            .as_str()
            .ok_or("Missing GPU ball model")?;
        if source != "vballnet" {
            return Err("Unrecognized GPU ball model".into());
        }
        let candidate: volley_core::fusion::Candidate =
            serde_json::from_value(row["detection"].clone())
                .map_err(|_| "Invalid GPU ball candidate")?;
        candidate.validate(first, "ball")?;
        if candidate.frame_index != expected || candidate.class_name != "ball" {
            return Err("GPU ball candidate is out of frame".into());
        }
        let [x1, y1, x2, y2] = candidate.bbox_xyxy_norm;
        balls.push(json!({"source":source,"score":candidate.score,
            "point":[(x1+x2)*0.5,(y1+y2)*0.5]}));
    }
    Ok(json!({"balls":balls,"players":players,"poses":[]}))
}

fn extract_gpu_frames(
    path: &Path,
    sha: &str,
    total: u64,
    start: u64,
    end: u64,
) -> Result<Vec<Value>, String> {
    extract_gpu_frames_with_stabilizer(path, sha, total, start, end, None)
}

fn extract_gpu_frames_with_stabilizer(
    path: &Path,
    sha: &str,
    total: u64,
    start: u64,
    end: u64,
    settings: Option<volley_core::ball_interpolation::BallStabilizerSettings>,
) -> Result<Vec<Value>, String> {
    use crate::pose_inference::interpolation::{interpolate_boxes, FrameBoxes, MAX_GAP_FRAMES};
    use std::collections::VecDeque;
    use volley_core::ball_interpolation::{stabilize_ball_motion, ScoredBallSample};

    let margin = settings.map_or(MAX_GAP_FRAMES, |v| {
        MAX_GAP_FRAMES.max((v.max_gap_frames + 18) as u64)
    });
    let context_start = start.saturating_sub(margin);
    let context_end = end.saturating_add(margin).min(total);
    let index = index_for(path, sha, total)?;
    let anchor = context_start / STRIDE * STRIDE;
    let offset = index.offsets[(context_start / STRIDE) as usize];
    let mut file = File::open(path).map_err(|e| format!("Open GPU frames: {e}"))?;
    file.seek(SeekFrom::Start(offset))
        .map_err(|e| format!("Seek GPU frames: {e}"))?;
    let mut reader = BufReader::new(file);
    let mut output = Vec::with_capacity((end - start) as usize);
    let mut measured = VecDeque::with_capacity((context_end - context_start) as usize);
    let mut ball_samples = Vec::new();
    for i in anchor..context_end {
        let line = bounded_line(&mut reader)?.ok_or("GPU frame evidence truncated")?;
        if i < context_start {
            continue;
        }
        let row: Value =
            serde_json::from_slice(&line).map_err(|_| "Malformed GPU frame evidence")?;
        let raw = gpu_raw_frame(&row, i)?;
        if settings.is_some() {
            for ball in raw["balls"].as_array().ok_or("Invalid GPU ball samples")? {
                let point: [f64; 2] = serde_json::from_value(ball["point"].clone())
                    .map_err(|_| "Invalid raw ball point")?;
                let confidence: f32 = serde_json::from_value(ball["score"].clone())
                    .map_err(|_| "Invalid raw ball confidence")?;
                ball_samples.push(ScoredBallSample {
                    frame: (i - context_start) as usize,
                    point,
                    confidence,
                });
            }
        }
        measured.push_back(FrameBoxes {
            frame: i,
            boxes: crate::pose_inference::boxes(&row),
        });
        if i >= start && i < end {
            output.push(json!({"frame":i,"raw":raw}));
        }
    }
    let stabilized = if let Some(settings) = settings {
        Some(
            stabilize_ball_motion(
                &ball_samples,
                (context_end - context_start) as usize,
                settings,
            )
            .map_err(str::to_owned)?,
        )
    } else {
        None
    };
    for item in &mut output {
        let current = item["frame"].as_u64().ok_or("Invalid raw frame index")?;
        if let Some(stabilized) = &stabilized {
            let index = (current - context_start) as usize;
            item["stabilized_ball"] = json!(stabilized.points[index]);
            item["ball_interpolated"] = json!(stabilized.interpolated[index]);
            item["ball_rejected"] = json!(stabilized.rejected_frames.binary_search(&index).is_ok());
        }
        let original = measured
            .iter()
            .find(|v| v.frame == current)
            .ok_or("Missing raw detector frame")?;
        let predicted = interpolate_boxes(&measured, current, &original.boxes);
        item["raw"]["players_interpolated"] = json!(predicted
            .into_iter()
            .map(|bbox| json!({"box":bbox}))
            .collect::<Vec<_>>());
    }
    Ok(output)
}

/// Resolve the player detector from the original immutable GPU evidence,
/// never from the environment of the currently running Studio.
fn gpu_person_detector(project_root: &Path, fusion: &Value) -> &'static str {
    let Some(source) = fusion["sources"]["person_pose"].as_object() else {
        return "unknown";
    };
    let Some(job_id) = source.get("job_id").and_then(Value::as_str) else {
        return "unknown";
    };
    let Some(sha) = source.get("sha256").and_then(Value::as_str) else {
        return "unknown";
    };
    if !volley_core::contracts::job_id(job_id) || !volley_core::contracts::sha256(sha) {
        return "unknown";
    }
    let runs = project_root.join("native_gpu_runs");
    let Ok(()) = safe_folder(&runs) else {
        return "unknown";
    };
    let folder = runs.join(job_id);
    let Ok(()) = safe_folder(&folder) else {
        return "unknown";
    };
    let Ok(file) = safe_file(&folder, "manifest.json", MAX_MANIFEST_BYTES) else {
        return "unknown";
    };
    let Ok(bytes) = fs::read(file) else {
        return "unknown";
    };
    let Ok(model) = serde_json::from_slice::<Value>(&bytes) else {
        return "unknown";
    };
    if model["schema"] != "volley-native-gpu-model-detections/1"
        || model["status"] != "model_raw_detections_complete"
        || model["model"] != "players"
        || model["job_id"] != job_id
        || model["project_id"] != fusion["project_id"]
        || model["video"] != fusion["video"]
        || model["sha256"] != sha
        || model["source_identity"] != fusion["source_identity"]
    {
        return "unknown";
    }
    let pipeline = model["person_pipeline"].as_str();
    if let Some(detector) =
        pipeline.and_then(volley_inference::person::DetectorVariant::from_pipeline_tag)
    {
        return detector.id();
    }
    match pipeline {
        // Read-only historical evidence remains viewable after retiring
        // its detector; do not label it as a current RF-DETR run.
        Some(pipeline) if pipeline.starts_with("rtmdet_nano_") => "legacy",
        None => "legacy",
        _ => "unknown",
    }
}
type GpuSourceInspection = (PathBuf, String, u64, u32, u32, PathBuf, &'static str, f64);

fn inspect_gpu_source(
    state: &AppState,
    query: &GpuOverlayQuery,
) -> Result<GpuSourceInspection, storage::ApiError> {
    storage::project_id(&query.project_id)?;
    storage::video_name(&query.video)?;
    if !volley_core::contracts::job_id(&query.fusion_id) {
        return Err(storage::bad_request("Invalid GPU fusion ID"));
    }
    let project = projects::existing_project(state, &query.project_id)?;
    if !project["videos"].as_array().is_some_and(|videos| {
        videos
            .iter()
            .any(|v| v.as_str() == Some(query.video.as_str()))
    }) {
        return Err(storage::bad_request("GPU video does not belong to project"));
    }
    let plan = preparation::plan_for_run(
        state,
        &query.project_id,
        &query.video,
        "native_gpu_fusions",
        &query.fusion_id,
    )?;
    let prepared = plan
        .ready_path()
        .ok_or_else(|| storage::bad_request("Prepared GPU video is unavailable"))?;
    let (size, mtime) = inference_stream::source_stamp(prepared).map_err(storage::bad_request)?;
    let dimensions = volley_media::probe(prepared).map_err(storage::bad_request)?;
    let root = projects::project_root(state).join(&query.project_id);
    safe_folder(&root).map_err(storage::bad_request)?;
    let fusion_root = root.join("native_gpu_fusions");
    safe_folder(&fusion_root).map_err(storage::bad_request)?;
    let folder = fusion_root.join(&query.fusion_id);
    safe_folder(&folder).map_err(storage::bad_request)?;
    let manifest: Value = serde_json::from_slice(
        &fs::read(
            safe_file(&folder, "manifest.json", MAX_MANIFEST_BYTES)
                .map_err(storage::bad_request)?,
        )
        .map_err(|e| storage::bad_request(format!("Read GPU fusion: {e}")))?,
    )
    .map_err(|_| storage::bad_request("Invalid GPU fusion manifest"))?;
    if manifest["schema"] != "volley-native-gpu-fusion/1"
        || manifest["state"] != "raw_candidates_fused"
        || manifest["project_id"] != query.project_id
        || manifest["fusion_id"] != query.fusion_id
        || manifest["video"] != query.video
        || manifest["fps"] != 30
        || manifest["file"] != "frames.jsonl"
        || manifest["source_identity"] != json!({"bytes":size,"mtime_ns":mtime})
        || manifest["player_track_ids_confirmed"] != false
        || manifest["touches_confirmed"] != false
        || manifest["cpu_processing_complete"] != false
    {
        return Err(storage::bad_request("GPU source provenance mismatch"));
    }
    let total = manifest["emitted_frames"]
        .as_u64()
        .filter(|n| *n > 0 && *n <= 48 * 3600 * 30 && *n % 9 == 0)
        .ok_or_else(|| storage::bad_request("Invalid GPU fusion frame count"))?;
    if manifest["windows"].as_u64() != Some(total / 9) {
        return Err(storage::bad_request("GPU fusion window count mismatch"));
    }
    let sha = manifest["sha256"]
        .as_str()
        .filter(|s| volley_core::contracts::sha256(s))
        .ok_or_else(|| storage::bad_request("Invalid GPU fusion SHA"))?
        .to_owned();
    let path =
        safe_file(&folder, "frames.jsonl", MAX_REPLAY_BYTES).map_err(storage::bad_request)?;
    let person_detector = gpu_person_detector(&root, &manifest);
    let range: Option<volley_media::raw_decoder::AnalysisRange> =
        serde_json::from_value(manifest["analysis_range"].clone())
            .map_err(|e| storage::bad_request(format!("Invalid GPU interval: {e}")))?;
    if let Some(range) = range {
        range
            .validate(dimensions.duration_sec)
            .map_err(storage::bad_request)?;
    }
    let analysis_offset = crate::native_rally_evidence::preview_ball_offset(
        &root,
        &plan.source,
        &manifest,
        &manifest["sources"]["vballnet"]["job_id"],
        manifest["sources"]["vballnet"].get("sha256"),
        range.map_or(0.0, |r| r.start_sec),
    );
    Ok((
        path,
        sha,
        total,
        dimensions.width,
        dimensions.height,
        root,
        person_detector,
        analysis_offset,
    ))
}

pub async fn gpu(
    State(state): State<Arc<AppState>>,
    Query(query): Query<GpuOverlayQuery>,
) -> ApiResult<Value> {
    if query.count == 0 || query.count > MAX_WINDOW {
        return Err(storage::bad_request("Invalid GPU overlay window"));
    }
    let mut settings = volley_core::ball_interpolation::BallStabilizerSettings::default();
    if query.stabilizer {
        settings.max_gap_frames = query.stabilizer_gap.unwrap_or(settings.max_gap_frames);
        settings.max_step_fraction = query
            .stabilizer_max_step
            .unwrap_or(settings.max_step_fraction);
        settings.validate().map_err(storage::bad_request)?;
    }
    let (path, sha, total, width, height, root, person_detector, analysis_offset) =
        tokio::task::spawn_blocking({
            let state = state.clone();
            let query = GpuOverlayQuery {
                project_id: query.project_id.clone(),
                video: query.video.clone(),
                fusion_id: query.fusion_id.clone(),
                start_frame: query.start_frame,
                count: query.count,
                stabilizer: query.stabilizer,
                stabilizer_gap: query.stabilizer_gap,
                stabilizer_max_step: query.stabilizer_max_step,
            };
            move || inspect_gpu_source(&state, &query)
        })
        .await
        .map_err(|e| storage::internal(format!("GPU source inspect task: {e}")))??;
    if query.start_frame >= total {
        return Err(storage::bad_request("GPU overlay frame is beyond source"));
    }
    let start = query.start_frame;
    let end = start.saturating_add(query.count).min(total);
    let fusion = query.fusion_id.clone();
    let response_sha = sha.clone();
    let stabilize = query.stabilizer;
    let (frames, pose_run_id) = tokio::task::spawn_blocking(move || {
        let mut frames = if stabilize {
            extract_gpu_frames_with_stabilizer(&path, &sha, total, start, end, Some(settings))?
        } else {
            extract_gpu_frames(&path, &sha, total, start, end)?
        };
        let pose_run_id =
            native_preview_pose::raw_window(&root, &fusion, total, start, end, &mut frames)?;
        Ok::<_, String>((frames, pose_run_id))
    })
    .await
    .map_err(|e| storage::internal(format!("GPU overlay task: {e}")))?
    .map_err(storage::bad_request)?;
    let stabilizer_stats = if query.stabilizer {
        json!({
            "version":volley_core::ball_interpolation::BALL_STABILIZER_ALGORITHM_VERSION,
            "settings":settings,
            "raw":frames.iter().map(|row| row["raw"]["balls"].as_array().map_or(0, Vec::len)).sum::<usize>(),
            "accepted":frames.iter().filter(|row| row["stabilized_ball"].is_array() && row["ball_interpolated"] == false).count(),
            "rejected":frames.iter().filter(|row| row["ball_rejected"] == true).count(),
            "interpolated":frames.iter().filter(|row| row["ball_interpolated"] == true).count()
        })
    } else {
        Value::Null
    };
    Ok(Json(json!({"schema":"volley-native-gpu-overlay/1",
        "ball_stabilizer":stabilizer_stats,
        "project_id":query.project_id,"video":query.video,"fusion_id":query.fusion_id,
        "source_fusion_sha256":response_sha,"fps":30,
        "width":width,"height":height,"total_frames":total,"person_detector":person_detector,
        "analysis_offset_sec":analysis_offset,
        "start_frame":start,"end_frame":end,"frames":frames,
        "poses_available":pose_run_id.is_some(),"pose_run_id":pose_run_id,
        "touches_verified":false,"athlete_identities_verified":false})))
}

#[cfg(test)]
mod tests {

    #[test]
    fn spatial_touch_highlight_is_bounded_and_attributed_across_windows() {
        let windows = native_rally_evidence::RallyWindows {
            intervals: vec![(10, 25), (26, 40)],
            contexts: Default::default(),
        };
        let player = |frame, track_id, serve| SpatialEvent {
            frame,
            image: None,
            kind: SpatialEventKind::Player {
                track_id,
                landmark: None,
                serve,
            },
        };
        let events = vec![
            player(14, 1, true),
            player(20, 2, false),
            SpatialEvent {
                frame: 25,
                image: None,
                kind: SpatialEventKind::Floor,
            },
            SpatialEvent {
                frame: 30,
                image: None,
                kind: SpatialEventKind::Net,
            },
            player(36, 1, false),
        ];
        let frames: Vec<_> = (10..=40)
            .map(|frame| {
                json!({
                    "frame":frame,"players":[],
                    "spatial":{"players":[{"id":1,"team_side":"near"},{"id":2,"team_side":"far"}]}
                })
            })
            .collect();
        let mut annotated = frames.clone();
        annotate_spatial_touch_highlights(&mut annotated, &events, &windows);
        let highlights = |row: &Value| -> Vec<u64> {
            row["spatial"]["players"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|p| p["touch_highlight"] == true)
                .filter_map(|p| p["id"].as_u64())
                .collect()
        };
        for row in &annotated {
            let frame = row["frame"].as_u64().unwrap();
            let expected = match frame {
                10..=17 | 32..=40 => vec![1],
                18..=24 => vec![2],
                _ => vec![],
            };
            assert_eq!(highlights(row), expected, "frame {frame}");
            assert_eq!(row["spatial"]["players"][0]["team_side"], "near");
            assert_eq!(row["spatial"]["players"][1]["team_side"], "far");
        }
        let mut clipped = frames[6..10].to_vec();
        annotate_spatial_touch_highlights(&mut clipped, &events, &windows);
        assert_eq!(clipped, annotated[6..10]);
        let mut boundary = vec![frames[15].clone(), frames[16].clone()];
        annotate_spatial_touch_highlights(&mut boundary, &[player(25, 2, false)], &windows);
        assert_eq!(highlights(&boundary[0]), vec![2]);
        assert!(highlights(&boundary[1]).is_empty());
    }

    #[test]
    fn spatial_team_sides_follow_saved_rally_membership_even_without_camera_detection() {
        let rallies = vec![
            json!({"metadata":{"team_1":[1,3],"team_2":[2,3]}}),
            json!({"metadata":{"team_1":[2],"team_2":[1]}}),
        ];
        let windows = native_rally_evidence::RallyWindows {
            intervals: vec![(10, 12), (20, 22)],
            contexts: Default::default(),
        };
        let players = |x: f64| {
            json!({"players":[
                {"id":1,"floor_xy_m":[x,0.0]},
                {"id":2,"floor_xy_m":[-x,0.0]},
                {"id":3,"floor_xy_m":[x,0.0]},
                {"id":4,"floor_xy_m":[-x,0.0]}
            ]})
        };
        let mut frames = vec![
            json!({"frame":10,"players":[{"id":1},{"id":2}],"spatial":players(-1.0)}),
            json!({"frame":11,"players":[],"spatial":players(1.0)}),
            json!({"frame":20,"players":[{"id":1},{"id":2}],"spatial":players(-1.0)}),
        ];
        let mut spatial_only = frames.clone();
        annotate_saved_team_sides(&mut frames, &rallies, &windows, true, true);
        annotate_saved_team_sides(&mut spatial_only, &rallies, &windows, false, true);
        for row in &frames[..2] {
            assert_eq!(row["spatial"]["players"][0]["team_side"], "near");
            assert_eq!(row["spatial"]["players"][1]["team_side"], "far");
            assert!(row["spatial"]["players"][2]["team_side"].is_null());
            assert!(row["spatial"]["players"][3]["team_side"].is_null());
        }
        assert_eq!(frames[0]["players"][0]["team_side"], "near");
        assert_eq!(frames[2]["players"][0]["team_side"], "far");
        assert_eq!(frames[2]["spatial"]["players"][0]["team_side"], "far");
        assert_eq!(frames[2]["spatial"]["players"][1]["team_side"], "near");
        assert!(spatial_only[0]["players"][0].get("team_side").is_none());
        for (a, b) in frames.iter().zip(&spatial_only) {
            assert_eq!(a["spatial"], b["spatial"]);
        }
    }

    #[test]
    fn spatial_players_smooth_jitter_and_bridge_short_pose_gaps_without_moving_contacts() {
        let project = |[x, y, z]: [f64; 3]| {
            let c = 0.84_f64.sqrt();
            let depth = 22.0 + c * x - 0.4 * z;
            [
                0.5 + 1.2 * y / (depth * (16.0 / 9.0)),
                0.5 + 1.2 * (-0.4 * x - c * z) / depth,
            ]
        };
        let snapshot = crate::video_edits::SpatialSnapshot {
            transform: volley_core::court_geometry::CourtTransform::new(
                [
                    [-9., -4.5, 0.],
                    [9., -4.5, 0.],
                    [9., 4.5, 0.],
                    [-9., 4.5, 0.],
                ]
                .map(project),
            )
            .unwrap()
            .with_camera_dimensions([1920, 1080]),
            revision: "motion".into(),
            net_height_m: Some(2.43),
            net_marked: true,
        };
        let mut frames:Vec<_>=(0..41_u64).map(|i|{
            let x=-3.0+0.04*i as f64;
            let jitter=if i==20{1.4}else if i==10{0.0}else if i%2==0{0.15}else{-0.15};
            let floor=project([x+jitter,0.,0.]);
            let mut joints=[[0.,0.,0.];17];
            for (j,y,z) in [(0,0.,1.7),(5,-0.2,1.4),(6,0.2,1.4),(7,-0.3,1.55),(9,-0.4,1.75),(11,-0.15,0.9),(12,0.15,0.9),(15,-0.15,0.05),(16,0.15,0.05)]{
                let [u,v]=project([x+jitter,y,z+if j==9{jitter.clamp(-0.15,0.15)}else{0.0}]);
                joints[j]=[u,v,0.95];
            }
            let mut player=json!({"id":42,"box":[floor[0]-0.03,floor[1]-0.12,floor[0]+0.03,floor[1]],"interpolated":false});
            if !(14..=16).contains(&i){player["pose"]=json!(joints);}
            json!({"frame":i,"in_rally":true,"players":[player]})
        }).collect();
        let original = frames.clone();
        let events = vec![SpatialEvent {
            frame: 10,
            image: Some(project([-2.6, 0., 1.5])),
            kind: SpatialEventKind::Player {
                track_id: 42,
                landmark: None,
                serve: false,
            },
        }];
        spatial_window(&mut frames, &[], &snapshot, &[(0, 40)], Some(&events));
        let positions: Vec<[f64; 2]> = frames
            .iter()
            .map(|r| {
                serde_json::from_value(r["spatial"]["players"][0]["floor_xy_m"].clone()).unwrap()
            })
            .collect();
        assert!(
            (positions[10][0] + 2.6).abs() < 1e-8,
            "contact anchor moved"
        );
        assert!(
            positions
                .windows(2)
                .all(|p| (p[1][0] - p[0][0]).hypot(p[1][1] - p[0][1]) <= 8.0 / 30.0 + 1e-8),
            "unphysical jump"
        );
        assert!(
            (positions[20][0] + 2.2).abs() < 0.12,
            "outlier not corrected"
        );
        let wrists: Vec<f64> = frames
            .iter()
            .map(|r| {
                r["spatial"]["players"][0]["body_joints_xyz_m"][9][2]
                    .as_f64()
                    .unwrap()
            })
            .collect();
        assert!(
            wrists.windows(2).all(|z| (z[1] - z[0]).abs() < 0.12),
            "wrist jitter"
        );
        assert_eq!(
            frames[15]["spatial"]["players"][0]["body_pose_source"],
            "rtmpose_interpolated_plane_estimate"
        );
        for (row, before) in frames.iter_mut().zip(original) {
            row.as_object_mut().unwrap().remove("spatial");
            assert_eq!(*row, before);
        }
    }

    #[test]
    fn spatial_player_body_uses_pose_and_keeps_floor_anchor() {
        let project = |[x, y, z]: [f64; 3]| {
            let c = 0.84_f64.sqrt();
            let depth = 22.0 + c * x - 0.4 * z;
            [
                0.5 + 1.2 * y / (depth * (16.0 / 9.0)),
                0.5 + 1.2 * (-0.4 * x - c * z) / depth,
            ]
        };
        let court = volley_core::court_geometry::CourtTransform::new(
            [
                [-9., -4.5, 0.],
                [9., -4.5, 0.],
                [9., 4.5, 0.],
                [-9., 4.5, 0.],
            ]
            .map(project),
        )
        .unwrap()
        .with_camera_dimensions([1920, 1080]);
        let floor = [2., -1.];
        let f = project([floor[0], floor[1], 0.]);
        let mut joints = [[0., 0., 0.]; 17];
        for (i, p) in [
            (0, [2., -1., 1.7]),
            (5, [2., -1.2, 1.4]),
            (6, [2., -0.8, 1.4]),
            (7, [2., -1.35, 1.8]),
            (9, [2., -1.4, 2.2]),
            (11, [2., -1.15, 0.9]),
            (12, [2., -0.85, 0.9]),
            (15, [2., -1.15, 0.05]),
            (16, [2., -0.85, 0.05]),
        ] {
            let [x, y] = project(p);
            joints[i] = [x, y, 0.95];
        }
        let frames = vec![
            json!({"players":[{"id":42,"box":[f[0]-0.03,f[1]-0.12,f[0]+0.03,f[1]],"pose":joints,"pose_interpolated":false}]}),
            json!({"players":[]}),
        ];
        let result = spatial_player_tracks(&frames, &court);
        let observed = &result[0][0];
        let wrist: [f64; 3] =
            serde_json::from_value(observed["body_joints_xyz_m"][9].clone()).unwrap();
        assert!((wrist[2] - 2.2).abs() < 0.05);
        assert!(observed["body_joints_xyz_m"][10].is_null());
        assert_eq!(observed["body_pose_source"], "rtmpose_plane_estimate");
        let p: [f64; 2] = serde_json::from_value(observed["floor_xy_m"].clone()).unwrap();
        assert!((p[0] - floor[0]).abs() < 1e-8 && (p[1] - floor[1]).abs() < 1e-8);
        assert_eq!(result[1][0]["body_pose_source"], "schematic");
        assert!(result[1][0]["body_joints_xyz_m"].is_null());
    }

    #[test]
    fn spatial_hidden_server_reconstructs_only_missing_prefix_from_service_origin() {
        let project = |[x, y, z]: [f64; 3]| {
            let c = 0.84_f64.sqrt();
            let depth = 22.0 + c * x - 0.4 * z;
            [
                0.5 + 1.2 * y / (depth * (16.0 / 9.0)),
                0.5 + 1.2 * (-0.4 * x - c * z) / depth,
            ]
        };
        let snapshot = crate::video_edits::SpatialSnapshot {
            transform: volley_core::court_geometry::CourtTransform::new(
                [
                    [-9., -4.5, 0.],
                    [9., -4.5, 0.],
                    [9., 4.5, 0.],
                    [-9., 4.5, 0.],
                ]
                .map(project),
            )
            .unwrap()
            .with_camera_dimensions([1920, 1080]),
            revision: "hidden-serve".into(),
            net_height_m: Some(2.43),
            net_marked: true,
        };
        let strike = [10., -3., 1.1];
        let receive = [-6., -1., 1.5];
        let launch = 110_u64;
        let observed = 160;
        let end = 170_u64;
        let canonical: Vec<_> = (100..=end)
            .map(|frame| {
                let u = frame.saturating_sub(launch) as f64 / 60.0;
                let position = [
                    strike[0] + u * (receive[0] - strike[0]),
                    strike[1] + u * (receive[1] - strike[1]),
                    strike[2] + u * (receive[2] - strike[2]) + 4.905 * 4.0 * u * (1.0 - u),
                ];
                cpu_touches::CanonicalBallFrame {
                    frame,
                    ball: Some(project(position)),
                    interpolated: false,
                    rejected: false,
                }
            })
            .collect();
        let player = |id, p: [f64; 2]| {
            let [x, y] = project([p[0], p[1], 0.0]);
            json!({"id":id,"box":[x-0.01,y-0.04,x+0.01,y],"interpolated":false})
        };
        let original:Vec<_>=(100..=end).map(|frame|{
            let mut players=vec![player(21,[receive[0],receive[1]])];
            if frame>=observed {players.push(player(18,[5.0,-2.0]));}
            json!({"frame":frame,"in_rally":true,"ball":canonical[(frame-100) as usize].ball,"players":players})
        }).collect();
        let events = vec![
            SpatialEvent {
                frame: launch,
                image: Some(project(strike)),
                kind: SpatialEventKind::Player {
                    track_id: 18,
                    landmark: None,
                    serve: true,
                },
            },
            SpatialEvent {
                frame: end,
                image: Some(project(receive)),
                kind: SpatialEventKind::Player {
                    track_id: 21,
                    landmark: None,
                    serve: false,
                },
            },
        ];
        let mut rows = original.clone();
        let summary = spatial_window(
            &mut rows,
            &canonical,
            &snapshot,
            &[(100, end)],
            Some(&events),
        );
        assert_eq!(summary["contact_constraints_matched"], 2);
        let at = &rows[(launch - 100) as usize]["spatial"];
        let ball: [f64; 3] = serde_json::from_value(at["ball_xyz_m"].clone()).unwrap();
        assert!(ball[0] >= 9.0 && ball[1] < -2.0);
        let server = at["players"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == 18)
            .unwrap();
        assert_eq!(server["position_method"], "serve_origin_estimate");
        assert_eq!(server["interpolated"], true);
        let at_observed = &rows[(observed - 100) as usize]["spatial"]["players"];
        let actual = at_observed
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == 18)
            .unwrap();
        assert_eq!(actual["position_method"], "bbox_foot_projection");
        assert_eq!(actual["interpolated"], false);
        let floor: [f64; 2] = serde_json::from_value(actual["floor_xy_m"].clone()).unwrap();
        assert!((floor[0] - 5.0).abs() < 1e-8 && (floor[1] + 2.0).abs() < 1e-8);
        for (row, before) in rows.iter_mut().zip(original) {
            row.as_object_mut().unwrap().remove("spatial");
            assert_eq!(*row, before);
        }
    }

    #[test]
    fn spatial_saved_contacts_are_bound_to_the_rally_track_and_cache_scope() {
        let project = |[x, y, z]: [f64; 3]| {
            let c = 0.84_f64.sqrt();
            let depth = 22.0 + c * x - 0.4 * z;
            [
                0.5 + 1.2 * y / (depth * (16.0 / 9.0)),
                0.5 + 1.2 * (-0.4 * x - c * z) / depth,
            ]
        };
        let snapshot = crate::video_edits::SpatialSnapshot {
            transform: volley_core::court_geometry::CourtTransform::new(
                [
                    [-9.0, -4.5, 0.0],
                    [9.0, -4.5, 0.0],
                    [9.0, 4.5, 0.0],
                    [-9.0, 4.5, 0.0],
                ]
                .map(project),
            )
            .unwrap()
            .with_camera_dimensions([1920, 1080]),
            revision: "contacts".into(),
            net_height_m: Some(2.43),
            net_marked: true,
        };
        let contact_a = [-3.0, 0.0, 1.5];
        let contact_b = [2.0, 1.0, 1.8];
        let pixel = |p| {
            let [x, y] = project(p);
            [x * 1920.0, y * 1080.0]
        };
        let timeline = json!({
            "touch_annotations":[
                {"frame_index":100,"kind":"serve","touch_attributed":true,"provisional_track_id":10,"ball_position_px":pixel(contact_a)},
                {"frame_index":115,"kind":"unknown_touch","touch_attributed":false,"provisional_track_id":11,"ball_position_px":[10.0,20.0]},
                {"frame_index":130,"kind":"dig","touch_attributed":true,"provisional_track_id":11,"contact_verified":true,"ball_position_px":pixel(contact_b),"contact_landmark":{"point_px":pixel(contact_b)}}
            ],
            "serve_proposals":[{"trajectory_start_frame":101,"provisional_track_id":10}],
            "surface_contact_candidates":[]
        });
        let events = spatial_timeline_events(&timeline, 1920, 1080);
        assert_eq!(
            events.iter().map(|e| e.frame).collect::<Vec<_>>(),
            vec![100, 130]
        );
        let canonical: Vec<_> = (100..=130)
            .map(|frame| {
                let u = (frame - 100) as f64 / 30.0;
                let position = [
                    contact_a[0] + u * (contact_b[0] - contact_a[0]),
                    contact_a[1] + u * (contact_b[1] - contact_a[1]),
                    contact_a[2] + u * (contact_b[2] - contact_a[2]) + 4.905 * u * (1.0 - u),
                ];
                cpu_touches::CanonicalBallFrame {
                    frame,
                    ball: Some(project(position)),
                    interpolated: false,
                    rejected: false,
                }
            })
            .collect();
        let player = |id, p: [f64; 3]| {
            let [x, y] = project([p[0], p[1], 0.0]);
            json!({"id":id,"box":[x-0.02,y-0.08,x+0.02,y],"interpolated":false})
        };
        let original: Vec<_> = (100..=130)
            .map(|frame| {
                json!({
                    "frame":frame,"in_rally":true,"ball":canonical[(frame-100) as usize].ball,
                    "players":[player(10,contact_a),player(11,contact_b)]
                })
            })
            .collect();
        let mut rows = original.clone();
        let summary = spatial_window(
            &mut rows,
            &canonical,
            &snapshot,
            &[(100, 130)],
            Some(&events),
        );
        assert_eq!(summary["contact_constraints_total"], 2);
        assert_eq!(summary["contact_constraints_matched"], 2);
        assert_eq!(summary["contact_fit_context_unsupported_segments"], 0);
        assert_eq!(rows[0]["spatial"]["contacts"][0]["track_id"], 10);
        assert_eq!(rows[30]["spatial"]["contacts"][0]["track_id"], 11);
        assert!(rows[15]["spatial"]["contacts"]
            .as_array()
            .unwrap()
            .is_empty());
        assert!(rows[1..]
            .iter()
            .all(|r| r["spatial"]["ball_link_previous"] == true));
        for (row, before) in rows.iter_mut().zip(original) {
            row.as_object_mut().unwrap().remove("spatial");
            assert_eq!(*row, before);
        }
        let root = std::env::temp_dir();
        assert_ne!(
            spatial_cache_path(
                &root,
                "fixture",
                &canonical,
                &snapshot,
                100,
                131,
                (&[(100, 130)], None)
            ),
            spatial_cache_path(
                &root,
                "fixture",
                &canonical,
                &snapshot,
                100,
                131,
                (&[(100, 130)], Some("touch-sha"))
            )
        );
    }

    #[test]
    fn spatial_preview_fills_rally_edges_and_player_gaps_without_rewriting_camera() {
        let project = |[x, y, z]: [f64; 3]| {
            let c = 0.84_f64.sqrt();
            let depth = 22.0 + c * x - 0.4 * z;
            [
                0.5 + 1.2 * y / (depth * (16.0 / 9.0)),
                0.5 + 1.2 * (-0.4 * x - c * z) / depth,
            ]
        };
        let snapshot = crate::video_edits::SpatialSnapshot {
            transform: volley_core::court_geometry::CourtTransform::new(
                [
                    [-9.0, -4.5, 0.0],
                    [9.0, -4.5, 0.0],
                    [9.0, 4.5, 0.0],
                    [-9.0, 4.5, 0.0],
                ]
                .map(project),
            )
            .unwrap()
            .with_camera_dimensions([1920, 1080]),
            revision: "continuity".into(),
            net_height_m: None,
            net_marked: false,
        };
        let canonical: Vec<_> = (0..70)
            .map(|frame| {
                let t = (frame as f64 - 35.0) / 30.0;
                cpu_touches::CanonicalBallFrame {
                    frame,
                    ball: (12..=60)
                        .contains(&frame)
                        .then(|| project([1.0 + 2.0 * t, 0.3 + t, 6.0 - 4.905 * t * t])),
                    interpolated: false,
                    rejected: false,
                }
            })
            .collect();
        let original: Vec<_> = (0..70).map(|frame| json!({
            "frame":frame,"in_rally":(1..69).contains(&frame),
            "ball":canonical[frame as usize].ball,
            "players":if frame==20 || frame==45 { vec![json!({"id":53,"box":[0.48,0.3,0.52,0.5],"interpolated":false})] } else {vec![]}
        })).collect();
        let mut frames = original.clone();
        let summary = spatial_window(&mut frames, &canonical, &snapshot, &[(1, 68)], None);
        assert_eq!(summary["estimated_ball_frames"], 68);
        assert_eq!(summary["player_frames"], 68);
        assert!(frames[1..69]
            .iter()
            .all(|r| r["spatial"]["players"][0]["id"] == 53));
        assert_eq!(frames[1]["spatial"]["players"][0]["interpolated"], true);
        assert_eq!(frames[20]["spatial"]["players"][0]["interpolated"], false);
        assert_eq!(
            frames[30]["spatial"]["players"][0]["position_method"],
            "rally_track_interpolation"
        );
        assert_eq!(frames[1]["spatial"]["ball_interpolated"], true);
        assert!(frames[2..69]
            .iter()
            .all(|r| r["spatial"]["ball_link_previous"] == true));
        assert!(frames[0]["spatial"].is_null() && frames[69]["spatial"].is_null());
        for (row, before) in frames.iter_mut().zip(original) {
            row.as_object_mut().unwrap().remove("spatial");
            assert_eq!(*row, before);
        }
    }

    #[test]
    fn spatial_cache_preserves_original_evidence_and_rejects_wrong_revision() {
        let project = |[x, y, z]: [f64; 3]| {
            let c = 0.84_f64.sqrt();
            let depth = 22.0 + c * x - 0.4 * z;
            [
                0.5 + 1.2 * y / (depth * (16.0 / 9.0)),
                0.5 + 1.2 * (-0.4 * x - c * z) / depth,
            ]
        };
        let corners = [
            [-9.0, -4.5, 0.0],
            [9.0, -4.5, 0.0],
            [9.0, 4.5, 0.0],
            [-9.0, 4.5, 0.0],
        ]
        .map(project);
        let transform = volley_core::court_geometry::CourtTransform::new(corners)
            .unwrap()
            .with_camera_dimensions([1920, 1080]);
        let snapshot = crate::video_edits::SpatialSnapshot {
            transform,
            revision: "calibration-a".into(),
            net_height_m: None,
            net_marked: false,
        };
        let mut canonical: Vec<_> = (0..=60)
            .map(|frame| {
                let t = (frame as f64 - 30.0) / 30.0;
                cpu_touches::CanonicalBallFrame {
                    frame,
                    ball: Some(project([1.0 + 2.0 * t, 0.3 + t, 6.0 - 4.905 * t * t])),
                    interpolated: false,
                    rejected: false,
                }
            })
            .collect();
        canonical[29].ball = Some([0.1, 0.1]);
        canonical[29].interpolated = true;
        canonical[30].ball = None;
        let original = vec![
            json!({"frame":29,"in_rally":false,"ball":canonical[29].ball,"players":[]}),
            json!({"frame":30,"in_rally":true,"ball":canonical[30].ball,"players":[{"id":42,"box":[0.48,0.3,0.52,0.5],"interpolated":false}],"touch":"unchanged"}),
        ];
        let mut frames = original.clone();
        let summary = spatial_window(&mut frames, &canonical, &snapshot, &[(30, 30)], None);
        assert_eq!(summary["estimated_ball_frames"], 1);
        assert_eq!(summary["interpolated_ball_frames"], 1);
        assert_eq!(
            summary["trajectory_source"],
            "experimental_spatial_ball_stabilizer"
        );
        assert_eq!(frames[1]["ball"], Value::Null);
        assert_eq!(frames[1]["spatial"]["ball_interpolated"], true);
        assert_eq!(summary["net_check"], "unmarked");
        assert_eq!(frames[0]["spatial"], Value::Null);
        assert_eq!(frames[1]["spatial"]["ball_link_previous"], false);
        let z = frames[1]["spatial"]["ball_xyz_m"][2].as_f64().unwrap();
        assert!((z - 6.0).abs() < 1e-6);
        assert_eq!(frames[1]["spatial"]["players"][0]["id"], 42);
        for (frame, before) in frames.iter().zip(&original) {
            let mut copy = frame.clone();
            copy.as_object_mut().unwrap().remove("spatial");
            assert_eq!(&copy, before);
        }
        let root =
            std::env::temp_dir().join(format!("volley-spatial-cache-{}", uuid::Uuid::new_v4()));
        let path = root.join("key.json");
        write_spatial_cache(&path, &frames, &summary).unwrap();
        let mut restored = original.clone();
        assert_eq!(
            read_spatial_cache(&path, &mut restored, "calibration-a"),
            Some(summary)
        );
        assert_eq!(restored[1]["spatial"]["players"][0]["id"], 42);
        assert!((restored[1]["spatial"]["ball_xyz_m"][2].as_f64().unwrap() - z).abs() < 1e-12);
        assert!(read_spatial_cache(&path, &mut original.clone(), "calibration-b").is_none());
        let mut narrower = original.clone();
        narrower[1]["in_rally"] = json!(false);
        let clipped = read_spatial_cache(&path, &mut narrower, "calibration-a").unwrap();
        assert_eq!(clipped["estimated_ball_frames"], 0);
        assert!(narrower[1]["spatial"].is_null());
        let mut wider = original.clone();
        wider[0]["in_rally"] = json!(true);
        assert!(read_spatial_cache(&path, &mut wider, "calibration-a").is_none());
        let mut corrupted = storage::read_json(&path).unwrap().unwrap();
        corrupted["rows_json"] = json!("[]");
        storage::write_json_atomic(&path, &corrupted).unwrap();
        assert!(read_spatial_cache(&path, &mut original.clone(), "calibration-a").is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn spatial_model_is_populated_from_primary_files_before_publication() {
        let project = |[x, y, z]: [f64; 3]| {
            let c = 0.84_f64.sqrt();
            let depth = 22.0 + c * x - 0.4 * z;
            [
                0.5 + 1.2 * y / (depth * (16.0 / 9.0)),
                0.5 + 1.2 * (-0.4 * x - c * z) / depth,
            ]
        };
        let corners = [
            [-9.0, -4.5, 0.0],
            [9.0, -4.5, 0.0],
            [9.0, 4.5, 0.0],
            [-9.0, 4.5, 0.0],
        ]
        .map(project);
        let snapshot = crate::video_edits::SpatialSnapshot {
            transform: volley_core::court_geometry::CourtTransform::new(corners)
                .unwrap()
                .with_camera_dimensions([1920, 1080]),
            revision: "early-calibration".into(),
            net_height_m: None,
            net_marked: false,
        };
        assert_eq!(
            spatial_calibration_summary(&snapshot)["coordinates_state"],
            "waiting"
        );
        let root =
            std::env::temp_dir().join(format!("volley-spatial-primary-{}", uuid::Uuid::new_v4()));
        let replay_dir = root.join("native_cpu_replays").join("fixture");
        let ball_dir = root.join("native_gpu_runs").join("fixture");
        fs::create_dir_all(&replay_dir).unwrap();
        fs::create_dir_all(&ball_dir).unwrap();
        let replay = replay_dir.join("tracked_frames.jsonl");
        let ball = ball_dir.join("trajectory.jsonl");
        let rows=(0..63).map(|frame|json!({
            "frame_index":frame,"track_ids_provisional":true,"confirmed_athlete_identities":false,"touches_confirmed":false,
            "tracked_players":[{"track_id":42,"is_verified_athlete":false,"detection":{"bbox_xyxy_norm":[0.48,0.3,0.52,0.5]}}]
        }).to_string()+"\n").collect::<String>();
        let canonical=(0..65).map(|frame|{
            let t=(frame as f64-30.0)/30.0;
            json!({"frame":frame,"ball":project([1.0+2.0*t,0.3+t,6.0-4.905*t*t]),"interpolated":false,"rejected":false}).to_string()+"\n"
        }).collect::<String>();
        fs::write(&replay, &rows).unwrap();
        fs::write(&ball, &canonical).unwrap();
        let replay_sha = format!("{:x}", Sha256::digest(rows.as_bytes()));
        let ball_sha = format!("{:x}", Sha256::digest(canonical.as_bytes()));
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let mut progress = Vec::new();
        let summary = populate_spatial_windows(
            (&replay, &replay_sha, 63),
            (&ball, &ball_sha, 65),
            vec![(0, 62)],
            &snapshot,
            &cancel,
            |done, total| {
                progress.push((done, total));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(summary["coordinates_state"], "ready");
        assert_eq!(summary["windows"], 1);
        assert_eq!(summary["cached_windows"], 0);
        assert_eq!(summary["player_window_frames"], 63);
        assert!(summary["estimated_ball_window_frames"].as_u64().unwrap() > 0);
        assert_eq!(progress, vec![(0, 1), (1, 1)]);
        assert!(!root.join("native_cpu_rallies").exists());
        assert!(!root.join("native_cpu_touch_runs").exists());
        let canonical = canonical_ball_window(&ball, &ball_sha, 65, 0, 63).unwrap();
        let cache = spatial_cache_path(
            &replay_dir,
            &replay_sha,
            &canonical,
            &snapshot,
            0,
            63,
            (&[(0, 62)], None),
        );
        let mut preview: Vec<_> = (0..63)
            .map(|frame| json!({"frame":frame,"in_rally":frame==30}))
            .collect();
        let stats = read_spatial_cache(&cache, &mut preview, &snapshot.revision).unwrap();
        assert_eq!(stats["estimated_ball_frames"], 1);
        assert_eq!(preview[30]["spatial"]["players"][0]["id"], 42);
        assert_eq!(preview[30]["spatial"]["ball_link_previous"], true);
        assert!((preview[30]["spatial"]["ball_xyz_m"][2].as_f64().unwrap() - 6.0).abs() < 1e-6);
        let repeat = populate_spatial_windows(
            (&replay, &replay_sha, 63),
            (&ball, &ball_sha, 65),
            vec![(0, 62)],
            &snapshot,
            &cancel,
            |_, _| Ok(()),
        )
        .unwrap();
        assert_eq!(repeat["cached_windows"], 1);
        let mut changed = canonical.clone();
        changed[30].ball = None;
        assert_ne!(
            cache,
            spatial_cache_path(
                &replay_dir,
                &replay_sha,
                &changed,
                &snapshot,
                0,
                63,
                (&[(0, 62)], None)
            )
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn preview_keeps_an_interpolated_track_behind_its_recorded_occluder() {
        let observed = |id| {
            json!({"track_id":id,"is_verified_athlete":false,
            "detection":{"bbox_xyxy_norm":[0.44,0.46,0.49,0.62]}})
        };
        let mut row = json!({"frame_index":495,"interpolated_track_ids":[7],"tracked_players":[
            observed(4),
            {"track_id":7,"is_verified_athlete":false,"occluding_track_id":4,
             "detection":{"bbox_xyxy_norm":[0.45,0.45,0.48,0.53]}}
        ]});
        let players = overlay_players(&row);
        assert_eq!(players.len(), 2);
        assert_eq!(players[1]["occluding_track_id"], 4);
        row["tracked_players"]
            .as_array_mut()
            .unwrap()
            .push(observed(9));
        assert!(overlay_players(&row).iter().all(|player| player["id"] != 7));
    }

    use super::*;

    #[test]
    fn gpu_person_detector_uses_saved_gpu_model_not_current_environment() {
        let root = std::env::temp_dir().join(format!("volley-gpu-model-{}", uuid::Uuid::new_v4()));
        let job_id = "0123456789abcdef0123456789abcdef";
        let folder = root.join("native_gpu_runs").join(job_id);
        fs::create_dir_all(&folder).unwrap();
        let sha = "a".repeat(64);
        let source = json!({"schema":"volley-native-gpu-model-detections/1",
            "status":"model_raw_detections_complete","model":"players",
            "job_id":job_id,"project_id":"0123456789ab","video":"game.mp4",
            "sha256":sha,"source_identity":{"bytes":123,"mtime_ns":456},
            "person_pipeline":"rfdetr_medium_18250b5a_rtmpose_m_detector_boxes_3hz_v1"});
        let fusion = json!({"project_id":"0123456789ab","video":"game.mp4",
            "sources":{"person_pose":{"job_id":job_id,"sha256":sha}},
            "source_identity":{"bytes":123,"mtime_ns":456}});
        let save = |value: &Value| {
            fs::write(
                folder.join("manifest.json"),
                serde_json::to_vec(value).unwrap(),
            )
            .unwrap()
        };
        save(&source);
        assert_eq!(gpu_person_detector(&root, &fusion), "rfdetr-medium");
        let mut legacy = source.clone();
        legacy["person_pipeline"] = json!("rtmdet_nano_tiled_rtmpose_m_coco17_3hz_v5");
        save(&legacy);
        assert_eq!(gpu_person_detector(&root, &fusion), "legacy");
        legacy.as_object_mut().unwrap().remove("person_pipeline");
        save(&legacy);
        assert_eq!(gpu_person_detector(&root, &fusion), "legacy");
        let mut changed = fusion.clone();
        changed["sources"]["person_pose"]["sha256"] = json!("b".repeat(64));
        assert_eq!(gpu_person_detector(&root, &changed), "unknown");
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn raw_gpu_window_is_independent_of_cpu_and_rejects_changed_sha() {
        let root = std::env::temp_dir().join(format!("volley-raw-gpu-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("frames.jsonl");
        let mut bytes = Vec::new();
        for frame in 0..9u64 {
            let ball = json!({"source_model":"vballnet","detection":{
                "frame_index":frame,"class_name":"ball","score":0.61,
                "bbox_xyxy_norm":[0.1,0.1,0.2,0.2]}});
            let player = json!({"frame_index":frame,"class_name":"player",
                "score":0.72,"bbox_xyxy_norm":[0.2,0.2,0.4,0.8],
                "query_index":5,"touch_probability":0.83});
            let row = json!({"frame_index":frame,
                "player_candidates":[player],"ball_candidates":[ball],
                "player_track_ids_confirmed":false,"touches_confirmed":false});
            bytes.extend(serde_json::to_vec(&row).unwrap());
            bytes.push(b'\n');
        }
        fs::write(&path, &bytes).unwrap();
        let sha = format!("{:x}", Sha256::digest(&bytes));
        let window = extract_gpu_frames(&path, &sha, 9, 3, 6).unwrap();
        assert_eq!(window.len(), 3);
        assert_eq!(window[0]["frame"], 3);
        assert_eq!(window[0]["raw"]["players"][0]["score"], 0.72);
        assert_eq!(window[0]["raw"]["players"][0]["touch_probability"], 0.83);
        assert_eq!(window[0]["raw"]["balls"][0]["score"], 0.61);
        assert!(window[0]["raw"]["poses"].as_array().unwrap().is_empty());
        assert!(window[0].get("track_id").is_none());
        assert!(extract_gpu_frames(&path, &"0".repeat(64), 9, 3, 6).is_err());
        let mut changed = bytes;
        changed[16] ^= 1;
        fs::write(&path, changed).unwrap();
        assert!(extract_gpu_frames(&path, &sha, 9, 3, 6).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn raw_gpu_overlay_keeps_real_boxes_and_marks_bounded_interpolation_separately() {
        let root = std::env::temp_dir().join(format!("volley-raw-gap-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("frames.jsonl");
        let mut evidence = Vec::new();
        for frame in 0..21_u64 {
            let players = if frame == 0 || frame == 20 {
                vec![json!({
                    "frame_index":frame,"class_name":"player","score":0.91,"query_index":0,
                    "bbox_xyxy_norm":if frame == 0 {
                        [0.2,0.2,0.3,0.8]
                    } else {
                        [0.22,0.2,0.32,0.8]
                    }
                })]
            } else {
                Vec::new()
            };
            let row = json!({
                "frame_index":frame,"player_candidates":players,"ball_candidates":[],
                "player_track_ids_confirmed":false,"touches_confirmed":false
            });
            evidence.extend(serde_json::to_vec(&row).unwrap());
            evidence.push(b'\n');
        }
        fs::write(&path, &evidence).unwrap();
        let sha = format!("{:x}", Sha256::digest(&evidence));
        let window = extract_gpu_frames(&path, &sha, 21, 8, 13).unwrap();
        assert_eq!(window.len(), 5);
        assert!(window[2]["raw"]["players"].as_array().unwrap().is_empty());
        let interpolated = window[2]["raw"]["players_interpolated"].as_array().unwrap();
        assert_eq!(interpolated.len(), 1);
        let x = interpolated[0]["box"][0].as_f64().unwrap();
        assert!((x - 0.21).abs() < 1e-9);
        assert!(interpolated[0].get("track_id").is_none());
        let anchor = extract_gpu_frames(&path, &sha, 21, 0, 1).unwrap();
        assert_eq!(anchor[0]["raw"]["players"].as_array().unwrap().len(), 1);
        assert!(anchor[0]["raw"]["players_interpolated"]
            .as_array()
            .unwrap()
            .is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ball_stabilizer_overlay_keeps_raw_and_marks_false_and_interpolated_frames() {
        let root =
            std::env::temp_dir().join(format!("volley-ball-stabilizer-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("frames.jsonl");
        let mut evidence = Vec::new();
        for frame in 0..63_u64 {
            let x = if frame == 20 {
                0.92
            } else {
                0.20 + frame as f64 * 0.003
            };
            let ball = if (31..=33).contains(&frame) {
                Vec::new()
            } else {
                vec![json!({"source_model":"vballnet","detection":{
                    "frame_index":frame,"class_name":"ball",
                    "score":if frame == 6 { 0.49 } else { 0.93 },
                    "bbox_xyxy_norm":[x-0.005,0.4,x+0.005,0.41]
                }})]
            };
            let row = json!({
                "frame_index":frame,"player_candidates":[],"ball_candidates":ball,
                "player_track_ids_confirmed":false,"touches_confirmed":false
            });
            evidence.extend(serde_json::to_vec(&row).unwrap());
            evidence.push(b'\n');
        }
        fs::write(&path, &evidence).unwrap();
        let sha = format!("{:x}", Sha256::digest(&evidence));
        let raw = extract_gpu_frames(&path, &sha, 63, 10, 45).unwrap();
        assert!(raw[10].get("stabilized_ball").is_none());
        let result = extract_gpu_frames_with_stabilizer(
            &path,
            &sha,
            63,
            10,
            45,
            Some(volley_core::ball_interpolation::BallStabilizerSettings::default()),
        )
        .unwrap();
        assert_eq!(result[10]["frame"], 20);
        assert_eq!(result[10]["raw"]["balls"][0]["score"], 0.93);
        assert_eq!(result[10]["ball_rejected"], true);
        assert_eq!(result[10]["ball_interpolated"], true);
        assert!(result[10]["stabilized_ball"][0].as_f64().unwrap() < 0.4);
        assert_eq!(result[22]["frame"], 32);
        assert_eq!(result[22]["ball_interpolated"], true);
        assert!(result[22]["raw"]["balls"].as_array().unwrap().is_empty());
        assert_eq!(result[24]["ball_rejected"], false);
        assert_eq!(result[24]["ball_interpolated"], false);
        assert!(result[24]["stabilized_ball"].is_array());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn raw_gpu_fusion_refuses_fabricated_track_provenance() {
        let row = json!({"frame_index":0,"player_track_ids_confirmed":true,
            "touches_confirmed":false,"player_candidates":[],"ball_candidates":[]});
        assert!(gpu_raw_frame(&row, 0).is_err());
        let row = json!({"frame_index":0,"player_track_ids_confirmed":false,
            "touches_confirmed":false,
            "player_candidates":[{"frame_index":0,"class_name":"player",
                "score":0.9,"bbox_xyxy_norm":[0.2,0.2,0.4,0.8],
                "query_index":5,"touch_probability":0.85}],
            "ball_candidates":[]});
        let result = gpu_raw_frame(&row, 0).unwrap();
        assert_eq!(result["players"][0]["touch_probability"], 0.85);
        assert!(
            result["touches"].is_null(),
            "A model contact probability is not a CPU Touch"
        );
    }
    #[test]
    fn persisted_index_restores_and_rejects_corruption_or_changed_source() {
        let root =
            std::env::temp_dir().join(format!("volley-overlay-persist-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("tracked_frames.jsonl");
        let mut content = Vec::new();
        for frame in 0..390u64 {
            content.extend(serde_json::to_vec(&json!({"frame_index":frame})).unwrap());
            content.push(b'\n');
        }
        fs::write(&source, &content).unwrap();
        let sha = format!("{:x}", Sha256::digest(&content));
        let initial = index_for(&source, &sha, 390).unwrap();
        let meta = fs::metadata(&source).unwrap();
        let modified = meta.modified().ok();
        let change = volley_media::preparation::file_change_stamp(&source, &meta);
        let disk = offset_index_path(&source);
        if change.is_some() && unix_modified_ns(modified).is_some() {
            assert!(
                disk.exists(),
                "Verified index should survive server restart"
            );
            let restored = saved_offset_index(&source, &sha, 390, &meta, modified, change).unwrap();
            assert_eq!(*restored.offsets, *initial.offsets);
            let mut tampered: Value = serde_json::from_slice(&fs::read(&disk).unwrap()).unwrap();
            tampered["offsets"][1] = json!(42);
            fs::write(&disk, serde_json::to_vec(&tampered).unwrap()).unwrap();
            assert!(
                saved_offset_index(&source, &sha, 390, &meta, modified, change).is_none(),
                "A corrupted offset table cannot be trusted"
            );
            // Mimic a process restart, so the in-memory verified copy is gone.
            INDICES
                .get()
                .unwrap()
                .lock()
                .unwrap()
                .retain(|row| row.path != source);
            let repaired = index_for(&source, &sha, 390).unwrap();
            assert_eq!(*repaired.offsets, *initial.offsets);
            assert!(
                saved_offset_index(&source, &sha, 390, &meta, modified, change).is_some(),
                "Full source re-verification repairs the derived cache"
            );
        }
        let mut changed = content;
        changed[15] ^= 1;
        fs::write(&source, changed).unwrap();
        // No reused in-memory or on-disk SHA after source mutation.
        assert!(index_for(&source, &sha, 390).is_err());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn concurrent_overlay_requests_share_the_verified_index() {
        let root =
            std::env::temp_dir().join(format!("volley-overlay-index-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let input = root.join("tracked_frames.jsonl");
        let data = b"{}\n".repeat(100_000);
        fs::write(&input, &data).unwrap();
        let sha = format!("{:x}", Sha256::digest(&data));
        let barrier = Arc::new(std::sync::Barrier::new(4));
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let path = input.clone();
                let sha = sha.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    index_for(&path, &sha, 100_000).unwrap()
                })
            })
            .collect();
        let indices: Vec<_> = threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect();
        assert!(indices
            .iter()
            .all(|index| index.offsets.as_ptr() == indices[0].offsets.as_ptr()));
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn raw_fusion_players_are_not_dependent_on_cpu_replay() {
        let frame = json!({"player_candidates":[{"score":0.6,"touch_probability":0.9,"bbox_xyxy_norm":[0.2,0.2,0.4,0.8]}]});
        let raw = raw_frame(&frame, 50, 60, 80);
        assert_eq!(raw["players"].as_array().unwrap().len(), 1);
        assert_eq!(raw["touches"].as_array().unwrap().len(), 1);
    }
    #[test]
    fn raw_thresholds_filter_ball_player_and_touch_independently() {
        let frame = json!({
            "ball_candidates":[{"source_model":"vballnet","detection":{"score":0.7,"bbox_xyxy_norm":[0.1,0.1,0.2,0.2]}},{"source_model":"invalid","detection":{"score":0.8,"bbox_xyxy_norm":[0.3,0.3,0.4,0.4]}}],
            "raw_player_candidates":[{"score":0.6,"touch_probability":0.9,"bbox_xyxy_norm":[0.2,0.2,0.4,0.8]}]
        });
        let raw = raw_frame(&frame, 80, 70, 80);
        assert_eq!(raw["balls"].as_array().unwrap().len(), 0);
        assert_eq!(raw["players"].as_array().unwrap().len(), 0);
        assert_eq!(raw["touches"].as_array().unwrap().len(), 1);
        let raw = raw_frame(&frame, 70, 60, 95);
        assert_eq!(raw["balls"].as_array().unwrap().len(), 1);
        assert_eq!(raw["players"].as_array().unwrap().len(), 1);
        assert_eq!(raw["touches"].as_array().unwrap().len(), 0);
        let raw = raw_frame(&frame, 90, 60, 95);
        assert!(raw["balls"].as_array().unwrap().is_empty());
    }
    #[test]
    fn processed_overlay_uses_only_vball_observations() {
        let samples = vec![
            Some(("invalid", [0.1, 0.1])),
            Some(("vballnet", [0.0, 0.2])),
            Some(("vballnet", [0.1, 0.2])),
            Some(("vballnet", [0.2, 0.2])),
            Some(("invalid", [0.3, 0.2])),
            Some(("invalid", [0.9, 0.9])),
            Some(("vballnet", [0.5, 0.2])),
            Some(("invalid", [0.6, 0.2])),
        ];
        let result = gated_ball_observations(&samples);
        let expected = vec![
            None,
            Some([0.0, 0.2]),
            Some([0.1, 0.2]),
            Some([0.2, 0.2]),
            Some([0.3, 0.2]),
            Some([0.4, 0.2]),
            Some([0.5, 0.2]),
            None,
        ];
        for (actual, expected) in result.iter().zip(expected) {
            match (actual, expected) {
                (Some(actual), Some(expected)) => assert!(
                    (actual[0] - expected[0]).abs() < 1e-12
                        && (actual[1] - expected[1]).abs() < 1e-12
                ),
                (None, None) => (),
                _ => panic!("unsupported cannot become an observed processed ball"),
            }
        }
    }

    #[test]
    fn seeking_inside_remote_ball_streak_keeps_original_leading_ball() {
        let root = std::env::temp_dir().join(format!("leading-ball-page-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("tracked_frames.jsonl");
        let mut bytes = Vec::new();
        for frame in 0..500_u64 {
            let x = if (370..450).contains(&frame) {
                0.85 + (frame - 370) as f64 * 0.001
            } else {
                0.30 + frame as f64 * 0.0005
            };
            let row = json!({"frame_index":frame,"track_ids_provisional":true,
                "confirmed_athlete_identities":false,"touches_confirmed":false,
                "selected_ball":{"source_model":"vballnet","detection":{
                    "score":0.8,"bbox_xyxy_norm":[x,0.4,x+0.01,0.41]}},"tracked_players":[]});
            bytes.extend(serde_json::to_vec(&row).unwrap());
            bytes.push(b'\n');
        }
        fs::write(&path, &bytes).unwrap();
        let sha = format!("{:x}", Sha256::digest(&bytes));
        let scope = native_rally_evidence::RallyWindows {
            intervals: vec![(0, 499)],
            contexts: std::collections::BTreeMap::new(),
        };
        let rows = extract_frames(
            (&path, &sha, 500),
            (400, 405),
            &scope,
            (1280, 720),
            0.35,
            (None, None),
            None,
        )
        .unwrap();
        assert!(rows.iter().all(|row| row["ball"].is_null()));
        assert_eq!(fs::read(&path).unwrap(), bytes);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn processed_overlay_reads_saved_ball_without_repairing_missing_data() {
        let root = std::env::temp_dir().join(format!("volley-ball-gap-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("tracked_frames.jsonl");
        let mut data = Vec::new();
        for frame in 0..8u64 {
            let source = if (3..=4).contains(&frame) {
                "invalid"
            } else {
                "vballnet"
            };
            let bbox = match frame {
                0 => [0.0, 0.2, 0.1, 0.3],
                1 => [0.1, 0.2, 0.2, 0.3],
                2 => [0.2, 0.2, 0.3, 0.3],
                5 => [0.5, 0.2, 0.6, 0.3],
                _ => [0.9, 0.8, 1.0, 0.9],
            };
            let ball = (frame <= 5).then(|| {
                json!({
                    "source_model": source,
                    "detection": {"score":0.95,"bbox_xyxy_norm":bbox}
                })
            });
            let row = json!({
                "frame_index":frame,"track_ids_provisional":true,
                "confirmed_athlete_identities":false,"touches_confirmed":false,
                "selected_ball":ball,
                "ball_candidates":ball.iter().cloned().collect::<Vec<_>>(),
                "tracked_players":[]
            });
            data.extend(serde_json::to_vec(&row).unwrap());
            data.push(b'\n');
        }
        fs::write(&path, &data).unwrap();
        let sha = format!("{:x}", Sha256::digest(&data));
        let scope = native_rally_evidence::RallyWindows {
            intervals: vec![(0, 7)],
            contexts: std::collections::BTreeMap::new(),
        };
        // A request beginning inside the hole needs the VballNet anchors
        // outside the requested subwindow. The +/-8-frame read halo supplies them.
        let frames = extract_frames(
            (&path, &sha, 8),
            (3, 5),
            &scope,
            (640, 360),
            0.35,
            (Some((50, 50, 50)), None),
            None,
        )
        .unwrap();
        assert_eq!(frames.len(), 2);
        for row in &frames {
            assert_eq!(row["ball_interpolated"], false);
            assert!(row["ball_origin"].is_null());
            assert!(row["ball"].is_null());
            assert!(row["raw"]["balls"].as_array().unwrap().is_empty());
        }
        let canonical = (0..8u64)
            .map(|frame| cpu_touches::CanonicalBallFrame {
                frame,
                ball: Some([0.21 + frame as f64 * 0.01, 0.48]),
                interpolated: frame == 3,
                rejected: frame == 4,
            })
            .collect::<Vec<_>>();
        let canonical_rows = extract_frames(
            (&path, &sha, 8),
            (3, 5),
            &scope,
            (640, 360),
            0.35,
            (Some((50, 50, 50)), None),
            Some(&canonical),
        )
        .unwrap();
        assert_eq!(canonical_rows[0]["ball"], json!([0.24, 0.48]));
        assert_eq!(canonical_rows[0]["ball_before"], Value::Null);
        assert_eq!(canonical_rows[0]["ball_interpolated"], true);
        assert_eq!(canonical_rows[1]["ball"], json!([0.25, 0.48]));
        assert_eq!(canonical_rows[1]["ball_rejected"], true);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn processed_ball_interpolation_stays_within_saved_rally_boundaries() {
        let root = std::env::temp_dir().join(format!("volley-rally-gap-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("tracked_frames.jsonl");
        let mut data = Vec::new();
        for frame in 0..12 {
            let x = 0.20 + f64::from(frame) * 0.01;
            let ball = (!(4..=5).contains(&frame)).then(|| {
                json!({
                    "source_model":"vballnet",
                    "detection":{"score":0.95,"bbox_xyxy_norm":[x,0.39,x+0.01,0.41]}
                })
            });
            let row = json!({
                "frame_index":frame,"track_ids_provisional":true,
                "confirmed_athlete_identities":false,"touches_confirmed":false,
                "selected_ball":ball,"tracked_players":[]
            });
            data.extend(serde_json::to_vec(&row).unwrap());
            data.push(b'\n');
        }
        fs::write(&path, &data).unwrap();
        let sha = format!("{:x}", Sha256::digest(&data));
        for (intervals, filled) in [
            (vec![(0, 11)], false),
            (vec![(0, 4), (5, 11)], false),
            (vec![(0, 3), (6, 11)], false),
            (vec![], false),
        ] {
            let scope = native_rally_evidence::RallyWindows {
                intervals,
                contexts: std::collections::BTreeMap::new(),
            };
            let frames = extract_frames(
                (&path, &sha, 12),
                (4, 6),
                &scope,
                (1280, 720),
                0.35,
                (None, Some((&[0], 0.35))),
                None,
            )
            .unwrap();
            for row in frames {
                assert_eq!(row["ball_interpolated"], filled);
                assert_eq!(row["ball"].is_array(), filled);
                if filled {
                    let expected = if row["frame"] == 4 { 0.245 } else { 0.255 };
                    assert!((row["ball"][0].as_f64().unwrap() - expected).abs() < 1e-12);
                }
            }
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn inferred_player_labels_never_cover_a_different_measured_player() {
        let frame = json!({
            "interpolated_track_ids":[2,3],
            "tracked_players":[
                {"track_id":1,"is_verified_athlete":false,
                    "detection":{"bbox_xyxy_norm":[0.40,0.30,0.48,0.64]}},
                {"track_id":2,"is_verified_athlete":false,
                    "detection":{"bbox_xyxy_norm":[0.415,0.32,0.485,0.63]}},
                {"track_id":3,"is_verified_athlete":false,
                    "detection":{"bbox_xyxy_norm":[0.72,0.27,0.79,0.63]}}
            ]
        });
        let players = overlay_players(&frame);
        assert_eq!(players.len(), 2);
        assert_eq!(players[0]["id"], 1, "measured player retains its ID");
        assert_eq!(players[0]["interpolated"], false);
        assert_eq!(
            players[1]["id"], 3,
            "independent visual interpolation remains visible"
        );
        assert_eq!(players[1]["interpolated"], true);
        assert!(
            !players.iter().any(|player| player["id"] == 2),
            "ghost player may not put a second identity over a measured body"
        );
    }

    #[test]
    fn overlays_hide_players_outside_plays_and_keep_inside_player_ids() {
        let root =
            std::env::temp_dir().join(format!("volley-overlay-scope-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let input = root.join("tracked_frames.jsonl");
        let mut data = Vec::new();
        for frame in 0..6u64 {
            let row = json!({
                "frame_index":frame,"track_ids_provisional":true,
                "confirmed_athlete_identities":false,"touches_confirmed":false,
                "selected_ball":null,
                "tracked_players":[{"track_id":7,"is_verified_athlete":false,
                    "detection":{"bbox_xyxy_norm":[0.1,0.1,0.2,0.8]}}]
            });
            data.extend(serde_json::to_vec(&row).unwrap());
            data.push(b'\n');
        }
        fs::write(&input, &data).unwrap();
        let sha = format!("{:x}", Sha256::digest(&data));
        let active = native_rally_evidence::RallyWindows {
            intervals: vec![(2, 4)],
            contexts: std::collections::BTreeMap::new(),
        };
        let overlay = extract_frames(
            (&input, &sha, 6),
            (0, 6),
            &active,
            (640, 360),
            0.35,
            (None, None),
            None,
        )
        .unwrap();
        assert_eq!(overlay.len(), 6);
        for (frame, item) in overlay.iter().enumerate() {
            let in_rally = (2..=4).contains(&frame);
            assert_eq!(item["in_rally"], in_rally);
            assert_eq!(
                item["players"].as_array().unwrap().len(),
                if in_rally { 1 } else { 0 }
            );
        }
        assert_eq!(overlay[2]["players"][0]["id"], 7);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn player_identity_conflicts_are_marked_only_on_simultaneous_frames() {
        let owners = std::collections::BTreeMap::from([(12, "p".into()), (14, "p".into())]);
        let mut frames = vec![
            json!({"players":[{"id":12},{"id":14}]}),
            json!({"players":[{"id":14}]}),
        ];
        mark_identity_conflicts(&mut frames, &owners);
        assert_eq!(frames[0]["players"][0]["identity_conflict"], true);
        assert_eq!(frames[0]["players"][1]["identity_conflict"], true);
        assert_eq!(frames[1]["players"][0]["identity_conflict"], false);
    }

    #[test]
    fn player_labels_include_only_manually_reviewed_owners() {
        use std::collections::{BTreeMap, BTreeSet};
        let reviewed = NativeReviewedOwners {
            source_sha: "a".repeat(64),
            revision: "test".into(),
            owners: BTreeMap::from([
                (7, "player-a".into()),
                (8, "player-b".into()),
                (9, "missing".into()),
            ]),
            excluded: BTreeSet::new(),
            roster: BTreeMap::from([
                ("player-a".into(), "Ильнур".into()),
                ("player-b".into(), " ".into()),
            ]),
        };
        let names = reviewed_player_names(&reviewed);
        assert_eq!(names.get("7").map(String::as_str), Some("Ильнур"));
        assert!(!names.contains_key("8"));
        assert!(!names.contains_key("9"));
        assert_eq!(names.len(), 1);
    }

    #[test]
    fn rejects_invalid_boxes() {
        assert!(box_norm(&json!([0.1, 0.2, 0.9, 0.8])).is_some());
        assert!(box_norm(&json!([0.8, 0.2, 0.1, 0.7])).is_none());
        assert!(box_norm(&json!([-0.1, 0.2, 0.9, 0.7])).is_none());
        assert!(box_norm(&json!([0.1, 0.2, 0.9])).is_none());
    }
}
