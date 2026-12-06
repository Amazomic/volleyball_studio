use super::{BoundedReader, PlayerFrameScope, MAX_ROW_BYTES};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::{self, OpenOptions},
    io::{BufWriter, Write},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};
#[cfg(test)]
use volley_core::tracker::DEFAULT_PLAYER_MAX_GAP_FRAMES;
use volley_core::{
    court_geometry::{
        CourtTransform, COURT_LENGTH_M, COURT_WIDTH_M, ON_COURT_LENGTH_MARGIN_M,
        SERVE_ZONE_MARGIN_M,
    },
    fusion::Candidate,
};

#[derive(Deserialize)]
struct Frame {
    frame_index: u64,
    tracked_players: Vec<Observation>,
    #[serde(default)]
    pending_short_track_observations: Vec<Observation>,
    #[serde(default)]
    selected_ball: Value,
}

#[derive(Deserialize)]
struct Observation {
    track_id: u64,
    detection: Candidate,
}

#[derive(Default)]
struct Track {
    start: Option<u64>,
    end: u64,
    observed: u64,
    first_boxes: Vec<(u64, [f64; 4])>,
    last_boxes: VecDeque<(u64, [f64; 4])>,
    first_reliable: Option<(u64, [f64; 4])>,
    last_reliable: Option<(u64, [f64; 4])>,
    first_occluder: Option<u64>,
    last_occluder: Option<u64>,
}

#[derive(Default)]
struct Simultaneous {
    total: u32,
    compatible: u32,
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    values[values.len() / 2]
}

#[derive(Clone, Copy)]
struct Motion {
    origin: f64,
    value: f64,
    velocity: f64,
    error: f64,
}

impl Motion {
    fn at(self, frame: f64) -> f64 {
        self.value + self.velocity * (frame - self.origin)
    }
}

fn fit_motion(samples: &[(u64, [f64; 4])], point: impl Fn([f64; 4]) -> f64) -> Option<Motion> {
    let first = samples.first()?.0;
    let last = samples.last()?.0;
    if samples.len() < 3 || last - first < 4 || last - first > 60 {
        return None;
    }
    let origin = first as f64;
    let mut slopes = Vec::new();
    for (i, &(at, a)) in samples.iter().enumerate() {
        for &(next, b) in &samples[i + 1..] {
            if next - at >= 3 {
                slopes.push((point(b) - point(a)) / (next - at) as f64);
            }
        }
    }
    if slopes.is_empty() {
        return None;
    }
    let velocity = median(slopes);
    let value = median(
        samples
            .iter()
            .map(|&(at, b)| point(b) - velocity * (at as f64 - origin))
            .collect(),
    );
    let error = median(
        samples
            .iter()
            .map(|&(at, b)| (point(b) - value - velocity * (at as f64 - origin)).abs())
            .collect(),
    );
    Some(Motion {
        origin,
        value,
        velocity,
        error,
    })
}

fn box_size(b: [f64; 4]) -> [f64; 2] {
    [b[2] - b[0], b[3] - b[1]]
}

fn box_center_x(b: [f64; 4]) -> f64 {
    (b[0] + b[2]) * 0.5
}

fn compatible_boxes(a: [f64; 4], b: [f64; 4]) -> bool {
    let [aw, ah] = box_size(a);
    let [bw, bh] = box_size(b);
    let intersection =
        (a[2].min(b[2]) - a[0].max(b[0])).max(0.0) * (a[3].min(b[3]) - a[1].max(b[1])).max(0.0);
    let width = aw.min(bw);
    let height = ah.min(bh);
    width >= 0.008
        && height >= 0.025
        && intersection >= 0.75 * (aw * ah).min(bw * bh)
        && (box_center_x(a) - box_center_x(b)).abs() <= (0.35 * width).max(0.004)
        && (a[1] - b[1]).abs().min((a[3] - b[3]).abs()) <= (0.12 * height).max(0.005)
}

fn motion_handoff(old: &Track, new: &Track, start: u64, max_gap_frames: u64) -> Option<f64> {
    let a = old.last_boxes.iter().copied().collect::<Vec<_>>();
    let b = &new.first_boxes;
    let gap = start.saturating_sub(old.end);
    if gap > max_gap_frames
        || old.end.saturating_sub(a.last()?.0) > 10
        || b.first()?.0.saturating_sub(start) > 10
    {
        return None;
    }
    let size = |samples: &[(u64, [f64; 4])], axis: usize| {
        median(
            samples
                .iter()
                .map(|&(_, bbox)| box_size(bbox)[axis])
                .collect(),
        )
    };
    let (aw, bw) = (size(&a, 0), size(b, 0));
    let (ah, bh) = (size(&a, 1), size(b, 1));
    if aw.min(bw) < 0.008
        || ah.min(bh) < 0.025
        || aw.max(bw) > 1.8 * aw.min(bw)
        || ah.max(bh)
            > if gap == 0 {
                2.5 * ah.min(bh)
            } else {
                2.0 * ah.min(bh)
            }
    {
        return None;
    }
    let stable = |samples: &[(u64, [f64; 4])], width: f64, height: f64| {
        samples
            .iter()
            .copied()
            .filter(|&(_, bbox)| {
                let [w, h] = box_size(bbox);
                w >= 0.7 * width && h >= 0.75 * height && h <= 1.35 * height
            })
            .collect::<Vec<_>>()
    };
    let a = stable(&a, aw, ah);
    let b = stable(b, bw, bh);
    let from = old.end as f64;
    let to = start as f64;
    let tolerance_x = (aw.min(bw) * 0.40 + 0.00015 * gap as f64).clamp(0.006, 0.025);
    let tolerance_y = (ah.min(bh) * 0.12 + 0.0002 * gap as f64).clamp(0.007, 0.035);
    let compare = |left: Motion, right: Motion, tolerance: f64| -> Option<f64> {
        if left.error > tolerance * 0.6 || right.error > tolerance * 0.6 {
            return None;
        }
        let forward = (left.at(to) - right.at(to)).abs();
        let backward = (left.at(from) - right.at(from)).abs();
        if forward.max(backward) > tolerance {
            return None;
        }
        Some((forward + backward) * 0.5)
    };
    let x = compare(
        fit_motion(&a, box_center_x)?,
        fit_motion(&b, box_center_x)?,
        tolerance_x,
    )?;
    let y = [1, 3]
        .into_iter()
        .filter_map(|edge| {
            compare(
                fit_motion(&a, |bbox| bbox[edge])?,
                fit_motion(&b, |bbox| bbox[edge])?,
                tolerance_y,
            )
        })
        .min_by(f64::total_cmp)?;
    Some(x.hypot(y) + 0.0006 * gap as f64)
}
fn complementary_parts(a: &Candidate, b: &Candidate) -> bool {
    let (a, b) = (a.bbox_xyxy_norm, b.bbox_xyxy_norm);
    let (width_a, width_b) = (a[2] - a[0], b[2] - b[0]);
    let (height_a, height_b) = (a[3] - a[1], b[3] - b[1]);
    if width_a.min(width_b) < 0.010 || height_a.min(height_b) < 0.040 {
        return false;
    }
    let horizontal = (a[2].min(b[2]) - a[0].max(b[0])).max(0.0);
    let center_x = ((a[0] + a[2]) - (b[0] + b[2])).abs() * 0.5;
    let overlap_y = (a[3].min(b[3]) - a[1].max(b[1])).max(0.0);
    let gap_y = (a[1].max(b[1]) - a[3].min(b[3])).max(0.0);
    horizontal >= 0.70 * width_a.min(width_b)
        && center_x <= 0.25 * width_a.min(width_b)
        && overlap_y <= 0.12 * height_a.min(height_b)
        && gap_y <= 0.012
}

fn observed_row(reader: &mut BoundedReader, expected_frame: u64) -> Result<Frame, String> {
    let line = reader
        .line()?
        .ok_or("Confirmed Track ID replay truncated during handoff stitching")?;
    let row: Frame = serde_json::from_slice(&line)
        .map_err(|e| format!("Invalid confirmed tracking row: {e}"))?;
    if row.frame_index != expected_frame
        || row.tracked_players.len() + row.pending_short_track_observations.len() > 128
    {
        return Err("Track ID stitching requires ordered confirmed frames".into());
    }
    Ok(row)
}

#[derive(Clone, Copy)]
struct OcclusionBridge {
    left: u64,
    right: u64,
    occluder: u64,
}

fn occlusion_bridge(old: &Track, new: &Track, start: u64) -> Option<(f64, OcclusionBridge)> {
    let occluder = old.last_occluder?;
    if start - old.end > 16 || Some(occluder) != new.first_occluder {
        return None;
    }
    let ((left, a), (right, b)) = (old.last_reliable?, new.first_reliable?);
    if old.end - left > 4 || right - start > 4 || (left == old.end && right == start) {
        return None;
    }
    let (aw, ah) = (a[2] - a[0], a[3] - a[1]);
    let (bw, bh) = (b[2] - b[0], b[3] - b[1]);
    let dx = ((a[0] + a[2]) - (b[0] + b[2])).abs() * 0.5;
    let dy = ((a[1] + a[3]) - (b[1] + b[3])).abs() * 0.5;
    let distance = dx.hypot(dy);
    (aw.min(bw) >= 0.005
        && ah.min(bh) >= 0.02
        && aw.max(bw) <= 1.65 * aw.min(bw)
        && ah.max(bh) <= 1.50 * ah.min(bh)
        && dx <= 1.55 * aw.max(bw)
        && dy <= 0.25 * ah.min(bh)
        && distance <= 0.045)
        .then_some((
            distance,
            OcclusionBridge {
                left,
                right,
                occluder,
            },
        ))
}

fn foreground_track(target: &Observation, players: &[Observation]) -> Option<u64> {
    let a = target.detection.bbox_xyxy_norm;
    let width = a[2] - a[0];
    let height = a[3] - a[1];
    let mut covering = players.iter().filter(|other| {
        let b = other.detection.bbox_xyxy_norm;
        other.track_id != target.track_id
            && other.detection.score >= 0.45
            && b[3] - b[1] >= 1.30 * height
            && b[3] > a[3] + 0.25 * height
            && a[2].min(b[2]) - a[0].max(b[0]) >= width * 0.30
            && a[3].min(b[3]) - a[1].max(b[1]) >= height * 0.35
    });
    let first = covering.next()?;
    covering.next().is_none().then_some(first.track_id)
}

#[derive(Default)]
struct Handoffs {
    aliases: BTreeMap<u64, u64>,
    occlusions: BTreeMap<u64, Vec<OcclusionBridge>>,
}

#[cfg(test)]
fn find_handoffs(
    source: &Path,
    expected_sha: &str,
    frames: u64,
    scope: Option<&PlayerFrameScope>,
) -> Result<BTreeMap<u64, u64>, String> {
    find_links(
        source,
        expected_sha,
        frames,
        DEFAULT_PLAYER_MAX_GAP_FRAMES,
        scope,
    )
    .map(|links| links.aliases)
}

fn find_links(
    source: &Path,
    expected_sha: &str,
    frames: u64,
    max_gap_frames: u64,
    scope: Option<&PlayerFrameScope>,
) -> Result<Handoffs, String> {
    let mut tracks = BTreeMap::<u64, Track>::new();
    let mut pairs = BTreeMap::<(u64, u64), Simultaneous>::new();
    let mut reader = BoundedReader::open(source)?;

    for frame in 0..frames {
        let row = observed_row(&mut reader, frame)?;
        let mut in_frame = BTreeSet::new();
        for observation in &row.tracked_players {
            if observation.track_id == 0 || !in_frame.insert(observation.track_id) {
                return Err("Duplicate or invalid Track ID before stitching".into());
            }
            if !tracks.contains_key(&observation.track_id) && tracks.len() >= 1_000_000 {
                return Err("Too many Track IDs for bounded stitching".into());
            }
            let track = tracks.entry(observation.track_id).or_default();
            let occluder = foreground_track(observation, &row.tracked_players);
            if track.start.is_none() {
                track.first_occluder = occluder;
            }
            track.last_occluder = occluder;
            track.start.get_or_insert(frame);
            track.end = frame;
            track.observed += 1;
            if observation.detection.score >= 0.35 {
                let reliable = (frame, observation.detection.bbox_xyxy_norm);
                track.first_reliable.get_or_insert(reliable);
                track.last_reliable = Some(reliable);
                if track.first_boxes.len() < 12 && frame - track.start.unwrap_or(frame) <= 60 {
                    track.first_boxes.push(reliable);
                }
                track.last_boxes.push_back(reliable);
                while track.last_boxes.len() > 12
                    || track
                        .last_boxes
                        .front()
                        .is_some_and(|(at, _)| frame - at > 60)
                {
                    track.last_boxes.pop_front();
                }
            }
        }
        for (i, a) in row.tracked_players.iter().enumerate() {
            for b in row.tracked_players.iter().skip(i + 1) {
                let pair = (a.track_id.min(b.track_id), a.track_id.max(b.track_id));
                if !pairs.contains_key(&pair) && pairs.len() >= 200_000 {
                    return Err("Too many independently visible Track ID pairs".into());
                }
                let evidence = pairs.entry(pair).or_default();
                evidence.total += 1;
                evidence.compatible += u32::from(
                    compatible_boxes(a.detection.bbox_xyxy_norm, b.detection.bbox_xyxy_norm)
                        || complementary_parts(&a.detection, &b.detection),
                );
            }
        }
    }
    if reader.line()?.is_some() || reader.finish() != expected_sha {
        return Err("Confirmed tracking source SHA-256 mismatch before Track ID stitching".into());
    }
    let mut aliases = BTreeMap::new();
    let mut gap_candidates = Vec::new();
    let mut starts = BTreeMap::<u64, Vec<u64>>::new();
    for (&id, track) in &tracks {
        if let Some(start) = track.start {
            starts.entry(start).or_default().push(id);
        }
    }
    for (&old_id, old) in &tracks {
        if old.observed < 3 {
            continue;
        }
        for &new_id in starts
            .range(old.end.saturating_sub(7)..=old.end.saturating_add(max_gap_frames))
            .flat_map(|(_, ids)| ids)
        {
            let new = &tracks[&new_id];
            if old_id == new_id || new.observed < 3 {
                continue;
            }
            let (Some(old_start), Some(start)) = (old.start, new.start) else {
                continue;
            };
            if start <= old_start
                || new.end <= old.end
                || old.end.saturating_sub(start) > 7
                || !scope.is_some_and(|mask| {
                    mask.same_confirmed_rally(old.end.min(start), old.end.max(start))
                })
            {
                continue;
            }
            if start <= old.end {
                let Some(evidence) = pairs.get(&(old_id.min(new_id), old_id.max(new_id))) else {
                    continue;
                };
                if evidence.total == 0 || evidence.total != evidence.compatible {
                    continue;
                }
            }
            if let Some(distance) = motion_handoff(old, new, start, max_gap_frames) {
                gap_candidates.push((distance, old_id, new_id, None));
            } else if start > old.end {
                if let Some((distance, bridge)) =
                    occlusion_bridge(old, new, start).filter(|&(_, bridge)| {
                        scope.is_some_and(|mask| {
                            mask.same_confirmed_rally(bridge.left, bridge.right)
                        })
                    })
                {
                    gap_candidates.push((distance, old_id, new_id, Some(bridge)));
                }
            }
        }
    }
    gap_candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut successors = BTreeMap::new();
    let mut predecessors = BTreeSet::new();
    for &(distance, old_id, new_id, bridge) in &gap_candidates {
        if successors.contains_key(&old_id) || predecessors.contains(&new_id) {
            continue;
        }
        if gap_candidates
            .iter()
            .any(|&(other_distance, other_old, other_new, _)| {
                (other_old == old_id && other_new != new_id
                    || other_new == new_id && other_old != old_id)
                    && other_distance <= distance + 0.006
            })
        {
            continue;
        }
        successors.insert(old_id, (new_id, bridge));
        predecessors.insert(new_id);
    }
    let mut occlusions = BTreeMap::<u64, Vec<OcclusionBridge>>::new();
    for &root in successors.keys().filter(|id| !predecessors.contains(id)) {
        let mut current = root;
        while let Some(&(next, bridge)) = successors.get(&current) {
            if let Some(bridge) = bridge {
                occlusions.entry(root).or_default().push(bridge);
            }
            if pairs
                .get(&(root.min(next), root.max(next)))
                .is_some_and(|p| p.total != p.compatible)
            {
                break;
            }
            aliases.insert(next, root);
            current = next;
        }
    }
    Ok(Handoffs {
        aliases,
        occlusions,
    })
}

#[derive(Clone, Copy)]
struct RosterObservation {
    id: u64,
    bbox: [f64; 4],
    score: f64,
}

#[derive(Clone, Copy)]
struct RosterSlot {
    id: u64,
    source_id: u64,
    frame: usize,
    max_gap_frames: usize,
    bbox: [f64; 4],
    velocity: [f64; 2],
}

impl RosterSlot {
    fn new(observation: RosterObservation, frame: usize, max_gap_frames: u64) -> Self {
        Self {
            id: observation.id,
            source_id: observation.id,
            frame,
            max_gap_frames: max_gap_frames as usize,
            bbox: observation.bbox,
            velocity: [0.0; 2],
        }
    }

    fn predict(&self, frame: usize) -> [f64; 4] {
        let dt = (frame as f64 - self.frame as f64).clamp(-12.0, 12.0);
        std::array::from_fn(|i| self.bbox[i] + self.velocity[i % 2] * dt)
    }

    fn continuation_cost(&self, observation: RosterObservation, frame: usize) -> Option<f64> {
        if self.frame.abs_diff(frame) > 2 {
            return None;
        }
        let a = self.predict(frame);
        let b = observation.bbox;
        let [aw, ah] = box_size(a);
        let [bw, bh] = box_size(b);
        if aw.min(bw) < 0.003
            || ah.min(bh) < 0.015
            || ah.min(bh) < 0.78 * ah.max(bh)
            || aw.min(bw) < 0.5 * aw.max(bw)
        {
            return None;
        }
        let dx = (box_center_x(a) - box_center_x(b)).abs() / aw.max(bw);
        let dy = (a[3] - b[3]).abs() / ah.max(bh);
        if dx > 0.45 || dy > 0.16 {
            return None;
        }
        Some(dx + 2.0 * dy + 0.15 * (ah / bh).ln().abs())
    }
    fn score(&self, observation: RosterObservation, frame: usize) -> Result<f64, &'static str> {
        let gap = self.frame.abs_diff(frame);
        let same_source = self.source_id == observation.id;
        if gap > self.max_gap_frames {
            return Err("player_gap_exceeds_limit");
        }
        let a = self.predict(frame);
        let b = observation.bbox;
        let [aw, ah] = box_size(a);
        let [bw, bh] = box_size(b);
        if aw.min(bw) < 0.003 || ah.min(bh) < 0.015 {
            return Err("invalid_box_size");
        }
        let dx = (box_center_x(a) - box_center_x(b)).abs();
        let bottom = (a[3] - b[3]).abs();
        let center_y = ((a[1] + a[3] - b[1] - b[3]) * 0.5).abs();
        let partial = ah.min(bh) < 0.78 * ah.max(bh);
        let contained_y = (a[1].max(b[1]) - a[3].min(b[3])).max(0.0);
        let dy = if partial && dx <= 0.65 * aw.max(bw) {
            bottom.min(center_y).min(contained_y + 0.18 * ah.min(bh))
        } else {
            bottom.min(center_y + 0.01)
        };
        let spread = gap.min(90) as f64 * if gap > 2 { 0.0020 } else { 0.0012 };
        let tx = (0.75 * aw.max(bw) + spread).clamp(0.012, 0.16);
        let ty = (0.35 * ah.max(bh) + spread).clamp(0.018, 0.16);
        let distance = (dx / tx).hypot(dy / ty);
        let size_cost = ((aw / bw).ln().abs() + (ah / bh).ln().abs()) * 0.09;
        if distance > 1.25 {
            return Err("predicted_distance_exceeds_limit");
        }
        if !same_source && aw.max(bw) > 2.5 * aw.min(bw) {
            return Err("different_source_box_width_ratio_exceeds_limit");
        }
        let continuity = if same_source {
            0.24
        } else if self.id == observation.id {
            0.08
        } else {
            0.0
        };
        let score = 0.95 - 0.55 * distance - size_cost + continuity + 0.06 * observation.score;
        (score > 0.20)
            .then_some(score.min(1.0))
            .ok_or("association_score_too_low")
    }

    fn update(&mut self, observation: RosterObservation, frame: usize) {
        let previous = self.bbox;
        let predicted = self.predict(frame);
        let mut bbox = observation.bbox;
        let [pw, ph] = box_size(predicted);
        let [w, h] = box_size(bbox);
        if h < 0.75 * ph
            && w <= 1.3 * pw
            && (box_center_x(predicted) - box_center_x(bbox)).abs() <= 0.55 * pw
            && bbox[1] <= predicted[3]
            && bbox[3] >= predicted[1]
        {
            let dx = box_center_x(bbox) - box_center_x(predicted);
            let top = bbox[1] - predicted[1];
            let bottom = bbox[3] - predicted[3];
            let dy = if top.abs() < bottom.abs() {
                top
            } else {
                bottom
            };
            bbox = [
                predicted[0] + dx,
                predicted[1] + dy,
                predicted[2] + dx,
                predicted[3] + dy,
            ];
        }
        let dt = frame as f64 - self.frame as f64;
        if dt != 0.0 {
            let vx = ((box_center_x(bbox) - box_center_x(previous)) / dt).clamp(-0.008, 0.008);
            let vy = ((bbox[3] - previous[3]) / dt).clamp(-0.012, 0.012);
            self.velocity = [
                self.velocity[0] * 0.55 + vx * 0.45,
                self.velocity[1] * 0.55 + vy * 0.45,
            ];
        }
        self.bbox = bbox;
        self.frame = frame;
        self.source_id = observation.id;
    }
}

fn roster_fragment(a: [f64; 4], b: [f64; 4]) -> bool {
    let [aw, ah] = box_size(a);
    let [bw, bh] = box_size(b);
    let intersection =
        (a[2].min(b[2]) - a[0].max(b[0])).max(0.0) * (a[3].min(b[3]) - a[1].max(b[1])).max(0.0);
    aw.min(bw) >= 0.003
        && ah.min(bh) >= 0.015
        && (box_center_x(a) - box_center_x(b)).abs() <= 0.35 * aw.max(bw)
        && (intersection >= 0.80 * (aw * ah).min(bw * bh)
            || (a[3].min(b[3]) - a[1].max(b[1])).abs() <= 0.008
                && (a[2].min(b[2]) - a[0].max(b[0])) >= 0.8 * aw.min(bw))
}

fn assign_roster_frame(
    observations: &[RosterObservation],
    slots: &mut [RosterSlot],
    frame: usize,
    diagnostics: &mut Vec<Value>,
) -> Vec<Option<u64>> {
    let costs = observations
        .iter()
        .map(|&observation| {
            slots
                .iter()
                .map(|slot| slot.continuation_cost(observation, frame))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let unique_best = |values: &[(usize, f64)]| {
        let mut ordered = values.to_vec();
        ordered.sort_by(|a, b| a.1.total_cmp(&b.1));
        let &(index, cost) = ordered.first()?;
        if ordered
            .get(1)
            .is_some_and(|&(_, other)| other - cost < 0.15)
        {
            return None;
        }
        Some(index)
    };
    let mut result = vec![None; observations.len()];
    let mut matched = Vec::new();
    let mut reserved = vec![false; slots.len()];
    for (i, row) in costs.iter().enumerate() {
        let candidates = row
            .iter()
            .enumerate()
            .filter_map(|(j, c)| c.map(|c| (j, c)))
            .collect::<Vec<_>>();
        let Some(j) = unique_best(&candidates) else {
            continue;
        };
        let competitors = costs
            .iter()
            .enumerate()
            .filter_map(|(k, r)| r[j].map(|c| (k, c)))
            .collect::<Vec<_>>();
        if unique_best(&competitors) == Some(i) {
            result[i] = Some(slots[j].id);
            reserved[j] = true;
            matched.push((i, j));
        }
    }
    let scores = observations
        .iter()
        .enumerate()
        .map(|(i, &o)| {
            slots
                .iter()
                .enumerate()
                .map(|(j, slot)| {
                    if result[i].is_some() || reserved[j] {
                        None
                    } else {
                        slot.score(o, frame).ok()
                    }
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    for (index, slot) in volley_core::tracker::assign_track_scores(&scores)
        .into_iter()
        .enumerate()
    {
        if let Some(slot) = slot {
            result[index] = Some(slots[slot].id);
            matched.push((index, slot));
        }
    }
    for (index, o) in observations.iter().enumerate() {
        if result[index].is_some() {
            continue;
        }
        let mut compatible = matched
            .iter()
            .filter(|&&(i, _)| roster_fragment(observations[i].bbox, o.bbox));
        if let Some(&(_, slot)) = compatible.next() {
            if compatible.next().is_none() {
                result[index] = Some(slots[slot].id);
            }
        }
    }
    for (index, observation) in observations.iter().enumerate() {
        if result[index].is_some() {
            continue;
        }
        let candidates = slots
            .iter()
            .enumerate()
            .map(|(slot_index, slot)| {
                let association = slot.score(*observation, frame);
                let occupied = matched.iter().find(|&&(_, j)| j == slot_index);
                let continuation = costs[index][slot_index];
                let reason = match (occupied, association) {
                    (Some(_), _) => "slot_already_assigned",
                    (None, Err(reason)) => reason,
                    (None, Ok(_)) => "assignment_not_selected",
                };
                json!({
                    "candidate_track_id": slot.id,
                    "candidate_source_track_id": slot.source_id,
                    "last_matched_offset": slot.frame,
                    "gap_frames": slot.frame.abs_diff(frame),
                    "max_gap_frames": slot.max_gap_frames,
                    "predicted_bbox_xyxy_norm": slot.predict(frame),
                    "reason": reason,
                    "association_rejection": association.err(),
                    "association_score": association.ok(),
                    "continuation_cost": continuation,
                    "occupied_by_source_track_id": occupied.map(|&(i, _)| observations[i].id)
                })
            })
            .collect::<Vec<_>>();
        diagnostics.push(json!({
            "stage": "rally_roster",
            "reason": "no_roster_assignment",
            "observation_index": index,
            "source_track_id": observation.id,
            "score": observation.score,
            "bbox_xyxy_norm": observation.bbox,
            "candidates": candidates
        }));
    }
    for (index, slot) in matched {
        let mut observation = observations[index];
        for (i, &owner) in result.iter().enumerate() {
            if i != index && owner == Some(slots[slot].id) {
                let b = observations[i].bbox;
                let a = observation.bbox;
                observation.bbox = [
                    a[0].min(b[0]),
                    a[1].min(b[1]),
                    a[2].max(b[2]),
                    a[3].max(b[3]),
                ];
            }
        }
        slots[slot].update(observation, frame);
    }
    result
}

fn assign_roster_frame_with_short(
    observations: &[RosterObservation],
    short: &[RosterObservation],
    slots: &mut [RosterSlot],
    frame: usize,
    diagnostics: &mut Vec<Value>,
) -> Vec<Option<u64>> {
    let mut owners = assign_roster_frame(observations, slots, frame, diagnostics);
    let occupied = owners.iter().flatten().copied().collect::<BTreeSet<_>>();
    if short.is_empty() {
        return owners;
    }
    let overlap = short
        .iter()
        .map(|observation| {
            observations.iter().zip(&owners).any(|(other, owner)| {
                owner.is_some()
                    && (compatible_boxes(observation.bbox, other.bbox)
                        || roster_fragment(observation.bbox, other.bbox))
            })
        })
        .collect::<Vec<_>>();
    let scores = short
        .iter()
        .enumerate()
        .map(|(i, &observation)| {
            slots
                .iter()
                .map(|slot| {
                    if overlap[i]
                        || occupied.contains(&slot.id)
                        || slot.frame.abs_diff(frame) > slot.max_gap_frames
                    {
                        None
                    } else {
                        slot.score(observation, frame).ok()
                    }
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let unique_best = |values: &[Option<f64>]| {
        let mut ranked = values
            .iter()
            .enumerate()
            .filter_map(|(i, score)| score.map(|score| (i, score)))
            .collect::<Vec<_>>();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        let &(index, score) = ranked.first()?;
        if ranked.get(1).is_some_and(|other| score - other.1 < 0.11) {
            None
        } else {
            Some(index)
        }
    };
    let mut matched = Vec::new();
    for (index, row) in scores.iter().enumerate() {
        let slot_index = unique_best(row).filter(|&j| {
            let competing = scores.iter().map(|row| row[j]).collect::<Vec<_>>();
            unique_best(&competing) == Some(index)
        });
        if let Some(j) = slot_index {
            matched.push((index, j));
            owners.push(Some(slots[j].id));
            continue;
        }
        let reason = if overlap[index] {
            "short_observation_overlaps_assigned_box"
        } else if row.iter().any(Option::is_some) {
            "short_observation_ambiguous_assignment"
        } else {
            "short_observation_not_associated"
        };
        diagnostics.push(json!({
            "stage":"rally_roster", "reason":reason,
            "observation_index":observations.len()+index,
            "source_track_id":short[index].id,
            "score":short[index].score,
            "bbox_xyxy_norm":short[index].bbox,
            "candidates":slots.iter().enumerate().map(|(j,slot)| {
                let association = slot.score(short[index],frame);
                let rejection = if overlap[index] {
                    Some("overlaps_assigned_box")
                } else if occupied.contains(&slot.id) {
                    Some("slot_already_assigned")
                } else if slot.frame.abs_diff(frame)>slot.max_gap_frames {
                    Some("player_gap_exceeds_limit")
                } else {
                    association.err()
                };
                json!({
                    "candidate_track_id":slot.id,
                    "candidate_source_track_id":slot.source_id,
                    "gap_frames":slot.frame.abs_diff(frame),
                    "max_gap_frames":slot.max_gap_frames,
                    "last_matched_offset":slot.frame,
                    "predicted_bbox_xyxy_norm":slot.predict(frame),
                    "association_rejection":rejection,
                    "association_score":scores[index][j]
                })
            }).collect::<Vec<_>>()
        }));
        owners.push(None);
    }
    for (index, j) in matched {
        slots[j].update(short[index], frame);
    }
    owners
}

fn roster_plan(
    frames: &[Vec<RosterObservation>],
    short_frames: &[Vec<RosterObservation>],
    max_gap_frames: u64,
    start: usize,
    end: usize,
    court: Option<(&CourtTransform, u64)>,
    diagnostics: &mut Vec<Vec<Value>>,
) -> Option<Vec<Vec<Option<u64>>>> {
    let short_at = |frame: usize| short_frames.get(frame).map_or(&[][..], Vec::as_slice);
    let sample = frames.get(start..=end)?;
    let counts = sample.iter().map(|row| row.len() as u8).collect::<Vec<_>>();
    let target = volley_core::rally_reconstruction::stable_track_count(&counts) as usize;
    if target == 0 {
        return None;
    }
    let mut support = BTreeMap::<u64, usize>::new();
    for row in sample {
        for observation in row {
            *support.entry(observation.id).or_default() += 1;
        }
    }
    let mid = (start + end) / 2;
    let seed = (start..=end)
        .filter(|&i| frames[i].len() == target)
        .max_by(|&a, &b| {
            let quality = |i: usize| {
                let row = &frames[i];
                let duplicates = row
                    .iter()
                    .enumerate()
                    .map(|(j, p)| {
                        row.iter()
                            .skip(j + 1)
                            .filter(|q| compatible_boxes(p.bbox, q.bbox))
                            .count()
                    })
                    .sum::<usize>();
                let stability = row.iter().map(|p| support[&p.id]).sum::<usize>();
                (
                    std::cmp::Reverse(duplicates),
                    stability,
                    std::cmp::Reverse(i.abs_diff(mid)),
                )
            };
            quality(a).cmp(&quality(b))
        })?;
    let (seed, seed_observations) = court
        .and_then(|(court, minimum)| {
            supported_court_roster_seed(frames, start, end, target, court, minimum, &support)
        })
        .unwrap_or_else(|| (seed, frames[seed].clone()));
    let seed_slots = seed_observations
        .iter()
        .copied()
        .map(|o| RosterSlot::new(o, seed, max_gap_frames))
        .collect::<Vec<_>>();
    let mut plan = vec![Vec::new(); frames.len()];
    diagnostics.resize_with(frames.len(), Vec::new);
    plan[seed] = frames[seed]
        .iter()
        .map(|o| {
            seed_slots
                .iter()
                .find(|slot| slot.id == o.id)
                .map(|slot| slot.id)
        })
        .collect();
    for (index, observation) in frames[seed].iter().enumerate() {
        if plan[seed][index].is_none() {
            diagnostics[seed].push(json!({
                "stage": "rally_roster",
                "reason": "not_in_seed_roster",
                "observation_index": index,
                "source_track_id": observation.id,
                "score": observation.score,
                "bbox_xyxy_norm": observation.bbox,
                "seed_track_ids": seed_slots.iter().map(|slot| slot.id).collect::<Vec<_>>()
            }));
        }
    }
    for (i, observation) in short_at(seed).iter().enumerate() {
        plan[seed].push(None);
        diagnostics[seed].push(json!({
            "stage":"rally_roster","reason":"short_observation_not_in_seed_roster",
            "observation_index":frames[seed].len()+i,"source_track_id":observation.id,
            "score":observation.score,"bbox_xyxy_norm":observation.bbox
        }));
    }
    let mut slots = seed_slots.clone();
    for frame in seed + 1..frames.len() {
        plan[frame] = assign_roster_frame_with_short(
            &frames[frame],
            short_at(frame),
            &mut slots,
            frame,
            &mut diagnostics[frame],
        );
    }
    let mut slots = seed_slots;
    for frame in (0..seed).rev() {
        plan[frame] = assign_roster_frame_with_short(
            &frames[frame],
            short_at(frame),
            &mut slots,
            frame,
            &mut diagnostics[frame],
        );
    }
    if let Some((court, minimum)) = court {
        retain_independent_court_tracks(
            frames,
            &mut plan,
            start,
            end,
            court,
            minimum,
            seed_observations.len(),
        );
    }
    for (frame, row) in diagnostics.iter_mut().enumerate() {
        row.retain(|d| plan[frame][d["observation_index"].as_u64().unwrap() as usize].is_none());
        for record in row {
            record["seed_offset"] = json!(seed);
            record["direction"] = json!(if frame < seed {
                "backward"
            } else if frame > seed {
                "forward"
            } else {
                "seed"
            });
        }
    }
    Some(plan)
}

fn supported_court_roster_seed(
    frames: &[Vec<RosterObservation>],
    start: usize,
    end: usize,
    baseline: usize,
    court: &CourtTransform,
    minimum: u64,
    support: &BTreeMap<u64, usize>,
) -> Option<(usize, Vec<RosterObservation>)> {
    let minimum = minimum.max(3) as usize;
    let mut court_support = BTreeMap::<u64, usize>::new();
    for row in &frames[start..=end] {
        for observation in row {
            if court
                .to_court([box_center_x(observation.bbox), observation.bbox[3]])
                .is_some_and(inside_court_lines)
            {
                *court_support.entry(observation.id).or_default() += 1;
            }
        }
    }
    let mut counts = BTreeMap::<usize, usize>::new();
    let mut seeds = BTreeMap::<usize, (usize, Vec<RosterObservation>)>::new();
    let mid = (start + end) / 2;
    let quality = |frame: usize, row: &[RosterObservation]| {
        (
            row.iter().map(|o| support[&o.id]).sum::<usize>(),
            std::cmp::Reverse(frame.abs_diff(mid)),
        )
    };
    for (offset, row) in frames[start..=end].iter().enumerate() {
        let frame = start + offset;
        let mut eligible = row
            .iter()
            .copied()
            .filter(|o| court_support.get(&o.id).is_some_and(|&n| n >= minimum))
            .collect::<Vec<_>>();
        eligible.sort_by(|a, b| {
            support[&b.id]
                .cmp(&support[&a.id])
                .then_with(|| b.score.total_cmp(&a.score))
                .then_with(|| a.id.cmp(&b.id))
        });
        let mut independent: Vec<RosterObservation> = Vec::new();
        for observation in eligible {
            if independent.iter().all(|other| {
                observation.id != other.id
                    && !compatible_boxes(observation.bbox, other.bbox)
                    && !roster_fragment(observation.bbox, other.bbox)
            }) {
                independent.push(observation);
            }
        }
        let count = independent.len();
        if count <= baseline {
            continue;
        }
        *counts.entry(count).or_default() += 1;
        if seeds
            .get(&count)
            .is_none_or(|(previous, row)| quality(frame, &independent) > quality(*previous, row))
        {
            seeds.insert(count, (frame, independent));
        }
    }
    let count = counts
        .into_iter()
        .rev()
        .find_map(|(count, frames)| (frames >= minimum).then_some(count))?;
    seeds.remove(&count)
}

fn retain_independent_court_tracks(
    frames: &[Vec<RosterObservation>],
    plan: &mut [Vec<Option<u64>>],
    start: usize,
    end: usize,
    court: &CourtTransform,
    minimum: u64,
    seed_count: usize,
) {
    let assigned_sources = frames
        .iter()
        .zip(plan.iter())
        .flat_map(|(row, owners)| {
            row.iter()
                .zip(owners)
                .filter_map(|(observation, owner)| owner.map(|_| observation.id))
        })
        .collect::<BTreeSet<_>>();
    let mut support = BTreeMap::<u64, u64>::new();
    for (row, owners) in frames[start..=end].iter().zip(&plan[start..=end]) {
        if owners
            .iter()
            .flatten()
            .copied()
            .collect::<BTreeSet<_>>()
            .len()
            < seed_count
        {
            continue;
        }
        let independent = row
            .iter()
            .zip(owners)
            .filter(|(observation, owner)| {
                owner.is_none()
                    && !assigned_sources.contains(&observation.id)
                    && court
                        .to_court([box_center_x(observation.bbox), observation.bbox[3]])
                        .is_some_and(inside_court_lines)
                    && row.iter().zip(owners).all(|(other, owner)| {
                        owner.is_none()
                            || (!compatible_boxes(observation.bbox, other.bbox)
                                && !roster_fragment(observation.bbox, other.bbox))
                    })
            })
            .map(|(observation, _)| observation.id)
            .collect::<BTreeSet<_>>();
        for id in independent {
            *support.entry(id).or_default() += 1;
        }
    }
    for (row, owners) in frames.iter().zip(plan.iter_mut()) {
        for (observation, owner) in row.iter().zip(owners) {
            if owner.is_none()
                && support
                    .get(&observation.id)
                    .is_some_and(|&count| count >= minimum.max(3))
            {
                *owner = Some(observation.id);
            }
        }
    }
}

pub(super) fn append_filtered_diagnostics(row: &mut Value, diagnostics: Vec<Value>) {
    if diagnostics.is_empty() {
        return;
    }
    if let Some(existing) = row["filtered_track_diagnostics"].as_array_mut() {
        existing.extend(diagnostics);
    } else {
        row["filtered_track_diagnostics"] = json!(diagnostics);
    }
}

type RosterPlan = (u64, u64, Vec<Vec<Option<u64>>>, Vec<Vec<Value>>);

pub(super) struct RosterResult {
    pub sha: String,
    pub tracks: u64,
    pub merged_boxes: u64,
    pub unmatched_boxes: u64,
    pub recovered_short_boxes: u64,
}

pub(super) fn reconcile_rally_rosters(
    source: &Path,
    expected_sha: &str,
    frames: u64,
    max_gap_frames: u64,
    scope: &PlayerFrameScope,
    court: Option<(&CourtTransform, u64)>,
    cancel: Option<&AtomicBool>,
) -> Result<RosterResult, String> {
    let tmp = source.with_extension("rally-rosters");
    let result = (|| {
        let mut compact = BoundedReader::open(source)?;
        let mut reader = BoundedReader::open(source)?;
        let mut writer = BufWriter::new(
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)
                .map_err(|e| e.to_string())?,
        );
        let mut sha = Sha256::new();
        let mut tracks = BTreeSet::new();
        let mut merged_boxes = 0;
        let mut unmatched_boxes = 0;
        let mut recovered_short_boxes = 0;
        let windows = crate::rally_handoff::rally_windows(&scope.selected, &scope.rallies)?;
        let mut index = 0;
        let mut plan: Option<RosterPlan> = None;
        for frame in 0..frames {
            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                return Err("cancelled".into());
            }
            if plan.as_ref().is_some_and(|(_, end, _, _)| frame > *end) {
                plan = None;
            }
            if windows.get(index).is_some_and(|w| w.left == frame) {
                let crate::rally_handoff::RallyWindow {
                    left,
                    right,
                    start,
                    end,
                } = windows[index];
                index += 1;
                if right - left >= 1_000_000 {
                    return Err("Rally roster exceeds bounded frame limit".into());
                }
                let mut observations = Vec::new();
                let mut short_observations = Vec::new();
                let mut total = 0;
                for at in left..=right {
                    if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                        return Err("cancelled".into());
                    }
                    let row = observed_row(&mut compact, at)?;
                    total += row.tracked_players.len() + row.pending_short_track_observations.len();
                    if total > 1_000_000 {
                        return Err("Rally roster exceeds bounded observation limit".into());
                    }
                    short_observations.push(
                        row.pending_short_track_observations
                            .into_iter()
                            .map(|o| RosterObservation {
                                id: o.track_id,
                                bbox: o.detection.bbox_xyxy_norm,
                                score: o.detection.score,
                            })
                            .collect::<Vec<_>>(),
                    );
                    observations.push(
                        row.tracked_players
                            .into_iter()
                            .map(|o| RosterObservation {
                                id: o.track_id,
                                bbox: o.detection.bbox_xyxy_norm,
                                score: o.detection.score,
                            })
                            .collect::<Vec<_>>(),
                    );
                }
                let mut diagnostics = Vec::new();
                let owners = roster_plan(
                    &observations,
                    &short_observations,
                    max_gap_frames,
                    (start - left) as usize,
                    (end - left) as usize,
                    court,
                    &mut diagnostics,
                )
                .unwrap_or_else(|| {
                    observations
                        .iter()
                        .zip(&short_observations)
                        .map(|(r, short)| {
                            r.iter()
                                .map(|o| Some(o.id))
                                .chain(short.iter().map(|_| None))
                                .collect()
                        })
                        .collect()
                });
                diagnostics.resize_with(owners.len(), Vec::new);
                plan = Some((left, right, owners, diagnostics));
            } else if plan.is_none() {
                observed_row(&mut compact, frame)?;
            }
            let mut row: Value =
                serde_json::from_slice(&reader.line()?.ok_or("Roster replay truncated")?)
                    .map_err(|e| e.to_string())?;
            if row["frame_index"].as_u64() != Some(frame) {
                return Err("Roster frame order mismatch".into());
            }
            if let Some((left, _, _, _)) = plan.as_ref() {
                row["rally_roster_window"] = json!(left);
            }
            let pending = row
                .as_object_mut()
                .unwrap()
                .remove("pending_short_track_observations")
                .and_then(|v| v.as_array().cloned())
                .unwrap_or_default();
            let players = row["tracked_players"]
                .as_array_mut()
                .ok_or("Missing roster observations")?;
            if let Some((left, _, ref owners, ref diagnostics)) = plan {
                let owners = &owners[(frame - left) as usize];
                let regular_count = players.len();
                if owners.len() != regular_count + pending.len() {
                    return Err("Roster observations changed".into());
                }
                let mut canonical = BTreeMap::<u64, Value>::new();
                let mut dropped = 0;
                let mut rewritten = false;
                let mut merged_diagnostics = Vec::new();
                let mut recovered = BTreeSet::new();
                for (index, (mut player, &owner)) in std::mem::take(players)
                    .into_iter()
                    .chain(pending)
                    .zip(owners)
                    .enumerate()
                {
                    let is_short = index >= regular_count;
                    let Some(id) = owner else {
                        if !is_short {
                            unmatched_boxes += 1;
                            dropped += 1;
                        }
                        continue;
                    };
                    if is_short {
                        let source_id = player["track_id"]
                            .as_u64()
                            .ok_or("Missing short source ID")?;
                        recovered.insert(source_id);
                        recovered_short_boxes += 1;
                        player["recovered_short_track_id"] = json!(source_id);
                    }
                    let source_id = player["track_id"].as_u64();
                    rewritten |= source_id != Some(id);
                    player["track_id"] = json!(id);
                    match canonical.get_mut(&id) {
                        Some(previous) => {
                            merged_boxes += 1;
                            merged_diagnostics.push(json!({
                                "stage": "rally_roster",
                                "reason": "merged_as_roster_fragment",
                                "source_track_id": source_id,
                                "candidate_track_id": id,
                                "bbox_xyxy_norm": player["detection"]["bbox_xyxy_norm"],
                                "score": player["detection"]["score"]
                            }));
                            let a: [f64; 4] = serde_json::from_value(
                                previous["detection"]["bbox_xyxy_norm"].clone(),
                            )
                            .map_err(|e| e.to_string())?;
                            let b: [f64; 4] = serde_json::from_value(
                                player["detection"]["bbox_xyxy_norm"].clone(),
                            )
                            .map_err(|e| e.to_string())?;
                            if player["detection"]["score"].as_f64()
                                > previous["detection"]["score"].as_f64()
                            {
                                *previous = player;
                            }
                            previous["detection"]["bbox_xyxy_norm"] = json!([
                                a[0].min(b[0]),
                                a[1].min(b[1]),
                                a[2].max(b[2]),
                                a[3].max(b[3])
                            ]);
                            previous["pose_crop_origin"] = json!("combined_track_box");
                        }
                        None => {
                            canonical.insert(id, player);
                        }
                    }
                }
                *players = canonical.into_values().collect();
                for player in players.iter_mut() {
                    if rewritten {
                        player
                            .as_object_mut()
                            .ok_or("Invalid roster player")?
                            .remove("occlusion_bridge");
                    }
                }
                tracks.extend(players.iter().filter_map(|p| p["track_id"].as_u64()));
                if dropped > 0 {
                    row["unassigned_rally_boxes"] = json!(dropped);
                }
                if let Some(records) = row["filtered_track_diagnostics"].as_array_mut() {
                    records.retain(|d| {
                        !(d["stage"] == "track_pruning"
                            && d["reason"] == "insufficient_track_observations"
                            && d["source_track_id"]
                                .as_u64()
                                .is_some_and(|id| recovered.contains(&id)))
                    });
                }
                append_filtered_diagnostics(&mut row, diagnostics[(frame - left) as usize].clone());
                append_filtered_diagnostics(&mut row, merged_diagnostics);
                if rewritten || dropped > 0 {
                    row["new_track_diagnostics"] = json!([]);
                }
            } else {
                tracks.extend(players.iter().filter_map(|p| p["track_id"].as_u64()));
            }
            let mut bytes = serde_json::to_vec(&row).map_err(|e| e.to_string())?;
            bytes.push(b'\n');
            if bytes.len() > MAX_ROW_BYTES {
                return Err("Roster row exceeds limit".into());
            }
            writer.write_all(&bytes).map_err(|e| e.to_string())?;
            sha.update(&bytes);
        }
        if index != windows.len()
            || reader.line()?.is_some()
            || compact.line()?.is_some()
            || reader.finish() != expected_sha
            || compact.finish() != expected_sha
        {
            return Err("Roster source SHA mismatch".into());
        }
        writer.flush().map_err(|e| e.to_string())?;
        writer.get_ref().sync_all().map_err(|e| e.to_string())?;
        drop(writer);
        fs::rename(&tmp, source).map_err(|e| e.to_string())?;
        Ok(RosterResult {
            sha: format!("{:x}", sha.finalize()),
            tracks: tracks.len() as u64,
            merged_boxes,
            unmatched_boxes,
            recovered_short_boxes,
        })
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}
pub(super) struct CourtFilter<'a> {
    pub court: &'a CourtTransform,
    pub scope: &'a PlayerFrameScope,
    pub serve_points: Option<(&'a BTreeMap<u64, [f64; 2]>, u64)>,
}

impl CourtFilter<'_> {
    fn serve_score(&self, frame: u64, bbox: [f64; 4], ball: &Value) -> Option<(u64, f64)> {
        let index = self
            .scope
            .rallies
            .partition_point(|&(start, _)| start <= frame);
        let &(start, end) = self.scope.rallies.get(index.checked_sub(1)?)?;
        if frame > end
            || frame
                >= start
                    + crate::cpu_touches::INITIAL_SERVE_SEARCH_FRAMES
                    + crate::cpu_touches::INITIAL_SERVE_CONTACT_FRAMES
        {
            return None;
        }
        let [x1, y1, x2, y2] = bbox;
        let width = x2 - x1;
        let height = y2 - y1;
        let score = |[x, y]: [f64; 2]| {
            let dx = (x - (x1 + x2) * 0.5).abs() / width;
            let dy = (y - (y1 + height * 0.25)).abs() / height;
            (dx <= 1.0 && dy <= 0.85).then_some(dx.hypot(dy))
        };
        let best = if let Some((points, offset)) = self.serve_points {
            let frame = frame + offset;
            points
                .range(frame.saturating_sub(10)..=frame + 10)
                .filter_map(|(_, &point)| score(point))
                .min_by(f64::total_cmp)
        } else if ball["source_model"] == "vballnet" {
            let [a, b, c, d]: [f64; 4] =
                serde_json::from_value(ball["detection"]["bbox_xyxy_norm"].clone()).ok()?;
            score([(a + c) * 0.5, (b + d) * 0.5])
        } else {
            None
        };
        best.map(|value| (start, value))
    }
}

const LINE_MARGIN_M: f64 = 0.35;

fn inside_court_lines([x, y]: [f64; 2]) -> bool {
    x.abs() <= COURT_LENGTH_M / 2.0 + LINE_MARGIN_M
        && y.abs() <= COURT_WIDTH_M / 2.0 + LINE_MARGIN_M
}

struct TrackShape {
    first: u64,
    last: u64,
    count: u64,
    min_edges: [f64; 4],
    max_edges: [f64; 4],
    max_aspect: f64,
    court_observations: u64,
    inside_court: bool,
}

impl TrackShape {
    fn new(frame: u64, bbox: [f64; 4]) -> Self {
        Self {
            first: frame,
            last: frame,
            count: 0,
            min_edges: bbox,
            max_edges: bbox,
            max_aspect: 0.0,
            court_observations: 0,
            inside_court: false,
        }
    }

    fn observe(&mut self, frame: u64, bbox: [f64; 4]) {
        self.last = frame;
        self.count += 1;
        for (i, edge) in bbox.into_iter().enumerate() {
            self.min_edges[i] = self.min_edges[i].min(edge);
            self.max_edges[i] = self.max_edges[i].max(edge);
        }
        let [width, height] = box_size(bbox);
        self.max_aspect = self.max_aspect.max(width / height);
    }

    fn stationary_post(&self) -> bool {
        let span = self.last - self.first + 1;
        span >= 90
            && self.count >= 60
            && self.count * 3 >= span * 2
            && self.max_aspect <= 0.17
            && self
                .min_edges
                .iter()
                .zip(self.max_edges)
                .all(|(min, max)| max - min <= 0.004)
    }
}

pub(super) struct PrunedTracks {
    pub sha: String,
    pub short_tracks: u64,
    pub short_detections: u64,
    pub static_tracks: u64,
    pub static_detections: u64,
    pub outside_tracks: u64,
    pub outside_detections: u64,
}

pub(super) fn prune_unreliable(
    source: &Path,
    expected_sha: &str,
    frames: u64,
    minimum: u64,
    court_filter: Option<&CourtFilter<'_>>,
    preserve_short: bool,
    cancel: Option<&AtomicBool>,
) -> Result<PrunedTracks, String> {
    let mut counts = BTreeMap::<u64, TrackShape>::new();
    let mut servers = BTreeMap::<u64, (u64, f64)>::new();
    let mut reader = BoundedReader::open(source)?;
    for frame in 0..frames {
        if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return Err("cancelled".into());
        }
        let row = observed_row(&mut reader, frame)?;
        for player in row.tracked_players {
            let bbox = player.detection.bbox_xyxy_norm;
            let shape = counts
                .entry(player.track_id)
                .or_insert_with(|| TrackShape::new(frame, bbox));
            shape.observe(frame, bbox);
            if let Some(filter) = court_filter {
                let feet = [(bbox[0] + bbox[2]) * 0.5, bbox[3]];
                if let Some([x, y]) = filter.court.to_court(feet) {
                    shape.court_observations += 1;
                    shape.inside_court |= inside_court_lines([x, y]);
                    if x.abs() >= COURT_LENGTH_M / 2.0 - SERVE_ZONE_MARGIN_M
                        && x.abs() <= COURT_LENGTH_M / 2.0 + ON_COURT_LENGTH_MARGIN_M
                        && y.abs() <= COURT_WIDTH_M / 2.0 + LINE_MARGIN_M
                    {
                        if let Some((start, score)) =
                            filter.serve_score(frame, bbox, &row.selected_ball)
                        {
                            let best = servers.entry(start).or_insert((player.track_id, score));
                            if score < best.1 {
                                *best = (player.track_id, score);
                            }
                        }
                    }
                }
            }
        }
    }
    if reader.line()?.is_some() || reader.finish() != expected_sha {
        return Err("Stitched track SHA mismatch".into());
    }
    let short = counts
        .iter()
        .filter(|(_, shape)| shape.count < minimum)
        .map(|(&id, _)| id)
        .collect::<BTreeSet<_>>();
    let stationary = counts
        .iter()
        .filter(|(id, shape)| !short.contains(id) && shape.stationary_post())
        .map(|(&id, _)| id)
        .collect::<BTreeSet<_>>();
    let server_ids = servers.values().map(|(id, _)| *id).collect::<BTreeSet<_>>();
    let outside = counts
        .iter()
        .filter(|(id, shape)| {
            !short.contains(id)
                && !stationary.contains(id)
                && !server_ids.contains(id)
                && shape.court_observations >= 3
                && !shape.inside_court
        })
        .map(|(&id, _)| id)
        .collect::<BTreeSet<_>>();
    let mut pruned = PrunedTracks {
        sha: expected_sha.to_owned(),
        short_tracks: short.len() as u64,
        short_detections: short.iter().map(|id| counts[id].count).sum(),
        static_tracks: stationary.len() as u64,
        static_detections: stationary.iter().map(|id| counts[id].count).sum(),
        outside_tracks: outside.len() as u64,
        outside_detections: outside.iter().map(|id| counts[id].count).sum(),
    };
    let rejected = short
        .union(&stationary)
        .copied()
        .chain(outside.iter().copied())
        .collect::<BTreeSet<_>>();
    if rejected.is_empty() {
        return Ok(pruned);
    }
    let tmp = source.with_extension("short-tracks");
    let result = (|| {
        let mut reader = BoundedReader::open(source)?;
        let mut writer = BufWriter::new(
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)
                .map_err(|e| e.to_string())?,
        );
        let mut sha = Sha256::new();
        let mut removed = 0;
        for frame in 0..frames {
            if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                return Err("cancelled".into());
            }
            let mut row: Value =
                serde_json::from_slice(&reader.line()?.ok_or("Stitched track truncated")?)
                    .map_err(|e| e.to_string())?;
            if row["frame_index"].as_u64() != Some(frame) {
                return Err("Stitched frame order mismatch".into());
            }
            let players = row["tracked_players"]
                .as_array_mut()
                .ok_or("Missing stitched players")?;
            let before = players.len();
            let pending = if preserve_short {
                players
                    .iter()
                    .filter(|p| p["track_id"].as_u64().is_some_and(|id| short.contains(&id)))
                    .cloned()
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            let diagnostics = players
                .iter()
                .filter_map(|p| {
                    let id = p["track_id"].as_u64()?;
                    let reason = if short.contains(&id) {
                        "insufficient_track_observations"
                    } else if stationary.contains(&id) {
                        "stationary_net_post"
                    } else if outside.contains(&id) {
                        "never_inside_court"
                    } else {
                        return None;
                    };
                    Some(json!({
                        "stage": "track_pruning",
                        "reason": reason,
                        "source_track_id": id,
                        "observation_count": counts[&id].count,
                        "minimum_observations": minimum,
                        "court_observations": counts[&id].court_observations,
                        "bbox_xyxy_norm": p["detection"]["bbox_xyxy_norm"],
                        "score": p["detection"]["score"]
                    }))
                })
                .collect::<Vec<_>>();
            players.retain(|p| {
                p["track_id"]
                    .as_u64()
                    .is_some_and(|id| !rejected.contains(&id))
            });
            removed += (before - players.len()) as u64;
            if !pending.is_empty() {
                row["pending_short_track_observations"] = json!(pending);
            }
            append_filtered_diagnostics(&mut row, diagnostics);
            if let Some(diagnostics) = row["new_track_diagnostics"].as_array_mut() {
                diagnostics.retain(|p| {
                    p["track_id"]
                        .as_u64()
                        .is_none_or(|id| !rejected.contains(&id))
                });
            }
            let mut bytes = serde_json::to_vec(&row).map_err(|e| e.to_string())?;
            bytes.push(b'\n');
            if bytes.len() > MAX_ROW_BYTES {
                return Err("Stitched row exceeds limit".into());
            }
            writer.write_all(&bytes).map_err(|e| e.to_string())?;
            sha.update(&bytes);
        }
        if reader.line()?.is_some() || reader.finish() != expected_sha {
            return Err("Stitched track SHA mismatch".into());
        }
        writer.flush().map_err(|e| e.to_string())?;
        writer.get_ref().sync_all().map_err(|e| e.to_string())?;
        drop(writer);
        if removed != pruned.short_detections + pruned.static_detections + pruned.outside_detections
        {
            return Err("Pruned Track ID counts changed".into());
        }
        fs::rename(&tmp, source).map_err(|e| e.to_string())?;
        pruned.sha = format!("{:x}", sha.finalize());
        Ok(pruned)
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}
pub(super) fn stitch(
    source: &Path,
    expected_sha: &str,
    frames: u64,
    max_gap_frames: u64,
    scope: Option<&PlayerFrameScope>,
    interpolate_players: bool,
) -> Result<(String, u64, u64), String> {
    let Handoffs {
        aliases,
        occlusions,
    } = find_links(source, expected_sha, frames, max_gap_frames, scope)?;
    if aliases.is_empty() {
        return Ok((expected_sha.to_owned(), 0, 0));
    }
    let temp = source.with_extension("stitch.partial");
    let result = (|| -> Result<(String, u64), String> {
        let mut reader = BoundedReader::open(source)?;
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|e| format!("Create Track ID stitch output: {e}"))?;
        let mut writer = BufWriter::new(file);
        let mut sha = Sha256::new();
        let mut removed = 0_u64;
        for frame_index in 0..frames {
            let line = reader
                .line()?
                .ok_or("Confirmed tracking truncated during Track ID rewrite")?;
            let mut row: Value = serde_json::from_slice(&line)
                .map_err(|e| format!("Invalid Track ID rewrite row: {e}"))?;
            if row["frame_index"].as_u64() != Some(frame_index) {
                return Err("Track ID stitching changed frame order".into());
            }
            let players = row["tracked_players"]
                .as_array_mut()
                .ok_or("Missing confirmed Track ID array")?;
            let mut canonical = BTreeMap::<u64, Value>::new();
            let mut filtered_diagnostics = Vec::new();
            for mut player in std::mem::take(players) {
                let id = player["track_id"]
                    .as_u64()
                    .ok_or("Missing Track ID in stitching")?;
                let source_id = id;
                let id = aliases.get(&id).copied().unwrap_or(id);
                if interpolate_players
                    && player["detection"]["score"]
                        .as_f64()
                        .is_some_and(|score| score < 0.35)
                    && occlusions.get(&id).is_some_and(|bridges| {
                        bridges
                            .iter()
                            .any(|bridge| bridge.left < frame_index && frame_index < bridge.right)
                    })
                {
                    filtered_diagnostics.push(json!({
                        "stage": "track_stitch",
                        "reason": "low_confidence_inside_occlusion_bridge",
                        "source_track_id": source_id,
                        "candidate_track_id": id,
                        "bbox_xyxy_norm": player["detection"]["bbox_xyxy_norm"],
                        "score": player["detection"]["score"]
                    }));
                    continue;
                }
                if interpolate_players {
                    if let Some(bridge) = occlusions
                        .get(&id)
                        .into_iter()
                        .flatten()
                        .find(|bridge| bridge.right == frame_index)
                    {
                        player["occlusion_bridge"] =
                            json!({"left":bridge.left,"occluder":bridge.occluder});
                    }
                }
                player["track_id"] = json!(id);
                let quality = |player: &Value| {
                    let pose = u8::from(player["measurement_source"] == "rtmpose_rgb");
                    let score = player["detection"]["score"].as_f64().unwrap_or(0.0);
                    (pose, score)
                };
                match canonical.get_mut(&id) {
                    Some(previous) => {
                        removed += 1;
                        filtered_diagnostics.push(json!({
                            "stage": "track_stitch",
                            "reason": "merged_duplicate_track_box",
                            "source_track_id": source_id,
                            "candidate_track_id": id,
                            "bbox_xyxy_norm": player["detection"]["bbox_xyxy_norm"],
                            "score": player["detection"]["score"]
                        }));
                        let bounds = serde_json::from_value::<[f64; 4]>(
                            previous["detection"]["bbox_xyxy_norm"].clone(),
                        )
                        .ok()
                        .zip(
                            serde_json::from_value::<[f64; 4]>(
                                player["detection"]["bbox_xyxy_norm"].clone(),
                            )
                            .ok(),
                        );
                        if quality(&player) > quality(previous) {
                            *previous = player;
                        }
                        if let Some((a, b)) = bounds {
                            previous["detection"]["bbox_xyxy_norm"] = json!([
                                a[0].min(b[0]),
                                a[1].min(b[1]),
                                a[2].max(b[2]),
                                a[3].max(b[3]),
                            ]);
                            previous["pose_crop_origin"] = json!("combined_track_box");
                        }
                    }
                    None => {
                        canonical.insert(id, player);
                    }
                }
            }
            *players = canonical.into_values().collect();
            append_filtered_diagnostics(&mut row, filtered_diagnostics);
            if let Some(diagnostics) = row["new_track_diagnostics"].as_array_mut() {
                diagnostics.retain(|record| {
                    !record["track_id"]
                        .as_u64()
                        .is_some_and(|id| aliases.contains_key(&id))
                });
                for record in diagnostics {
                    if let Some(id) = record["closest_previous_track_id"].as_u64() {
                        if let Some(canonical) = aliases.get(&id) {
                            record["closest_previous_track_id"] = json!(canonical);
                        }
                    }
                }
            }
            let mut bytes = serde_json::to_vec(&row)
                .map_err(|e| format!("Serialize stitched Track IDs: {e}"))?;
            bytes.push(b'\n');
            if bytes.len() > MAX_ROW_BYTES {
                return Err("Track ID stitched row exceeds 512 KiB".into());
            }
            writer
                .write_all(&bytes)
                .map_err(|e| format!("Write stitched Track IDs: {e}"))?;
            sha.update(&bytes);
        }
        if reader.line()?.is_some() || reader.finish() != expected_sha {
            return Err("Confirmed Track ID source changed during stitching".into());
        }
        writer
            .flush()
            .map_err(|e| format!("Flush stitched Track IDs: {e}"))?;
        writer
            .get_ref()
            .sync_all()
            .map_err(|e| format!("Sync stitched Track IDs: {e}"))?;
        drop(writer);
        fs::rename(&temp, source).map_err(|e| format!("Publish stitched Track IDs: {e}"))?;
        Ok((format!("{:x}", sha.finalize()), removed))
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result.map(|(sha, removed)| (sha, aliases.len() as u64, removed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn rally_scope(selected: Vec<(u64, u64)>) -> PlayerFrameScope {
        PlayerFrameScope {
            rallies: selected.clone(),
            selected,
            ball_job_id: "fixture".into(),
            mask_sha256: "a".repeat(64),
        }
    }

    fn candidate(frame: u64, bbox: [f64; 4], head: Option<[f64; 2]>) -> Value {
        json!({
            "frame_index":frame,
            "class_name":"player",
            "query_index":0,
            "score":0.70,
            "bbox_xyxy_norm":bbox,
            "head_point_norm":head
        })
    }

    #[test]
    fn short_observation_cannot_steal_occupied_or_ambiguous_roster_slots() {
        let a = RosterObservation {
            id: 1,
            bbox: [0.4, 0.3, 0.45, 0.4],
            score: 0.9,
        };
        let b = RosterObservation { id: 2, ..a };
        let short = RosterObservation { id: 3, ..a };
        let mut slots = [
            RosterSlot::new(a, 0, DEFAULT_PLAYER_MAX_GAP_FRAMES),
            RosterSlot::new(b, 0, DEFAULT_PLAYER_MAX_GAP_FRAMES),
        ];
        let mut diagnostics = Vec::new();
        assert_eq!(
            assign_roster_frame_with_short(&[], &[short], &mut slots, 1, &mut diagnostics),
            vec![None]
        );
        assert_eq!(
            diagnostics[0]["reason"],
            "short_observation_ambiguous_assignment"
        );
        let mut slots = [RosterSlot::new(a, 0, DEFAULT_PLAYER_MAX_GAP_FRAMES)];
        let mut diagnostics = Vec::new();
        assert_eq!(
            assign_roster_frame_with_short(&[a], &[short], &mut slots, 1, &mut diagnostics),
            vec![Some(1), None]
        );
        assert_eq!(
            diagnostics[0]["reason"],
            "short_observation_overlaps_assigned_box"
        );
        let mut slots = [RosterSlot::new(a, 0, DEFAULT_PLAYER_MAX_GAP_FRAMES)];
        let mut diagnostics = Vec::new();
        assert_eq!(
            assign_roster_frame_with_short(&[], &[short, b], &mut slots, 1, &mut diagnostics),
            vec![None, None]
        );
        assert_eq!(
            diagnostics[0]["reason"],
            "short_observation_ambiguous_assignment"
        );
    }

    #[test]
    fn short_observation_bridges_roster_gap_without_creating_an_id() {
        let root = std::env::temp_dir().join(format!("volley-short-anchor-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("tracks.jsonl");
        let mut bytes = Vec::new();
        for frame in 0..280_u64 {
            let mut players =
                vec![json!({"track_id":1,"detection":candidate(frame,[0.15,0.3,0.21,0.4],None)})];
            let id = if frame < 20 {
                Some(2)
            } else if frame == 85 {
                Some(3)
            } else if frame >= 148 {
                Some(4)
            } else {
                None
            };
            if let Some(id) = id {
                let x = if id == 3 { 0.64 } else { 0.62 };
                players.push(
                    json!({"track_id":id,"detection":candidate(frame,[x,0.3,x+0.05,0.4],None)}),
                );
            }
            if frame == 85 {
                players.push(
                    json!({"track_id":5,"detection":candidate(frame,[0.85,0.65,0.9,0.75],None)}),
                );
            }
            serde_json::to_writer(
                &mut bytes,
                &json!({"frame_index":frame,"tracked_players":players}),
            )
            .unwrap();
            bytes.push(b'\n');
        }
        fs::write(&path, &bytes).unwrap();
        let scope = rally_scope(vec![(0, 279)]);
        let pruned = prune_unreliable(
            &path,
            &format!("{:x}", Sha256::digest(&bytes)),
            280,
            12,
            None,
            true,
            None,
        )
        .unwrap();
        let roster = reconcile_rally_rosters(
            &path,
            &pruned.sha,
            280,
            DEFAULT_PLAYER_MAX_GAP_FRAMES,
            &scope,
            None,
            None,
        )
        .unwrap();
        let rows: Vec<Value> = fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let early = rows[19]["tracked_players"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["track_id"] != 1)
            .unwrap();
        let late = rows[148]["tracked_players"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["track_id"] != 1)
            .unwrap();
        assert_eq!(early["track_id"], late["track_id"]);
        let mid = rows[85]["tracked_players"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["track_id"] == late["track_id"])
            .unwrap();
        assert_eq!(mid["recovered_short_track_id"], 3);
        assert_eq!(mid["detection"]["bbox_xyxy_norm"][0], 0.64);
        assert_eq!(roster.recovered_short_boxes, 1);
        assert_eq!(roster.tracks, 2);
        let (sha, inferred) = super::super::fill_confirmed_track_gaps(
            &path,
            &roster.sha,
            280,
            DEFAULT_PLAYER_MAX_GAP_FRAMES,
            Some(&scope),
            None,
        )
        .unwrap();
        assert!(!sha.is_empty());
        assert_eq!(inferred, 127);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn prune_stationary_net_posts_but_keep_stationary_players() {
        let root = std::env::temp_dir().join(format!("volley-posts-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("tracks.jsonl");
        let mut bytes = Vec::new();
        for frame in 0..180 {
            let jitter = (frame % 5) as f64 * 0.0004;
            let movement = (frame % 30) as f64 * 0.001;
            let players = [
                (
                    4,
                    [0.80 - movement * 0.4, 0.47, 0.84 + movement * 0.3, 0.66],
                ),
                (5, [0.283, 0.451 + jitter, 0.302 + jitter, 0.595]),
                (6, [0.661, 0.444 + jitter, 0.676, 0.581 + jitter]),
                (7, [0.50 + movement, 0.44, 0.515 + movement, 0.58]),
                (8, [0.10, 0.30, 0.15, 0.50]),
            ]
            .into_iter()
            .map(|(id, bbox)| {
                json!({
                    "track_id":id, "detection":candidate(frame,bbox,None)
                })
            })
            .collect::<Vec<_>>();
            serde_json::to_writer(
                &mut bytes,
                &json!({
                    "frame_index":frame,"tracked_players":players
                }),
            )
            .unwrap();
            bytes.push(b'\n');
        }
        fs::write(&source, &bytes).unwrap();
        let pruned = prune_unreliable(
            &source,
            &format!("{:x}", Sha256::digest(&bytes)),
            180,
            12,
            None,
            false,
            None,
        )
        .unwrap();
        assert_eq!(pruned.static_tracks, 2);
        assert_eq!(pruned.static_detections, 360);
        assert_eq!(pruned.short_tracks, 0);
        let result = fs::read_to_string(&source).unwrap();
        for line in result.lines() {
            let row: Value = serde_json::from_str(line).unwrap();
            let ids = row["tracked_players"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| p["track_id"].as_u64().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(ids, vec![4, 7, 8]);
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn prune_persistent_spectator_but_keep_player_excursion_and_server() {
        let root = std::env::temp_dir().join(format!("volley-court-filter-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("tracks.jsonl");
        let mut bytes = Vec::new();
        for frame in 0..90 {
            let players = [
                (1, [0.46, 0.3, 0.52, if frame > 60 { 0.83 } else { 0.6 }]),
                (2, [0.46, 0.69, 0.52, 0.93]),
                (3, [0.04, 0.35, 0.10, 0.6]),
                (4, [0.04, 0.65, 0.10, 0.93]),
            ]
            .into_iter()
            .map(|(id, bbox)| json!({"track_id":id,"detection":candidate(frame,bbox,None)}))
            .collect::<Vec<_>>();
            serde_json::to_writer(&mut bytes, &json!({
                "frame_index":frame,"tracked_players":players,
                "selected_ball":if frame == 0 { json!({"source_model":"vballnet","detection":{"bbox_xyxy_norm":[0.05,0.31,0.07,0.33]}}) } else { Value::Null },
                "raw_player_candidates":[candidate(frame,[0.46,0.69,0.52,0.93],None)]
            })).unwrap();
            bytes.push(b'\n');
        }
        fs::write(&source, &bytes).unwrap();
        let court = CourtTransform::new([[0.2, 0.2], [0.8, 0.2], [0.8, 0.8], [0.2, 0.8]]).unwrap();
        let scope = rally_scope(vec![(0, 89)]);
        let filter = CourtFilter {
            court: &court,
            scope: &scope,
            serve_points: None,
        };
        let pruned = prune_unreliable(
            &source,
            &format!("{:x}", Sha256::digest(&bytes)),
            90,
            12,
            Some(&filter),
            false,
            None,
        )
        .unwrap();
        assert_eq!(pruned.outside_tracks, 2);
        assert_eq!(pruned.outside_detections, 180);
        let result = fs::read_to_string(&source).unwrap();
        for line in result.lines() {
            let row: Value = serde_json::from_str(line).unwrap();
            let ids = row["tracked_players"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| p["track_id"].as_u64().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(ids, vec![1, 3]);
            assert_eq!(row["raw_player_candidates"].as_array().unwrap().len(), 1);
        }
        assert_eq!(pruned.short_tracks, 0);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn visible_player_keeps_id_when_occluded_neighbor_reappears() {
        for reverse in [false, true] {
            let at = if reverse { 40 } else { 60 };
            let prior = if reverse { 41 } else { 59 };
            let missing = if reverse { 55 } else { 45 };
            let near = RosterObservation {
                id: 4,
                bbox: [0.44, 0.46, 0.482, 0.615],
                score: 0.9,
            };
            let far = RosterObservation {
                id: 7,
                bbox: [0.468, 0.44, 0.49, 0.52],
                score: 0.8,
            };
            let mut slots = [
                RosterSlot::new(near, prior, DEFAULT_PLAYER_MAX_GAP_FRAMES),
                RosterSlot::new(far, missing, DEFAULT_PLAYER_MAX_GAP_FRAMES),
            ];
            slots[1].velocity = [if reverse { -0.001 } else { 0.001 }, 0.0];
            let observations = [
                RosterObservation {
                    id: 7,
                    bbox: [0.447, 0.465, 0.486, 0.617],
                    score: 0.88,
                },
                RosterObservation {
                    id: 4,
                    bbox: [0.423, 0.448, 0.455, 0.536],
                    score: 0.61,
                },
            ];
            let assigned = assign_roster_frame(&observations, &mut slots, at, &mut Vec::new());
            assert_eq!(
                assigned[0],
                Some(4),
                "reverse={reverse}, assigned={assigned:?}"
            );
            assert_eq!(assigned[1], Some(7));
            assert_eq!(slots[0].frame, at);
            assert!(slots[0].bbox[3] > 0.60);
        }
    }
    #[test]
    fn rally_roster_reconnects_different_sources_within_four_seconds() {
        let late = RosterObservation {
            id: 2,
            bbox: [0.64, 0.31, 0.68, 0.37],
            score: 0.85,
        };
        let early = RosterObservation {
            id: 1,
            bbox: [0.65, 0.29, 0.675, 0.345],
            score: 0.83,
        };
        for (limit, gap) in [(120, 105), (120, 120), (120, 121), (150, 150), (150, 151)] {
            for reverse in [false, true] {
                let (anchor, observation, start, end) = if reverse {
                    (late, early, gap, 0)
                } else {
                    (early, late, 0, gap)
                };
                let mut slots = [RosterSlot::new(anchor, start, limit)];
                let assigned =
                    assign_roster_frame(&[observation], &mut slots, end, &mut Vec::new());
                assert_eq!(
                    assigned,
                    vec![((gap as u64) <= limit).then_some(anchor.id)],
                    "gap={gap}, reverse={reverse}"
                );
            }
        }
        let mut slots = [RosterSlot::new(late, 120, DEFAULT_PLAYER_MAX_GAP_FRAMES)];
        let far = RosterObservation {
            bbox: [0.15, 0.29, 0.18, 0.345],
            ..early
        };
        assert_eq!(
            assign_roster_frame(&[far], &mut slots, 0, &mut Vec::new()),
            vec![None]
        );
    }

    #[test]
    fn roster_diagnostics_distinguish_gap_geometry_and_occupied_slots() {
        let anchor = RosterObservation {
            id: 2,
            bbox: [0.64, 0.31, 0.68, 0.37],
            score: 0.85,
        };
        let early = RosterObservation { id: 1, ..anchor };
        let mut slots = [RosterSlot::new(anchor, 121, DEFAULT_PLAYER_MAX_GAP_FRAMES)];
        let mut diagnostics = Vec::new();
        assert_eq!(
            assign_roster_frame(&[early], &mut slots, 0, &mut diagnostics),
            vec![None]
        );
        assert_eq!(
            diagnostics[0]["candidates"][0]["association_rejection"],
            "player_gap_exceeds_limit"
        );
        assert_eq!(diagnostics[0]["candidates"][0]["gap_frames"], 121);
        let mut slots = [RosterSlot::new(anchor, 120, DEFAULT_PLAYER_MAX_GAP_FRAMES)];
        let mut diagnostics = Vec::new();
        let far = RosterObservation {
            bbox: [0.15, 0.29, 0.18, 0.345],
            ..early
        };
        assert_eq!(
            assign_roster_frame(&[far], &mut slots, 0, &mut diagnostics),
            vec![None]
        );
        assert_eq!(
            diagnostics[0]["candidates"][0]["association_rejection"],
            "predicted_distance_exceeds_limit"
        );
        let mut slots = [RosterSlot::new(anchor, 120, DEFAULT_PLAYER_MAX_GAP_FRAMES)];
        let mut diagnostics = Vec::new();
        let result = assign_roster_frame(&[anchor, far], &mut slots, 119, &mut diagnostics);
        assert_eq!(result, vec![Some(2), None]);
        assert_eq!(
            diagnostics[0]["candidates"][0]["reason"],
            "slot_already_assigned"
        );
    }

    #[test]
    fn rally_roster_does_not_force_an_independent_far_box_into_existing_id() {
        let frames = (0..70)
            .map(|frame| {
                let mut row = vec![
                    RosterObservation {
                        id: 1,
                        bbox: [0.2, 0.3, 0.25, 0.6],
                        score: 0.9,
                    },
                    RosterObservation {
                        id: 2,
                        bbox: [0.6, 0.3, 0.65, 0.6],
                        score: 0.9,
                    },
                ];
                if (30..45).contains(&frame) {
                    row.push(RosterObservation {
                        id: 3,
                        bbox: [0.85, 0.3, 0.90, 0.6],
                        score: 0.8,
                    });
                }
                row
            })
            .collect::<Vec<_>>();
        let owners = roster_plan(
            &frames,
            &[],
            DEFAULT_PLAYER_MAX_GAP_FRAMES,
            0,
            69,
            None,
            &mut Vec::new(),
        )
        .unwrap();
        for (frame, assigned) in owners.iter().enumerate() {
            assert_eq!(assigned[0], Some(1));
            assert_eq!(assigned[1], Some(2));
            if (30..45).contains(&frame) {
                assert_eq!(assigned[2], None);
            }
        }
    }

    #[test]
    fn rally_roster_preserves_sixth_player_when_five_is_the_mode() {
        let court = CourtTransform::new([[0.1, 0.1], [0.9, 0.1], [0.9, 0.9], [0.1, 0.9]]).unwrap();
        let frames = (0..100)
            .map(|frame| {
                let observation = |id, x| RosterObservation {
                    id,
                    bbox: [x - 0.018, 0.3, x + 0.018, 0.55],
                    score: 0.9,
                };
                let mut row = (1..=5)
                    .map(|id| observation(id, 0.16 + id as f64 * 0.09))
                    .collect::<Vec<_>>();
                if (30..45).contains(&frame) || (60..75).contains(&frame) {
                    row.push(observation(if frame < 50 { 6 } else { 8 }, 0.79));
                    row.push(observation(9, 0.96));
                }
                row
            })
            .collect::<Vec<_>>();
        let owners = roster_plan(
            &frames,
            &[],
            DEFAULT_PLAYER_MAX_GAP_FRAMES,
            0,
            99,
            Some((&court, 12)),
            &mut Vec::new(),
        )
        .unwrap();
        let mut sixth = None;
        for (frame, assigned) in owners.iter().enumerate() {
            for (id, owner) in (1..=5).zip(assigned) {
                assert_eq!(*owner, Some(id));
            }
            if (30..45).contains(&frame) || (60..75).contains(&frame) {
                let id = assigned[5].expect("independent sixth player must survive");
                assert_eq!(*sixth.get_or_insert(id), id, "fragmented sixth player");
                assert_eq!(assigned[6], None, "spectator");
            }
        }
        let ids = owners
            .iter()
            .flatten()
            .flatten()
            .copied()
            .collect::<BTreeSet<_>>();
        assert_eq!(ids.len(), 6);
    }
    #[test]
    fn rally_roster_keeps_late_court_entrant_but_not_spectator() {
        let court = CourtTransform::new([[0.2, 0.2], [0.8, 0.2], [0.8, 0.8], [0.2, 0.8]]).unwrap();
        let frames = (0..100)
            .map(|frame| {
                let observation = |id, bbox| RosterObservation {
                    id,
                    bbox,
                    score: 0.9,
                };
                let mut row = vec![
                    observation(1, [0.27, 0.3, 0.31, 0.55]),
                    observation(2, [0.48, 0.3, 0.52, 0.55]),
                ];
                if frame >= 65 {
                    let bottom = 0.90 - (frame - 65) as f64 * 0.009;
                    row.push(observation(3, [0.68, bottom - 0.2, 0.72, bottom]));
                    row.push(observation(4, [0.04, 0.3, 0.08, 0.55]));
                }
                row
            })
            .collect::<Vec<_>>();
        let owners = roster_plan(
            &frames,
            &[],
            DEFAULT_PLAYER_MAX_GAP_FRAMES,
            0,
            99,
            Some((&court, 12)),
            &mut Vec::new(),
        )
        .unwrap();
        for (frame, assigned) in owners.iter().enumerate() {
            assert_eq!(assigned[0], Some(1));
            assert_eq!(assigned[1], Some(2));
            if frame >= 65 {
                assert_eq!(assigned[2], Some(3), "frame {frame}");
                assert_eq!(assigned[3], None, "frame {frame}");
            }
        }
    }

    #[test]
    fn roster_window_prevents_interpolation_of_id_across_another_rally() {
        let path =
            std::env::temp_dir().join(format!("volley-roster-boundary-{}.jsonl", Uuid::new_v4()));
        let mut raw = Vec::new();
        for frame in 0..20_u64 {
            let window = if frame < 5 {
                0
            } else if frame < 15 {
                5
            } else {
                15
            };
            let players = if !(5..15).contains(&frame) {
                vec![json!({"track_id":1,"detection":candidate(frame,[0.2,0.3,0.25,0.6],None)})]
            } else {
                vec![json!({"track_id":2,"detection":candidate(frame,[0.6,0.3,0.65,0.6],None)})]
            };
            serde_json::to_writer(&mut raw,&json!({"frame_index":frame,"rally_roster_window":window,"tracked_players":players})).unwrap();
            raw.push(b'\n');
        }
        fs::write(&path, &raw).unwrap();
        let sha = format!("{:x}", Sha256::digest(&raw));
        let (_, filled) = super::super::fill_confirmed_track_gaps(
            &path,
            &sha,
            20,
            DEFAULT_PLAYER_MAX_GAP_FRAMES,
            None,
            None,
        )
        .unwrap();
        assert_eq!(filled, 0);
        fs::remove_file(path).unwrap();
    }
    #[test]
    fn rally_roster_reconnects_fragments_and_keeps_only_two_ids() {
        let path = std::env::temp_dir().join(format!("volley-roster-{}.jsonl", Uuid::new_v4()));
        let mut raw = Vec::new();
        for frame in 0..100_u64 {
            let x = 0.25 + frame as f64 * 0.0004;
            let mut players =
                vec![json!({"track_id":2,"detection":candidate(frame,[0.65,0.3,0.70,0.55],None)})];
            if !(50..65).contains(&frame) {
                let id = if frame < 50 { 1 } else { 8 };
                players.push(json!({"track_id":id,"detection":candidate(frame,[x-0.02,0.30,x+0.02,0.52],None)}));
            }
            if (70..85).contains(&frame) {
                players.push(json!({"track_id":9,"detection":candidate(frame,[x-0.015,0.39,x+0.015,0.52],None)}));
            }
            serde_json::to_writer(
                &mut raw,
                &json!({"frame_index":frame,"tracked_players":players}),
            )
            .unwrap();
            raw.push(b'\n');
        }
        fs::write(&path, &raw).unwrap();
        let sha = format!("{:x}", Sha256::digest(&raw));
        let scope = rally_scope(vec![(0, 99)]);
        let (sha, _, _) = stitch(
            &path,
            &sha,
            100,
            DEFAULT_PLAYER_MAX_GAP_FRAMES,
            Some(&scope),
            true,
        )
        .unwrap();
        let result = reconcile_rally_rosters(
            &path,
            &sha,
            100,
            DEFAULT_PLAYER_MAX_GAP_FRAMES,
            &scope,
            None,
            None,
        )
        .unwrap();
        let sha = result.sha;
        let (_, _) = super::super::fill_confirmed_track_gaps(
            &path,
            &sha,
            100,
            DEFAULT_PLAYER_MAX_GAP_FRAMES,
            Some(&scope),
            None,
        )
        .unwrap();
        let rows = fs::read_to_string(&path).unwrap();
        let mut ids = BTreeSet::new();
        for line in rows.lines() {
            let row: Value = serde_json::from_str(line).unwrap();
            let players = row["tracked_players"].as_array().unwrap();
            assert_eq!(players.len(), 2, "frame {}", row["frame_index"]);
            ids.extend(players.iter().map(|p| p["track_id"].as_u64().unwrap()));
        }
        assert_eq!(ids, BTreeSet::from([1, 2]));
        fs::remove_file(path).unwrap();
    }
    #[test]
    fn single_frame_partial_pose_handoff_keeps_first_id_across_rally_context() {
        for distinct in [false, true] {
            let path = std::env::temp_dir()
                .join(format!("volley-partial-handoff-{}.jsonl", Uuid::new_v4()));
            let mut raw = Vec::new();
            for frame in 0..90_u64 {
                let mut players = Vec::new();
                for (id, start, end) in [(5, 0, 25), (7, 25, 89)] {
                    if !(start..=end).contains(&frame) {
                        continue;
                    }
                    let x = 0.43 + if distinct && id == 7 { 0.035 } else { 0.0 };
                    let joints: [[f64; 3]; 17] = std::array::from_fn(|i| {
                        [
                            x + (i % 2) as f64 * 0.010,
                            0.44 + (i / 2) as f64 * 0.009,
                            if i < 11 { 0.43 } else { 0.20 },
                        ]
                    });
                    players.push(json!({"track_id":id,"pose":joints,"measurement_source":"rtmpose_rgb",
                        "detection":candidate(frame, [x-0.01,0.43,x+0.023,if id==5 {0.49} else {0.56}], Some([x,0.44]))}));
                }
                serde_json::to_writer(
                    &mut raw,
                    &json!({"frame_index":frame,"tracked_players":players}),
                )
                .unwrap();
                raw.push(b'\n');
            }
            fs::write(&path, &raw).unwrap();
            let sha = format!("{:x}", Sha256::digest(&raw));
            let scope = rally_scope(vec![(0, 49), (60, 89)]);
            let (_, merged, removed) = stitch(
                &path,
                &sha,
                90,
                DEFAULT_PLAYER_MAX_GAP_FRAMES,
                Some(&scope),
                true,
            )
            .unwrap();
            assert_eq!((merged, removed), if distinct { (0, 0) } else { (1, 1) });
            if !distinct {
                let rows = fs::read_to_string(&path).unwrap();
                for line in rows.lines() {
                    let row: Value = serde_json::from_str(line).unwrap();
                    assert_eq!(row["tracked_players"].as_array().unwrap().len(), 1);
                    assert_eq!(row["tracked_players"][0]["track_id"], 5);
                }
            }
            fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn stable_box_motion_reconnects_without_joints_or_head() {
        for gap in [0_u64, 1, 20] {
            for distinct in [false, true] {
                let path = std::env::temp_dir()
                    .join(format!("volley-box-motion-{}.jsonl", Uuid::new_v4()));
                let mut raw = Vec::new();
                for frame in 0..80_u64 {
                    let x = 0.40 + frame as f64 * 0.001;
                    let mut players = Vec::new();
                    if frame <= 25 {
                        let top = if frame >= 23 { 0.50 } else { 0.46 };
                        players.push(json!({"track_id":15,
                            "detection":candidate(frame,[x-0.015,top,x+0.015,0.58],None)}));
                    }
                    if frame >= 25 + gap {
                        let x = x + if distinct { 0.050 } else { 0.0 };
                        players.push(json!({"track_id":21,
                            "detection":candidate(frame,[x-0.015,0.46,x+0.015,0.58],None)}));
                    }
                    serde_json::to_writer(
                        &mut raw,
                        &json!({"frame_index":frame,"tracked_players":players}),
                    )
                    .unwrap();
                    raw.push(b'\n');
                }
                fs::write(&path, &raw).unwrap();
                let sha = format!("{:x}", Sha256::digest(&raw));
                let scope = rally_scope(vec![(0, 79)]);
                let expected = if distinct {
                    BTreeMap::new()
                } else {
                    BTreeMap::from([(21, 15)])
                };
                assert_eq!(
                    find_handoffs(&path, &sha, 80, Some(&scope)).unwrap(),
                    expected,
                    "gap={gap}, distinct={distinct}"
                );
                fs::remove_file(path).unwrap();
            }
        }
    }
    #[test]
    fn moving_pose_gap_reconnects_and_interpolates_under_original_id() {
        let path = std::env::temp_dir().join(format!("volley-moving-gap-{}.jsonl", Uuid::new_v4()));
        let mut raw = Vec::new();
        for frame in 0..85_u64 {
            let id = if frame <= 24 {
                Some(5)
            } else if frame >= 55 {
                Some(7)
            } else {
                None
            };
            let x = 0.30 + frame as f64 * 0.002;
            let players = id
                .map(|id| {
                    let joints: [[f64; 3]; 17] = std::array::from_fn(|i| {
                        [
                            x + (i % 2) as f64 * 0.018,
                            0.35 + (i / 2) as f64 * 0.025,
                            0.85,
                        ]
                    });
                    vec![
                        json!({"track_id":id,"pose":joints,"measurement_source":"rtmpose_rgb",
                    "detection":candidate(frame,[x-0.02,0.33,x+0.04,0.65],Some([x,0.35]))}),
                    ]
                })
                .unwrap_or_default();
            serde_json::to_writer(
                &mut raw,
                &json!({"frame_index":frame,"tracked_players":players}),
            )
            .unwrap();
            raw.push(b'\n');
        }
        fs::write(&path, &raw).unwrap();
        let sha = format!("{:x}", Sha256::digest(&raw));
        let scope = rally_scope(vec![(0, 84)]);
        let (sha, merged, removed) = stitch(
            &path,
            &sha,
            85,
            DEFAULT_PLAYER_MAX_GAP_FRAMES,
            Some(&scope),
            true,
        )
        .unwrap();
        assert_eq!((merged, removed), (1, 0));
        let (_, filled) = super::super::fill_confirmed_track_gaps(
            &path,
            &sha,
            85,
            DEFAULT_PLAYER_MAX_GAP_FRAMES,
            Some(&scope),
            None,
        )
        .unwrap();
        assert_eq!(filled, 30);
        let rows = fs::read_to_string(&path).unwrap();
        for line in rows.lines() {
            let row: Value = serde_json::from_str(line).unwrap();
            assert_eq!(row["tracked_players"].as_array().unwrap().len(), 1);
            assert_eq!(row["tracked_players"][0]["track_id"], 5);
            let frame = row["frame_index"].as_u64().unwrap();
            if (25..55).contains(&frame) {
                assert_eq!(row["interpolated_track_ids"], json!([5]));
                assert_eq!(
                    row["tracked_players"][0]["measurement_source"],
                    "interpolated_track_bbox"
                );
            }
        }
        fs::remove_file(path).unwrap();
    }
    #[test]
    fn long_overlap_is_not_merged_by_joint_agreement_alone() {
        for distinct in [false, true] {
            let path =
                std::env::temp_dir().join(format!("volley-shared-joints-{}.jsonl", Uuid::new_v4()));
            let mut raw = Vec::new();
            for frame in 0..80_u64 {
                let mut players = Vec::new();
                for (id, start, end) in [(2, 0, 49), (10, 20, 79)] {
                    if !(start..=end).contains(&frame) {
                        continue;
                    }
                    let mut joints = [[0.0; 3]; 17];
                    for (i, joint) in joints.iter_mut().enumerate().skip(7) {
                        let shift = if id == 10 && distinct { 0.07 } else { 0.0 };
                        *joint = [
                            0.55 + shift + (i % 2) as f64 * 0.018,
                            0.46 + (i / 2) as f64 * 0.012,
                            0.9,
                        ];
                    }
                    if id == 2 {
                        joints[11][2] = 0.0;
                        joints[12][2] = 0.0;
                    }
                    players.push(json!({"track_id":id,"pose":joints,"measurement_source":"rtmpose_rgb",
                        "detection":candidate(frame, if id == 2 {[0.53,0.48,0.58,0.59]} else {[0.52,0.40,0.62,0.63]}, None)}));
                }
                serde_json::to_writer(
                    &mut raw,
                    &json!({"frame_index":frame,"tracked_players":players}),
                )
                .unwrap();
                raw.push(b'\n');
            }
            fs::write(&path, &raw).unwrap();
            let sha = format!("{:x}", Sha256::digest(&raw));
            let rally = rally_scope(vec![(0, 79)]);
            let (_, merged, dropped) = stitch(
                &path,
                &sha,
                80,
                DEFAULT_PLAYER_MAX_GAP_FRAMES,
                Some(&rally),
                true,
            )
            .unwrap();
            assert_eq!((merged, dropped), (0, 0));
            fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn short_occlusion_reconnects_without_pose_and_interpolates_moving_boxes() {
        let path = std::env::temp_dir().join(format!("volley-occlusion-{}.jsonl", Uuid::new_v4()));
        let frames = 60;
        let mut raw = Vec::new();
        for frame in 0..frames {
            let mut players = vec![json!({"track_id":4,"detection":
                candidate(frame,[0.444,0.464,0.485,0.620],None)})];
            let endpoint = match frame {
                0..=19 => Some((7, [0.468, 0.439, 0.490, 0.519], 0.67)),
                20..=22 => Some((7, [0.466, 0.464, 0.492, 0.528], 0.12)),
                32 => Some((14, [0.431, 0.443, 0.459, 0.538], 0.295)),
                34..=59 => Some((14, [0.423, 0.448, 0.455, 0.536], 0.61)),
                _ => None,
            };
            if let Some((id, bbox, score)) = endpoint {
                let mut detection = candidate(frame, bbox, None);
                detection["score"] = json!(score);
                players.push(json!({"track_id":id,"detection":detection}));
            }
            serde_json::to_writer(
                &mut raw,
                &json!({"frame_index":frame,"tracked_players":players}),
            )
            .unwrap();
            raw.push(b'\n');
        }
        fs::write(&path, &raw).unwrap();
        let sha = format!("{:x}", Sha256::digest(&raw));
        let rally = rally_scope(vec![(0, 59)]);
        let mut split = rally_scope(vec![(0, 59)]);
        split.rallies = vec![(0, 25), (29, 59)];
        assert!(find_handoffs(&path, &sha, frames, Some(&split))
            .unwrap()
            .is_empty());
        let no_blocker =
            std::env::temp_dir().join(format!("volley-no-occlusion-{}.jsonl", Uuid::new_v4()));
        let mut separate = Vec::new();
        for line in raw
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
        {
            let mut row: Value = serde_json::from_slice(line).unwrap();
            row["tracked_players"]
                .as_array_mut()
                .unwrap()
                .retain(|p| p["track_id"] != 4);
            serde_json::to_writer(&mut separate, &row).unwrap();
            separate.push(b'\n');
        }
        let separate_sha = format!("{:x}", Sha256::digest(&separate));
        fs::write(&no_blocker, &separate).unwrap();
        assert!(
            find_handoffs(&no_blocker, &separate_sha, frames, Some(&rally))
                .unwrap()
                .is_empty()
        );
        fs::remove_file(no_blocker).unwrap();
        let (stitched, count, _) = stitch(
            &path,
            &sha,
            frames,
            DEFAULT_PLAYER_MAX_GAP_FRAMES,
            Some(&rally),
            true,
        )
        .unwrap();
        assert_eq!(count, 1);
        super::super::fill_confirmed_track_gaps(
            &path,
            &stitched,
            frames,
            DEFAULT_PLAYER_MAX_GAP_FRAMES,
            Some(&rally),
            None,
        )
        .unwrap();
        for line in fs::read_to_string(&path).unwrap().lines() {
            let row: Value = serde_json::from_str(line).unwrap();
            let frame = row["frame_index"].as_u64().unwrap();
            let players = row["tracked_players"].as_array().unwrap();
            assert!(players.iter().any(|p| p["track_id"] == 4));
            assert!(players.iter().all(|p| p["track_id"] != 14));
            let player = players.iter().find(|p| p["track_id"] == 7).unwrap();
            if (20..34).contains(&frame) {
                assert_eq!(player["measurement_source"], "interpolated_track_bbox");
                assert_eq!(player["occluding_track_id"], 4);
                if frame == 30 {
                    let x = player["detection"]["bbox_xyxy_norm"][0].as_f64().unwrap();
                    assert!(x > 0.423 && x < 0.468);
                }
            }
        }
        fs::remove_file(path).unwrap();
    }

    fn fixture(
        different_heads: bool,
        long_overlap: bool,
        no_head: bool,
    ) -> (std::path::PathBuf, String, u64) {
        let path =
            std::env::temp_dir().join(format!("volley-track-stitch-{}.jsonl", Uuid::new_v4()));
        let frames = 65_u64;
        let mut raw = Vec::new();
        for frame in 0..frames {
            let mut players = Vec::new();
            let overlap_start = if long_overlap { 12 } else { 21 };
            let old_end = 24;
            if frame <= old_end {
                let (bbox, head) = if frame >= overlap_start {
                    ([0.5828536, 0.5042917, 0.5995204, 0.5638375], None)
                } else {
                    (
                        [0.576917, 0.444316, 0.592963, 0.560484],
                        (!no_head).then_some([0.579157, 0.453301]),
                    )
                };
                players.push(json!({
                    "track_id":3,
                    "measurement_source":if head.is_some() {"rtmpose_rgb"} else {"detector_bbox"},
                    "detection":candidate(frame,bbox,head)
                }));
            }
            if frame >= overlap_start {
                let head = if frame >= old_end + 2 && !no_head {
                    Some(if different_heads {
                        [0.585066, 0.529]
                    } else {
                        [0.585066, 0.451639]
                    })
                } else {
                    None
                };
                let bbox = if frame <= old_end {
                    [0.582925, 0.435986, 0.597286, 0.499780]
                } else {
                    [0.582951, 0.442672, 0.596922, 0.559037]
                };
                let bbox = if different_heads {
                    [bbox[0] + 0.05, bbox[1], bbox[2] + 0.05, bbox[3]]
                } else {
                    bbox
                };
                players.push(json!({
                    "track_id":7,
                    "measurement_source":if head.is_some() {"rtmpose_rgb"} else {"detector_bbox"},
                    "detection":candidate(frame,bbox,head)
                }));
            }
            players.push(json!({
                "track_id":15,
                "measurement_source":"rtmpose_rgb",
                "detection":candidate(frame,[0.21,0.45,0.28,0.69],Some([0.25,0.46]))
            }));
            let row = json!({
                "frame_index":frame,
                "tracked_players":players,
                "new_track_diagnostics": if frame == overlap_start {
                    vec![json!({"track_id":7,"reason":"new_track"})]
                } else {Vec::new()},
                "track_ids_provisional":true,
                "ball_candidates":[]
            });
            raw.extend(serde_json::to_vec(&row).unwrap());
            raw.push(b'\n');
        }
        fs::write(&path, &raw).unwrap();
        (path, format!("{:x}", Sha256::digest(&raw)), frames)
    }

    #[test]
    fn stitches_id3_to_id7_before_pose_using_complementary_crops() {
        let (path, sha, count) = fixture(false, false, false);
        assert_eq!(
            find_handoffs(&path, &sha, count, Some(&rally_scope(vec![(0, count - 1)])))
                .unwrap()
                .get(&7),
            Some(&3)
        );
        let (rewritten, merged, dropped) = stitch(
            &path,
            &sha,
            count,
            DEFAULT_PLAYER_MAX_GAP_FRAMES,
            Some(&rally_scope(vec![(0, count - 1)])),
            true,
        )
        .unwrap();
        assert_eq!(merged, 1);
        assert_eq!(dropped, 4);
        let contents = fs::read_to_string(&path).unwrap();
        assert_eq!(
            rewritten,
            format!("{:x}", Sha256::digest(contents.as_bytes()))
        );
        for (frame, line) in contents.lines().enumerate() {
            let row: Value = serde_json::from_str(line).unwrap();
            let ids: Vec<_> = row["tracked_players"]
                .as_array()
                .unwrap()
                .iter()
                .map(|player| player["track_id"].as_u64().unwrap())
                .collect();
            assert_eq!(ids, vec![3, 15], "frame {frame}");
            assert!(row["new_track_diagnostics"].as_array().unwrap().is_empty());
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn separate_motion_cannot_be_stitched() {
        let (path, sha, frames) = fixture(true, false, false);
        let scope = rally_scope(vec![(0, frames - 1)]);
        assert!(find_handoffs(&path, &sha, frames, Some(&scope))
            .unwrap()
            .is_empty());
        assert_eq!(
            stitch(
                &path,
                &sha,
                frames,
                DEFAULT_PLAYER_MAX_GAP_FRAMES,
                Some(&scope),
                true
            )
            .unwrap(),
            (sha, 0, 0)
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn sustained_independent_overlap_cannot_be_stitched() {
        let (path, sha, frames) = fixture(false, true, false);
        assert!(find_handoffs(&path, &sha, frames, None).unwrap().is_empty());
        assert_eq!(
            stitch(
                &path,
                &sha,
                frames,
                DEFAULT_PLAYER_MAX_GAP_FRAMES,
                None,
                true
            )
            .unwrap(),
            (sha, 0, 0)
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn unscoped_fragments_are_not_stitched_across_unknown_rallies() {
        let (path, sha, frames) = fixture(false, false, true);
        assert!(find_handoffs(&path, &sha, frames, None).unwrap().is_empty());
        assert_eq!(
            stitch(
                &path,
                &sha,
                frames,
                DEFAULT_PLAYER_MAX_GAP_FRAMES,
                None,
                true
            )
            .unwrap(),
            (sha, 0, 0)
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn short_pose_gap_stitches_same_body_without_shared_observations() {
        let path = std::env::temp_dir().join(format!("volley-gap-stitch-{}.jsonl", Uuid::new_v4()));
        let mut raw = Vec::new();
        for frame in 0..48_u64 {
            let person = if frame <= 17 {
                Some(3)
            } else if (23..=47).contains(&frame) {
                Some(7)
            } else {
                None
            };
            let players = person
                .map(|id| {
                    vec![json!({
                        "track_id": id,
                        "measurement_source": "rtmpose_rgb",
                        "detection": candidate(frame, [0.50, 0.35, 0.58, 0.67], Some([0.54, 0.39]))
                    })]
                })
                .unwrap_or_default();
            raw.extend(
                serde_json::to_vec(&json!({
                    "frame_index":frame,
                    "tracked_players":players,
                    "new_track_diagnostics":[],
                    "ball_candidates":[]
                }))
                .unwrap(),
            );
            raw.push(b'\n');
        }
        fs::write(&path, &raw).unwrap();
        let sha = format!("{:x}", Sha256::digest(&raw));
        let separated = rally_scope(vec![(0, 17), (23, 47)]);
        assert_eq!(
            stitch(
                &path,
                &sha,
                48,
                DEFAULT_PLAYER_MAX_GAP_FRAMES,
                Some(&separated),
                true
            )
            .unwrap(),
            (sha.clone(), 0, 0)
        );
        let rally = rally_scope(vec![(0, 47)]);
        let (updated, merged, removed) = stitch(
            &path,
            &sha,
            48,
            DEFAULT_PLAYER_MAX_GAP_FRAMES,
            Some(&rally),
            true,
        )
        .unwrap();
        assert_eq!((merged, removed), (1, 0));
        assert_ne!(updated, sha);
        for line in fs::read_to_string(&path).unwrap().lines() {
            let row: Value = serde_json::from_str(line).unwrap();
            for player in row["tracked_players"].as_array().unwrap() {
                assert_eq!(player["track_id"], 3);
            }
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn stable_box_edge_stitches_different_crops_only_within_one_rally() {
        let path =
            std::env::temp_dir().join(format!("volley-torso-stitch-{}.jsonl", Uuid::new_v4()));
        let mut raw = Vec::new();
        let joints = [[0.54, 0.47, 0.9]; 17];
        for frame in 0..106 {
            let players = if frame <= 17 {
                vec![json!({"track_id":3,"pose":joints,
                    "detection":candidate(frame,[0.50,0.35,0.58,0.67],None)})]
            } else if frame >= 82 {
                vec![json!({"track_id":7,"pose":joints,
                    "detection":candidate(frame,[0.515,0.35,0.565,0.53],None)})]
            } else {
                vec![]
            };
            serde_json::to_writer(
                &mut raw,
                &json!({
                    "frame_index":frame,"tracked_players":players,
                }),
            )
            .unwrap();
            raw.push(b'\n');
        }
        fs::write(&path, &raw).unwrap();
        let sha = format!("{:x}", Sha256::digest(&raw));
        let separate = rally_scope(vec![(0, 17), (82, 105)]);
        assert!(find_handoffs(&path, &sha, 106, Some(&separate))
            .unwrap()
            .is_empty());
        let rally = rally_scope(vec![(0, 105)]);
        assert_eq!(
            find_handoffs(&path, &sha, 106, Some(&rally)).unwrap(),
            BTreeMap::from([(7, 3)])
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn ambiguous_short_gap_does_not_steal_player_identity() {
        let path =
            std::env::temp_dir().join(format!("volley-ambiguous-gap-{}.jsonl", Uuid::new_v4()));
        let mut raw = Vec::new();
        for frame in 0..48_u64 {
            let mut players = Vec::new();
            for (id, start, end, head) in [
                (3, 0, 17, [0.530, 0.39]),
                (4, 0, 17, [0.550, 0.39]),
                (7, 23, 47, [0.540, 0.39]),
            ] {
                if (start..=end).contains(&frame) {
                    players.push(json!({
                        "track_id":id,
                        "measurement_source":"rtmpose_rgb",
                        "detection":candidate(frame, [head[0]-0.035, 0.35, head[0]+0.035, 0.67], Some(head))
                    }));
                }
            }
            raw.extend(
                serde_json::to_vec(&json!({
                    "frame_index":frame,
                    "tracked_players":players,
                    "new_track_diagnostics":[],
                    "ball_candidates":[]
                }))
                .unwrap(),
            );
            raw.push(b'\n');
        }
        fs::write(&path, &raw).unwrap();
        let sha = format!("{:x}", Sha256::digest(&raw));
        let rally = rally_scope(vec![(0, 47)]);
        assert!(find_handoffs(&path, &sha, 48, Some(&rally))
            .unwrap()
            .is_empty());
        assert_eq!(
            stitch(
                &path,
                &sha,
                48,
                DEFAULT_PLAYER_MAX_GAP_FRAMES,
                Some(&rally),
                true
            )
            .unwrap(),
            (sha, 0, 0)
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn torso_handoffs_chain_to_first_id_inside_one_rally() {
        let path = std::env::temp_dir().join(format!("volley-chain-{}.jsonl", Uuid::new_v4()));
        let mut raw = Vec::new();
        for frame in 0..80_u64 {
            let mut players = Vec::new();
            for (id, start, end, x) in [
                (3, 0, 17, 0.54),
                (7, 21, 38, 0.54),
                (12, 42, 59, 0.54),
                (19, 62, 79, 0.54),
                (25, 0, 79, 0.65),
            ] {
                if (start..=end).contains(&frame) {
                    let joints = [[x, 0.47, 0.9]; 17];
                    players.push(json!({
                        "track_id":id,"pose":joints,
                        "detection":candidate(frame,[x-0.04,0.35,x+0.04,0.67],None)
                    }));
                }
            }
            serde_json::to_writer(
                &mut raw,
                &json!({"frame_index":frame,"tracked_players":players}),
            )
            .unwrap();
            raw.push(b'\n');
        }
        fs::write(&path, &raw).unwrap();
        let sha = format!("{:x}", Sha256::digest(&raw));
        let rally = rally_scope(vec![(0, 79)]);
        let (updated, merged, removed) = stitch(
            &path,
            &sha,
            80,
            DEFAULT_PLAYER_MAX_GAP_FRAMES,
            Some(&rally),
            true,
        )
        .unwrap();
        assert_eq!((merged, removed), (3, 0));
        assert_ne!(updated, sha);
        for line in fs::read_to_string(&path).unwrap().lines() {
            let row: Value = serde_json::from_str(line).unwrap();
            for player in row["tracked_players"].as_array().unwrap() {
                assert!(matches!(player["track_id"].as_u64(), Some(3 | 25)));
            }
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn hash_mismatch_never_modifies_source() {
        let (path, sha, frames) = fixture(false, false, false);
        let actual = fs::read(&path).unwrap();
        assert!(stitch(
            &path,
            &"0".repeat(64),
            frames,
            DEFAULT_PLAYER_MAX_GAP_FRAMES,
            None,
            true
        )
        .is_err());
        assert_eq!(actual, fs::read(&path).unwrap());
        fs::remove_file(path).unwrap();
        assert_eq!(sha.len(), 64);
    }
}
