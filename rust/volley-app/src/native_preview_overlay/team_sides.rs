use super::{for_each_verified_scoped_frame, overlay_players};
#[cfg(test)]
use serde_json::json;
use serde_json::Value;
use std::{
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};
use volley_core::court_geometry::{resolve_team_sides, CourtSide, CourtTransform, TeamSideVotes};

pub(crate) type Sides = BTreeMap<u64, CourtSide>;
type CacheKey = (PathBuf, String, String, (u64, u64));
type Cache = VecDeque<(CacheKey, Arc<Sides>)>;
static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();

pub(crate) fn rally_sides(
    source: (&Path, &str, u64),
    interval: (u64, u64),
    court: &CourtTransform,
    revision: &str,
) -> Result<Arc<Sides>, String> {
    let (path, sha, total) = source;
    let key = (
        path.to_owned(),
        sha.to_owned(),
        revision.to_owned(),
        interval,
    );
    let cache = CACHE.get_or_init(|| Mutex::new(VecDeque::new()));
    if let Some(sides) = cache
        .lock()
        .map_err(|_| "Team side cache lock")?
        .iter()
        .find(|(cached, _)| cached == &key)
        .map(|(_, sides)| Arc::clone(sides))
    {
        return Ok(sides);
    }
    let mut votes = BTreeMap::<u64, TeamSideVotes>::new();
    for_each_verified_scoped_frame(path, sha, total, &[interval], |item| {
        if let Some((frame, bytes)) = item {
            let row: Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
            if row["frame_index"].as_u64() != Some(frame) {
                return Err("Invalid team side source frame".into());
            }
            for player in overlay_players(&row) {
                if player["interpolated"] == true {
                    continue;
                }
                if let (Some(id), Some(bbox)) =
                    (player["id"].as_u64(), super::box_norm(&player["box"]))
                {
                    let ankles = (player["pose_interpolated"] != true)
                        .then(|| player["pose"].as_array())
                        .flatten()
                        .and_then(|pose| {
                            Some([
                                serde_json::from_value(pose.get(15)?.clone()).ok()?,
                                serde_json::from_value(pose.get(16)?.clone()).ok()?,
                            ])
                        });
                    votes
                        .entry(id)
                        .or_default()
                        .observe_with_pose(court, bbox, ankles);
                }
            }
        }
        Ok(())
    })?;
    let sides = Arc::new(resolve_team_sides(votes));
    let mut entries = cache.lock().map_err(|_| "Team side cache lock")?;
    if entries.len() >= 128 {
        entries.pop_front();
    }
    entries.push_back((key, Arc::clone(&sides)));
    Ok(sides)
}

#[cfg(test)]
pub(super) fn annotate(
    frames: &mut [Value],
    source: (&Path, &str, u64),
    intervals: &[(u64, u64)],
    court: &CourtTransform,
    revision: &str,
) -> Result<(), String> {
    for &(start, end) in intervals {
        if !frames.iter().any(|row| {
            row["frame"]
                .as_u64()
                .is_some_and(|frame| (start..=end).contains(&frame))
        }) {
            continue;
        }
        let sides = rally_sides(source, (start, end), court, revision)?;
        for row in frames.iter_mut().filter(|row| {
            row["frame"]
                .as_u64()
                .is_some_and(|frame| (start..=end).contains(&frame))
        }) {
            if let Some(players) = row["players"].as_array_mut() {
                for player in players {
                    player["team_side"] =
                        json!(player["id"].as_u64().and_then(|id| sides.get(&id)));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::fs;

    #[test]
    fn measured_ankles_resolve_weak_box_side_without_changing_clear_players() {
        let root = std::env::temp_dir().join(format!("volley-pose-sides-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("tracked_frames.jsonl");
        let court = CourtTransform::new([[0.1, 0.2], [0.9, 0.2], [0.9, 0.8], [0.1, 0.8]]).unwrap();
        let mut bytes = Vec::new();
        for frame in 0..30 {
            let player = |id, box_x, ankle_x, synthetic| {
                let [x, y] = court.floor_to_image([box_x, 0.0]).unwrap();
                let [ax, ay] = court.floor_to_image([ankle_x, 0.0]).unwrap();
                let mut pose = [[0.0; 3]; 17];
                pose[15] = [ax, ay, 0.9];
                pose[16] = [ax, ay, 0.9];
                json!({"track_id":id,"is_verified_athlete":false,
                    "detection":{"bbox_xyxy_norm":[x-0.1,y-0.2,x+0.1,y]},
                    "pose":pose,"pose_interpolated":synthetic})
            };
            let row = json!({"frame_index":frame,"tracked_players":[
                player(1,-1.0,0.4,false),player(2,1.0,-0.4,false),
                player(3,-0.5,0.4,false),player(4,-0.5,0.4,true)
            ]});
            bytes.extend(serde_json::to_vec(&row).unwrap());
            bytes.push(b'\n');
        }
        fs::write(&path, &bytes).unwrap();
        let sha = format!("{:x}", Sha256::digest(&bytes));
        let sides = rally_sides((&path, &sha, 30), (0, 29), &court, "pose-test").unwrap();
        assert_eq!(sides[&1], CourtSide::Near);
        assert_eq!(sides[&2], CourtSide::Far);
        assert_eq!(sides[&3], CourtSide::Far);
        assert_eq!(sides[&4], CourtSide::Near);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn balanced_sides_use_the_full_rally_and_keep_confirmed_players() {
        let root =
            std::env::temp_dir().join(format!("volley-balanced-sides-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("tracked_frames.jsonl");
        let mut bytes = Vec::new();
        for frame in 0..10 {
            let (near, far) = if frame < 5 {
                (0.25, 0.75)
            } else {
                (0.75, 0.25)
            };
            let p = |id, x: f64| {
                json!({"track_id":id,"is_verified_athlete":false,
                "detection":{"bbox_xyxy_norm":[x-0.02,0.3,x+0.02,0.6]}})
            };
            let ambiguous = [near, far, near, far, 0.5][frame % 5];
            let row = json!({
                "frame_index":frame,"track_ids_provisional":true,
                "confirmed_athlete_identities":false,"touches_confirmed":false,
                "interpolated_track_ids":[8],
                "tracked_players":[p(1,near),p(2,near),p(3,near),p(4,far),p(5,far),p(6,ambiguous),p(8,near)]
            });
            bytes.extend(serde_json::to_vec(&row).unwrap());
            bytes.push(b'\n');
        }
        fs::write(&path, &bytes).unwrap();
        let sha = format!("{:x}", Sha256::digest(&bytes));
        let court = CourtTransform::new([[0.1, 0.2], [0.9, 0.2], [0.9, 0.8], [0.1, 0.8]]).unwrap();
        let mut frames = vec![
            json!({"frame":0,"players":[{"id":1},{"id":6},{"id":8}]}),
            json!({"frame":4,"players":[{"id":1},{"id":6},{"id":8}]}),
            json!({"frame":5,"players":[{"id":1},{"id":6},{"id":8}]}),
        ];
        annotate(
            &mut frames,
            (&path, &sha, 10),
            &[(0, 4), (5, 9)],
            &court,
            "test",
        )
        .unwrap();
        assert_eq!(frames[0]["players"][0]["team_side"], "near");
        assert_eq!(frames[0]["players"][1]["team_side"], "far");
        assert_eq!(frames[1]["players"][1]["team_side"], "far");
        assert_eq!(frames[2]["players"][0]["team_side"], "far");
        assert_eq!(frames[2]["players"][1]["team_side"], "near");
        assert!(frames[0]["players"][2]["team_side"].is_null());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn team_sides_are_constant_within_each_rally_and_ignore_interpolation() {
        let root = std::env::temp_dir().join(format!("volley-team-sides-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("tracked_frames.jsonl");
        let mut bytes = Vec::new();
        for frame in 0..10 {
            let (x, y) = if frame < 5 {
                (0.25, 0.75)
            } else {
                (0.75, 0.25)
            };
            let p = |id, x: f64| {
                json!({"track_id":id,"is_verified_athlete":false,
                "detection":{"bbox_xyxy_norm":[x-0.02,0.3,x+0.02,0.6]}})
            };
            let row = json!({
                "frame_index":frame,"track_ids_provisional":true,
                "confirmed_athlete_identities":false,"touches_confirmed":false,
                "interpolated_track_ids":[3],
                "tracked_players":[p(1,if frame==4 {y} else {x}),p(2,y),p(3,0.35)]
            });
            bytes.extend(serde_json::to_vec(&row).unwrap());
            bytes.push(b'\n');
        }
        fs::write(&path, &bytes).unwrap();
        let sha = format!("{:x}", Sha256::digest(&bytes));
        let court = CourtTransform::new([[0.1, 0.2], [0.9, 0.2], [0.9, 0.8], [0.1, 0.8]]).unwrap();
        let mut frames = vec![
            json!({"frame":4,"players":[{"id":1},{"id":2},{"id":3}]}),
            json!({"frame":5,"players":[{"id":1},{"id":2},{"id":3}]}),
        ];
        annotate(
            &mut frames,
            (&path, &sha, 10),
            &[(0, 4), (5, 9)],
            &court,
            "test",
        )
        .unwrap();
        assert_eq!(frames[0]["players"][0]["team_side"], "near");
        assert_eq!(frames[0]["players"][1]["team_side"], "far");
        assert!(frames[0]["players"][2]["team_side"].is_null());
        assert_eq!(frames[1]["players"][0]["team_side"], "far");
        assert_eq!(frames[1]["players"][1]["team_side"], "near");
        assert!(frames[1]["players"][2]["team_side"].is_null());
        fs::remove_dir_all(root).unwrap();
    }
}
