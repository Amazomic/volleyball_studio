use super::*;

type Stage = (
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str)],
);
const STAGES: &[Stage] = include!(concat!(env!("OUT_DIR"), "/stages.rs"));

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

fn sources() -> Value {
    let mut files = json!({});
    for &(id, _, paths) in STAGES {
        for &(name, hash) in paths {
            files[id][name] = json!(hash);
        }
    }
    files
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
    let mut files = sources();
    for (stage, file) in model_files(&gpu) {
        files[stage][format!("models/{file}")] = Value::Null;
    }
    Json(names(&files))
}

fn names(files: &Value) -> Value {
    let mut out = json!({});
    for &(stage, _, _) in STAGES {
        out[stage] = json!(files[stage].as_object().unwrap().keys().collect::<Vec<_>>());
    }
    out
}

pub(super) fn record(repo: &Path, gpu: &GpuProfile, status: &mut Value) {
    let mut files = sources();
    for (stage, file) in model_files(gpu) {
        if stage == "pose" && !gpu.pose_enabled {
            continue;
        }
        if file.ends_with("batch16.onnx") && !repo.join("models").join(file).exists() {
            continue;
        }
        files[stage][format!("models/{file}")] =
            json!(inference_full::model_digest(repo, file).ok());
    }
    status["stage_files"] = names(&files);
    status["stage_checksums"] = checksums(&files);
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
    current[stage]
        .as_str()
        .is_some_and(volley_core::contracts::sha256)
        && saved["stage_checksums"][stage] == current[stage]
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
    checksums(&sources())
}

pub(crate) fn spatial_key() -> &'static str {
    static KEY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    KEY.get_or_init(|| {
        checksums(&sources())["spatial_reconstruction"]
            .as_str()
            .unwrap()
            .to_owned()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn catalog_has_sources_for_each_graph_stage() {
        let files = sources();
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
        assert!(!matches_stage(&Value::Null, &last, "ball"));
        let mut saved = json!({"stage_checksums":last});
        assert!(matches_stage(&saved, &last, "publish"));
        saved["stage_checksums"]["touch_detector"] = Value::Null;
        assert!(matches_stage(&saved, &last, "ball"));
        assert!(!matches_stage(&saved, &last, "publish"));
    }
}
