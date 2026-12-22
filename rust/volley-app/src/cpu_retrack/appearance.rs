use super::{pose_refinement::decode_pose_frames, BoundedReader, PlayerFrameScope, MAX_ROW_BYTES};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::{BufWriter, Write},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};
use volley_inference::reid_openvino::{self, ReidDevice};
use volley_media::raw_decoder::AnalysisRange;

struct Sample {
    frame: u64,
    feature: Vec<f32>,
    isolated_bbox: Option<[f64; 4]>,
}

type Evidence = BTreeMap<(u64, u64), Vec<Sample>>;

#[derive(Debug, PartialEq, Eq)]
struct Correction {
    window: u64,
    uncertain_start: u64,
    start: u64,
    id: u64,
    swap_with: Option<u64>,
}

struct Transition<'a> {
    window: u64,
    id: u64,
    before: &'a [Sample],
    after: &'a [Sample],
}

impl Transition<'_> {
    fn bounds(&self) -> (u64, u64) {
        (self.before[1].frame + 1, self.after[0].frame)
    }

    fn exchanges_with(&self, other: &Self) -> bool {
        let (left, right) = self.bounds();
        let (other_left, other_right) = other.bounds();
        self.window == other.window
            && self.id != other.id
            && left <= other_right
            && other_left <= right
            && similarities(self.before, other.after).all(|score| score >= 0.72)
            && similarities(other.before, self.after).all(|score| score >= 0.72)
    }
}

fn similarities<'a>(a: &'a [Sample], b: &'a [Sample]) -> impl Iterator<Item = f32> + 'a {
    a.iter().flat_map(|left| {
        b.iter().map(|right| {
            left.feature
                .iter()
                .zip(&right.feature)
                .map(|(x, y)| x * y)
                .sum()
        })
    })
}

fn corrections(evidence: &Evidence) -> Vec<Correction> {
    let mut transitions = Vec::new();
    for (&(window, id), samples) in evidence {
        for run in samples.windows(4) {
            let (before, after) = run.split_at(2);
            if run
                .windows(2)
                .all(|pair| pair[1].frame - pair[0].frame <= 30)
                && after[0].frame - before[1].frame <= 20
                && similarities(&before[..1], &before[1..]).all(|s| s >= 0.72)
                && similarities(&after[..1], &after[1..]).all(|s| s >= 0.72)
                && similarities(before, after).all(|s| s <= 0.55)
            {
                transitions.push(Transition {
                    window,
                    id,
                    before,
                    after,
                });
            }
        }
    }
    let partner = |index: usize| {
        let mut matches = transitions
            .iter()
            .enumerate()
            .filter(|(_, other)| transitions[index].exchanges_with(other));
        let (partner, _) = matches.next()?;
        matches.next().is_none().then_some(partner)
    };
    let mut changes = Vec::new();
    for (index, transition) in transitions.iter().enumerate() {
        let (mut uncertain_start, mut start) = transition.bounds();
        let mut swap_with = None;
        if let Some(other) = partner(index).filter(|&other| partner(other) == Some(index)) {
            if other < index {
                continue;
            }
            let (other_left, other_start) = transitions[other].bounds();
            uncertain_start = uncertain_start.min(other_left);
            start = start.max(other_start);
            swap_with = Some(transitions[other].id);
        } else if let (Some(a), Some(b)) = (
            transition.before[1].isolated_bbox,
            transition.after[0].isolated_bbox,
        ) {
            if start - transition.before[1].frame == SAMPLE_STRIDE
                && volley_core::bbox_iou(a, b) >= 0.50
            {
                continue;
            }
        }
        changes.push(Correction {
            window: transition.window,
            uncertain_start,
            start,
            id: transition.id,
            swap_with,
        });
    }
    changes.sort_unstable_by_key(|event| (event.start, event.id));
    changes
}

const SAMPLE_STRIDE: u64 = 10;
const BATCH_SIZE: usize = 32;
pub(super) const POLICY: &str = "local_appearance_handoffs_v2";

struct Crop {
    frame: u64,
    window: u64,
    id: u64,
    bbox: [f64; 4],
    isolated: bool,
}

#[derive(Default)]
pub(super) struct Outcome {
    pub sha: String,
    pub samples: u64,
    pub swaps: u64,
    pub splits: u64,
    pub withheld_detections: u64,
    pub withheld_poses: u64,
}

pub(super) struct Input<'a> {
    pub path: &'a Path,
    pub sha: &'a str,
    pub frames: u64,
    pub decoded_frames: u64,
    pub original: &'a Path,
    pub range: Option<AnalysisRange>,
    pub scope: &'a PlayerFrameScope,
    pub repository: &'a Path,
    pub device: ReidDevice,
    pub fingerprint: &'a str,
    pub last_allocated_id: u64,
}

fn sample_plan(input: &Input<'_>, cancel: &AtomicBool) -> Result<BTreeMap<u64, Vec<Crop>>, String> {
    let mut reader = BoundedReader::open(input.path)?;
    let mut plan = BTreeMap::<u64, Vec<Crop>>::new();
    let mut counts = BTreeMap::<(u64, u64), usize>::new();
    for frame in 0..input.frames {
        if cancel.load(Ordering::Acquire) {
            return Err("cancelled".into());
        }
        let line = reader.line()?.ok_or("Appearance input truncated")?;
        if !frame.is_multiple_of(SAMPLE_STRIDE) {
            continue;
        }
        let row: Value = serde_json::from_slice(&line).map_err(|error| error.to_string())?;
        if row["frame_index"] != frame {
            return Err("Appearance input frame mismatch".into());
        }
        let Some(window) = row["rally_roster_window"].as_u64() else {
            continue;
        };
        let players = row["tracked_players"]
            .as_array()
            .ok_or("Missing appearance players")?;
        let boxes = players
            .iter()
            .map(|player| {
                serde_json::from_value::<[f64; 4]>(player["detection"]["bbox_xyxy_norm"].clone())
                    .map_err(|error| error.to_string())
            })
            .collect::<Result<Vec<_>, _>>()?;
        for (index, player) in players.iter().enumerate() {
            if player["measurement_source"] != "detector_bbox"
                || !player["pose_crop_origin"].is_null()
                || !player["occluding_track_id"].is_null()
                || player["occluding_track_ids"]
                    .as_array()
                    .is_some_and(|ids| !ids.is_empty())
                || player["detection"]["score"]
                    .as_f64()
                    .is_none_or(|score| score < 0.55)
            {
                continue;
            }
            let id = player["track_id"]
                .as_u64()
                .ok_or("Missing appearance Track ID")?;
            let bbox = boxes[index];
            let isolated = boxes.iter().enumerate().all(|(other, &candidate)| {
                index == other || volley_core::bbox_iou(bbox, candidate) == 0.0
            });
            plan.entry(frame).or_default().push(Crop {
                frame,
                window,
                id,
                bbox,
                isolated,
            });
            *counts.entry((window, id)).or_default() += 1;
        }
    }
    if reader.line()?.is_some() || reader.finish() != input.sha {
        return Err("Appearance input checksum mismatch".into());
    }
    plan.retain(|_, crops| {
        crops.retain(|crop| counts[&(crop.window, crop.id)] >= 4);
        !crops.is_empty()
    });
    Ok(plan)
}

fn infer(
    input: &Input<'_>,
    library: &Path,
    cpu: &mut Option<reid_openvino::Encoder>,
    pending: &mut Vec<(Crop, Vec<f32>)>,
    evidence: &mut Evidence,
    changes: &mut Vec<Correction>,
    sample_count: &mut u64,
) -> Result<(), String> {
    if pending.is_empty() {
        return Ok(());
    }
    let inputs = pending
        .iter()
        .map(|(_, tensor)| tensor.as_slice())
        .collect::<Vec<_>>();
    let vectors = if input.device == ReidDevice::Cpu {
        let encoder = match cpu {
            Some(encoder) => encoder,
            None => cpu.insert(reid_openvino::Encoder::load(input.repository, library)?),
        };
        inputs
            .iter()
            .map(|pixels| encoder.infer(pixels))
            .collect::<Result<Vec<_>, _>>()?
    } else {
        reid_openvino::infer_batch_on(input.repository, library, &inputs, input.device)?
    };
    if vectors.len() != pending.len() {
        return Err("Appearance batch count changed".into());
    }
    for ((crop, _), feature) in pending.drain(..).zip(vectors) {
        if evidence
            .first_key_value()
            .is_some_and(|(&(window, _), _)| window != crop.window)
        {
            changes.extend(corrections(evidence));
            evidence.clear();
        }
        if feature.is_empty() || feature.iter().any(|value| !value.is_finite()) {
            return Err("Invalid appearance embedding".into());
        }
        evidence
            .entry((crop.window, crop.id))
            .or_default()
            .push(Sample {
                frame: crop.frame,
                feature,
                isolated_bbox: crop.isolated.then_some(crop.bbox),
            });
        *sample_count += 1;
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct Edit {
    uncertain_start: u64,
    start: u64,
    target: u64,
}

type Edits = BTreeMap<u64, Vec<Edit>>;

fn track_edits(changes: &[Correction], mut last_id: u64) -> Result<Edits, String> {
    let mut edits = Edits::new();
    for change in changes {
        let target = |id| {
            edits
                .get(&id)
                .and_then(|history| history.last())
                .map_or(id, |edit| edit.target)
        };
        let id = change.id;
        let (replacement, swapped) = if let Some(other) = change.swap_with {
            (target(other), Some((other, target(id))))
        } else {
            last_id = last_id
                .checked_add(1)
                .ok_or("Appearance Track ID overflow")?;
            (last_id, None)
        };
        let edit = Edit {
            uncertain_start: change.uncertain_start,
            start: change.start,
            target: replacement,
        };
        edits.entry(id).or_default().push(edit);
        if let Some((other, target)) = swapped {
            edits
                .entry(other)
                .or_default()
                .push(Edit { target, ..edit });
        }
    }
    Ok(edits)
}

fn resolved_track(edits: &Edits, id: u64, frame: u64) -> Option<u64> {
    let Some(history) = edits.get(&id) else {
        return Some(id);
    };
    for edit in history.iter().rev() {
        if frame >= edit.uncertain_start {
            return (frame >= edit.start).then_some(edit.target);
        }
    }
    Some(id)
}

fn rewrite_frame(
    row: &mut Value,
    frame: u64,
    edits: &Edits,
    outcome: &mut Outcome,
) -> Result<(), String> {
    let resolve = |id| resolved_track(edits, id, frame);
    let mut withheld = Vec::new();
    let players = row["tracked_players"]
        .as_array_mut()
        .ok_or("Missing finalized players")?;
    let mut ids = BTreeSet::new();
    for player in players.iter_mut() {
        let id = player["track_id"]
            .as_u64()
            .ok_or("Missing finalized Track ID")?;
        let Some(target) = resolve(id) else {
            outcome.withheld_detections +=
                u64::from(player["measurement_source"] == "detector_bbox");
            outcome.withheld_poses += u64::from(!player["pose"].is_null());
            withheld.push(id);
            *player = Value::Null;
            continue;
        };
        if !ids.insert(target) {
            return Err("Appearance correction generated a duplicate Track ID".into());
        }
        if target != id {
            player["track_id"] = json!(target);
            player["rally_roster_track_id"] = json!(id);
        }
        if let Some(id) = player["occluding_track_id"].as_u64() {
            if let Some(target) = resolve(id) {
                player["occluding_track_id"] = json!(target);
            } else {
                player.as_object_mut().unwrap().remove("occluding_track_id");
            }
        }
        if let Some(ids) = player
            .get_mut("occluding_track_ids")
            .and_then(Value::as_array_mut)
        {
            *ids = ids
                .iter()
                .filter_map(|id| resolve(id.as_u64()?))
                .map(|id| json!(id))
                .collect();
        }
    }
    players.retain(|player| !player.is_null());
    if let Some(ids) = row
        .get_mut("interpolated_track_ids")
        .and_then(Value::as_array_mut)
    {
        *ids = ids
            .iter()
            .filter_map(|id| resolve(id.as_u64()?))
            .map(|id| json!(id))
            .collect();
    }
    if !withheld.is_empty() {
        row["appearance_unresolved_track_ids"] = json!(withheld);
    }
    Ok(())
}

fn apply(
    input: &Input<'_>,
    changes: &[Correction],
    outcome: &mut Outcome,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let edits = track_edits(changes, input.last_allocated_id)?;
    let affected = changes
        .iter()
        .map(|change| change.window)
        .collect::<BTreeSet<_>>();
    let mut windows =
        crate::rally_handoff::rally_windows(&input.scope.selected, &input.scope.rallies)?
            .into_iter()
            .filter(|window| affected.contains(&window.left))
            .peekable();
    let tmp = input.path.with_extension("appearance.partial");
    let mut reader = BoundedReader::open(input.path)?;
    let mut writer = BufWriter::new(
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp)
            .map_err(|error| error.to_string())?,
    );
    let mut hash = Sha256::new();
    for frame in 0..input.frames {
        if cancel.load(Ordering::Acquire) {
            return Err("cancelled".into());
        }
        let line = reader
            .line()?
            .ok_or("Appearance input truncated before publication")?;
        while windows.peek().is_some_and(|window| frame > window.right) {
            windows.next();
        }
        if windows.peek().is_none_or(|window| frame < window.left) {
            writer.write_all(&line).map_err(|error| error.to_string())?;
            hash.update(&line);
            continue;
        }
        let mut row: Value = serde_json::from_slice(&line).map_err(|error| error.to_string())?;
        if row["frame_index"] != frame {
            return Err("Appearance input changed before publication".into());
        }
        rewrite_frame(&mut row, frame, &edits, outcome)?;
        let mut bytes = serde_json::to_vec(&row).map_err(|error| error.to_string())?;
        bytes.push(b'\n');
        if bytes.len() > MAX_ROW_BYTES {
            return Err("Appearance output exceeds frame size limit".into());
        }
        writer
            .write_all(&bytes)
            .map_err(|error| error.to_string())?;
        hash.update(&bytes);
    }
    if reader.line()?.is_some() || reader.finish() != input.sha {
        return Err("Appearance source changed before publication".into());
    }
    writer.flush().map_err(|error| error.to_string())?;
    writer
        .get_ref()
        .sync_all()
        .map_err(|error| error.to_string())?;
    drop(writer);
    fs::rename(tmp, input.path).map_err(|error| error.to_string())?;
    outcome.sha = format!("{:x}", hash.finalize());
    Ok(())
}

pub(super) fn check(input: Input<'_>, cancel: &AtomicBool) -> Result<Outcome, String> {
    let mut outcome = Outcome {
        sha: input.sha.to_owned(),
        ..Outcome::default()
    };
    let mut plan = sample_plan(&input, cancel)?;
    if plan.is_empty() {
        return Ok(outcome);
    }

    let library = std::env::var_os("VOLLEY_OPENVINO_C_LIB")
        .ok_or("Native OpenVINO C runtime is not configured for appearance comparison")?;
    let library = Path::new(&library);
    let mut evidence = Evidence::new();
    let mut changes = Vec::new();
    let mut intervals = Vec::<(u64, u64)>::new();
    for &frame in plan.keys() {
        match intervals.last_mut() {
            Some((_, end)) if frame - *end <= SAMPLE_STRIDE * 3 => *end = frame,
            _ => intervals.push((frame, frame)),
        }
    }
    let mut pending = Vec::with_capacity(BATCH_SIZE);
    let mut cpu = None;
    let mut feed = |pending: &mut Vec<_>| {
        infer(
            &input,
            library,
            &mut cpu,
            pending,
            &mut evidence,
            &mut changes,
            &mut outcome.samples,
        )
    };
    decode_pose_frames(
        input.original,
        input.decoded_frames,
        input.range,
        Some(&intervals),
        cancel,
        |frame, image| {
            if let Some(crops) = plan.remove(&frame) {
                for crop in crops {
                    if let Some(tensor) = image.appearance_tensor(crop.bbox)? {
                        pending.push((crop, tensor));
                        if pending.len() == BATCH_SIZE {
                            feed(&mut pending)?;
                        }
                    }
                }
            }
            Ok(())
        },
    )?;
    feed(&mut pending)?;
    if !plan.is_empty() || reid_openvino::fingerprint(input.repository)? != input.fingerprint {
        return Err("Appearance source frames or model changed".into());
    }
    changes.extend(corrections(&evidence));
    outcome.swaps = changes
        .iter()
        .filter(|change| change.swap_with.is_some())
        .count() as u64;
    outcome.splits = changes.len() as u64 - outcome.swaps;
    if !changes.is_empty() {
        changes.sort_unstable_by_key(|event| (event.start, event.id));
        apply(&input, &changes, &mut outcome, cancel)?;
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(labels: &[usize]) -> Vec<Sample> {
        labels
            .iter()
            .enumerate()
            .map(|(index, &label)| Sample {
                frame: 100 + index as u64 * 10,
                feature: (0..3).map(|i| f32::from(i == label)).collect(),
                isolated_bbox: None,
            })
            .collect()
    }

    #[test]
    fn appearance_restores_original_ids_after_a_mutual_switch() {
        let evidence = BTreeMap::from([
            ((10, 4), samples(&[0, 0, 0, 1, 1, 1])),
            ((10, 7), samples(&[1, 1, 1, 0, 0, 0])),
            ((99, 9), samples(&[1, 1, 1, 0, 0, 0])),
        ]);
        assert_eq!(
            corrections(&evidence)[0],
            Correction {
                window: 10,
                uncertain_start: 121,
                start: 130,
                id: 4,
                swap_with: Some(7),
            }
        );
    }

    #[test]
    fn appearance_rewrites_ids_without_moving_measured_pose() {
        let changes = vec![Correction {
            window: 10,
            uncertain_start: 121,
            start: 130,
            id: 4,
            swap_with: Some(7),
        }];
        let edits = track_edits(&changes, 7).unwrap();
        let original = json!({"tracked_players":[
            {"track_id":4,"measurement_source":"detector_bbox","pose":[[0.3,0.5,0.95]],"occluding_track_ids":[7]},
            {"track_id":7,"measurement_source":"interpolated_track_bbox","pose":[[0.6,0.7,0.8]]}
        ],"interpolated_track_ids":[7]});
        let mut uncertain = original.clone();
        let mut outcome = Outcome::default();
        rewrite_frame(&mut uncertain, 125, &edits, &mut outcome).unwrap();
        assert_eq!(uncertain["tracked_players"], json!([]));
        assert_eq!(uncertain["interpolated_track_ids"], json!([]));
        assert_eq!(outcome.withheld_detections, 1);
        let mut corrected = original;
        rewrite_frame(&mut corrected, 130, &edits, &mut outcome).unwrap();
        assert_eq!(corrected["tracked_players"][0]["track_id"], 7);
        assert_eq!(
            corrected["tracked_players"][0]["pose"],
            json!([[0.3, 0.5, 0.95]])
        );
        assert_eq!(
            corrected["tracked_players"][0]["occluding_track_ids"],
            json!([4])
        );
        assert_eq!(corrected["interpolated_track_ids"], json!([4]));
    }

    #[test]
    fn appearance_runs_on_local_video_crops_without_reference_photos() {
        let Some(repository) = std::env::var_os("VOLLEY_TEST_APPEARANCE_REPOSITORY") else {
            return;
        };
        let repository = Path::new(&repository);
        let root = std::env::temp_dir().join(format!("volley-appearance-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let original = root.join("synthetic.mp4");
        let tracked = root.join("tracked.jsonl");
        let encoded = std::process::Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:size=128x192:rate=30",
                "-frames:v",
                "60",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&original)
            .output()
            .unwrap();
        assert!(
            encoded.status.success(),
            "{}",
            String::from_utf8_lossy(&encoded.stderr)
        );
        let bytes = (0..60)
            .map(|frame| {
                let row = json!({"frame_index":frame,"rally_roster_window":0,"tracked_players":[
                    {"track_id":1,"measurement_source":"detector_bbox","detection":{
                        "score":0.95,"bbox_xyxy_norm":[0.2,0.2,0.8,0.8]
                    }}
                ]});
                format!("{row}\n")
            })
            .collect::<String>()
            .into_bytes();
        fs::write(&tracked, &bytes).unwrap();
        let sha = format!("{:x}", Sha256::digest(&bytes));
        let scope = PlayerFrameScope {
            selected: vec![(0, 59)],
            rallies: vec![(0, 59)],
            ball_job_id: String::new(),
            mask_sha256: String::new(),
        };
        let fingerprint = reid_openvino::fingerprint(repository).unwrap();
        let result = check(
            Input {
                path: &tracked,
                sha: &sha,
                frames: 60,
                decoded_frames: 60,
                original: &original,
                range: None,
                scope: &scope,
                repository,
                device: ReidDevice::Cpu,
                fingerprint: &fingerprint,
                last_allocated_id: 1,
            },
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!((result.samples, result.swaps, result.splits), (6, 0, 0));
        assert_eq!(result.sha, sha);
        assert_eq!(fs::read(&tracked).unwrap(), bytes);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn appearance_keeps_an_isolated_player_when_the_crop_changes() {
        let mut run = samples(&[0, 0, 1, 1]);
        for (sample, bbox) in run.iter_mut().zip([
            [0.531, 0.329, 0.582, 0.371],
            [0.531, 0.328, 0.583, 0.370],
            [0.525, 0.321, 0.583, 0.370],
            [0.518, 0.319, 0.560, 0.372],
        ]) {
            sample.isolated_bbox = Some(bbox);
        }
        assert!(corrections(&BTreeMap::from([((10, 4), run)])).is_empty());
    }

    #[test]
    fn appearance_keeps_reciprocal_evidence_when_one_box_stays_in_place() {
        let mut run = samples(&[0, 0, 1, 1]);
        for sample in &mut run {
            sample.isolated_bbox = Some([0.3, 0.4, 0.4, 0.6]);
        }
        let evidence = BTreeMap::from([((10, 4), run), ((10, 7), samples(&[1, 1, 0, 0]))]);
        let changes = corrections(&evidence);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].swap_with, Some(7));
    }

    #[test]
    fn appearance_splits_sustained_handoff_but_ignores_one_bad_crop() {
        let evidence = BTreeMap::from([
            ((10, 4), samples(&[0, 0, 2, 0, 0])),
            ((10, 7), samples(&[1, 1, 1, 0, 0, 0])),
        ]);
        assert_eq!(
            corrections(&evidence),
            vec![Correction {
                window: 10,
                uncertain_start: 121,
                start: 130,
                id: 7,
                swap_with: None,
            }]
        );
    }
}
