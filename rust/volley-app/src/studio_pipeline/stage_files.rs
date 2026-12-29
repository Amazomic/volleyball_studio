use super::*;

type Stage = (&'static str, &'static str, &'static [&'static str]);
const STAGES: &[Stage] = include!(concat!(env!("OUT_DIR"), "/stages.rs"));

pub(super) const GRAPH: &[(&str, u8, &str)] = include!(concat!(env!("OUT_DIR"), "/graph.rs"));

fn model_files(gpu: &GpuProfile) -> [(&'static str, &'static str); 7] {
    let memory = gpu.gpu_memory_limit_mb / if gpu.pose_enabled { 3 } else { 2 };
    [
        ("ball", "VballNetV4c_seq9_grayscale_20260908_213829.onnx"),
        ("ball", "VballNetV4c_seq9_grayscale_20260908_213829.json"),
        (
            "players",
            volley_inference::person::PersonEngine::primary_model_file(gpu.person_detector, memory),
        ),
        ("pose", volley_inference::pose::MODEL_FILE),
        (
            "identity",
            "openvino/person-reidentification-retail-0287.xml",
        ),
        (
            "identity",
            "openvino/person-reidentification-retail-0287.bin",
        ),
        (
            "identity",
            "openvino/person-reidentification-retail-0287-batch16.onnx",
        ),
    ]
}

mod legacy;

fn algorithms() -> Value {
    use volley_core::{
        ball_interpolation, court_geometry, motion, pose_classification, rally_reconstruction,
        rally_score, touch_pipeline,
    };
    json!({
        "video": ["original_display_30fps_v1"],
        "ball": ["vballnet_v4c_grayscale_seq9_v1"],
        "ball_stabilizer": [ball_interpolation::BALL_STABILIZER_ALGORITHM_VERSION],
        "touch_detector": [touch_pipeline::TRAJECTORY_DETECTOR_VERSION],
        "serve_detector": [rally_reconstruction::serve_flight::SERVE_FLIGHT_VERSION],
        "net_detector": [motion::TERMINAL_NET_RETURN_VERSION],
        "sand_detector": [motion::GROUND_DETECTOR_VERSION],
        "under_net_detector": [rally_reconstruction::under_net::UNDER_NET_VERSION],
        "ball_hold_detector": [rally_reconstruction::ball_hold::BALL_HOLD_VERSION],
        "rallies": [cpu_retrack::ball_track::MOVEMENT_FILTER_VERSION, inference_full::GAMEPLAY_CONTACT_FILTER_VERSION, "ground_ends_rally_v10"],
        "players": ["rfdetr_original30_direct_model_pixels_v1"],
        "fusion": ["raw_candidates_fused_v1"],
        "boxes": [cpu_retrack::TRACK_ASSOCIATION_VERSION, cpu_retrack::PLAYER_INTERPOLATION_VERSION],
        "pose": [cpu_retrack::POSE_REFINEMENT_POLICY],
        "tracking": ["measured_pose_attached_to_stable_track_id_v1"],
        "touches": ["vballnet_touch_detector_v10", cpu_touches::INITIAL_SERVE_ATTRIBUTION_VERSION, crate::court_touch::TOUCH_SIDE_ATTRIBUTION_VERSION, pose_classification::ACTION_PREDICTION_POLICY_VERSION, cpu_retrack::ball_track::LOCAL_POLICY],
        "rally_score": [rally_score::RALLY_SCORE_VERSION, court_geometry::TEAM_SIDE_VERSION],
        "publish": ["primary_detector_contacts_v6"],
        "spatial_reconstruction": [crate::native_preview_overlay::SPATIAL_CACHE_VERSION],
        "identity": ["track_photo_consensus_v1"],
        "cache": ["stage_keys_v2"]
    })
}

fn algorithm_inputs(versions: &Value) -> Value {
    let mut inputs = json!({});
    for &(id, _, _) in STAGES {
        inputs[id][format!("algorithm/{id}")] = versions[id].clone();
    }
    inputs
}

fn stage_inputs() -> Value {
    algorithm_inputs(&algorithms())
}

fn catalog_files(inputs: &Value) -> Value {
    let mut files = json!({});
    for &(id, _, paths) in STAGES {
        for &path in paths {
            files[id][path] = Value::Null;
        }
        for path in inputs[id]
            .as_object()
            .unwrap()
            .keys()
            .filter(|name| name.starts_with("models/"))
        {
            files[id][path] = Value::Null;
        }
    }
    names(&card_files(files))
}

pub(crate) async fn catalog(
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Json<Value> {
    let mut gpu = GpuProfile::default();
    if params.get("detector").is_some_and(|s| s == "rfdetr-large") {
        gpu.person_detector = DetectorVariant::RfDetrLarge;
    }
    if let Some(memory) = params.get("memory").and_then(|n| n.parse().ok()) {
        gpu.gpu_memory_limit_mb = memory;
    }
    gpu.pose_enabled = params.get("pose").is_none_or(|s| s != "false");
    let mut files = stage_inputs();
    for (stage, file) in model_files(&gpu) {
        files[stage][format!("models/{file}")] = Value::Null;
    }
    Json(catalog_files(&files))
}

fn names(files: &Value) -> Value {
    let mut out = json!({});
    for &(stage, _, _) in STAGES {
        out[stage] = json!(files[stage].as_object().unwrap().keys().collect::<Vec<_>>());
    }
    out
}

pub(super) fn record(repo: &Path, gpu: &GpuProfile, status: &mut Value) {
    record_with(repo, gpu, status, |file| {
        inference_full::model_digest(repo, file).ok()
    })
}

pub(super) fn record_with(
    repo: &Path,
    gpu: &GpuProfile,
    status: &mut Value,
    digest: impl Fn(&str) -> Option<String>,
) {
    let mut files = stage_inputs();
    for (stage, file) in model_files(gpu) {
        if stage == "pose" && !gpu.pose_enabled {
            continue;
        }
        if file.ends_with("batch16.onnx") && !repo.join("models").join(file).exists() {
            continue;
        }
        files[stage][format!("models/{file}")] = json!(digest(file));
    }
    record_files(files, status);
}

fn card_files(mut files: Value) -> Value {
    for &(id, _, parent) in GRAPH {
        if id != parent {
            let nested = files[id].as_object().unwrap().clone();
            files[parent].as_object_mut().unwrap().extend(nested);
        }
    }
    files
}

fn record_files(files: Value, status: &mut Value) {
    status["stage_files"] = catalog_files(&files);
    let mut versions = json!({});
    let mut models = json!({});
    for &(id, _, _) in STAGES {
        versions[id] = files[id][format!("algorithm/{id}")].clone();
        for (path, hash) in files[id].as_object().unwrap() {
            if path.starts_with("models/") {
                models[id][path] = hash.clone();
            }
        }
    }
    status["stage_algorithm_versions"] = versions;
    status["stage_model_digests"] = models;
    record_keys(files, status);
}

fn record_keys(files: Value, status: &mut Value) {
    status["stage_cache_keys"] = checksums(&files);
    let cards = card_files(files);

    record_cards(&cards, GRAPH, status);
    status["stage_settings_version"] = Value::Null;
    include_settings(status);
}

fn stage_settings(status: &Value) -> [(&'static str, Value); 11] {
    let gpu = &status["profile"]["gpu"];
    let post = &status["profile"]["post"];
    [
        ("video", json!([status["analysis_range"]])),
        (
            "ball",
            json!([
                gpu["stride"],
                gpu["gpu_memory_limit_mb"],
                gpu["cpu_threads"]
            ]),
        ),
        ("ball_stabilizer", post["ball_stabilizer"].clone()),
        (
            "rallies",
            json!([gpu["primary_rallies"], status["court_revision"]]),
        ),
        (
            "players",
            json!([
                gpu["person_detector"],
                gpu["pose_stride"],
                gpu["touch_pose_stride"],
                gpu["background_pose_stride"]
            ]),
        ),
        (
            "boxes",
            json!([post["tracking"], post["interpolate_players"]]),
        ),
        (
            "pose",
            json!([
                gpu["pose_enabled"],
                gpu["pose_mode"],
                post["interpolate_pose"],
                gpu["parallel_rally_poses"]
            ]),
        ),
        (
            "tracking",
            json!([post["tracking"], post["interpolate_players"]]),
        ),
        (
            "touches",
            json!([
                post["touches"],
                post["pose_classification"],
                post["rallies"]
            ]),
        ),
        ("rally_score", post["rallies"].clone()),
        (
            "identity",
            json!([
                post["auto_assign_threshold_percent"],
                post["reid_device"],
                post["reid_buffer_mib"]
            ]),
        ),
    ]
}

pub(crate) fn clear_deleted(
    project: &Path,
    project_id: &str,
    names: &Value,
    detached: impl Fn(&Value) -> bool,
) -> Result<(), ApiError> {
    let root = project.join("native_studio_pipelines");
    for id in history_ids(&root)? {
        let path = status_path(&root, &id)?;
        let Ok(Some(mut row)) = storage::read_json(&path) else {
            continue;
        };
        if row["schema"] != SCHEMA
            || row["project_id"] != project_id
            || row["id"] != id
            || !(lineage::deleted_launch(names, &id, &row)
                || (row["queue_id"].is_null() && detached(&row)))
        {
            continue;
        }
        let fields = row.as_object_mut().unwrap();
        let before = fields.len();
        for key in [
            "stage_checksums",
            "stage_cache_keys",
            "stage_settings_version",
            "stage_algorithm_versions",
            "stage_model_digests",
            "stage_files",
            "stage_phases",
        ] {
            fields.remove(key);
        }
        if fields.len() != before {
            storage::write_json_atomic(&path, &row)?;
        }
    }
    Ok(())
}

pub(super) fn project_changes(root: &Path, request: &StartRequest) -> Result<Value, ApiError> {
    let Some(AnalysisBaseline::Launch(id)) = &request.baseline else {
        return Ok(json!([]));
    };
    let rows = read_queue_rows(root, &request.project_id, id)?;
    let project = root
        .parent()
        .ok_or_else(|| storage::bad_request("Нет проекта"))?;
    let names =
        storage::read_json(&project.join("native_analysis_names.json"))?.unwrap_or_default();
    if rows
        .iter()
        .any(|row| lineage::deleted_launch(&names, id, row))
    {
        return Err(storage::conflict(
            "Выбранный анализ удалён. Обновите список анализов.",
        ));
    }
    let current = stage_settings(&json!({"profile":{"gpu":request.gpu,"post":request.post}}));
    let mut changed = BTreeSet::new();
    for row in rows {
        let previous = stage_settings(&json!({"profile":row["profile"]}));
        for ((stage, params), (_, saved)) in current.iter().zip(previous) {
            if params != &saved {
                changed.insert(*stage);
            }
        }
    }
    Ok(json!(changed))
}

pub(super) fn include_settings(status: &mut Value) {
    if !status["stage_cache_keys"].is_object()
        || !status["profile"].is_object()
        || !status["stage_settings_version"].is_null()
    {
        return;
    }
    let settings = stage_settings(status);
    for (stage, params) in settings {
        for field in ["stage_cache_keys", "stage_checksums"] {
            if let Some(hash) = status[field][stage].as_str() {
                status[field][stage] = json!(format!(
                    "{:x}",
                    Sha256::digest(serde_json::to_vec(&(hash, &params)).unwrap())
                ));
            }
        }
    }
    let keys = &mut status["stage_cache_keys"];
    for &(id, parents, _) in STAGES {
        if parents.is_empty() || !keys[id].is_string() {
            continue;
        }
        let inputs = parents
            .split_whitespace()
            .map(|parent| &keys[parent])
            .collect::<Vec<_>>();
        let digest = Sha256::digest(serde_json::to_vec(&(&keys[id], inputs)).unwrap());
        keys[id] = json!(format!("{digest:x}"));
    }
    status["stage_settings_version"] = json!(1);
}

fn record_cards(cards: &Value, graph: &[(&str, u8, &str)], status: &mut Value) {
    let mut phases = std::collections::BTreeMap::<u8, Vec<&str>>::new();
    let mut sums = json!({});
    for &(id, phase, parent) in graph {
        if id != parent {
            continue;
        }
        phases.entry(phase).or_default().push(id);
        sums[id] = if cards[id].as_object().unwrap().values().any(Value::is_null) {
            Value::Null
        } else {
            json!(format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&cards[id]).unwrap())
            ))
        };
    }
    status["stage_phases"] = json!(phases);
    status["stage_checksums"] = sums;
}

fn cache_keys(status: &Value) -> &Value {
    status
        .get("stage_cache_keys")
        .unwrap_or(&status["stage_checksums"])
}

pub(super) fn prepare_comparison(saved: &mut Value, current: &Value) {
    include_settings(saved);
    legacy::compare(saved, current);
}

pub(super) fn inherit_primary(status: &mut Value, source: &Value) {
    for &(id, phase, parent) in GRAPH {
        if phase != 1 {
            continue;
        }
        status["stage_files"][id] = source["stage_files"][id].clone();
        status["stage_cache_keys"][id] = cache_keys(source)[id].clone();
        if id == parent {
            status["stage_checksums"][id] = if source["stage_cache_keys"].is_object() {
                source["stage_checksums"][id].clone()
            } else {
                Value::Null
            };
        }
    }
    status["stage_cache_keys"]["fusion"] = cache_keys(source)["fusion"].clone();
}

fn checksums(files: &Value) -> Value {
    let mut out = json!({});
    for &(stage, deps, _) in STAGES {
        let inputs = deps
            .split_whitespace()
            .map(|id| &out[id])
            .collect::<Vec<_>>();
        let invalid = inputs.iter().any(|v| v.is_null())
            || files[stage]
                .as_object()
                .is_some_and(|m| m.values().any(Value::is_null));
        let hash = if invalid {
            Value::Null
        } else {
            json!(format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&(stage, &files[stage], inputs)).unwrap())
            ))
        };
        out[stage] = hash;
    }
    out
}

pub(super) fn matches_stage(saved: &Value, current: &Value, stage: &str) -> bool {
    if current["project_changed_stages"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|id| id == stage))
    {
        return false;
    }
    let keys = cache_keys(current);
    let card = GRAPH
        .iter()
        .any(|&(id, _, parent)| id == stage && id == parent);
    keys[stage]
        .as_str()
        .is_some_and(volley_core::contracts::sha256)
        && cache_keys(saved)[stage] == keys[stage]
        && (!card
            || !saved["stage_cache_keys"].is_object()
            || (current["stage_checksums"][stage].is_string()
                && saved["stage_checksums"][stage] == current["stage_checksums"][stage]))
        && STAGES
            .iter()
            .find(|row| row.0 == stage)
            .is_some_and(|(_, parents, _)| {
                parents
                    .split_whitespace()
                    .all(|id| matches_stage(saved, current, id))
            })
}

#[cfg(test)]
pub(super) fn test_keys() -> Value {
    checksums(&stage_inputs())
}

pub(crate) fn spatial_key() -> &'static str {
    static KEY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    KEY.get_or_init(|| {
        checksums(&stage_inputs())["spatial_reconstruction"]
            .as_str()
            .unwrap()
            .to_owned()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stage_keys_track_algorithm_versions_independently_of_the_source_catalog() {
        let mut status = json!({});
        record_files(stage_inputs(), &mut status);
        assert_eq!(
            status["stage_algorithm_versions"]["boxes"][0],
            cpu_retrack::TRACK_ASSOCIATION_VERSION
        );
        assert_eq!(
            status["stage_algorithm_versions"]["ball_stabilizer"][0],
            volley_core::ball_interpolation::BALL_STABILIZER_ALGORITHM_VERSION
        );
        for &(id, _, _) in STAGES {
            assert!(
                status["stage_algorithm_versions"][id]
                    .as_array()
                    .is_some_and(|v| !v.is_empty()),
                "{id}"
            );
        }
    }

    #[test]
    fn each_algorithm_invalidates_only_itself_and_its_descendants() {
        let mut saved =
            json!({"profile":{"gpu":GpuProfile::default(),"post":PostProfile::default()}});
        record_files(stage_inputs(), &mut saved);
        for &(changed, _, _) in STAGES {
            let mut versions = algorithms();
            versions[changed] = json!(["new_algorithm"]);
            let mut current = saved.clone();
            record_files(algorithm_inputs(&versions), &mut current);
            let mut affected = BTreeSet::from([changed]);
            for &(id, parents, _) in STAGES {
                if parents
                    .split_whitespace()
                    .any(|parent| affected.contains(parent))
                {
                    affected.insert(id);
                }
                assert_eq!(
                    matches_stage(&saved, &current, id),
                    !affected.contains(id),
                    "changed {changed}, checking {id}"
                );
            }
        }
    }

    #[test]
    fn court_revision_is_a_rally_input_and_model_weights_are_local_to_the_detector() {
        let mut saved = json!({"court_revision":"a","profile":{"gpu":GpuProfile::default(),"post":PostProfile::default()}});
        let mut inputs = stage_inputs();
        inputs["players"]["models/players.onnx"] = json!("a".repeat(64));
        record_files(inputs.clone(), &mut saved);
        let mut edited = saved.clone();
        edited["court_revision"] = json!("b");
        record_files(inputs.clone(), &mut edited);
        for id in ["video", "ball", "ball_stabilizer", "touch_detector"] {
            assert!(matches_stage(&saved, &edited, id), "{id}");
        }
        assert!(!matches_stage(&saved, &edited, "rallies"));
        assert!(!matches_stage(&saved, &edited, "players"));
        let mut changed = saved.clone();
        inputs["players"]["models/players.onnx"] = json!("b".repeat(64));
        record_files(inputs, &mut changed);
        assert!(matches_stage(&saved, &changed, "rallies"));
        assert!(!matches_stage(&saved, &changed, "players"));
        assert!(!matches_stage(&saved, &changed, "boxes"));
    }

    #[test]
    fn settings_invalidate_only_dependent_stages() {
        let mut status =
            json!({"profile":{"gpu":GpuProfile::default(),"post":PostProfile::default()}});
        record_files(stage_inputs(), &mut status);
        let mut changed = status.clone();
        changed["profile"]["post"]["interpolate_players"] = json!(false);
        record_files(stage_inputs(), &mut changed);
        assert!(matches_stage(&status, &changed, "players"));
        assert_ne!(
            status["stage_checksums"]["boxes"],
            changed["stage_checksums"]["boxes"]
        );
        assert_ne!(
            status["stage_cache_keys"]["publish"],
            changed["stage_cache_keys"]["publish"]
        );
        assert!(!matches_stage(&status, &changed, "publish"));
        changed = status.clone();
        changed["profile"]["post"]["auto_assign_threshold_percent"] = json!(80);
        record_files(stage_inputs(), &mut changed);
        assert!(matches_stage(&status, &changed, "publish"));
        assert!(!matches_stage(&status, &changed, "identity"));
    }

    #[test]
    fn legacy_settings_and_all_profile_fields_are_checked() {
        let mut current =
            json!({"profile":{"gpu":GpuProfile::default(),"post":PostProfile::default()}});
        record_files(stage_inputs(), &mut current);
        let mut legacy = json!({});
        record_files(stage_inputs(), &mut legacy);
        legacy["profile"] = current["profile"].clone();
        include_settings(&mut legacy);
        assert!(matches_stage(&legacy, &current, "identity"));
        for group in ["gpu", "post"] {
            for field in current["profile"][group].as_object().unwrap().keys() {
                let mut changed = current.clone();
                changed["profile"][group][field] = if field == "reid_buffer_mib" {
                    json!(512)
                } else {
                    Value::Null
                };
                record_files(stage_inputs(), &mut changed);
                assert_ne!(
                    changed["stage_checksums"], current["stage_checksums"],
                    "{group}.{field}"
                );
                assert!(
                    !matches_stage(&changed, &current, "identity"),
                    "{group}.{field}"
                );
            }
        }
    }

    #[test]
    fn one_checksum_per_card_without_internal_operations() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().simple().to_string());
        let gpu = GpuProfile::default();
        for (_, name) in model_files(&gpu) {
            let path = root.join("models").join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, name).unwrap();
        }
        let mut status = json!({});
        record(&root, &gpu, &mut status);
        fs::remove_dir_all(root).unwrap();
        let keys = status["stage_checksums"].as_object().unwrap();
        let main = GRAPH
            .iter()
            .filter(|(id, _, parent)| id == parent)
            .collect::<Vec<_>>();
        assert_eq!(keys.len(), main.len());
        assert!(keys
            .values()
            .all(|key| key.as_str().is_some_and(volley_core::contracts::sha256)));
        assert!(!keys.contains_key("touch_detector") && !keys.contains_key("fusion"));
        for phase in [1, 2] {
            let ids = main
                .iter()
                .filter(|(_, row, _)| *row == phase)
                .map(|(id, _, _)| *id)
                .collect::<Vec<_>>();
            assert_eq!(status["stage_phases"][phase.to_string()], json!(ids));
        }
        let mut graph = GRAPH.to_vec();
        graph.retain(|(id, _, _)| *id != "pose");
        graph.push(("fusion", 2, "fusion"));
        let mut changed = json!({});
        record_cards(&card_files(stage_inputs()), &graph, &mut changed);
        assert!(changed["stage_checksums"]["pose"].is_null());
        assert!(changed["stage_checksums"]["fusion"].is_string());
        assert_eq!(
            changed["stage_phases"]["2"]
                .as_array()
                .unwrap()
                .last()
                .unwrap(),
            "fusion"
        );
    }

    #[test]
    fn unchanged_card_still_requires_all_current_inputs() {
        let mut files = stage_inputs();
        let mut old = json!({});
        record_files(files.clone(), &mut old);
        files["serve_detector"]["algorithm/serve_detector"] = json!(["new"]);
        let mut current = json!({});
        record_files(files, &mut current);
        assert_ne!(
            old["stage_checksums"]["rallies"],
            current["stage_checksums"]["rallies"]
        );
        assert_eq!(
            old["stage_checksums"]["players"],
            current["stage_checksums"]["players"]
        );
        assert!(matches_stage(&old, &current, "ball"));
        assert!(!matches_stage(&old, &current, "players"));
        assert!(!matches_stage(&old, &current, "publish"));
        let mut invalid = current.clone();
        invalid["stage_checksums"]["touches"] = Value::Null;
        assert!(matches_stage(&invalid, &current, "tracking"));
        assert!(!matches_stage(&invalid, &current, "publish"));
        assert!(matches_stage(&current, &current, "identity"));
    }

    #[test]
    fn catalog_has_sources_for_each_graph_stage() {
        let files = stage_inputs();
        let catalog = catalog_files(&files);
        let keys = checksums(&files);
        let ui = include_str!("../../static/studio_tabs.js");
        let graph = ui
            .split_once("const pipelineStages=[")
            .unwrap()
            .1
            .split_once("];")
            .unwrap()
            .0;
        for line in graph.lines().filter(|l| l.contains("[\"")) {
            let id = line.split('"').nth(1).unwrap();
            let sources = catalog[id].as_array().unwrap();
            assert!(!sources.is_empty(), "{id}");
            assert!(!sources
                .iter()
                .any(|s| s == "volley-core/src/court_geometry.rs"));
            assert!(
                files[id].as_object().is_some_and(|paths| !paths.is_empty()),
                "{id}"
            );
            assert!(
                keys[id]
                    .as_str()
                    .is_some_and(volley_core::contracts::sha256),
                "{id}"
            );
        }
    }

    #[test]
    fn stage_checksums_follow_dependencies() {
        let mut files = json!({"ball":{"model":"a"},"rallies":{"detector":"a"},"players":{"model":"a"},"touches":{"serve":"a"}});
        let before = checksums(&files);
        files["rallies"]["detector"] = json!("b");
        let after = checksums(&files);
        assert_eq!(before["ball"], after["ball"]);
        for id in [
            "rallies",
            "players",
            "tracking",
            "touches",
            "rally_score",
            "identity",
        ] {
            assert_ne!(before[id], after[id], "{id}");
        }
        files["touches"]["serve"] = json!("b");
        let last = checksums(&files);
        assert_eq!(after["tracking"], last["tracking"]);
        assert_ne!(after["publish"], last["publish"]);
        let last = json!({"stage_checksums":last});
        assert!(!matches_stage(&Value::Null, &last, "ball"));
        let mut saved = last.clone();
        assert!(matches_stage(&saved, &last, "publish"));
        saved["stage_checksums"]["touch_detector"] = Value::Null;
        assert!(matches_stage(&saved, &last, "ball"));
        assert!(!matches_stage(&saved, &last, "publish"));
    }
}
