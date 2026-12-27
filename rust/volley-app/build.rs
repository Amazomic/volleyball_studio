use std::{env, fs, path::Path, process::Command};

fn git_output(repo: &Path, args: &[&str], git_dir: Option<(&Path, &Path)>) -> Option<String> {
    let mut command = Command::new("git");
    if let Some((dir, worktree)) = git_dir {
        command
            .arg("--git-dir")
            .arg(dir)
            .arg("--work-tree")
            .arg(worktree);
    }
    let output = command.arg("-C").arg(repo).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8(output.stdout).ok()?.trim().to_owned())
}

fn git(repo: &Path, args: &[&str]) -> Option<String> {
    if let Some(result) = git_output(repo, args, None) {
        return Some(result);
    }

    let root = repo
        .ancestors()
        .find(|ancestor| ancestor.join(".git").is_file())?;
    let pointer = fs::read_to_string(root.join(".git")).ok()?;
    let raw_git_dir = pointer.trim().strip_prefix("gitdir: ")?.trim();
    let git_dir = if Path::new(raw_git_dir).is_absolute() {
        std::path::PathBuf::from(raw_git_dir)
    } else if raw_git_dir.len() >= 3
        && raw_git_dir.as_bytes()[0].is_ascii_alphabetic()
        && raw_git_dir.as_bytes()[1] == b':'
        && matches!(raw_git_dir.as_bytes()[2], b'/' | b'\\')
    {
        let output = Command::new("wslpath")
            .args(["-u", raw_git_dir])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        std::path::PathBuf::from(String::from_utf8(output.stdout).ok()?.trim())
    } else {
        root.join(raw_git_dir)
    };
    let git_dir = git_dir.canonicalize().ok()?;
    git_output(repo, args, Some((&git_dir, root)))
}

fn stage_manifest() {
    use sha2::{Digest, Sha256};
    println!("cargo:rerun-if-changed=static/studio_tabs.js");
    let ui = fs::read_to_string("static/studio_tabs.js").unwrap();
    let graph = ui
        .split_once("const pipelineStages=")
        .unwrap()
        .1
        .split_once(';')
        .unwrap()
        .0;
    let rows: Vec<serde_json::Value> = serde_json::from_str(graph).expect("Invalid pipelineStages");
    let mut registry = std::collections::BTreeSet::new();
    let mut data = String::from("&[");
    for (stage, dependencies, sources) in [
    ("video", "", "volley-media/src/preparation.rs volley-app/src/preparation.rs volley-media/src/frame_windows.rs"),
    ("ball", "video", "volley-inference/src/lib.rs volley-inference/src/decode.rs volley-inference/src/gpu_preprocess.rs volley-inference/src/gpu_preprocess.cu volley-inference/src/cuda_input.rs volley-media/src/nvdec.rs volley-media/src/raw_decoder.rs volley-media/src/raw_decoder/shared.rs volley-media/src/raw_decoder/shared/backend.rs volley-app/src/inference_stream.rs volley-app/src/inference_full.rs volley-app/src/inference_full/joint.rs volley-app/src/inference_full/joint/zero_copy.rs"),
    ("ball_stabilizer", "ball", "volley-app/src/cpu_touches/ball_replay.rs volley-app/src/cpu_retrack/ball_track.rs volley-core/src/ball_interpolation.rs volley-core/src/ball_interpolation/flight_estimation.rs volley-core/src/motion.rs"),
    ("touch_detector", "ball_stabilizer", "volley-app/src/cpu_touches/primary_contacts.rs volley-core/src/motion/touch_detector.rs volley-core/src/touch_pipeline.rs volley-core/src/touch_pipeline/geometry.rs volley-core/src/touch_pipeline/ball_continuity.rs volley-core/src/touch_pipeline/ball_continuity/leading_ball.rs"),
    ("serve_detector", "ball_stabilizer", "volley-core/src/rally_reconstruction/serve_flight.rs volley-core/src/court_geometry.rs"),
    ("net_detector", "touch_detector", "volley-app/src/cpu_touches/ground_stage.rs volley-core/src/motion.rs volley-core/src/court_geometry.rs volley-core/src/rally_reconstruction.rs"),
    ("sand_detector", "touch_detector", "volley-app/src/cpu_touches/ground_stage.rs volley-core/src/motion/ground_detector.rs volley-core/src/court_geometry.rs"),
    ("under_net_detector", "ball_stabilizer", "volley-core/src/rally_reconstruction/under_net.rs volley-core/src/court_geometry.rs"),
    ("ball_hold_detector", "ball_stabilizer", "volley-core/src/rally_reconstruction/ball_hold.rs"),
    ("rallies", "serve_detector net_detector sand_detector under_net_detector ball_hold_detector", "volley-app/src/inference_full/joint/rally_mask.rs volley-core/src/rally_reconstruction.rs volley-app/src/studio_pipeline/primary_scope.rs"),
    ("players", "rallies", "volley-inference/src/person.rs volley-inference/src/gpu_preprocess.rs volley-inference/src/gpu_preprocess.cu volley-inference/src/cuda_input.rs volley-app/src/inference_full/joint/zero_copy.rs"),
    ("fusion", "players", "volley-core/src/fusion.rs volley-app/src/inference_fusion.rs volley-app/src/inference_evidence.rs"),
    ("boxes", "players", "volley-app/src/rally_handoff.rs volley-core/src/tracker.rs volley-core/src/tracker/association.rs volley-core/src/tracker/bytetrack.rs volley-core/src/tracker/confirmation.rs volley-app/src/cpu_retrack/gap_interpolation.rs volley-app/src/cpu_retrack/occlusion.rs volley-app/src/cpu_retrack/track_stitch.rs"),
    ("pose", "boxes", "volley-inference/src/pose.rs volley-app/src/pose_inference.rs volley-app/src/pose_inference/stream.rs volley-app/src/cpu_retrack/pose_refinement.rs volley-app/src/cpu_retrack/pose_refinement/early.rs"),
    ("tracking", "fusion pose", "volley-app/src/cpu_retrack.rs volley-app/src/cpu_retrack/pose_source.rs volley-core/src/tracker/pose_matching.rs"),
    ("touches", "tracking", "volley-app/src/court_touch.rs volley-app/src/cpu_touches.rs volley-app/src/cpu_touches/ball_replay.rs volley-app/src/cpu_touches/contact_sequence.rs volley-app/src/cpu_touches/ground_stage.rs volley-app/src/cpu_touches/pose_attribution.rs volley-app/src/cpu_touches/primary_contacts.rs volley-app/src/cpu_touches/publication.rs volley-app/src/cpu_touches/serve.rs volley-app/src/cpu_touches/stream.rs volley-core/src/pose_classification.rs volley-core/src/pose_contact.rs volley-core/src/touch_pipeline/attribution.rs volley-core/src/touch_pipeline/player_gap.rs volley-core/src/touch_pipeline/pose_motion.rs volley-core/src/rally_contact_context.rs"),
    ("rally_score", "touches", "volley-core/src/rally_score.rs volley-app/src/cpu_rallies.rs"),
    ("publish", "rally_score", "volley-app/src/cpu_rallies.rs volley-app/src/native_rally_evidence.rs"),
    ("spatial_reconstruction", "publish", "volley-app/src/native_preview_overlay.rs volley-app/src/native_preview_overlay/team_sides.rs volley-app/src/native_preview_overlay/continuity.rs volley-core/src/ball_flight.rs volley-core/src/court_geometry.rs"),
    ("identity", "publish", "volley-app/src/native_player_tracks/reid_handlers.rs volley-app/src/native_player_tracks/photos.rs volley-app/src/native_player_tracks/trajectory.rs volley-inference/src/reid_openvino.rs volley-core/src/reid.rs volley-core/src/reid/tracklet_stitch.rs volley-app/src/reid_native.rs volley-app/src/native_reid_cache.rs volley-app/src/native_player_tracks.rs volley-app/src/native_player_tracks/assignments.rs volley-app/src/native_player_tracks/embedding_jobs.rs volley-app/src/native_player_tracks/photo_comparison.rs volley-app/src/native_player_tracks/reference_store.rs volley-app/src/native_player_tracks/reference_refresh.rs volley-app/src/native_player_tracks/shared_crops.rs volley-app/src/native_player_tracks/source_index.rs volley-app/src/native_player_tracks/photo_samples.rs volley-app/src/native_player_tracks/continuity.rs"),
    ("cache", "", "volley-app/src/studio_pipeline/lineage.rs volley-app/src/studio_pipeline/execution.rs volley-app/src/studio_pipeline/stage_files.rs"),
    ] {
        assert!(dependencies.split_whitespace().all(|parent|registry.contains(parent)), "Missing or unordered dependency of {stage}");
        assert!(registry.insert(stage) && !sources.is_empty(),"Invalid stage {stage}");
        data.push_str(&format!("({stage:?},{dependencies:?},&["));
        for source in sources.split_whitespace() {
            let path = Path::new("..").join(source);
            println!("cargo:rerun-if-changed={}", path.display());
            let bytes = fs::read(&path).unwrap_or_else(|e| panic!("{source}: {e}"));
            data.push_str(&format!("({source:?},\"{:x}\"),", Sha256::digest(bytes)));
        }
        data.push_str("]),");
    }
    let mut graph_data = String::from("&[");
    let mut ids = std::collections::BTreeSet::new();
    for row in &rows {
        let id = row[0].as_str().unwrap();
        let phase = row[3].as_u64().unwrap();
        let parent = row[4].as_str().unwrap_or(id);
        assert!(
            ids.insert(id) && registry.contains(id),
            "Missing files or duplicate graph stage: {id}"
        );
        assert!(
            rows.iter()
                .any(|r| r[0] == parent && r[3] == phase && r[4].is_null()),
            "Invalid parent of {id}"
        );
        graph_data.push_str(&format!("({id:?},{phase},{parent:?}),"));
    }
    graph_data.push(']');
    fs::write(
        Path::new(&env::var_os("OUT_DIR").unwrap()).join("graph.rs"),
        graph_data,
    )
    .unwrap();
    data.push(']');
    fs::write(
        Path::new(&env::var_os("OUT_DIR").unwrap()).join("stages.rs"),
        data,
    )
    .unwrap();
}

fn main() {
    stage_manifest();
    let manifest = std::path::PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let Some(root) = git(&manifest, &["rev-parse", "--show-toplevel"]) else {
        return;
    };
    let root = std::path::PathBuf::from(root);
    if !root.join(".git").exists() {
        return;
    }
    let Some(remote) = git(&manifest, &["remote", "get-url", "origin"]) else {
        return;
    };
    if !remote.contains("github.com/") && !remote.contains("github.com:") {
        return;
    }
    let Some(sha) = git(&manifest, &["rev-parse", "HEAD"]) else {
        return;
    };
    if sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return;
    }
    println!("cargo:rustc-env=VOLLEY_BUILD_GIT_SHA={sha}");
    println!("cargo:rustc-env=VOLLEY_BUILD_GIT_ROOT={}", root.display());

    if let Some(git_dir) = git(&manifest, &["rev-parse", "--absolute-git-dir"]) {
        let git_dir = std::path::PathBuf::from(git_dir);
        let head = git_dir.join("HEAD");
        println!("cargo:rerun-if-changed={}", head.display());
        if let Ok(reference) = fs::read_to_string(head) {
            if let Some(reference) = reference.trim().strip_prefix("ref: ") {
                println!(
                    "cargo:rerun-if-changed={}",
                    git_dir.join(reference).display()
                );
            }
        }
        println!(
            "cargo:rerun-if-changed={}",
            git_dir.join("packed-refs").display()
        );
    }
}
