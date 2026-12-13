//! Non-destructive source trim and normalized four-corner court marking.
use crate::{
    project_guard, projects,
    storage::{self, ApiResult},
    AppState,
};
use axum::{
    extract::{Query, State},
    http::HeaderMap,
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, fs, path::PathBuf, sync::Arc};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoEdit {
    project_id: String,
    video: String,
    trim_start_sec: f64,
    trim_end_sec: Option<f64>,
    court: Vec<[f64; 2]>,
    #[serde(default)]
    net: Option<[[f64; 2]; 2]>,
    #[serde(default)]
    geometry_source: GeometryOrigin,
    #[serde(default)]
    expected_revision: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, serde::Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum GeometryOrigin {
    #[default]
    Manual,
    Automatic,
}

pub(crate) fn analysis_range(
    state: &AppState,
    project_id: &str,
    video: &str,
) -> Result<Option<volley_media::raw_decoder::AnalysisRange>, storage::ApiError> {
    let path = edit_path(state, project_id, video)?;
    if fs::symlink_metadata(&path)
        .is_ok_and(|meta| meta.file_type().is_symlink() || !meta.is_file())
    {
        return Err(storage::bad_request("Unsafe video analysis edit"));
    }
    let Some(edit) = storage::read_json(&path)? else {
        return Ok(None);
    };
    if edit["schema"] != "volley-video-edit/1"
        || edit["project_id"] != project_id
        || edit["video"] != video
    {
        return Err(storage::bad_request("Video trim belongs to another source"));
    }
    let source = edit_source(state, project_id, video)?;
    let duration = volley_media::probe(&source)
        .map_err(storage::bad_request)?
        .duration_sec;
    let start = edit["trim_start_sec"]
        .as_f64()
        .ok_or_else(|| storage::bad_request("Video trim start missing"))?;
    let end = if edit["trim_end_sec"].is_null() {
        duration
    } else {
        edit["trim_end_sec"]
            .as_f64()
            .ok_or_else(|| storage::bad_request("Video trim end invalid"))?
    };
    let range = volley_media::raw_decoder::AnalysisRange {
        start_sec: start,
        end_sec: end.min(duration),
    };
    range.validate(duration).map_err(storage::bad_request)?;
    if start == 0.0 && (end - duration).abs() <= 0.01 {
        Ok(None)
    } else {
        Ok(Some(range))
    }
}

pub(crate) fn calibration_source(
    state: &AppState,
    project_id: &str,
    video: &str,
) -> Result<PathBuf, storage::ApiError> {
    let _ = edit_path(state, project_id, video)?;
    edit_source(state, project_id, video)
}
fn edit_source(
    state: &AppState,
    project_id: &str,
    video: &str,
) -> Result<PathBuf, storage::ApiError> {
    let project = projects::existing_project(state, project_id)?;
    if project["quick_reel_internal"] == true {
        return crate::quick_reel_source::prepared_plan_for_quick_reel(state, &project, video)
            .map(|plan| plan.source);
    }
    projects::canonical_source(state, video)
}
fn edit_path(
    state: &AppState,
    project_id: &str,
    video: &str,
) -> Result<PathBuf, storage::ApiError> {
    storage::project_id(project_id)?;
    storage::video_name(video)?;
    let project = projects::existing_project(state, project_id)?;
    if !project["videos"]
        .as_array()
        .is_some_and(|rows| rows.iter().any(|v| v.as_str() == Some(video)))
    {
        return Err(storage::bad_request("Video does not belong to project"));
    }
    edit_source(state, project_id, video)?;
    let hash = format!("{:x}", Sha256::digest(video.as_bytes()));
    Ok(projects::project_root(state)
        .join(project_id)
        .join("video_edits")
        .join(format!("{hash}.json")))
}

fn with_revision(state: &AppState, record: Value) -> Result<Value, storage::ApiError> {
    let video = record["video"]
        .as_str()
        .ok_or_else(|| storage::bad_request("Missing edit video"))?;
    let project_id = record["project_id"]
        .as_str()
        .ok_or_else(|| storage::bad_request("Missing edit project"))?;
    let source = edit_source(state, project_id, video)?;
    revision_for_source(record, &source)
}
fn revision_for_source(
    mut record: Value,
    source: &std::path::Path,
) -> Result<Value, storage::ApiError> {
    let meta = fs::metadata(source)
        .map_err(|e| storage::internal(format!("Edit source metadata: {e}")))?;
    let modified = meta
        .modified()
        .map_err(|e| storage::internal(format!("Edit source timestamp: {e}")))?
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| storage::internal(format!("Edit source time: {e}")))?
        .as_nanos();
    let source_revision = format!(
        "{:x}",
        Sha256::digest(format!("{}:{}:{modified}", source.display(), meta.len()).as_bytes())
    );
    record["source_revision"] = json!(source_revision);
    record["edit_revision"] = json!(crate::versioned_store::revision(Some(
        &serde_json::to_vec(&record)
            .map_err(|e| storage::internal(format!("Edit revision: {e}")))?
    )));
    Ok(record)
}

pub async fn get(
    State(state): State<Arc<AppState>>,
    Query(query): Query<HashMap<String, String>>,
) -> ApiResult<Value> {
    let project_id = query
        .get("project_id")
        .map(String::as_str)
        .unwrap_or_default();
    let video = query.get("video").map(String::as_str).unwrap_or_default();
    let path = edit_path(&state, project_id, video)?;
    if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink() || !m.is_file()) {
        return Err(storage::bad_request("Unsafe video edit"));
    }
    if let Some(record) = storage::read_json(&path)? {
        if record["project_id"] != project_id
            || record["video"] != video
            || record["schema"] != "volley-video-edit/1"
        {
            return Err(storage::bad_request("Video edit belongs to another source"));
        }
        return Ok(Json(with_revision(&state, record)?));
    }
    Ok(Json(with_revision(
        &state,
        json!({"schema":"volley-video-edit/1","project_id":project_id,"video":video,
        "trim_start_sec":0.0,"trim_end_sec":null,"court":[],"net":null}),
    )?))
}

// Coordinates are normalized against the *image*, not the editing stage.
// The extra margin permits estimated court corners outside the camera view.
pub(crate) fn court_is_valid(court: &[[f64; 2]]) -> bool {
    court.is_empty()
        || (court.len() == 4
            && court
                .iter()
                .flatten()
                .all(|v| v.is_finite() && (-0.5..=1.5).contains(v))
            && volley_core::court_geometry::CourtTransform::new([
                court[0], court[1], court[2], court[3],
            ])
            .is_ok())
}

pub async fn set(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(edit): Json<VideoEdit>,
) -> ApiResult<Value> {
    storage::validate_origin(&headers)?;
    if !state.writes_enabled {
        return Err(storage::conflict("Studio data directory is read only"));
    }
    if !edit.trim_start_sec.is_finite()
        || edit.trim_start_sec < 0.0
        || edit
            .trim_end_sec
            .is_some_and(|end| !end.is_finite() || end <= edit.trim_start_sec)
        || !court_is_valid(&edit.court)
        || !volley_core::court_geometry::valid_net(edit.net)
    {
        return Err(storage::bad_request(
            "Invalid trim interval or court corners",
        ));
    }
    let _guard = project_guard::write_guard(&state, &edit.project_id)?;
    let path = edit_path(&state, &edit.project_id, &edit.video)?;
    let dir = path
        .parent()
        .ok_or_else(|| storage::bad_request("Invalid video edit path"))?;
    if fs::symlink_metadata(dir).is_ok_and(|m| m.file_type().is_symlink() || !m.is_dir()) {
        return Err(storage::bad_request("Unsafe video edits directory"));
    }
    fs::create_dir_all(dir).map_err(|e| storage::internal(format!("Create video edits: {e}")))?;
    if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink() || !m.is_file()) {
        return Err(storage::bad_request("Unsafe video edit file"));
    }
    if let Some(expected) = &edit.expected_revision {
        let current = storage::read_json(&path)?.unwrap_or_else(|| {
            json!({
                "schema":"volley-video-edit/1","project_id":edit.project_id,"video":edit.video,
                "trim_start_sec":0.0,"trim_end_sec":null,"court":[],"net":null
            })
        });
        if with_revision(&state, current)?["edit_revision"].as_str() != Some(expected) {
            return Err(storage::conflict(
                "Video geometry changed; reload before saving",
            ));
        }
    }
    let mut record = json!({"schema":"volley-video-edit/1","project_id":edit.project_id,
        "video":edit.video,"trim_start_sec":edit.trim_start_sec,
        "trim_end_sec":edit.trim_end_sec,"court":edit.court,"net":edit.net,
        "geometry_source":if edit.court.is_empty() && edit.net.is_none() {None} else {Some(edit.geometry_source)}});
    let source_revision = with_revision(&state, record.clone())?["source_revision"]
        .as_str()
        .ok_or_else(|| storage::internal("Missing source revision"))?
        .to_owned();
    let dimensions = if edit.court.is_empty() {
        [0, 0]
    } else {
        let source = edit_source(&state, &edit.project_id, &edit.video)?;
        let info = volley_media::probe(&source).map_err(storage::bad_request)?;
        [info.width, info.height]
    };
    save_camera_calibration(&mut record, &source_revision, dimensions)?;
    storage::write_json_atomic(&path, &record)?;
    Ok(Json(with_revision(&state, record)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn net_changes_geometry_revision_and_empty_geometry_stays_absent() {
        let base = json!({"court":[[0.1,0.2],[0.9,0.2],[0.9,0.8],[0.1,0.8]],"net":null});
        let first = geometry_snapshot(&base).unwrap().unwrap();
        let mut changed = base.clone();
        changed["net"] = json!([[0.1, 0.4], [0.9, 0.45]]);
        assert_ne!(
            first.revision,
            geometry_snapshot(&changed).unwrap().unwrap().revision
        );
        assert!(geometry_snapshot(&json!({"court":[],"net":null}))
            .unwrap()
            .is_none());
        changed["net"] = json!([[0.1, 0.4], [0.1, 0.4]]);
        assert!(geometry_snapshot(&changed).is_err());
        let net_only = geometry_snapshot(&json!({"court":[],"net":[[0.1,0.4],[0.9,0.4]]}))
            .unwrap()
            .unwrap();
        assert!(net_only.transform.is_none());
        assert!(net_only.net.is_some());
    }
    #[test]
    fn saved_camera_calibration_is_source_and_geometry_bound() {
        let mut record = json!({
            "court":[[0.1,0.2],[0.9,0.2],[0.9,0.8],[0.1,0.8]],
            "net":[[0.5,0.10],[0.5,0.70]], "geometry_source":"manual"
        });
        let initial = geometry_snapshot(&record).unwrap().unwrap();
        save_camera_calibration(&mut record, "source-a", [1920, 1080]).unwrap();
        let data = serde_json::to_vec(&record).unwrap();
        let mut record: Value = serde_json::from_slice(&data).unwrap();
        assert_eq!(record["camera_calibration"]["source_revision"], "source-a");
        assert_eq!(
            record["camera_calibration"]["geometry_revision"],
            initial.revision
        );
        assert!(calibration_source_matches(&record, "source-a"));
        assert!(!calibration_source_matches(&record, "source-b"));
        let restored = spatial_from_record(&record, "source-a", [1920, 1080])
            .unwrap()
            .unwrap();
        assert_eq!(
            geometry_snapshot(&record).unwrap().unwrap().revision,
            initial.revision
        );
        assert_eq!(
            restored.transform.calibration(),
            initial
                .transform
                .unwrap()
                .with_camera_dimensions([1920, 1080])
                .calibration()
        );
        assert!(spatial_from_record(&record, "source-b", [1920, 1080])
            .unwrap()
            .is_none());
        assert!(spatial_from_record(&record, "source-a", [1080, 1920])
            .unwrap()
            .is_none());
        record["court"][0][0] = json!(0.12);
        let changed = geometry_snapshot(&record).unwrap().unwrap();
        assert_ne!(
            changed.revision,
            record["camera_calibration"]["geometry_revision"]
        );
        assert!(changed.transform.is_some());
        assert!(spatial_from_record(&record, "source-a", [1920, 1080])
            .unwrap()
            .is_none());
        record["court"] = json!([]);
        record["net"] = Value::Null;
        save_camera_calibration(&mut record, "source-b", [1920, 1080]).unwrap();
        assert!(record.get("camera_calibration").is_none());
    }

    #[test]
    fn legacy_camera_marking_remains_readable_without_calibration() {
        let record = json!({"court":[[0.1,0.2],[0.9,0.2],[0.9,0.8],[0.1,0.8]],"net":null});
        assert!(calibration_source_matches(&record, "source-b"));
        assert!(geometry_snapshot(&record)
            .unwrap()
            .unwrap()
            .transform
            .is_some());
    }

    #[test]
    fn value_is_constrained() {
        let edit: VideoEdit = serde_json::from_value(json!({
            "project_id":"p","video":"a.mp4","trim_start_sec":0.0,
            "trim_end_sec":10.0,"court":[[0.1,0.1],[0.9,0.1],[0.9,0.9],[0.1,0.9]]
        }))
        .unwrap();
        assert_eq!(edit.court.len(), 4);
        assert!(court_is_valid(&edit.court));
    }

    #[test]
    fn off_frame_corners_are_bounded_but_supported() {
        assert!(court_is_valid(&[]));
        assert!(court_is_valid(&[
            [-0.21, 0.13],
            [1.18, -0.12],
            [1.09, 1.32],
            [0.12, 1.07],
        ]));
        assert!(!court_is_valid(&[[0.0, 0.0]]));
        assert!(!court_is_valid(&[
            [-0.51, 0.0],
            [0.8, 0.0],
            [0.8, 0.8],
            [0.1, 0.8],
        ]));
        assert!(!court_is_valid(&[
            [f64::NAN, 0.0],
            [0.8, 0.0],
            [0.8, 0.8],
            [0.1, 0.8],
        ]));
    }
    #[test]
    fn impossible_court_mapping_cannot_be_saved() {
        assert!(!court_is_valid(&[
            [0.1, 0.1],
            [0.9, 0.9],
            [0.9, 0.1],
            [0.1, 0.9]
        ]));
        assert!(!court_is_valid(&[
            [0.1, 0.1],
            [0.5, 0.5],
            [0.9, 0.9],
            [0.1, 0.9]
        ]));
    }
    #[test]
    fn draft_revision_changes_with_source_or_persisted_edit() {
        let path =
            std::env::temp_dir().join(format!("video-edit-revision-{}", uuid::Uuid::new_v4()));
        fs::write(&path, b"one").unwrap();
        let base = json!({"project_id":"project","video":"a.mp4","trim_start_sec":0,"trim_end_sec":null,"court":[]});
        let first = revision_for_source(base.clone(), &path).unwrap();
        assert_eq!(first, revision_for_source(base.clone(), &path).unwrap());
        let mut changed = base.clone();
        changed["trim_start_sec"] = json!(1);
        assert_ne!(
            first["edit_revision"],
            revision_for_source(changed, &path).unwrap()["edit_revision"]
        );
        fs::write(&path, b"longer").unwrap();
        assert_ne!(
            first["source_revision"],
            revision_for_source(base, &path).unwrap()["source_revision"]
        );
        fs::remove_file(path).unwrap();
    }
}

/// A source-scoped, immutable CPU calibration snapshot.
#[derive(Clone, Debug)]
pub(crate) struct CourtSnapshot {
    pub(crate) transform: Option<volley_core::court_geometry::CourtTransform>,
    pub(crate) revision: String,
    pub(crate) net: Option<[[f64; 2]; 2]>,
}

/// The CPU pipeline reads the same saved court.json-equivalent as the editor.
/// A change of any of the four corners creates a different CPU lineage,
/// without invalidating the previously computed GPU fusion.
pub(crate) fn court_snapshot(
    state: &AppState,
    project_id: &str,
    video: &str,
) -> Result<Option<CourtSnapshot>, storage::ApiError> {
    let path = edit_path(state, project_id, video)?;
    if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink() || !m.is_file()) {
        return Err(storage::bad_request("Unsafe court calibration file"));
    }
    let Some(record) = storage::read_json(&path)? else {
        return Ok(None);
    };
    if record["schema"] != "volley-video-edit/1"
        || record["project_id"] != project_id
        || record["video"] != video
    {
        return Err(storage::bad_request(
            "Court calibration has different source identity",
        ));
    }
    geometry_snapshot(&record)
}

pub(crate) fn require_court_revision(
    state: &AppState,
    project_id: &str,
    video: &str,
) -> Result<String, storage::ApiError> {
    court_snapshot(state, project_id, video)?
        .filter(|court| court.transform.is_some())
        .map(|court| court.revision)
        .ok_or_else(|| {
            storage::bad_request(format!(
                "Сохраните разметку четырёх углов площадки: {video}"
            ))
        })
}
fn calibration_source_matches(record: &Value, source_revision: &str) -> bool {
    record
        .get("camera_calibration")
        .is_none_or(|value| value["source_revision"].as_str() == Some(source_revision))
}

fn save_camera_calibration(
    record: &mut Value,
    source_revision: &str,
    dimensions: [u32; 2],
) -> Result<(), storage::ApiError> {
    let Some(snapshot) = geometry_snapshot(record)? else {
        record
            .as_object_mut()
            .ok_or_else(|| storage::bad_request("Invalid video edit"))?
            .remove("camera_calibration");
        return Ok(());
    };
    let Some(transform) = snapshot.transform else {
        record
            .as_object_mut()
            .ok_or_else(|| storage::bad_request("Invalid video edit"))?
            .remove("camera_calibration");
        return Ok(());
    };
    let transform = transform.with_camera_dimensions(dimensions);
    record["camera_calibration"] = json!({
        "source_revision":source_revision,
        "geometry_revision":snapshot.revision,
        "transform":transform.calibration()
    });
    Ok(())
}

#[derive(Clone, Debug)]
pub(crate) struct SpatialSnapshot {
    pub(crate) transform: volley_core::court_geometry::CourtTransform,
    pub(crate) revision: String,
    pub(crate) net_height_m: Option<f64>,
    pub(crate) net_marked: bool,
}

fn spatial_from_record(
    record: &Value,
    source_revision: &str,
    dimensions: [u32; 2],
) -> Result<Option<SpatialSnapshot>, storage::ApiError> {
    let Some(snapshot) = geometry_snapshot(record)? else {
        return Ok(None);
    };
    let Some(transform) = snapshot.transform else {
        return Ok(None);
    };
    if !calibration_source_matches(record, source_revision) {
        return Ok(None);
    }
    let transform = if let Some(saved) = record.get("camera_calibration") {
        if saved["geometry_revision"].as_str() != Some(snapshot.revision.as_str())
            || saved["transform"]["camera_dimensions"] != json!(dimensions)
        {
            return Ok(None);
        }
        let corners = serde_json::from_value(record["court"].clone())
            .map_err(|_| storage::bad_request("Invalid saved court"))?;
        let calibration = serde_json::from_value(saved["transform"].clone())
            .map_err(|_| storage::bad_request("Invalid saved camera calibration"))?;
        let Some(restored) = volley_core::court_geometry::CourtTransform::from_calibration(
            corners,
            snapshot.net,
            calibration,
        ) else {
            return Ok(None);
        };
        restored
    } else {
        transform.with_camera_dimensions(dimensions)
    };
    let bytes = serde_json::to_vec(&json!({"version":1,"source_revision":source_revision,"geometry_revision":snapshot.revision,"calibration":transform.calibration()}))
        .map_err(|e| storage::internal(format!("Spatial revision: {e}")))?;
    let net_height_m = transform.estimated_net_height();
    Ok(Some(SpatialSnapshot {
        transform,
        revision: crate::versioned_store::revision(Some(&bytes)),
        net_height_m,
        net_marked: snapshot.net.is_some(),
    }))
}

pub(crate) fn spatial_snapshot(
    state: &AppState,
    project_id: &str,
    video: &str,
) -> Result<Option<SpatialSnapshot>, storage::ApiError> {
    let path = edit_path(state, project_id, video)?;
    if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink() || !m.is_file()) {
        return Err(storage::bad_request("Unsafe spatial calibration file"));
    }
    let Some(record) = storage::read_json(&path)? else {
        return Ok(None);
    };
    if record["schema"] != "volley-video-edit/1"
        || record["project_id"] != project_id
        || record["video"] != video
    {
        return Err(storage::bad_request(
            "Spatial calibration belongs to another source",
        ));
    }
    let revision = with_revision(state, record.clone())?;
    let dimensions = if let Some(saved) = record.get("camera_calibration") {
        serde_json::from_value(saved["transform"]["camera_dimensions"].clone())
            .map_err(|_| storage::bad_request("Invalid saved camera dimensions"))?
    } else {
        let source = edit_source(state, project_id, video)?;
        let info = volley_media::probe(&source).map_err(storage::bad_request)?;
        [info.width, info.height]
    };
    spatial_from_record(
        &record,
        revision["source_revision"]
            .as_str()
            .ok_or_else(|| storage::internal("Missing source revision"))?,
        dimensions,
    )
}

fn geometry_snapshot(record: &Value) -> Result<Option<CourtSnapshot>, storage::ApiError> {
    let points: Vec<[f64; 2]> = serde_json::from_value(record["court"].clone())
        .map_err(|_| storage::bad_request("Invalid saved court coordinates"))?;
    let net: Option<[[f64; 2]; 2]> = serde_json::from_value(record["net"].clone())
        .map_err(|_| storage::bad_request("Invalid saved net coordinates"))?;
    if !court_is_valid(&points) || !volley_core::court_geometry::valid_net(net) {
        return Err(storage::bad_request("Invalid saved court or net"));
    }
    if points.is_empty() && net.is_none() {
        return Ok(None);
    }
    let transform = if points.is_empty() {
        None
    } else {
        let corners: [[f64; 2]; 4] = points
            .clone()
            .try_into()
            .map_err(|_| storage::bad_request("Court calibration requires four corners"))?;
        Some(
            volley_core::court_geometry::CourtTransform::new(corners)
                .and_then(|court| court.with_net(net))
                .map_err(storage::bad_request)?,
        )
    };
    let bytes = serde_json::to_vec(&json!({"version":2,"court":points,"net":net,
        "geometry_source":record["geometry_source"]}))
    .map_err(|e| storage::internal(format!("Serialize court revision: {e}")))?;
    Ok(Some(CourtSnapshot {
        transform,
        net,
        revision: crate::versioned_store::revision(Some(&bytes)),
    }))
}
