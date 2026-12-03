#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use uuid::Uuid;

    fn record(root: &Path, folder: &str, id: &str, mut data: Value) {
        let (schema, field) = match folder {
            "native_gpu_runs" => ("volley-native-gpu-model-detections/1", "job_id"),
            "native_gpu_fusions" => ("volley-native-gpu-fusion/1", "fusion_id"),
            "native_cpu_replays" => ("volley-native-cpu-tracking/1", "replay_id"),
            "native_cpu_touch_runs" => ("volley-native-cpu-touch-proposals/1", "touch_id"),
            "native_cpu_rallies" => ("volley-native-cpu-rally-proposals/1", "rally_run_id"),
            "native_gpu_pose_runs" => ("volley-native-gpu-pose/1", "pose_run_id"),
            "native_cpu_ball_stabilizer" => {
                ("volley-native-stabilized-ball-trajectory/1", "artifact_id")
            }
            _ => panic!("unknown fixture"),
        };
        data["schema"] = json!(schema);
        data[field] = json!(id);
        data["project_id"] = json!("123456abcdef");
        data["video"] = json!("match.mp4");
        let path = root.join(folder).join(id);
        fs::create_dir_all(&path).unwrap();
        fs::write(
            path.join("manifest.json"),
            serde_json::to_vec(&data).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn deleting_project_launch_removes_owned_results_and_preserves_shared_results() {
        let root = std::env::temp_dir().join(format!("volley-launch-delete-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let launch = "11111111111111111111111111111111";
        let other_launch = "22222222222222222222222222222222";
        let fusion = "33333333333333333333333333333333";
        let shared_fusion = "44444444444444444444444444444444";
        let replay = "55555555555555555555555555555555";
        let rally = "66666666666666666666666666666666";
        let shared_rally = "77777777777777777777777777777777";
        let gpu = "88888888888888888888888888888888";
        let second = "99999999999999999999999999999999";
        record(&root, "native_gpu_runs", gpu, json!({}));
        record(
            &root,
            "native_gpu_fusions",
            fusion,
            json!({"sources":{"vballnet":{"job_id":gpu}}}),
        );
        record(
            &root,
            "native_cpu_replays",
            replay,
            json!({"source_fusion_id":fusion}),
        );
        record(
            &root,
            "native_cpu_rallies",
            rally,
            json!({"source_replay_id":replay}),
        );
        record(&root, "native_gpu_fusions", shared_fusion, json!({}));
        record(&root, "native_cpu_rallies", shared_rally, json!({}));
        for (folder, id) in [
            ("native_gpu_fusions", shared_fusion),
            ("native_cpu_rallies", shared_rally),
        ] {
            let path = root.join(folder).join(id).join("manifest.json");
            let mut row = storage::read_json(&path).unwrap().unwrap();
            row["video"] = json!("other.mp4");
            storage::write_json_atomic(&path, &row).unwrap();
        }
        for (id, queue, runs, video, analysis, result) in [
            (
                launch,
                launch,
                vec![launch, second],
                "match.mp4",
                fusion,
                rally,
            ),
            (
                second,
                launch,
                vec![launch, second],
                "other.mp4",
                shared_fusion,
                shared_rally,
            ),
            (
                other_launch,
                other_launch,
                vec![other_launch],
                "other.mp4",
                shared_fusion,
                shared_rally,
            ),
        ] {
            let path = root.join("native_studio_pipelines").join(id);
            fs::create_dir_all(&path).unwrap();
            storage::write_json_atomic(
                &path.join("status.json"),
                &json!({
                    "schema":"volley-studio-pipeline/1","project_id":"123456abcdef",
                    "id":id,"queue_id":queue,"queue_runs":runs,"mode":"full",
                    "video":video,"analysis_id":analysis,"postprocessing_id":result
                }),
            )
            .unwrap();
        }
        let touch = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let trajectory = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let pose = "cccccccccccccccccccccccccccccccc";
        record(
            &root,
            "native_gpu_pose_runs",
            pose,
            json!({"fusion_id":fusion}),
        );
        record(
            &root,
            "native_cpu_ball_stabilizer",
            trajectory,
            json!({"source_replay_id":replay}),
        );
        record(
            &root,
            "native_cpu_touch_runs",
            touch,
            json!({
                "source_replay_id":replay,"ball_stabilizer":{"artifact_id":trajectory},
                "pose_source":{"pose_run_id":pose}
            }),
        );
        let rally_path = root
            .join("native_cpu_rallies")
            .join(rally)
            .join("manifest.json");
        let mut rally_record = storage::read_json(&rally_path).unwrap().unwrap();
        rally_record["source_touch_id"] = json!(touch);
        storage::write_json_atomic(&rally_path, &rally_record).unwrap();
        let checkpoint_root = root.join("native_studio_pipelines/phase1_checkpoints");
        let checkpoint = "a".repeat(64);
        let shared_checkpoint = "b".repeat(64);
        let unrelated_checkpoint = "c".repeat(64);
        for (key, video) in [
            (&checkpoint, "match.mp4"),
            (&shared_checkpoint, "other.mp4"),
            (&unrelated_checkpoint, "third.mp4"),
        ] {
            let path = checkpoint_root.join(key);
            fs::create_dir_all(&path).unwrap();
            storage::write_json_atomic(
                &path.join("identity.json"),
                &json!({
                    "schema":"volley-phase1-checkpoint/1","project":"123456abcdef","video":video
                }),
            )
            .unwrap();
        }
        let request = EditRequest {
            project_id: "123456abcdef".into(),
            video: "".into(),
            kind: "launch".into(),
            id: launch.into(),
            action: "delete".into(),
            name: None,
        };
        let trash = edit(&root, &request)
            .unwrap()
            .expect("owned results staged");
        assert!(trash.is_dir());
        for (folder, id) in [
            ("native_gpu_runs", gpu),
            ("native_gpu_fusions", fusion),
            ("native_cpu_replays", replay),
            ("native_cpu_rallies", rally),
            ("native_cpu_touch_runs", touch),
            ("native_cpu_ball_stabilizer", trajectory),
            ("native_gpu_pose_runs", pose),
        ] {
            assert!(!root.join(folder).join(id).exists(), "{folder}/{id}");
        }
        assert!(!checkpoint_root.join(&checkpoint).exists());
        assert!(checkpoint_root.join(&shared_checkpoint).is_dir());
        assert!(checkpoint_root.join(&unrelated_checkpoint).is_dir());
        assert!(root.join("native_gpu_fusions").join(shared_fusion).is_dir());
        assert!(root.join("native_cpu_rallies").join(shared_rally).is_dir());
        let launches = crate::studio_pipeline::project_launches(&root, "123456abcdef").unwrap();
        assert!(launches
            .iter()
            .any(|row| row["id"] == launch && row["hidden"] == true));
        assert!(launches
            .iter()
            .any(|row| row["id"] == other_launch && row["hidden"] != true));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn deleting_cpu_batch_preserves_gpu_launch_and_other_cpu_versions() {
        let root = std::env::temp_dir().join(format!("volley-cpu-delete-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let launch = "1".repeat(32);
        let post = "2".repeat(32);
        let fusion = "3".repeat(32);
        let replay = "4".repeat(32);
        let original = "5".repeat(32);
        let updated = "6".repeat(32);
        let legacy = "7".repeat(32);
        let shared = "8".repeat(32);
        let other_fusion = "9".repeat(32);
        let second_original = "a".repeat(32);
        let second_updated = "b".repeat(32);
        for (folder, id) in [
            ("native_gpu_fusions", &other_fusion),
            ("native_cpu_rallies", &shared),
        ] {
            record(&root, folder, id, json!({}));
            let path = root.join(folder).join(id).join("manifest.json");
            let mut row = storage::read_json(&path).unwrap().unwrap();
            row["video"] = json!("other.mp4");
            storage::write_json_atomic(&path, &row).unwrap();
        }
        record(&root, "native_gpu_fusions", &fusion, json!({}));
        record(
            &root,
            "native_cpu_replays",
            &replay,
            json!({"source_fusion_id":fusion}),
        );
        for rally in [&original, &updated, &legacy] {
            record(
                &root,
                "native_cpu_rallies",
                rally,
                json!({"source_replay_id":replay}),
            );
        }
        for (id, second, mode, parent, result) in [
            (&launch, &second_original, "full", Value::Null, &original),
            (&post, &second_updated, "post", json!(launch), &updated),
        ] {
            let path = root.join("native_studio_pipelines").join(id);
            fs::create_dir_all(&path).unwrap();
            storage::write_json_atomic(
                &path.join("status.json"),
                &json!({
                    "schema":"volley-studio-pipeline/1","project_id":"123456abcdef",
                    "id":id,"queue_id":id,"queue_runs":[id,second],"mode":mode,"source_launch_id":parent,
                    "video":"match.mp4","analysis_id":fusion,"postprocessing_id":result
                }),
            )
            .unwrap();
            let path = root.join("native_studio_pipelines").join(second);
            fs::create_dir_all(&path).unwrap();
            storage::write_json_atomic(&path.join("status.json"), &json!({
                "schema":"volley-studio-pipeline/1","project_id":"123456abcdef",
                "id":second,"queue_id":id,"queue_runs":[id,second],"mode":mode,"source_launch_id":parent,
                "video":"other.mp4","analysis_id":other_fusion,"postprocessing_id":shared
            })).unwrap();
        }
        let request = |id: &str| EditRequest {
            project_id: "123456abcdef".into(),
            video: "match.mp4".into(),
            kind: "post_batch".into(),
            id: id.into(),
            action: "delete".into(),
            name: None,
        };
        for (batch, rally) in [(&launch, &original), (&post, &updated), (&legacy, &legacy)] {
            let trash = edit(&root, &request(batch)).unwrap().unwrap();
            fs::remove_dir_all(trash).unwrap();
            assert!(!root.join("native_cpu_rallies").join(rally).exists());
            assert!(root.join("native_gpu_fusions").join(&fusion).is_dir());
            assert!(root.join("native_cpu_replays").join(&replay).is_dir());
            let launches = crate::studio_pipeline::project_launches(&root, "123456abcdef").unwrap();
            assert!(launches.iter().any(|row| row["id"] == launch
                && row["hidden"] != true
                && row["post_hidden"] == true));
            assert!(root.join("native_gpu_fusions").join(&other_fusion).is_dir());
            if batch == &launch {
                assert!(root.join("native_cpu_rallies").join(&shared).is_dir());
                assert!(root.join("native_cpu_rallies").join(&updated).is_dir());
                assert!(root.join("native_cpu_rallies").join(&legacy).is_dir());
            }
            if batch == &post {
                assert!(!root.join("native_cpu_rallies").join(&shared).exists());
            }
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn committed_launch_delete_recovers_hidden_marker_and_checkpoint() {
        let root = std::env::temp_dir().join(format!("volley-launch-recover-{}", Uuid::new_v4()));
        let id = "a".repeat(32);
        let key = "b".repeat(64);
        let folder = "native_studio_pipelines/phase1_checkpoints";
        let txn = root.join("native_analysis_deletion");
        fs::create_dir_all(root.join(folder).join(&key)).unwrap();
        fs::create_dir(&txn).unwrap();
        storage::write_json_atomic(
            &txn.join("journal.json"),
            &json!({
                "paths":[[folder,&key]],"hidden_launch":id
            }),
        )
        .unwrap();
        fs::rename(root.join(folder).join(&key), txn.join("0")).unwrap();
        recover(&root).unwrap();
        assert!(root.join(folder).join(&key).is_dir());
        assert!(!root.join("native_analysis_names.json").exists());
        fs::create_dir(&txn).unwrap();
        fs::rename(root.join(folder).join(&key), txn.join("0")).unwrap();
        storage::write_json_atomic(
            &root.join("native_analysis_deletion_committed.json"),
            &json!({
                "paths":[[folder,&key]],"hidden_launch":id
            }),
        )
        .unwrap();
        recover(&root).unwrap();
        let names = storage::read_json(&root.join("native_analysis_names.json"))
            .unwrap()
            .unwrap();
        assert_eq!(names[format!("hidden_launch:{id}")], true);
        assert!(!root.join(folder).join(&key).exists());
        assert!(!txn.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn catalog_reads_share_lock_without_allowing_concurrent_mutation() {
        let root = std::env::temp_dir().join(format!("volley-catalog-lock-{}", Uuid::new_v4()));
        fs::create_dir_all(root.join("123456abcdef")).unwrap();
        let first = read_catalog_guard(&root, "123456abcdef").unwrap();
        let second = read_catalog_guard(&root, "123456abcdef").unwrap();
        assert!(catalog_lock(&root, "123456abcdef", false).is_err());
        assert!(catalog_lock(&root, "abcdef123456", false).is_ok());
        drop(first);
        assert!(catalog_lock(&root, "123456abcdef", false).is_err());
        drop(second);
        let writer = catalog_lock(&root, "123456abcdef", false).unwrap();
        assert!(read_catalog_guard(&root, "123456abcdef").is_err());
        drop(writer);
        assert!(read_catalog_guard(&root, "123456abcdef").is_ok());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rename_and_delete_primary_preserve_unrelated_analysis() {
        let root = std::env::temp_dir().join(format!("volley-analysis-edit-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let f = "11111111111111111111111111111111";
        let other = "22222222222222222222222222222222";
        let replay = "33333333333333333333333333333333";
        let touch = "44444444444444444444444444444444";
        let rally = "55555555555555555555555555555555";
        record(&root, "native_gpu_fusions", f, json!({}));
        record(&root, "native_gpu_fusions", other, json!({}));
        record(
            &root,
            "native_cpu_replays",
            replay,
            json!({"source_fusion_id":f}),
        );
        record(
            &root,
            "native_cpu_touch_runs",
            touch,
            json!({"source_replay_id":replay}),
        );
        record(
            &root,
            "native_cpu_rallies",
            rally,
            json!({"source_replay_id":replay,"source_touch_id":touch}),
        );
        let mut request = EditRequest {
            project_id: "123456abcdef".into(),
            video: "match.mp4".into(),
            kind: "fusion".into(),
            id: f.into(),
            action: "rename".into(),
            name: Some("Мой анализ".into()),
        };
        edit(&root, &request).unwrap();
        assert_eq!(
            display_name(&root, "fusion", f).unwrap().as_deref(),
            Some("Мой анализ")
        );
        request.action = "delete".into();
        let staged = edit(&root, &request).unwrap().expect("staged cleanup");
        assert!(staged.is_dir());
        assert!(!root.join("native_gpu_fusions").join(f).exists());
        assert!(!root.join("native_cpu_replays").join(replay).exists());
        assert!(!root.join("native_cpu_touch_runs").join(touch).exists());
        assert!(!root.join("native_cpu_rallies").join(rally).exists());
        assert!(root.join("native_gpu_fusions").join(other).exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn deleting_secondary_keeps_the_source_and_other_results() {
        let root = std::env::temp_dir().join(format!("volley-analysis-edit-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let replay = "33333333333333333333333333333333";
        let first = "44444444444444444444444444444444";
        let second = "55555555555555555555555555555555";
        record(&root, "native_cpu_replays", replay, json!({}));
        record(
            &root,
            "native_cpu_rallies",
            first,
            json!({"source_replay_id":replay}),
        );
        record(
            &root,
            "native_cpu_rallies",
            second,
            json!({"source_replay_id":replay}),
        );
        let request = EditRequest {
            project_id: "123456abcdef".into(),
            video: "match.mp4".into(),
            kind: "rallies".into(),
            id: first.into(),
            action: "delete".into(),
            name: None,
        };
        edit(&root, &request).unwrap();
        assert!(!root.join("native_cpu_rallies").join(first).exists());
        assert!(root.join("native_cpu_rallies").join(second).exists());
        assert!(root.join("native_cpu_replays").join(replay).exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn deleting_secondary_removes_only_unshared_postprocessing_data() {
        let root = std::env::temp_dir().join(format!("volley-analysis-edit-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let replay = "33333333333333333333333333333333";
        let touch = "44444444444444444444444444444444";
        let rally = "55555555555555555555555555555555";
        record(&root, "native_cpu_replays", replay, json!({}));
        record(
            &root,
            "native_cpu_touch_runs",
            touch,
            json!({"source_replay_id":replay}),
        );
        record(
            &root,
            "native_cpu_rallies",
            rally,
            json!({"source_replay_id":replay,"source_touch_id":touch}),
        );
        let request = EditRequest {
            project_id: "123456abcdef".into(),
            video: "match.mp4".into(),
            kind: "rallies".into(),
            id: rally.into(),
            action: "delete".into(),
            name: None,
        };
        edit(&root, &request).unwrap();
        assert!(!root.join("native_cpu_rallies").join(rally).exists());
        assert!(!root.join("native_cpu_touch_runs").join(touch).exists());
        assert!(!root.join("native_cpu_replays").join(replay).exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn incomplete_gpu_job_does_not_prevent_renaming_a_completed_result() {
        let root = std::env::temp_dir().join(format!("volley-analysis-edit-{}", Uuid::new_v4()));
        fs::create_dir_all(
            root.join("native_gpu_runs")
                .join("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        )
        .unwrap();
        let id = "11111111111111111111111111111111";
        record(&root, "native_gpu_fusions", id, json!({}));
        let request = EditRequest {
            project_id: "123456abcdef".into(),
            video: "match.mp4".into(),
            kind: "fusion".into(),
            id: id.into(),
            action: "rename".into(),
            name: Some("Название".into()),
        };
        edit(&root, &request).unwrap();
        assert_eq!(
            display_name(&root, "fusion", id).unwrap().as_deref(),
            Some("Название")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn interrupted_delete_restores_moved_analysis() {
        let root = std::env::temp_dir().join(format!("volley-analysis-edit-{}", Uuid::new_v4()));
        let id = "11111111111111111111111111111111";
        record(&root, "native_gpu_fusions", id, json!({}));
        let txn = root.join("native_analysis_deletion");
        fs::create_dir(&txn).unwrap();
        storage::write_json_atomic(
            &txn.join("journal.json"),
            &json!({"paths":[["native_gpu_fusions",id]]}),
        )
        .unwrap();
        fs::rename(root.join("native_gpu_fusions").join(id), txn.join("0")).unwrap();
        recover(&root).unwrap();
        assert!(root.join("native_gpu_fusions").join(id).exists());
        assert!(!txn.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn committed_delete_finishes_interrupted_cleanup() {
        let root = std::env::temp_dir().join(format!("volley-analysis-edit-{}", Uuid::new_v4()));
        fs::create_dir_all(root.join("native_analysis_deletion").join("0")).unwrap();
        storage::write_json_atomic(
            &root.join("native_analysis_deletion_committed.json"),
            &json!({"paths":[]}),
        )
        .unwrap();
        recover(&root).unwrap();
        assert!(!root.join("native_analysis_deletion").exists());
        assert!(!root
            .join("native_analysis_deletion_committed.json")
            .exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recovery_restores_every_interruption_point_before_commit() {
        for moved in 0..=3 {
            let root = std::env::temp_dir()
                .join(format!("volley-analysis-interruption-{}", Uuid::new_v4()));
            let items = [
                ("native_gpu_fusions", "11111111111111111111111111111111"),
                ("native_cpu_replays", "22222222222222222222222222222222"),
                ("native_cpu_rallies", "33333333333333333333333333333333"),
            ];
            for (folder, id) in items {
                record(&root, folder, id, json!({}));
            }
            let txn = root.join("native_analysis_deletion");
            fs::create_dir(&txn).unwrap();
            storage::write_json_atomic(&txn.join("journal.json"), &json!({"paths":items})).unwrap();
            for (index, (folder, id)) in items.iter().enumerate().take(moved) {
                fs::rename(root.join(folder).join(id), txn.join(index.to_string())).unwrap();
            }
            recover(&root).unwrap();
            for (folder, id) in items {
                assert!(root.join(folder).join(id).join("manifest.json").is_file());
            }
            assert!(!txn.exists());
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn recovery_finishes_cleanup_after_each_committed_deletion_step() {
        for remaining in 0..=3 {
            let root =
                std::env::temp_dir().join(format!("volley-analysis-committed-{}", Uuid::new_v4()));
            let txn = root.join("native_analysis_deletion");
            fs::create_dir_all(&txn).unwrap();
            for index in 0..remaining {
                fs::create_dir(txn.join(index.to_string())).unwrap();
            }
            storage::write_json_atomic(
                &root.join("native_analysis_deletion_committed.json"),
                &json!({"paths":[]}),
            )
            .unwrap();
            recover(&root).unwrap();
            assert!(!txn.exists());
            assert!(!root
                .join("native_analysis_deletion_committed.json")
                .exists());
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn recovery_removes_incomplete_journal_before_any_move() {
        let root = std::env::temp_dir().join(format!("volley-analysis-prepare-{}", Uuid::new_v4()));
        let txn = root.join("native_analysis_deletion");
        fs::create_dir_all(&txn).unwrap();
        fs::write(
            txn.join(format!(".journal.json.{}.tmp", Uuid::new_v4())),
            b"partial",
        )
        .unwrap();
        recover(&root).unwrap();
        assert!(!txn.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cross_video_touch_reference_rejects_deletion() {
        let root = std::env::temp_dir().join(format!("volley-analysis-edit-{}", Uuid::new_v4()));
        let fusion = "11111111111111111111111111111111";
        let replay = "22222222222222222222222222222222";
        let touch = "33333333333333333333333333333333";
        let rally = "44444444444444444444444444444444";
        record(&root, "native_gpu_fusions", fusion, json!({}));
        record(
            &root,
            "native_cpu_replays",
            replay,
            json!({"source_fusion_id":fusion}),
        );
        record(
            &root,
            "native_cpu_touch_runs",
            touch,
            json!({"source_replay_id":replay}),
        );
        record(
            &root,
            "native_cpu_rallies",
            rally,
            json!({"source_replay_id":replay,"source_touch_id":touch}),
        );
        let path = root
            .join("native_cpu_touch_runs")
            .join(touch)
            .join("manifest.json");
        let mut value = storage::read_json(&path).unwrap().unwrap();
        value["video"] = json!("other.mp4");
        storage::write_json_atomic(&path, &value).unwrap();
        let request = EditRequest {
            project_id: "123456abcdef".into(),
            video: "match.mp4".into(),
            kind: "fusion".into(),
            id: fusion.into(),
            action: "delete".into(),
            name: None,
        };
        assert!(edit(&root, &request).is_err());
        assert!(root.join("native_gpu_fusions").join(fusion).exists());
        assert!(root.join("native_cpu_touch_runs").join(touch).exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn external_video_reference_prevents_deleting_shared_replay() {
        let root = std::env::temp_dir().join(format!("volley-analysis-edit-{}", Uuid::new_v4()));
        let fusion = "11111111111111111111111111111111";
        let replay = "22222222222222222222222222222222";
        let rally = "44444444444444444444444444444444";
        record(&root, "native_gpu_fusions", fusion, json!({}));
        record(
            &root,
            "native_cpu_replays",
            replay,
            json!({"source_fusion_id":fusion}),
        );
        record(
            &root,
            "native_cpu_rallies",
            rally,
            json!({"source_replay_id":replay}),
        );
        let path = root
            .join("native_cpu_rallies")
            .join(rally)
            .join("manifest.json");
        let mut value = storage::read_json(&path).unwrap().unwrap();
        value["video"] = json!("other.mp4");
        storage::write_json_atomic(&path, &value).unwrap();
        let request = EditRequest {
            project_id: "123456abcdef".into(),
            video: "match.mp4".into(),
            kind: "fusion".into(),
            id: fusion.into(),
            action: "delete".into(),
            name: None,
        };
        assert!(edit(&root, &request).is_err());
        assert!(root.join("native_cpu_replays").join(replay).exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn corrupted_identity_rejects_cascade_without_deleting() {
        let root = std::env::temp_dir().join(format!("volley-analysis-edit-{}", Uuid::new_v4()));
        let id = "11111111111111111111111111111111";
        let replay = "22222222222222222222222222222222";
        record(&root, "native_gpu_fusions", id, json!({}));
        record(
            &root,
            "native_cpu_replays",
            replay,
            json!({"source_fusion_id":id,"replay_id":"wrong"}),
        );
        let path = root
            .join("native_cpu_replays")
            .join(replay)
            .join("manifest.json");
        let mut value = storage::read_json(&path).unwrap().unwrap();
        value["replay_id"] = json!("wrong");
        storage::write_json_atomic(&path, &value).unwrap();
        let request = EditRequest {
            project_id: "123456abcdef".into(),
            video: "match.mp4".into(),
            kind: "fusion".into(),
            id: id.into(),
            action: "delete".into(),
            name: None,
        };
        assert!(edit(&root, &request).is_err());
        assert!(root.join("native_gpu_fusions").join(id).exists());
        assert!(root.join("native_cpu_replays").join(replay).exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn primary_deletion_follows_only_its_linked_postprocessing() {
        let entries = vec![
            ("tracking", "a", json!({"source_fusion_id":"f1"})),
            ("tracking", "b", json!({"source_fusion_id":"f2"})),
            ("touches", "c", json!({"source_replay_id":"a"})),
            ("touches", "d", json!({"source_replay_id":"b"})),
            (
                "rallies",
                "e",
                json!({"source_replay_id":"a","source_touch_id":"c"}),
            ),
            (
                "rallies",
                "f",
                json!({"source_replay_id":"b","source_touch_id":"d"}),
            ),
        ];
        let result = descendants("f1", &entries);
        assert_eq!(
            result,
            vec![("tracking", "a"), ("touches", "c"), ("rallies", "e")]
        );
    }
}
use crate::{
    cpu_retrack::opaque_id,
    project_guard, projects,
    storage::{self, safe_folder, ApiError, ApiResult},
    AppState,
};
use axum::{extract::State, http::HeaderMap, Json};
use fs2::FileExt;
use serde::Deserialize;
use serde_json::json;
use serde_json::Value;
use std::collections::HashSet;
use std::{fs, fs::File, path::Path, sync::Arc};

pub(crate) fn catalog_guard(state: &AppState, project_id: &str) -> Result<File, ApiError> {
    catalog_lock(&projects::project_root(state), project_id, false)
}

pub(crate) fn catalog_read_guard(state: &AppState, project_id: &str) -> Result<File, ApiError> {
    read_catalog_guard(&projects::project_root(state), project_id)
}

fn read_catalog_guard(root: &Path, project_id: &str) -> Result<File, ApiError> {
    let lock = catalog_lock(root, project_id, true)?;
    let project = root.join(project_id);
    if !project.join("native_analysis_deletion").exists()
        && !project
            .join("native_analysis_deletion_committed.json")
            .exists()
    {
        return Ok(lock);
    }
    drop(lock);
    let lock = catalog_lock(root, project_id, false)?;
    recover(&project)?;
    Ok(lock)
}

fn catalog_lock(root: &Path, project_id: &str, shared: bool) -> Result<File, ApiError> {
    storage::project_id(project_id)?;
    safe_folder(root).map_err(storage::bad_request)?;
    let locks = root.join(".analysis-locks");
    match fs::create_dir(&locks) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(storage::internal(format!("Analysis locks: {error}"))),
    }
    safe_folder(&locks).map_err(storage::bad_request)?;
    let path = locks.join(format!("{project_id}.lock"));
    if fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(storage::bad_request("Небезопасная блокировка анализа"));
    }
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|e| storage::internal(format!("Analysis lock: {e}")))?;
    if shared {
        FileExt::try_lock_shared(&lock)
    } else {
        FileExt::try_lock_exclusive(&lock)
    }
    .map_err(|_| storage::conflict("Данные проекта заняты другой операцией"))?;
    Ok(lock)
}

pub(crate) fn recover(root: &Path) -> Result<(), ApiError> {
    let txn = root.join("native_analysis_deletion");
    let committed = root.join("native_analysis_deletion_committed.json");
    if committed.exists() {
        let journal = storage::read_json(&committed)?
            .ok_or_else(|| storage::conflict("Повреждён журнал удаления"))?;
        finish_launch_deletion(root, &journal)?;
        if txn.exists() {
            safe_folder(&txn).map_err(storage::bad_request)?;
            fs::remove_dir_all(&txn)
                .map_err(|e| storage::internal(format!("Finish deletion: {e}")))?;
        }
        fs::remove_file(committed)
            .map_err(|e| storage::internal(format!("Finish deletion journal: {e}")))?;
        return Ok(());
    }
    if !txn.exists() {
        return Ok(());
    }
    safe_folder(&txn).map_err(storage::bad_request)?;
    if !txn.join("journal.json").exists() {
        for entry in fs::read_dir(&txn)
            .map_err(|e| storage::internal(format!("Read deletion journal: {e}")))?
        {
            let entry =
                entry.map_err(|e| storage::internal(format!("Read deletion entry: {e}")))?;
            let name = entry.file_name().to_string_lossy().to_string();
            let Some(id) = name
                .strip_prefix(".journal.json.")
                .and_then(|value| value.strip_suffix(".tmp"))
            else {
                return Err(storage::conflict(
                    "Незавершённое удаление требует восстановления",
                ));
            };
            if uuid::Uuid::parse_str(id).is_err()
                || !entry
                    .file_type()
                    .map_err(|e| storage::internal(format!("Inspect deletion entry: {e}")))?
                    .is_file()
            {
                return Err(storage::conflict("Небезопасный журнал удаления"));
            }
            fs::remove_file(entry.path())
                .map_err(|e| storage::internal(format!("Remove temporary journal: {e}")))?;
        }
        fs::remove_dir(&txn)
            .map_err(|e| storage::internal(format!("Remove empty deletion journal: {e}")))?;
        return Ok(());
    }
    let journal = storage::read_json(&txn.join("journal.json"))?
        .ok_or_else(|| storage::conflict("Незавершённое удаление требует восстановления"))?;
    let paths = journal["paths"]
        .as_array()
        .ok_or_else(|| storage::conflict("Повреждён журнал удаления"))?;
    for (index, item) in paths.iter().enumerate().rev() {
        let folder = item[0]
            .as_str()
            .ok_or_else(|| storage::conflict("Повреждён журнал удаления"))?;
        let name = item[1]
            .as_str()
            .ok_or_else(|| storage::conflict("Повреждён журнал удаления"))?;
        let stage_folder = STAGES.iter().any(|(_, path)| *path == folder);
        let sidecar_folder = [
            "native_rally_marks",
            "native_action_reviews",
            "native_track_assignments",
            "native_reid_reviews",
        ]
        .contains(&folder);
        let valid_name = if folder == "native_studio_pipelines/phase1_checkpoints" {
            checkpoint_id(name)
        } else if stage_folder {
            opaque_id(name)
        } else {
            sidecar_folder && name.strip_suffix(".json").is_some_and(opaque_id)
        };
        if !valid_name {
            return Err(storage::conflict("Повреждён журнал удаления"));
        }
        if folder == "native_studio_pipelines/phase1_checkpoints" {
            safe_folder(&root.join("native_studio_pipelines")).map_err(storage::bad_request)?;
        }
        let parent = root.join(folder);
        safe_folder(&parent).map_err(storage::bad_request)?;
        let saved = txn.join(index.to_string());
        let original = parent.join(name);
        if saved.exists() {
            if original.exists() {
                return Err(storage::conflict(
                    "Невозможно восстановить результат: имя занято",
                ));
            }
            fs::rename(saved, original)
                .map_err(|e| storage::internal(format!("Restore analysis: {e}")))?;
        }
    }
    fs::remove_dir_all(txn)
        .map_err(|e| storage::internal(format!("Remove deletion journal: {e}")))?;
    Ok(())
}

pub(crate) fn recover_projects(state: &AppState) -> Result<(), ApiError> {
    if !state.writes_enabled {
        return Ok(());
    }
    for project in projects::load_projects(state)? {
        let Some(id) = project["id"].as_str() else {
            continue;
        };
        storage::project_id(id)?;
        let root = projects::project_root(state).join(id);
        if !root.exists() {
            continue;
        }
        safe_folder(&root).map_err(storage::bad_request)?;
        if root.join("native_analysis_deletion").exists()
            || root
                .join("native_analysis_deletion_committed.json")
                .exists()
        {
            let _lock = project_guard::write_guard(state, id)?;
            recover(&root)?;
        }
    }
    Ok(())
}

/// Reclaim previously committed trash following an unexpected shutdown.
/// Uncommitted transactions are restored separately by recover_projects.
pub(crate) fn cleanup_orphaned_deletions(state: &AppState) {
    if !state.writes_enabled {
        return;
    }
    let Ok(projects) = projects::load_projects(state) else {
        return;
    };
    for project in projects {
        let Some(id) = project["id"].as_str() else {
            continue;
        };
        if storage::project_id(id).is_err() {
            continue;
        }
        let root = projects::project_root(state).join(id);
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let Some(token) = name.strip_prefix(".deleted-analysis-") else {
                continue;
            };
            if uuid::Uuid::parse_str(token).is_err()
                || !fs::symlink_metadata(entry.path())
                    .is_ok_and(|meta| meta.is_dir() && !meta.file_type().is_symlink())
            {
                continue;
            }
            if let Err(error) = fs::remove_dir_all(entry.path()) {
                eprintln!("Recover background analysis cleanup {}: {error}", name);
            }
        }
    }
}

const STAGES: [(&str, &str); 7] = [
    ("gpu", "native_gpu_runs"),
    ("fusion", "native_gpu_fusions"),
    ("tracking", "native_cpu_replays"),
    ("touches", "native_cpu_touch_runs"),
    ("rallies", "native_cpu_rallies"),
    ("pose", "native_gpu_pose_runs"),
    ("stabilizer", "native_cpu_ball_stabilizer"),
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditRequest {
    project_id: String,
    video: String,
    kind: String,
    id: String,
    action: String,
    name: Option<String>,
}

fn entries(root: &Path) -> Result<Vec<(String, String, Value)>, ApiError> {
    let mut result = Vec::new();
    for (stage, folder) in STAGES {
        let dir = root.join(folder);
        if !dir.exists() {
            continue;
        }
        safe_folder(&dir).map_err(storage::bad_request)?;
        for entry in
            fs::read_dir(dir).map_err(|e| storage::internal(format!("Read analyses: {e}")))?
        {
            let entry = entry.map_err(|e| storage::internal(format!("Read analysis: {e}")))?;
            let id = entry.file_name().to_string_lossy().to_string();
            if !opaque_id(&id) {
                continue;
            }
            safe_folder(&entry.path()).map_err(storage::bad_request)?;
            let Some(value) = storage::read_json(&entry.path().join("manifest.json"))? else {
                continue;
            };
            let (schema, field) = match stage {
                "gpu" => ("volley-native-gpu-model-detections/1", "job_id"),
                "fusion" => ("volley-native-gpu-fusion/1", "fusion_id"),
                "tracking" => ("volley-native-cpu-tracking/1", "replay_id"),
                "touches" => ("volley-native-cpu-touch-proposals/1", "touch_id"),
                "rallies" => ("volley-native-cpu-rally-proposals/1", "rally_run_id"),
                "pose" => ("volley-native-gpu-pose/1", "pose_run_id"),
                "stabilizer" => ("volley-native-stabilized-ball-trajectory/1", "artifact_id"),
                _ => return Err(storage::internal("Unknown analysis stage")),
            };
            if value["schema"] != schema || value[field] != id {
                return Err(storage::conflict("Повреждены сведения об анализе"));
            }
            result.push((stage.to_string(), id, value));
            if result.len() > 10000 {
                return Err(storage::conflict(
                    "Слишком много результатов для безопасного удаления",
                ));
            }
        }
    }
    Ok(result)
}

pub(crate) fn display_name(root: &Path, kind: &str, id: &str) -> Result<Option<String>, ApiError> {
    let names =
        storage::read_json(&root.join("native_analysis_names.json"))?.unwrap_or_else(|| json!({}));
    Ok(names[format!("{kind}:{id}")].as_str().map(str::to_owned))
}

fn edit_launch(root: &Path, req: &EditRequest) -> Result<Option<std::path::PathBuf>, ApiError> {
    let launches = crate::studio_pipeline::project_launches(root, &req.project_id)?;
    if !opaque_id(&req.id)
        || !launches
            .iter()
            .any(|row| row["id"] == req.id && row["hidden"] != true)
    {
        return Err(storage::not_found("Project analysis launch not found"));
    }
    let names_path = root.join("native_analysis_names.json");
    let mut names = storage::read_json(&names_path)?.unwrap_or_else(|| json!({}));
    let map = names
        .as_object_mut()
        .ok_or_else(|| storage::conflict("Invalid analysis names"))?;
    match req.action.as_str() {
        "rename" => {
            let name = req.name.as_deref().unwrap_or("").trim();
            if name.is_empty() || name.chars().count() > 100 || name.chars().any(char::is_control) {
                return Err(storage::bad_request(
                    "Analysis name must contain 1 to 100 characters",
                ));
            }
            map.insert(format!("launch:{}", req.id), json!(name));
        }
        "delete" => return delete_launch(root, req, &launches),
        _ => return Err(storage::bad_request("Unknown action")),
    }
    storage::write_json_atomic(&names_path, &names)?;
    Ok(None)
}

type Artifact<'a> = (&'a str, &'a str);

fn artifact_refs(row: &Value) -> Vec<Artifact<'_>> {
    [
        ("fusion", &row["analysis_id"]),
        ("gpu", &row["gpu_jobs"]["ball"]),
        ("gpu", &row["gpu_jobs"]["players"]),
        ("gpu", &row["current_gpu_job_id"]),
        ("pose", &row["gpu_jobs"]["pose"]),
        ("tracking", &row["primary_tracking"]["replay_id"]),
        ("tracking", &row["cpu_runs"]["tracking"]),
        ("touches", &row["cpu_runs"]["touches"]),
        ("rallies", &row["cpu_runs"]["rallies"]),
        ("rallies", &row["postprocessing_id"]),
        ("stabilizer", &row["ball_stabilizer"]["artifact_id"]),
    ]
    .into_iter()
    .filter_map(|(kind, id)| id.as_str().filter(|id| opaque_id(id)).map(|id| (kind, id)))
    .collect()
}

fn artifact_parents<'a>(stage: &str, row: &'a Value) -> Vec<Artifact<'a>> {
    let refs: &[(&str, &Value)] = match stage {
        "fusion" => &[
            ("gpu", &row["sources"]["person_pose"]["job_id"]),
            ("gpu", &row["sources"]["vballnet"]["job_id"]),
        ],
        "tracking" => &[
            ("fusion", &row["source_fusion_id"]),
            ("pose", &row["source_pose_run_id"]),
            ("tracking", &row["refined_pose_source_replay_id"]),
            ("gpu", &row["player_frame_scope_ball_job_id"]),
        ],
        "touches" => &[
            ("tracking", &row["source_replay_id"]),
            ("pose", &row["pose_source"]["pose_run_id"]),
            ("stabilizer", &row["ball_stabilizer"]["artifact_id"]),
            ("gpu", &row["primary_ball_job_id"]),
        ],
        "rallies" => &[
            ("tracking", &row["source_replay_id"]),
            ("touches", &row["source_touch_id"]),
            ("gpu", &row["primary_ball_job_id"]),
        ],
        "pose" => &[("fusion", &row["fusion_id"])],
        "stabilizer" => &[("tracking", &row["source_replay_id"])],
        _ => &[],
    };
    refs.iter()
        .filter_map(|(kind, id)| id.as_str().filter(|id| opaque_id(id)).map(|id| (*kind, id)))
        .collect()
}

fn delete_launch(
    root: &Path,
    req: &EditRequest,
    launches: &[Value],
) -> Result<Option<std::path::PathBuf>, ApiError> {
    let pipeline_root = root.join("native_studio_pipelines");
    let mut rows = Vec::new();
    let mut other_rows = Vec::new();
    for launch in launches {
        let id = launch["id"]
            .as_str()
            .ok_or_else(|| storage::conflict("Invalid launch ID"))?;
        let members = crate::studio_pipeline::read_queue_rows(&pipeline_root, &req.project_id, id)?;
        if id == req.id || launch["source_launch_id"] == req.id || launch["hidden"] == true {
            rows.extend(members);
        } else {
            other_rows.extend(members);
        }
    }
    let all = entries(root)?;
    let mut selected = HashSet::new();
    for row in &rows {
        let mut pending = artifact_refs(row);
        let mut visited = HashSet::new();
        while let Some(reference) = pending.pop() {
            if !visited.insert(reference) {
                continue;
            }
            if let Some((stage, id, manifest)) = all
                .iter()
                .find(|(kind, id, _)| (kind.as_str(), id.as_str()) == reference)
            {
                if manifest["project_id"] != req.project_id || manifest["video"] != row["video"] {
                    return Err(storage::conflict(
                        "Analysis artifact belongs to another video or project",
                    ));
                }
                selected.insert((stage.as_str(), id.as_str()));
                pending.extend(artifact_parents(stage, manifest));
            }
        }
    }
    for row in &other_rows {
        for reference in artifact_refs(row) {
            selected.remove(&reference);
        }
    }
    loop {
        let count = selected.len();
        for (stage, id, row) in &all {
            if !selected.contains(&(stage.as_str(), id.as_str())) {
                for parent in artifact_parents(stage, row) {
                    selected.remove(&parent);
                }
            }
        }
        if selected.len() == count {
            break;
        }
    }
    let mut selected: Vec<_> = selected.into_iter().collect();
    selected.sort_unstable();
    let mut paths = artifact_paths(root, &selected)?;
    let checkpoint_parent = pipeline_root.join("phase1_checkpoints");
    if checkpoint_parent.exists() {
        safe_folder(&checkpoint_parent).map_err(storage::bad_request)?;
        let unfinished =
            crate::studio_pipeline::unfinished_pipeline_videos(root, &req.project_id, &req.id)?;
        for entry in fs::read_dir(&checkpoint_parent)
            .map_err(|e| storage::internal(format!("Read checkpoints: {e}")))?
        {
            let entry = entry.map_err(|e| storage::internal(format!("Read checkpoint: {e}")))?;
            let id = entry.file_name().to_string_lossy().to_string();
            if !checkpoint_id(&id) {
                continue;
            }
            safe_folder(&entry.path()).map_err(storage::bad_request)?;
            let Some(identity) = storage::read_json(&entry.path().join("identity.json"))? else {
                continue;
            };
            if identity["schema"] != "volley-phase1-checkpoint/1"
                || identity["project"] != req.project_id
            {
                continue;
            }
            let belongs = rows.iter().any(|row| row["video"] == identity["video"]);
            let shared = identity["video"]
                .as_str()
                .is_some_and(|video| unfinished.contains(video))
                || other_rows
                    .iter()
                    .any(|row| row["phase1_checkpoint_key"] == id);
            if belongs && !shared {
                paths.push(("native_studio_pipelines/phase1_checkpoints".into(), id));
            }
        }
    }
    let staged = stage_deletion(root, &paths, Some(&req.id), None)?;
    Ok(Some(staged))
}

fn delete_post_batch(
    root: &Path,
    req: &EditRequest,
) -> Result<Option<std::path::PathBuf>, ApiError> {
    if !opaque_id(&req.id) || req.action != "delete" {
        return Err(storage::bad_request("Некорректная версия второй фазы"));
    }
    let launches = crate::studio_pipeline::project_launches(root, &req.project_id)?;
    let launch = launches.iter().find(|row| row["id"] == req.id);
    let all = entries(root)?;
    let mut selected = Vec::new();
    if let Some(launch) = launch {
        if launch["hidden"] == true || launch["post_hidden"] == true {
            return Err(storage::not_found("Версия второй фазы не найдена"));
        }
        let members = launch["members"]
            .as_array()
            .ok_or_else(|| storage::conflict("Нет видео второй фазы"))?;
        let mut found = false;
        for member in members {
            let Some(id) = member["postprocessing_id"]
                .as_str()
                .filter(|id| opaque_id(id))
            else {
                continue;
            };
            let Some((_, id, manifest)) = all
                .iter()
                .find(|(kind, key, _)| kind == "rallies" && key == id)
            else {
                continue;
            };
            if manifest["project_id"] != req.project_id || manifest["video"] != member["video"] {
                return Err(storage::conflict(
                    "Версия второй фазы относится к другому видео",
                ));
            }
            found = true;
            let shared = launches.iter().any(|other| {
                other["id"] != req.id
                    && other["hidden"] != true
                    && other["post_hidden"] != true
                    && other["members"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|row| row["postprocessing_id"] == *id)
            });
            if !shared {
                selected.push(("rallies", id.as_str()));
            }
        }
        if !found {
            return Err(storage::not_found("Версия второй фазы не найдена"));
        }
    } else {
        let target = all
            .iter()
            .find(|(kind, id, row)| {
                kind == "rallies"
                    && id == &req.id
                    && row["project_id"] == req.project_id
                    && row["video"] == req.video
            })
            .ok_or_else(|| storage::not_found("Версия второй фазы не найдена"))?;
        if launches.iter().any(|row| {
            row["members"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|member| member["postprocessing_id"] == req.id)
        }) {
            return Err(storage::conflict("Выберите общую версию второй фазы"));
        }
        selected.push(("rallies", target.1.as_str()));
    }
    selected.sort_unstable();
    selected.dedup();
    let paths = artifact_paths(root, &selected)?;
    let staged = stage_deletion(root, &paths, None, launch.map(|_| req.id.as_str()))?;
    Ok(Some(staged))
}

fn checkpoint_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn finish_launch_deletion(root: &Path, journal: &Value) -> Result<(), ApiError> {
    let mut markers = Vec::new();
    for field in ["hidden_launch", "hidden_post"] {
        if let Some(id) = journal.get(field).filter(|id| !id.is_null()) {
            let id = id
                .as_str()
                .filter(|id| opaque_id(id))
                .ok_or_else(|| storage::conflict("Invalid deleted launch ID"))?;
            markers.push((field, id));
        }
    }
    if markers.is_empty() {
        return Ok(());
    }
    let path = root.join("native_analysis_names.json");
    let mut names = storage::read_json(&path)?.unwrap_or_else(|| json!({}));
    let map = names
        .as_object_mut()
        .ok_or_else(|| storage::conflict("Invalid analysis names"))?;
    for (field, id) in markers {
        if field == "hidden_launch" {
            map.remove(&format!("launch:{id}"));
        }
        map.insert(format!("{field}:{id}"), json!(true));
    }
    storage::write_json_atomic(&path, &names)
}

fn edit(root: &Path, req: &EditRequest) -> Result<Option<std::path::PathBuf>, ApiError> {
    recover(root)?;
    if req.kind == "launch" {
        return edit_launch(root, req);
    }
    if req.kind == "post_batch" {
        return delete_post_batch(root, req);
    }
    if !opaque_id(&req.id)
        || !matches!(req.kind.as_str(), "gpu" | "fusion" | "unlinked" | "rallies")
    {
        return Err(storage::bad_request("Некорректный результат"));
    }
    if req.action == "delete"
        && matches!(req.kind.as_str(), "fusion" | "rallies")
        && crate::studio_pipeline::project_launches(root, &req.project_id)?
            .iter()
            .filter(|launch| launch["hidden"] != true)
            .any(|launch| {
                launch["members"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|member| {
                        let field = if req.kind == "fusion" {
                            "analysis_id"
                        } else {
                            "postprocessing_id"
                        };
                        member["video"] == req.video && member[field] == req.id
                    })
            })
    {
        return Err(storage::conflict(
            "Result belongs to a project analysis launch",
        ));
    }
    let all = entries(root)?;
    let target_kind = if req.kind == "unlinked" {
        "tracking"
    } else {
        req.kind.as_str()
    };
    let target = all
        .iter()
        .find(|(stage, id, row)| {
            stage == target_kind
                && id == &req.id
                && row["video"] == req.video
                && row["project_id"] == req.project_id
        })
        .or_else(|| {
            if req.kind == "unlinked" {
                all.iter().find(|(stage, id, row)| {
                    stage == "rallies"
                        && (id == &req.id || row["source_replay_id"] == req.id)
                        && row["video"] == req.video
                        && row["project_id"] == req.project_id
                })
            } else {
                None
            }
        })
        .ok_or_else(|| storage::not_found("Результат не найден"))?;
    let names_path = root.join("native_analysis_names.json");
    let mut names = storage::read_json(&names_path)?.unwrap_or_else(|| json!({}));
    let names_map = names
        .as_object_mut()
        .ok_or_else(|| storage::conflict("Некорректные имена анализов"))?;
    let key = format!("{}:{}", req.kind, req.id);
    if req.action == "rename" {
        let name = req.name.as_deref().unwrap_or("").trim();
        if name.is_empty() || name.chars().count() > 100 || name.chars().any(char::is_control) {
            return Err(storage::bad_request(
                "Введите название длиной от 1 до 100 символов",
            ));
        }
        names_map.insert(key, json!(name));
        storage::write_json_atomic(&names_path, &names)?;
        return Ok(None);
    }
    if req.action != "delete" {
        return Err(storage::bad_request("Неизвестное действие"));
    }
    if req.kind == "gpu"
        && all.iter().any(|(kind, _, v)| {
            kind == "fusion"
                && (v["sources"]["person_pose"]["job_id"] == req.id
                    || v["sources"]["vballnet"]["job_id"] == req.id)
        })
    {
        return Err(storage::conflict(
            "Этот GPU-результат используется другим анализом",
        ));
    }
    let mut selected = vec![(target.0.as_str(), target.1.as_str())];
    let refs: Vec<_> = all
        .iter()
        .filter(|(_, _, v)| v["project_id"] == req.project_id && v["video"] == req.video)
        .map(|(a, b, c)| (a.as_str(), b.as_str(), c.clone()))
        .collect();
    for (stage, _, rally) in &refs {
        if *stage != "rallies" {
            continue;
        }
        if let Some(touch) = rally["source_touch_id"].as_str() {
            if let Some((_, _, touch_record)) = all
                .iter()
                .find(|(kind, id, _)| kind == "touches" && id == touch)
            {
                if touch_record["source_replay_id"] != rally["source_replay_id"]
                    || touch_record["video"] != rally["video"]
                    || touch_record["project_id"] != rally["project_id"]
                {
                    return Err(storage::conflict("Связи постобработки повреждены"));
                }
            }
        }
        if let Some(replay) = rally["source_replay_id"].as_str() {
            if let Some((_, _, record)) = all
                .iter()
                .find(|(kind, id, _)| kind == "tracking" && id == replay)
            {
                if record["video"] != rally["video"] || record["project_id"] != rally["project_id"]
                {
                    return Err(storage::conflict("Связи постобработки повреждены"));
                }
            }
        }
    }
    if req.kind == "fusion" {
        selected.extend(descendants(&req.id, &refs));
    }
    if req.kind == "unlinked" {
        selected.extend(
            refs.iter()
                .filter(|(stage, _, v)| {
                    (*stage == "touches" || *stage == "rallies") && v["source_replay_id"] == req.id
                })
                .map(|(stage, id, _)| (*stage, *id)),
        );
    }
    if req.kind == "rallies" {
        if let Some(touch) = target.2["source_touch_id"].as_str() {
            let shared = all.iter().any(|(stage, id, row)| {
                stage == "rallies" && id != &req.id && row["source_touch_id"] == touch
            });
            if !shared
                && refs
                    .iter()
                    .any(|(stage, id, _)| *stage == "touches" && *id == touch)
            {
                selected.push(("touches", touch));
            }
        }
        if let Some(replay) = target.2["source_replay_id"].as_str() {
            let shared = all.iter().any(|(stage, id, row)| {
                ((stage == "rallies" && id != &req.id)
                    || (stage == "touches" && !selected.contains(&("touches", id.as_str()))))
                    && row["source_replay_id"] == replay
            });
            if !shared
                && refs
                    .iter()
                    .any(|(stage, id, _)| *stage == "tracking" && *id == replay)
            {
                selected.push(("tracking", replay));
            }
        }
    }
    if req.kind == "fusion" {
        for id in [
            target.2["sources"]["person_pose"]["job_id"].as_str(),
            target.2["sources"]["vballnet"]["job_id"].as_str(),
        ]
        .into_iter()
        .flatten()
        .filter(|id| opaque_id(id))
        {
            let shared = all.iter().any(|(kind, other, v)| {
                kind == "fusion"
                    && other != &req.id
                    && (v["sources"]["person_pose"]["job_id"] == id
                        || v["sources"]["vballnet"]["job_id"] == id)
            });
            if !shared
                && all.iter().any(|(kind, other, v)| {
                    kind == "gpu"
                        && other == id
                        && v["project_id"] == req.project_id
                        && v["video"] == req.video
                })
            {
                selected.push(("gpu", id));
            }
        }
    }
    selected.sort_unstable();
    selected.dedup();
    for (stage, _, row) in &all {
        if row["project_id"] == req.project_id && row["video"] == req.video {
            continue;
        }
        let referenced = match stage.as_str() {
            "fusion" => ["person_pose", "vballnet"].iter().any(|key| {
                row["sources"][key]["job_id"]
                    .as_str()
                    .is_some_and(|id| selected.contains(&("gpu", id)))
            }),
            "tracking" => row["source_fusion_id"]
                .as_str()
                .is_some_and(|id| selected.contains(&("fusion", id))),
            "touches" => row["source_replay_id"]
                .as_str()
                .is_some_and(|id| selected.contains(&("tracking", id))),
            "rallies" => {
                row["source_replay_id"]
                    .as_str()
                    .is_some_and(|id| selected.contains(&("tracking", id)))
                    || row["source_touch_id"]
                        .as_str()
                        .is_some_and(|id| selected.contains(&("touches", id)))
            }
            _ => false,
        };
        if referenced {
            return Err(storage::conflict("Результат связан с другим видео"));
        }
    }
    let mut paths = artifact_paths(root, &selected)?;
    if req.kind == "fusion" {
        let parent = root.join("native_gpu_pose_runs");
        if parent.exists() {
            safe_folder(&parent).map_err(storage::bad_request)?;
            for entry in fs::read_dir(&parent)
                .map_err(|e| storage::internal(format!("List pose runs: {e}")))?
            {
                let entry = entry.map_err(|e| storage::internal(format!("Read pose run: {e}")))?;
                let id = entry.file_name().to_string_lossy().to_string();
                if !opaque_id(&id) {
                    continue;
                }
                safe_folder(&entry.path()).map_err(storage::bad_request)?;
                let Some(row) = storage::read_json(&entry.path().join("manifest.json"))? else {
                    continue;
                };
                if row["schema"] != "volley-native-gpu-pose/1" || row["pose_run_id"] != id {
                    return Err(storage::conflict("Повреждены сведения о позах"));
                }
                if row["fusion_id"] == req.id
                    && row["project_id"] == req.project_id
                    && row["video"] == req.video
                {
                    paths.push(("native_gpu_pose_runs".into(), id));
                }
            }
        }
    }
    let staged = stage_deletion(root, &paths, None, None)?;
    for (stage, id) in &selected {
        names_map.remove(&format!("{stage}:{id}"));
    }
    names_map.remove(&key);
    if let Err(error) = storage::write_json_atomic(&names_path, &names) {
        eprintln!("Analysis display-name cleanup: {error:?}");
    }
    Ok(Some(staged))
}

fn artifact_paths(
    root: &Path,
    selected: &[Artifact<'_>],
) -> Result<Vec<(String, String)>, ApiError> {
    let mut paths: Vec<(String, String)> = Vec::new();
    for (stage, id) in selected {
        let folder = STAGES.iter().find(|(s, _)| s == stage).unwrap().1;
        safe_folder(&root.join(folder).join(id)).map_err(storage::bad_request)?;
        paths.push((folder.to_owned(), (*id).to_owned()));
        let sidecars: &[&str] = match *stage {
            "rallies" => &["native_rally_marks", "native_action_reviews"],
            "tracking" => &["native_track_assignments", "native_reid_reviews"],
            _ => &[],
        };
        for sidecar in sidecars {
            let parent = root.join(sidecar);
            if !parent.exists() {
                continue;
            }
            safe_folder(&parent).map_err(storage::bad_request)?;
            let name = format!("{id}.json");
            let path = parent.join(&name);
            if fs::symlink_metadata(&path).is_ok() {
                storage::read_json(&path)?;
                paths.push(((*sidecar).to_owned(), name));
            }
        }
    }
    Ok(paths)
}

fn stage_deletion(
    root: &Path,
    paths: &[(String, String)],
    hidden_launch: Option<&str>,
    hidden_post: Option<&str>,
) -> Result<std::path::PathBuf, ApiError> {
    let journal = json!({"paths":paths,"hidden_launch":hidden_launch,"hidden_post":hidden_post});
    let txn = root.join("native_analysis_deletion");
    fs::create_dir(&txn).map_err(|e| storage::internal(format!("Create deletion journal: {e}")))?;
    if let Err(error) = storage::write_json_atomic(&txn.join("journal.json"), &journal) {
        let _ = fs::remove_dir(&txn);
        return Err(error);
    }
    for (index, (folder, name)) in paths.iter().enumerate() {
        if let Err(error) = fs::rename(root.join(folder).join(name), txn.join(index.to_string())) {
            recover(root)?;
            return Err(storage::internal(format!(
                "Move analysis for deletion: {error}"
            )));
        }
    }
    if let Err(error) = fs::rename(
        txn.join("journal.json"),
        root.join("native_analysis_deletion_committed.json"),
    ) {
        recover(root)?;
        return Err(storage::internal(format!(
            "Commit analysis deletion: {error}"
        )));
    }
    finish_launch_deletion(root, &journal)?;
    // Rename the committed transaction out of the fixed staging slot before
    // responding. Deletion of large evidence trees must not block the UI.
    let trash = root.join(format!(
        ".deleted-analysis-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let staged = match fs::rename(&txn, &trash) {
        Ok(()) => {
            let _ = fs::remove_file(root.join("native_analysis_deletion_committed.json"));
            trash
        }
        Err(error) => {
            eprintln!("Analysis cleanup staging rename: {error}");
            txn
        }
    };
    Ok(staged)
}

pub async fn change(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<EditRequest>,
) -> ApiResult<Value> {
    storage::validate_origin(&headers)?;
    if req.kind != "launch" {
        storage::video_name(&req.video)?;
    }
    projects::existing_project(&state, &req.project_id)?;
    let _lock = project_guard::write_guard(&state, &req.project_id)?;
    let _catalog_lock = catalog_guard(&state, &req.project_id)?;
    if (matches!(req.kind.as_str(), "launch" | "post_batch")
        && crate::studio_pipeline::has_active_for_project(&req.project_id).await)
        || crate::studio_pipeline::uses_analysis(&state, &req.project_id, &req.video, &req.id)
            .await?
    {
        return Err(storage::conflict(
            "Этот результат используется выполняющимся анализом",
        ));
    }
    if req.action == "delete"
        && (state
            .full_inference
            .has_active_for_project(&req.project_id)
            .await
            || state.montage.has_active_for_project(&req.project_id).await
            || state
                .preparation
                .has_active_for_project(&req.project_id)
                .await)
    {
        return Err(storage::conflict(
            "Удаление недоступно во время другой операции с данными",
        ));
    }
    let root = projects::project_root(&state).join(&req.project_id);
    safe_folder(&root).map_err(storage::bad_request)?;
    let staged = edit(&root, &req)?;
    if let Some(trash) = staged {
        tokio::task::spawn_blocking(move || {
            if let Err(error) = fs::remove_dir_all(&trash) {
                eprintln!("Background analysis cleanup {}: {error}", trash.display());
            }
        });
    }
    Ok(Json(json!({"ok":true})))
}

pub async fn rename(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<EditRequest>,
) -> ApiResult<Value> {
    if req.action != "rename" {
        return Err(storage::bad_request("Доступно только переименование"));
    }
    change(State(state), headers, Json(req)).await
}

pub async fn capabilities() -> Json<Value> {
    Json(json!({"analysis_edit":true}))
}

fn descendants<'a>(
    fusion: &str,
    entries: &'a [(&'a str, &'a str, Value)],
) -> Vec<(&'a str, &'a str)> {
    let replay: HashSet<&str> = entries
        .iter()
        .filter(|(stage, _, record)| *stage == "tracking" && record["source_fusion_id"] == fusion)
        .map(|(_, id, _)| *id)
        .collect();
    let touches: HashSet<&str> = entries
        .iter()
        .filter(|(stage, _, record)| {
            *stage == "touches"
                && record["source_replay_id"]
                    .as_str()
                    .is_some_and(|id| replay.contains(id))
        })
        .map(|(_, id, _)| *id)
        .collect();
    entries
        .iter()
        .filter(|(stage, id, record)| match *stage {
            "tracking" => replay.contains(id),
            "touches" => touches.contains(id),
            "rallies" => {
                record["source_replay_id"]
                    .as_str()
                    .is_some_and(|id| replay.contains(id))
                    || record["source_touch_id"]
                        .as_str()
                        .is_some_and(|id| touches.contains(id))
            }
            _ => false,
        })
        .map(|(stage, id, _)| (*stage, *id))
        .collect()
}
