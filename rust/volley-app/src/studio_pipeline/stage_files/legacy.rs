use super::*;

struct Snapshot {
    files: Value,
    versions: Value,
}

fn snapshots() -> &'static [Snapshot] {
    static SNAPSHOTS: OnceLock<Vec<Snapshot>> = OnceLock::new();
    SNAPSHOTS.get_or_init(|| {
        let base: Value = serde_json::from_str(include_str!("legacy.json")).unwrap();
        let mut rows = Vec::new();
        for revision in std::iter::once(&Value::Null).chain(base["previous"].as_array().unwrap()) {
            let mut files = base["files"].clone();
            for stage in files.as_object_mut().unwrap().values_mut() {
                for (path, hash) in stage.as_object_mut().unwrap() {
                    if let Some(old) = revision["files"].get(path) {
                        *hash = old.clone();
                    }
                }
            }
            let mut versions = base["versions"].clone();
            if let Some(changes) = revision["versions"].as_object() {
                versions.as_object_mut().unwrap().extend(changes.clone());
            }
            rows.push(Snapshot { files, versions });
        }
        rows
    })
}

fn with_models(mut files: Value, models: &Value) -> Value {
    for &(id, _, _) in STAGES {
        if !files[id].is_object() {
            files[id] = json!({"missing_legacy_stage":null});
        }
        if let Some(entries) = models[id].as_object() {
            files[id].as_object_mut().unwrap().extend(entries.clone());
        }
    }
    files
}

fn settings(saved: &Value) -> Value {
    json!({
        "analysis_range":saved["analysis_range"],
        "court_revision":saved["court_revision"],
        "profile":saved["profile"]
    })
}

pub(super) fn compare(saved: &mut Value, current: &Value) {
    if !saved["stage_algorithm_versions"].is_null()
        || !current["stage_algorithm_versions"].is_object()
        || !saved["stage_cache_keys"].is_object()
        || !saved["stage_checksums"].is_object()
        || saved["stage_settings_version"] != 1
    {
        return;
    }
    let models = &current["stage_model_digests"];
    let mut keys = json!({});
    let mut cards = json!({});
    for snapshot in snapshots() {
        let mut expected = settings(saved);
        record_keys(with_models(snapshot.files.clone(), models), &mut expected);
        let mut compatible = settings(saved);
        record_keys(
            with_models(algorithm_inputs(&snapshot.versions), models),
            &mut compatible,
        );
        for &(id, _, _) in STAGES {
            if matches_stage(saved, &expected, id) {
                keys[id] = compatible["stage_cache_keys"][id].clone();
                if let Some(sum) = compatible["stage_checksums"].get(id) {
                    cards[id] = sum.clone();
                }
            }
        }
    }
    saved["stage_cache_keys"] = keys;
    saved["stage_checksums"] = cards;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verified_legacy_inputs_preserve_detection_cache_but_never_upgrade_an_old_roster() {
        let mut current =
            json!({"profile":{"gpu":GpuProfile::default(),"post":PostProfile::default()}});
        let mut inputs = algorithm_inputs(&snapshots()[0].versions);
        inputs["ball"]["models/ball.onnx"] = json!("a".repeat(64));
        record_files(inputs.clone(), &mut current);
        for snapshot in snapshots() {
            let mut old = settings(&current);
            record_keys(
                with_models(snapshot.files.clone(), &current["stage_model_digests"]),
                &mut old,
            );
            let mut compared = old.clone();
            prepare_comparison(&mut compared, &current);
            assert!(matches_stage(&compared, &current, "players"));
            assert!(matches_stage(&compared, &current, "fusion"));
            let roster_matches =
                snapshot.versions["boxes"] == current["stage_algorithm_versions"]["boxes"];
            assert_eq!(matches_stage(&compared, &current, "boxes"), roster_matches);
            assert_eq!(matches_stage(&compared, &current, "pose"), roster_matches);
            let mut changed = current.clone();
            let mut new_model = inputs.clone();
            new_model["ball"]["models/ball.onnx"] = json!("b".repeat(64));
            record_files(new_model, &mut changed);
            let mut incompatible = old.clone();
            prepare_comparison(&mut incompatible, &changed);
            assert!(!matches_stage(&incompatible, &changed, "ball"));
            for field in ["stage_cache_keys", "stage_checksums"] {
                let mut damaged = old.clone();
                damaged[field]["ball"] = json!("f".repeat(64));
                prepare_comparison(&mut damaged, &current);
                assert!(!matches_stage(&damaged, &current, "ball"));
                assert!(!matches_stage(&damaged, &current, "players"));
            }
        }
    }
}
