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
    tracker::TrackingOptions,
};

#[derive(Deserialize)]
struct Frame {
    frame_index: u64,
    tracked_players: Vec<Observation>,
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
    if row.frame_index != expected_frame || row.tracked_players.len() > 128 {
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
    measured_bbox: [f64; 4],
    measured_score: f64,
    velocity: Option<[f64; 2]>,
    config: TrackingOptions,
}

impl RosterSlot {
    fn new(observation: RosterObservation, frame: usize, id: u64, config: TrackingOptions) -> Self {
        Self {
            id,
            source_id: observation.id,
            frame,
            max_gap_frames: config.max_gap_frames as usize,
            bbox: observation.bbox,
            measured_bbox: observation.bbox,
            measured_score: observation.score,
            velocity: None,
            config,
        }
    }

    fn association_boxes(&self, frame: usize) -> [[f64; 4]; 2] {
        let gap = self.frame.abs_diff(frame);
        let [vx, vy] = self.velocity.filter(|_| gap <= 2).unwrap_or_default();
        let delta = if frame < self.frame {
            -(gap as f64)
        } else {
            gap as f64
        };
        let translate = |[x1, y1, x2, y2]: [f64; 4]| {
            [
                x1 + vx * delta,
                y1 + vy * delta,
                x2 + vx * delta,
                y2 + vy * delta,
            ]
        };
        [translate(self.measured_bbox), translate(self.bbox)]
    }

    fn continuation_cost(&self, observation: RosterObservation, frame: usize) -> Option<f64> {
        if self.frame.abs_diff(frame) > 2 {
            return None;
        }
        let [measured, full] = self.association_boxes(frame);
        let b = observation.bbox;
        Self::continuation_box_cost(measured, b)
            .or_else(|| Self::continuation_box_cost(full, b))
            .or_else(|| {
                let overlap = volley_core::bbox_iou(measured, b);
                (overlap >= 0.5).then_some(1.0 - overlap)
            })
    }

    fn continuation_box_cost(a: [f64; 4], b: [f64; 4]) -> Option<f64> {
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
        if gap > self.max_gap_frames {
            return Err("player_gap_exceeds_limit");
        }
        let [measured, full] = self.association_boxes(frame);
        let measured = self.score_box(measured, observation, gap);
        let full = self.score_box(full, observation, gap);
        match (measured, full) {
            (Ok(a), Ok(b)) => Ok(a.max(b)),
            (Ok(score), _) | (_, Ok(score)) => Ok(score),
            (Err(reason), _) => Err(reason),
        }
    }

    fn score_box(
        &self,
        a: [f64; 4],
        observation: RosterObservation,
        gap: usize,
    ) -> Result<f64, &'static str> {
        let b = observation.bbox;
        let config = self.config;
        if observation.score < volley_core::tracker::bytetrack::HIGH_DETECTION_SCORE {
            let overlap = volley_core::bbox_iou(a, b);
            if gap <= 15 {
                if overlap < 0.20 {
                    return Err("weak_observation_overlap_too_low");
                }
            } else if gap as u64 > config.lost_low_confidence_max_gap_frames
                || overlap < config.lost_low_confidence_min_iou
            {
                return Err("weak_observation_recovery_limit");
            }
        }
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
            return Err("observed_distance_exceeds_limit");
        }
        if aw.max(bw) > 2.5 * aw.min(bw)
            && !(gap <= 2 && roster_fragment(a, b) && bottom <= 0.16 * ah.max(bh))
        {
            return Err("box_width_ratio_exceeds_limit");
        }
        let score = 0.95 - 0.55 * distance - size_cost + 0.06 * observation.score;
        let minimum = (0.20 + (config.min_assignment_score - 0.43)).clamp(0.03, 0.95);
        (score > minimum)
            .then_some(score.min(1.0))
            .ok_or("association_score_too_low")
    }

    fn update(&mut self, observation: RosterObservation, frame: usize) {
        let previous = self.bbox;
        let mut bbox = observation.bbox;
        let [pw, ph] = box_size(previous);
        let [w, h] = box_size(bbox);
        if h < 0.75 * ph
            && w <= 1.5 * pw
            && (box_center_x(previous) - box_center_x(bbox)).abs() <= 0.55 * pw
            && bbox[1] <= previous[3]
            && bbox[3] >= previous[1]
        {
            let dx = box_center_x(bbox) - box_center_x(previous);
            let top = bbox[1] - previous[1];
            let bottom = bbox[3] - previous[3];
            let dy = if top.abs() < bottom.abs() {
                top
            } else {
                bottom
            };
            bbox = [
                previous[0] + dx,
                previous[1] + dy,
                previous[2] + dx,
                previous[3] + dy,
            ];
        }
        let gap = self.frame.abs_diff(frame);
        let high_score = volley_core::tracker::bytetrack::HIGH_DETECTION_SCORE;
        self.velocity = if (1..=2).contains(&gap)
            && self.measured_score >= high_score
            && observation.score >= high_score
            && Self::continuation_box_cost(self.measured_bbox, observation.bbox).is_some()
        {
            let delta = if frame < self.frame {
                -(gap as f64)
            } else {
                gap as f64
            };
            Some([
                (box_center_x(observation.bbox) - box_center_x(self.measured_bbox)) / delta,
                (observation.bbox[3] - self.measured_bbox[3]) / delta,
            ])
        } else {
            None
        };
        self.bbox = bbox;
        self.measured_bbox = observation.bbox;
        self.measured_score = observation.score;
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
    let mut scores = observations
        .iter()
        .enumerate()
        .map(|(i, &o)| {
            let claimed_by_fresh = costs[i]
                .iter()
                .enumerate()
                .any(|(j, c)| c.is_some() && slots[j].frame.abs_diff(frame) <= 2);
            slots
                .iter()
                .enumerate()
                .map(|(j, slot)| {
                    let occupied_fragment = slot.frame.abs_diff(frame) > 2
                        && matched.iter().any(|&(other, _)| {
                            let owner = observations[other];
                            let [ow, oh] = box_size(owner.bbox);
                            let [w, h] = box_size(o.bbox);
                            owner.score >= o.score
                                && ow * oh > w * h
                                && roster_fragment(owner.bbox, o.bbox)
                                && volley_core::bbox_iou(slot.measured_bbox, o.bbox) < 0.5
                        });
                    if result[i].is_some()
                        || reserved[j]
                        || occupied_fragment
                        || (claimed_by_fresh && slot.frame.abs_diff(frame) > 2)
                    {
                        None
                    } else {
                        slot.score(o, frame).ok()
                    }
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let mut ambiguous = BTreeSet::new();
    if let Some(config) = slots.first().map(|slot| slot.config) {
        for (index, row) in scores.iter().enumerate() {
            let mut available = row.iter().flatten().copied().collect::<Vec<_>>();
            available.sort_by(|a, b| b.total_cmp(a));
            if available.len() > 1
                && available[0] - available[1] < config.ambiguity_margin
                && !observations.iter().enumerate().any(|(i, other)| {
                    i != index
                        && result[i].is_none()
                        && !roster_fragment(observations[index].bbox, other.bbox)
                        && scores[i]
                            .iter()
                            .zip(row)
                            .any(|(a, b)| a.is_some() && b.is_some())
                })
            {
                ambiguous.insert(index);
            }
        }
        for &index in &ambiguous {
            scores[index].fill(None);
        }
    }
    let assignments = volley_core::tracker::assign_track_scores(&scores);
    if let Some(config) = slots.first().map(|slot| slot.config) {
        for (i, &first) in assignments.iter().enumerate() {
            let Some(first) = first else { continue };
            for (j, &second) in assignments.iter().enumerate().skip(i + 1) {
                let Some(second) = second else { continue };
                if let [Some(a), Some(b), Some(swapped_a), Some(swapped_b)] = [
                    scores[i][first],
                    scores[j][second],
                    scores[i][second],
                    scores[j][first],
                ] {
                    if (a + b) - (swapped_a + swapped_b) < config.ambiguity_margin {
                        ambiguous.extend([i, j]);
                    }
                }
            }
        }
    }
    for (index, slot) in assignments.into_iter().enumerate() {
        if let Some(slot) = slot.filter(|_| !ambiguous.contains(&index)) {
            result[index] = Some(slots[slot].id);
            matched.push((index, slot));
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
                    "last_observation_key": slot.source_id,
                    "last_matched_offset": slot.frame,
                    "gap_frames": slot.frame.abs_diff(frame),
                    "max_gap_frames": slot.max_gap_frames,
                    "last_measured_bbox_xyxy_norm": slot.measured_bbox,
                    "reason": reason,
                    "association_rejection": association.err(),
                    "association_score": association.ok(),
                    "continuation_cost": continuation,
                    "occupied_by_observation_key": occupied.map(|&(i, _)| observations[i].id)
                })
            })
            .collect::<Vec<_>>();
        diagnostics.push(json!({
            "stage": "rally_roster",
            "reason": if ambiguous.contains(&index) {"ambiguous_roster_assignment"} else {"no_roster_assignment"},
            "observation_index": index,
            "observation_key": observation.id,
            "score": observation.score,
            "bbox_xyxy_norm": observation.bbox,
            "candidates": candidates
        }));
    }
    for (index, slot) in matched {
        slots[slot].update(observations[index], frame);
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
    let margin = slots
        .first()
        .map(|slot| slot.config)
        .map_or(0.11, |c| c.ambiguity_margin);
    let unique_best = |values: &[Option<f64>]| {
        let mut ranked = values
            .iter()
            .enumerate()
            .filter_map(|(i, score)| score.map(|score| (i, score)))
            .collect::<Vec<_>>();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        let &(index, score) = ranked.first()?;
        if ranked.get(1).is_some_and(|other| score - other.1 < margin) {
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
            "observation_key":short[index].id,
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
                    "last_observation_key":slot.source_id,
                    "gap_frames":slot.frame.abs_diff(frame),
                    "max_gap_frames":slot.max_gap_frames,
                    "last_matched_offset":slot.frame,
                    "last_measured_bbox_xyxy_norm":slot.measured_bbox,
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

#[derive(Default)]
struct DirectFrame {
    strong: Vec<RosterObservation>,
    weak: Vec<RosterObservation>,
    candidates: Vec<Candidate>,
    diagnostics: Vec<Value>,
}

fn direct_frame(row: &Value, frame: u64, config: TrackingOptions) -> Result<DirectFrame, String> {
    let mut candidates: Vec<Candidate> =
        serde_json::from_value(row["raw_player_candidates"].clone())
            .map_err(|e| format!("Invalid rally detector observations: {e}"))?;
    if candidates.len() > 128 {
        return Err("Rally detector observation limit exceeded".into());
    }
    for c in &candidates {
        c.validate(frame - frame % 9, "players")?;
        if c.frame_index != frame || c.class_name != "player" {
            return Err("Invalid rally detector frame/class".into());
        }
    }
    candidates.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.query_index.cmp(&b.query_index))
    });
    let mut result = DirectFrame::default();
    for mut c in candidates {
        c.head_point_norm = None;
        let reason = if c.score < volley_core::tracker::bytetrack::LOW_DETECTION_SCORE {
            Some("detector_score_below_floor")
        } else if result.candidates.iter().any(|other| {
            volley_core::bbox_iou(other.bbox_xyxy_norm, c.bbox_xyxy_norm) >= config.nms_iou
        }) {
            Some("duplicate_detector_box")
        } else {
            None
        };
        if let Some(reason) = reason {
            result
                .diagnostics
                .push(json!({"stage":"rally_roster","reason":reason,
                "query_index":c.query_index,"score":c.score,"bbox_xyxy_norm":c.bbox_xyxy_norm}));
            continue;
        }
        let observation = RosterObservation {
            id: frame * 128 + result.candidates.len() as u64 + 1,
            bbox: c.bbox_xyxy_norm,
            score: c.score,
        };
        if c.score
            >= config
                .min_player_score
                .max(volley_core::tracker::bytetrack::HIGH_DETECTION_SCORE)
        {
            result.strong.push(observation);
        } else {
            result.weak.push(observation);
        }
        result.candidates.push(c);
    }
    Ok(result)
}

fn direct_seed_indices(
    row: &DirectFrame,
    court: Option<&CourtFilter<'_>>,
    frame: u64,
    ball: &Value,
) -> Vec<usize> {
    let mut indices = Vec::new();
    for (index, observation) in row.strong.iter().enumerate() {
        let bbox = observation.bbox;
        let eligible = court.is_none_or(|filter| {
            filter
                .court
                .to_court([box_center_x(bbox), bbox[3]])
                .is_some_and(|[x, y]| {
                    inside_court_lines([x, y])
                        || (x.abs() >= COURT_LENGTH_M / 2.0 - SERVE_ZONE_MARGIN_M
                            && x.abs() <= COURT_LENGTH_M / 2.0 + ON_COURT_LENGTH_MARGIN_M
                            && y.abs() <= COURT_WIDTH_M / 2.0 + LINE_MARGIN_M
                            && filter.serve_score(frame, bbox, ball).is_some())
                })
        });
        if eligible
            && indices.iter().all(|&i: &usize| {
                !compatible_boxes(row.strong[i].bbox, bbox)
                    && !roster_fragment(row.strong[i].bbox, bbox)
            })
        {
            indices.push(index);
        }
    }
    indices
}

type DirectPlan = Vec<Vec<Option<u64>>>;
type DirectPlanResult = (DirectPlan, Vec<Vec<Value>>, Option<usize>);

fn box_union(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

fn box_coverage(part: [f64; 4], full: [f64; 4]) -> f64 {
    let [w, h] = box_size(part);
    let x = (part[2].min(full[2]) - part[0].max(full[0])).max(0.0);
    let y = (part[3].min(full[3]) - part[1].max(full[1])).max(0.0);
    x * y / (w * h).max(f64::EPSILON)
}

fn fragment_union(a: [f64; 4], b: [f64; 4]) -> Option<[f64; 4]> {
    let [aw, ah] = box_size(a);
    let [bw, bh] = box_size(b);
    let union = box_union(a, b);
    let [uw, uh] = box_size(union);
    let horizontal = (a[2].min(b[2]) - a[0].max(b[0])).max(0.0);
    let gap = (a[1].max(b[1]) - a[3].min(b[3])).max(0.0);
    let contained = (aw * ah).min(bw * bh) <= 0.75 * (aw * ah).max(bw * bh)
        && box_coverage(a, b).max(box_coverage(b, a)) >= 0.70;
    let vertical = ah.max(bh) <= 0.78 * uh
        && horizontal >= 0.65 * aw.min(bw)
        && gap <= 0.20 * uh
        && uw <= 1.4 * aw.max(bw);
    let edge = a[3].min(b[3]) >= 0.975 || a[1].max(b[1]) <= 0.025;
    let vertical_overlap = (a[3].min(b[3]) - a[1].max(b[1])).max(0.0);
    let horizontal_gap = (a[0].max(b[0]) - a[2].min(b[2])).max(0.0);
    let side_parts = edge
        && aw.max(bw) <= 0.82 * uw
        && vertical_overlap >= 0.80 * ah.min(bh)
        && ah.min(bh) >= 0.65 * ah.max(bh)
        && horizontal_gap <= 0.08 * uw;
    (aw.min(bw) >= 0.003
        && ah.min(bh) >= 0.008
        && ((box_center_x(a) - box_center_x(b)).abs() <= 0.40 * aw.max(bw)
            && (contained || vertical)
            || side_parts))
        .then_some(union)
}

fn supported_fragment(
    frames: &[DirectFrame],
    at: usize,
    a: [f64; 4],
    b: [f64; 4],
    limit: usize,
) -> Option<[f64; 4]> {
    let combined = fragment_union(a, b)?;
    let [w, h] = box_size(combined);
    let supported = |index: usize| {
        let mut matches = frames[index].strong.iter().filter(|o| {
            let full = o.bbox;
            let [fw, fh] = box_size(full);
            fh >= 0.70 * h
                && fh <= 1.65 * h
                && fw >= 0.65 * w
                && fw <= 1.65 * w
                && (box_center_x(full) - box_center_x(combined)).abs() <= 0.40 * w.max(fw)
                && volley_core::bbox_iou(full, combined) >= 0.42
                && box_coverage(a, full) >= 0.35
                && box_coverage(b, full) >= 0.35
        });
        let Some(full) = matches.next() else {
            return false;
        };
        matches.next().is_none()
            && !frames[index].strong.iter().any(|o| {
                o.id != full.id
                    && box_coverage(o.bbox, full.bbox) < 0.60
                    && (volley_core::bbox_iou(o.bbox, a) >= 0.50
                        || volley_core::bbox_iou(o.bbox, b) >= 0.50)
            })
    };
    let before = (at.saturating_sub(limit)..at)
        .rev()
        .filter(|&i| supported(i))
        .take(3)
        .count();
    let after = (at + 1..frames.len().min(at + limit + 1))
        .filter(|&i| supported(i))
        .take(3)
        .count();
    let nested = box_coverage(a, b).max(box_coverage(b, a)) >= 0.85;
    let edge = a[3].min(b[3]) >= 0.975 || a[1].max(b[1]) <= 0.025;
    let bridge = frames[at].candidates.iter().any(|candidate| {
        let bbox = candidate.bbox_xyxy_norm;
        bbox != a
            && bbox != b
            && volley_core::bbox_iou(bbox, combined) >= 0.70
            && box_coverage(a, bbox) >= 0.85
            && box_coverage(b, bbox) >= 0.85
    });
    (before >= 2 && after >= 2 || (nested || edge && bridge) && (before >= 3 || after >= 3))
        .then_some(combined)
}

fn independent_roster_observation(row: &DirectFrame, index: usize) -> bool {
    let candidate = row.strong[index];
    !row.strong.iter().enumerate().any(|(i, other)| {
        i != index
            && candidate.score < 0.65 * other.score
            && (box_coverage(candidate.bbox, other.bbox) >= 0.30
                || box_coverage(other.bbox, candidate.bbox) >= 0.70)
    })
}

type GroupedRoster = (Vec<DirectFrame>, Vec<Vec<usize>>, Vec<Vec<usize>>);

fn overlapping_players(frames: &[DirectFrame], at: usize) -> BTreeSet<usize> {
    let mut separate = BTreeSet::new();
    let row = &frames[at].strong;
    for (i, a) in row.iter().enumerate() {
        for (j, b) in row.iter().enumerate().skip(i + 1) {
            let (left, right) = (a.bbox, b.bbox);
            let [aw, ah] = box_size(left);
            let [bw, bh] = box_size(right);
            if a.score.max(b.score) >= 0.65
                && a.score.min(b.score) >= 0.35
                && left[2].min(right[2]) > left[0].max(right[0])
                && left[3].min(right[3]) > left[1].max(right[1])
                && (left[3] - right[3]).abs() > 0.22 * ah.max(bh)
                && (at.saturating_sub(3)..frames.len().min(at + 4))
                    .filter(|&frame| {
                        frame != at
                            && frames[frame].strong.iter().any(|o| {
                                o.score >= 0.6
                                    && [left, right]
                                        .iter()
                                        .any(|&bbox| volley_core::bbox_iou(o.bbox, bbox) >= 0.72)
                            })
                    })
                    .nth(1)
                    .is_some()
            {
                separate.extend([i, j]);
                continue;
            }
            if a.score.min(b.score) < 0.50
                || left[2].min(right[2]) - left[0].max(right[0]) < 0.40 * aw.min(bw)
                || left[3].min(right[3]) - left[1].max(right[1]) < 0.40 * ah.min(bh)
                || box_coverage(left, right).max(box_coverage(right, left)) >= 0.85
            {
                continue;
            }
            let supported = (at.saturating_sub(3)..frames.len().min(at + 4))
                .filter(|&frame| {
                    if frame == at {
                        return false;
                    }
                    let closest = |bbox| {
                        frames[frame].strong.iter()
                            .filter(|o| o.score >= 0.50)
                            .map(|o| (o.id, volley_core::bbox_iou(o.bbox, bbox)))
                            .filter(|&(_, iou)| iou >= 0.60)
                            .max_by(|a, b| a.1.total_cmp(&b.1))
                    };
                    matches!((closest(left), closest(right)), (Some((a, _)), Some((b, _))) if a != b)
                })
                .nth(1)
                .is_some();
            if supported {
                separate.extend([i, j]);
            }
        }
    }
    separate
}

fn group_rally_fragments(
    frames: &[DirectFrame],
    eligible: &[Vec<usize>],
    config: TrackingOptions,
    cancel: Option<&AtomicBool>,
) -> Result<GroupedRoster, String> {
    let limit = (config.max_gap_frames as usize).min(30);
    let mut grouped = Vec::with_capacity(frames.len());
    let mut mapping = Vec::with_capacity(frames.len());
    let mut grouped_eligible = Vec::with_capacity(frames.len());
    for (at, row) in frames.iter().enumerate() {
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err("cancelled".into());
        }
        let observations = row.strong.iter().chain(&row.weak).collect::<Vec<_>>();
        let separate = overlapping_players(frames, at);
        let mut partners = vec![Vec::<(usize, [f64; 4])>::new(); observations.len()];
        for (i, a) in observations.iter().enumerate() {
            for (j, b) in observations.iter().enumerate().skip(i + 1) {
                if i >= row.strong.len() {
                    break;
                }
                if separate.contains(&i) || separate.contains(&j) {
                    continue;
                }
                if let Some(full) = supported_fragment(frames, at, a.bbox, b.bbox, limit) {
                    partners[i].push((j, full));
                    partners[j].push((i, full));
                }
            }
        }
        let mut output = DirectFrame {
            diagnostics: row.diagnostics.clone(),
            ..Default::default()
        };
        let mut owners = vec![usize::MAX; observations.len()];
        let mut seeds = BTreeSet::new();
        for (i, &observation) in observations.iter().enumerate() {
            if owners[i] != usize::MAX {
                continue;
            }
            let index = output.candidates.len();
            owners[i] = index;
            let mut merged = *observation;
            if !partners[i].is_empty() {
                let mut component = BTreeSet::from([i]);
                let mut pending = vec![i];
                let mut best = observation.bbox;
                while let Some(member) = pending.pop() {
                    for &(other, full) in &partners[member] {
                        if owners[other] == usize::MAX && component.insert(other) {
                            pending.push(other);
                        }
                        let [w, h] = box_size(full);
                        let [bw, bh] = box_size(best);
                        if w * h > bw * bh {
                            best = full;
                        }
                    }
                }
                let union = component.iter().fold(observation.bbox, |bbox, &member| {
                    box_union(bbox, observations[member].bbox)
                });
                if volley_core::bbox_iou(best, union) >= 0.85 {
                    for member in component {
                        owners[member] = index;
                        if eligible[at].contains(&member) {
                            seeds.insert(index);
                        }
                    }
                    merged.bbox = union;
                }
            }
            let mut candidate = row.candidates[i].clone();
            candidate.bbox_xyxy_norm = merged.bbox;
            output.candidates.push(candidate);
            if i < row.strong.len() {
                if eligible[at].contains(&i) {
                    seeds.insert(index);
                }
                output.strong.push(merged);
            } else {
                output.weak.push(merged);
            }
        }
        grouped.push(output);
        mapping.push(owners);
        grouped_eligible.push(
            seeds
                .into_iter()
                .filter(|&i| independent_roster_observation(&grouped[at], i))
                .collect(),
        );
    }
    Ok((grouped, mapping, grouped_eligible))
}

fn direct_roster_plan(
    frames: &[DirectFrame],
    eligible: &[Vec<usize>],
    interval: (usize, usize),
    config: TrackingOptions,
    calibrated: bool,
    next_id: &mut u64,
    cancel: Option<&AtomicBool>,
) -> Result<DirectPlanResult, String> {
    let (grouped, mapping, seeds) = group_rally_fragments(frames, eligible, config, cancel)?;
    let (owners, mut diagnostics, seed) = plan_grouped_roster(
        &grouped, &seeds, interval, config, calibrated, next_id, cancel,
    )?;
    let plan = owners
        .into_iter()
        .zip(&mapping)
        .map(|(row, indices)| indices.iter().map(|&i| row[i]).collect::<Vec<_>>())
        .collect();
    for (records, indices) in diagnostics.iter_mut().zip(&mapping) {
        for record in records {
            if let Some(i) = record["observation_index"].as_u64() {
                if let Some(original) = indices.iter().position(|&index| index == i as usize) {
                    record["observation_index"] = json!(original);
                }
            }
        }
    }
    Ok((plan, diagnostics, seed))
}

fn has_roster_support(
    frames: &[DirectFrame],
    at: usize,
    observation: RosterObservation,
    config: TrackingOptions,
) -> bool {
    let required = config.min_track_observations.min(3) as usize;
    let radius = (config.max_gap_frames as usize).min(6);
    (at.saturating_sub(radius)..frames.len().min(at + radius + 1))
        .filter(|&frame| {
            frame == at
                || frames[frame].strong.iter().any(|other| {
                    RosterSlot::continuation_box_cost(observation.bbox, other.bbox).is_some()
                        || volley_core::bbox_iou(observation.bbox, other.bbox) >= 0.45
                })
        })
        .take(required)
        .count()
        >= required
}

type RosterMeasurements = BTreeMap<usize, RosterObservation>;

fn same_frame_edge(a: [f64; 4], b: [f64; 4]) -> bool {
    for (edge, limit, axis) in [(0, 0.005, 1), (2, 0.995, 1), (1, 0.005, 0), (3, 0.995, 0)] {
        let touches = |bbox: [f64; 4]| {
            if edge < 2 {
                bbox[edge] <= limit
            } else {
                bbox[edge] >= limit
            }
        };
        let end = axis + 2;
        let size = (a[end] - a[axis]).max(b[end] - b[axis]);
        let overlap = a[end].min(b[end]) - a[axis].max(b[axis]);
        if touches(a)
            && touches(b)
            && overlap >= 0.3 * (a[end] - a[axis]).min(b[end] - b[axis])
            && (a[axis] + a[end] - b[axis] - b[end]).abs() <= 1.2 * size
        {
            return true;
        }
    }
    false
}

fn observed_fragment_boundary(
    before: &RosterMeasurements,
    after: &RosterMeasurements,
    left: usize,
    right: usize,
    config: TrackingOptions,
) -> Option<f64> {
    let gap = right.checked_sub(left)?;
    if gap > config.max_gap_frames as usize {
        return None;
    }
    let previous = before.range(left.saturating_sub(8)..=left).rev().take(6);
    let subsequent = after
        .range(right..=right.saturating_add(8))
        .take(6)
        .collect::<Vec<_>>();
    let mut scores = Vec::new();
    let mut right_support = BTreeSet::new();
    for (&a_frame, &a) in previous {
        let mut best: Option<(usize, f64)> = None;
        for &(&b_frame, &b) in &subsequent {
            let distance = (b_frame - a_frame).min(24);
            let minimum = 0.25 + 0.30 * (gap.saturating_sub(12) as f64 / 24.0).min(1.0);
            let score = if same_frame_edge(a.bbox, b.bbox) {
                Some(0.55)
            } else {
                let first = RosterSlot::new(a, a_frame, 0, config);
                let second = RosterSlot::new(b, b_frame, 0, config);
                first
                    .score_box(a.bbox, b, distance)
                    .ok()
                    .zip(second.score_box(b.bbox, a, distance).ok())
                    .map(|(forward, backward)| forward.min(backward))
                    .filter(|&score| score >= minimum)
            };
            if let Some(score) = score {
                if best.is_none_or(|(_, old)| score > old) {
                    best = Some((b_frame, score));
                }
                right_support.insert(b_frame);
            }
        }
        if let Some((_, score)) = best {
            scores.push(score);
        }
    }
    if scores.len() < 2 || right_support.len() < 2 {
        return None;
    }
    Some(scores.iter().sum::<f64>() / scores.len() as f64)
}

fn shares_clipped_edge(a: [f64; 4], b: [f64; 4]) -> bool {
    [0, 1, 2, 3].into_iter().any(|edge| {
        if edge < 2 {
            a[edge] <= 0.005 && b[edge] <= 0.005
        } else {
            a[edge] >= 0.995 && b[edge] >= 0.995
        }
    })
}

fn observed_edge_split_link(
    a: &RosterMeasurements,
    b: &RosterMeasurements,
    config: TrackingOptions,
) -> Option<f64> {
    let (&a_start, _) = a.first_key_value()?;
    let (&b_start, _) = b.first_key_value()?;
    let (early, late) = if a_start < b_start { (a, b) } else { (b, a) };
    let (&start, _) = late.first_key_value()?;
    let (&end, _) = early.last_key_value()?;
    if early.first_key_value()?.0 >= &start
        || late.last_key_value()?.0 <= &end
        || end.checked_sub(start)? >= 3
    {
        return None;
    }
    let splits = early
        .range(start..=end)
        .filter_map(|(&frame, part)| late.get(&frame).map(|other| (part.bbox, other.bbox)))
        .collect::<Vec<_>>();
    if splits.is_empty()
        || !splits
            .iter()
            .all(|&(left, right)| shares_clipped_edge(left, right))
        || splits
            .iter()
            .all(|&(left, right)| compatible_boxes(left, right) || roster_fragment(left, right))
    {
        return None;
    }
    let radius = (config.max_gap_frames as usize).min(24);
    let previous = early
        .range(start.saturating_sub(radius)..start)
        .map(|(_, sample)| sample)
        .collect::<Vec<_>>();
    let subsequent = late
        .range(end.saturating_add(1)..=end.saturating_add(radius))
        .map(|(_, sample)| sample)
        .collect::<Vec<_>>();
    if previous.len() < 2 || subsequent.len() < 2 {
        return None;
    }
    let supported = |full: &RosterObservation| {
        let bbox = full.bbox;
        let [w, h] = box_size(bbox);
        full.score >= volley_core::tracker::bytetrack::HIGH_DETECTION_SCORE
            && splits.iter().all(|&(left, right)| {
                let union = box_union(left, right);
                let [uw, uh] = box_size(union);
                shares_clipped_edge(union, bbox)
                    && w * h <= 5.0 * uw * uh
                    && box_coverage(left, bbox) >= 0.85
                    && box_coverage(right, bbox) >= 0.85
                    && [left, right].into_iter().all(|part| {
                        let [pw, ph] = box_size(part);
                        pw * ph <= 0.5 * w * h
                    })
            })
    };
    let witnessed = |full_side: &[&RosterObservation], partial_side: &[&RosterObservation]| {
        full_side
            .iter()
            .filter(|full| {
                supported(full)
                    && partial_side
                        .iter()
                        .filter(|part| {
                            shares_clipped_edge(part.bbox, full.bbox)
                                && box_coverage(part.bbox, full.bbox) >= 0.85
                        })
                        .take(2)
                        .count()
                        == 2
            })
            .take(2)
            .count()
            == 2
    };
    (witnessed(&subsequent, &previous) || witnessed(&previous, &subsequent)).then_some(0.65)
}

fn roster_fragment_link(
    a: &RosterMeasurements,
    b: &RosterMeasurements,
    config: TrackingOptions,
) -> Option<f64> {
    if let Some(score) = observed_edge_split_link(a, b, config) {
        return Some(score);
    }
    let mut events = BTreeMap::new();
    for (&frame, sample) in a {
        events.insert(frame, 1u8);
        if let Some(other) = b.get(&frame) {
            if !compatible_boxes(sample.bbox, other.bbox)
                && !roster_fragment(sample.bbox, other.bbox)
            {
                return None;
            }
        }
    }
    for &frame in b.keys() {
        *events.entry(frame).or_default() |= 2;
    }
    let mut previous = None;
    let mut scores = Vec::new();
    for (frame, owner) in events {
        if owner == 3 {
            continue;
        }
        if let Some((left, old)) = previous {
            if old != owner {
                let (before, after) = if old == 1 { (a, b) } else { (b, a) };
                scores.push(observed_fragment_boundary(
                    before, after, left, frame, config,
                )?);
            }
        }
        previous = Some((frame, owner));
    }
    if scores.is_empty() {
        return None;
    }
    scores.into_iter().reduce(f64::min)
}

fn remap_roster_ids(
    plan: &mut [Vec<Option<u64>>],
    diagnostics: &mut [Vec<Value>],
    canonical: impl Fn(u64) -> Option<u64>,
) {
    for owner in plan.iter_mut().flatten() {
        *owner = owner.and_then(&canonical);
    }
    for record in diagnostics.iter_mut().flatten() {
        let update = |entry: &mut Value| {
            if let Some(id) = entry["candidate_track_id"].as_u64() {
                entry["candidate_track_id"] = json!(canonical(id));
            }
        };
        update(record);
        if let Some(candidates) = record["candidates"].as_array_mut() {
            candidates.iter_mut().for_each(update);
        }
    }
}

fn recover_roster_pair(
    frames: &[DirectFrame],
    plan: &[Vec<Option<u64>>],
    at: usize,
    ids: [u64; 2],
    config: TrackingOptions,
) -> Option<Vec<(usize, usize)>> {
    let [missing, continuous] = ids;
    let tracked = |frame: usize, id| {
        let i = plan[frame].iter().position(|&owner| owner == Some(id))?;
        Some(frames[frame].strong.get(i)?.bbox)
    };
    let matching = |frame: usize, bbox| {
        let row = &frames[frame].strong;
        let (i, overlap) = row
            .iter()
            .enumerate()
            .map(|(i, o)| (i, volley_core::bbox_iou(o.bbox, bbox)))
            .max_by(|a, b| a.1.total_cmp(&b.1))?;
        if overlap < 0.60
            || row.iter().enumerate().any(|(j, other)| {
                j != i
                    && volley_core::bbox_iou(other.bbox, bbox) >= overlap - config.ambiguity_margin
            })
        {
            return None;
        }
        Some(i)
    };
    let a = tracked(at, continuous)?;
    let b = tracked(at, missing)?;
    if volley_core::bbox_iou(a, b) < 0.20 {
        return None;
    }
    let mut returning_box = tracked(at + 1, continuous)?;
    let mut other_box = tracked(at + 1, missing)?;
    let aligned = |x, y| {
        let first = volley_core::bbox_iou(a, x);
        let second = volley_core::bbox_iou(b, y);
        let swapped = volley_core::bbox_iou(a, y) + volley_core::bbox_iou(b, x);
        first.min(second) >= 0.40 && first + second > swapped + config.ambiguity_margin
    };
    if !aligned(returning_box, other_box) {
        return None;
    }
    let mut gap = Vec::new();
    for frame in (at.saturating_sub(config.max_gap_frames.min(30) as usize)..at).rev() {
        let i = matching(frame, returning_box)?;
        let j = matching(frame, other_box)?;
        if i == j || plan[frame][j] != Some(continuous) {
            return None;
        }
        returning_box = frames[frame].strong[i].bbox;
        other_box = frames[frame].strong[j].bbox;
        if frame + 1 == at && !aligned(returning_box, other_box) {
            return None;
        }
        if plan[frame][i] == Some(missing) {
            return (!gap.is_empty()).then_some(gap);
        }
        if plan[frame][i].is_some() || plan[frame].contains(&Some(missing)) {
            return None;
        }
        gap.push((frame, i));
    }
    None
}

fn reconcile_roster_swaps(
    frames: &[DirectFrame],
    plan: &mut [Vec<Option<u64>>],
    diagnostics: &mut [Vec<Value>],
    config: TrackingOptions,
) {
    let mut repair = None;
    for at in 2..frames.len().saturating_sub(1) {
        if !plan[at - 1][..frames[at - 1].strong.len()].contains(&None) {
            continue;
        }
        let current = &plan[at][..frames[at].strong.len()];
        for &missing in current.iter().flatten() {
            if plan[at - 1].contains(&Some(missing)) {
                continue;
            }
            for &continuous in current.iter().flatten().filter(|&&id| id != missing) {
                let Some(gap) =
                    recover_roster_pair(frames, plan, at, [missing, continuous], config)
                else {
                    continue;
                };
                if repair.is_some() {
                    return;
                }
                repair = Some((at, missing, continuous, gap));
            }
        }
    }
    let Some((at, missing, continuous, gap)) = repair else {
        return;
    };
    for (frame, i) in gap {
        plan[frame][i] = Some(missing);
        diagnostics[frame].retain(|d| d["observation_index"].as_u64() != Some(i as u64));
    }
    remap_roster_ids(&mut plan[at..], &mut diagnostics[at..], |id| {
        Some(if id == missing {
            continuous
        } else if id == continuous {
            missing
        } else {
            id
        })
    });
}

fn reconcile_roster_fragments(
    frames: &[DirectFrame],
    plan: &mut DirectPlan,
    diagnostics: &mut [Vec<Value>],
    config: TrackingOptions,
    first_id: u64,
    next_id: &mut u64,
    cancel: Option<&AtomicBool>,
) -> Result<(), String> {
    let mut aliases = BTreeMap::<u64, u64>::new();
    loop {
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err("cancelled".into());
        }
        let mut tracks = BTreeMap::<u64, RosterMeasurements>::new();
        for (frame, (row, owners)) in frames.iter().zip(plan.iter()).enumerate() {
            for (candidate, owner) in row.candidates.iter().zip(owners) {
                let Some(id) = owner else { continue };
                tracks
                    .entry(*id)
                    .or_default()
                    .entry(frame)
                    .and_modify(|sample| {
                        sample.bbox = box_union(sample.bbox, candidate.bbox_xyxy_norm);
                        sample.score = sample.score.max(candidate.score);
                    })
                    .or_insert(RosterObservation {
                        id: *id,
                        bbox: candidate.bbox_xyxy_norm,
                        score: candidate.score,
                    });
            }
        }
        let mut links = Vec::new();
        for (&a, left) in &tracks {
            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                return Err("cancelled".into());
            }
            for (&b, right) in
                tracks.range((std::ops::Bound::Excluded(a), std::ops::Bound::Unbounded))
            {
                if let Some(score) = roster_fragment_link(left, right, config) {
                    links.push((a, b, score));
                }
            }
        }
        links.sort_by(|a, b| b.2.total_cmp(&a.2));
        let best = links
            .iter()
            .find(|&&(a, b, score)| {
                !links.iter().any(|&(c, d, other)| {
                    (a, b) != (c, d)
                        && (a == c || a == d || b == c || b == d)
                        && other >= score - config.ambiguity_margin
                })
            })
            .copied();
        let Some((a, b, _)) = best else { break };
        for row in plan.iter_mut() {
            for owner in row {
                if *owner == Some(b) {
                    *owner = Some(a);
                }
            }
        }
        aliases.insert(b, a);
    }
    if aliases.is_empty() {
        return Ok(());
    }
    let ids = plan
        .iter()
        .flatten()
        .flatten()
        .copied()
        .collect::<BTreeSet<_>>();
    let remap = ids
        .into_iter()
        .enumerate()
        .map(|(i, id)| (id, first_id + i as u64))
        .collect::<BTreeMap<_, _>>();
    let canonical = |mut id| {
        while let Some(&next) = aliases.get(&id) {
            id = next;
        }
        remap.get(&id).copied()
    };
    remap_roster_ids(plan, diagnostics, canonical);
    *next_id = first_id + remap.len() as u64;
    Ok(())
}

fn plan_grouped_roster(
    frames: &[DirectFrame],
    eligible: &[Vec<usize>],
    interval: (usize, usize),
    config: TrackingOptions,
    calibrated: bool,
    next_id: &mut u64,
    cancel: Option<&AtomicBool>,
) -> Result<DirectPlanResult, String> {
    let first_id = *next_id;
    let (start, end) = interval;
    let counts = eligible[start..=end]
        .iter()
        .map(|r| r.len() as u8)
        .collect::<Vec<_>>();
    let baseline = volley_core::rally_reconstruction::stable_track_count(&counts) as usize;
    let mut frequencies = BTreeMap::<usize, usize>::new();
    for &count in &counts {
        *frequencies.entry(count as usize).or_default() += 1;
    }
    let target = if calibrated {
        frequencies
            .iter()
            .rev()
            .find_map(|(&n, &count)| {
                (n > baseline && count >= config.min_track_observations as usize).then_some(n)
            })
            .unwrap_or(baseline)
    } else {
        baseline
    };
    let mut plan = frames
        .iter()
        .map(|r| vec![None; r.candidates.len()])
        .collect::<Vec<_>>();
    let mut diagnostics = frames
        .iter()
        .map(|r| r.diagnostics.clone())
        .collect::<Vec<_>>();
    let mid = (start + end) / 2;
    let seed = (start..=end)
        .filter(|&i| target > 0 && eligible[i].len() == target)
        .max_by(|&a, &b| {
            let quality = |i: usize| {
                eligible[i]
                    .iter()
                    .map(|&j| frames[i].strong[j].score)
                    .sum::<f64>()
            };
            quality(a)
                .total_cmp(&quality(b))
                .then_with(|| b.abs_diff(mid).cmp(&a.abs_diff(mid)))
        });
    let Some(seed) = seed else {
        return Ok((plan, diagnostics, None));
    };
    let mut initial = Vec::new();
    for &i in &eligible[seed] {
        let id = *next_id;
        *next_id += 1;
        initial.push(RosterSlot::new(frames[seed].strong[i], seed, id, config));
        plan[seed][i] = Some(id);
    }

    for direction in [false, true] {
        let mut slots = initial.clone();
        let indices: Box<dyn Iterator<Item = usize>> = if direction {
            Box::new((0..seed).rev())
        } else {
            Box::new(seed + 1..frames.len())
        };
        for frame in indices {
            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                return Err("cancelled".into());
            }
            let row = &frames[frame];
            let mut rejected = Vec::new();
            let mut owners = assign_roster_frame_with_short(
                &row.strong,
                &row.weak,
                &mut slots,
                frame,
                &mut rejected,
            );
            for &i in &eligible[frame] {
                if owners[i].is_some() {
                    continue;
                }
                let observation = row.strong[i];
                let compatible = slots
                    .iter()
                    .any(|slot| slot.score(observation, frame).is_ok());
                let overlapping =
                    row.strong
                        .iter()
                        .chain(&row.weak)
                        .zip(&owners)
                        .any(|(other, owner)| {
                            owner.is_some()
                                && (compatible_boxes(observation.bbox, other.bbox)
                                    || roster_fragment(observation.bbox, other.bbox))
                        });
                if compatible
                    || overlapping
                    || !has_roster_support(frames, frame, observation, config)
                {
                    continue;
                }
                let mut missing = slots
                    .iter_mut()
                    .filter(|s| s.frame.abs_diff(frame) > s.max_gap_frames);
                if let Some(slot) = missing.next() {
                    if missing.next().is_none()
                        && observation.score >= 0.6
                        && volley_core::bbox_iou(slot.measured_bbox, observation.bbox) >= 0.5
                        && row
                            .strong
                            .iter()
                            .filter(|o| volley_core::bbox_iou(slot.measured_bbox, o.bbox) >= 0.5)
                            .count()
                            == 1
                    {
                        owners[i] = Some(slot.id);
                        slot.update(observation, frame);
                    }
                }
            }
            rejected.retain(|d| {
                d["observation_index"]
                    .as_u64()
                    .is_some_and(|i| owners[i as usize].is_none())
            });
            for mut record in rejected {
                record["seed_offset"] = json!(seed);
                record["direction"] = json!(if direction { "backward" } else { "forward" });
                if let Some(index) = record["observation_index"].as_u64() {
                    record["query_index"] = json!(row.candidates[index as usize].query_index);
                }
                diagnostics[frame].push(record);
            }
            plan[frame] = owners;
        }
    }
    for (i, owner) in plan[seed].iter().enumerate() {
        if owner.is_none() {
            let c = &frames[seed].candidates[i];
            diagnostics[seed].push(json!({"stage":"rally_roster","reason":"not_in_seed_roster",
                "query_index":c.query_index,"bbox_xyxy_norm":c.bbox_xyxy_norm,"score":c.score,
                "seed_offset":seed,"direction":"seed"}));
        }
    }
    reconcile_roster_swaps(frames, &mut plan, &mut diagnostics, config);
    reconcile_roster_fragments(
        frames,
        &mut plan,
        &mut diagnostics,
        config,
        first_id,
        next_id,
        cancel,
    )?;
    Ok((plan, diagnostics, Some(seed)))
}

fn outside_rally_diagnostics(
    row: &mut Value,
    frame: u64,
    config: TrackingOptions,
) -> Result<u64, String> {
    let prepared = direct_frame(row, frame, config)?;
    let count = (prepared.candidates.len() + prepared.diagnostics.len()) as u64;
    let mut diagnostics = prepared.diagnostics;
    for c in prepared.candidates {
        diagnostics.push(
            json!({"stage":"rally_roster","reason":"outside_rally_window",
            "query_index":c.query_index,"bbox_xyxy_norm":c.bbox_xyxy_norm,"score":c.score}),
        );
    }
    append_filtered_diagnostics(row, diagnostics);
    Ok(count)
}

pub(super) struct DirectRosterResult {
    pub sha: String,
    pub allocated: u64,
    pub detections: u64,
    pub unmatched: u64,
    pub rejected: u64,
    pub merged: u64,
    pub ambiguous: u64,
}

pub(super) fn direct_rally_rosters(
    paths: (&Path, &Path),
    expected_sha: &str,
    frames: u64,
    config: TrackingOptions,
    filter: Option<&CourtFilter<'_>>,
    scope: &PlayerFrameScope,
    cancel: Option<&AtomicBool>,
) -> Result<DirectRosterResult, String> {
    let (source, output) = paths;
    let windows = crate::rally_handoff::rally_windows(&scope.selected, &scope.rallies)?;
    let mut reader = BoundedReader::open(source)?;
    let mut compact = BoundedReader::open(source)?;
    let mut writer = BufWriter::new(
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(output)
            .map_err(|e| e.to_string())?,
    );
    let mut digest = Sha256::new();
    let mut result = DirectRosterResult {
        sha: String::new(),
        allocated: 0,
        detections: 0,
        unmatched: 0,
        rejected: 0,
        merged: 0,
        ambiguous: 0,
    };
    let mut next_id = 1;
    let mut current = 0;
    let read = |reader: &mut BoundedReader, frame: u64| -> Result<Value, String> {
        let row: Value =
            serde_json::from_slice(&reader.line()?.ok_or("Rally observations truncated")?)
                .map_err(|e| e.to_string())?;
        if row["frame_index"].as_u64() != Some(frame) {
            return Err("Rally observation frame order mismatch".into());
        }
        Ok(row)
    };
    let write =
        |row: &Value, writer: &mut BufWriter<fs::File>, hash: &mut Sha256| -> Result<(), String> {
            let mut bytes = serde_json::to_vec(row).map_err(|e| e.to_string())?;
            bytes.push(b'\n');
            if bytes.len() > MAX_ROW_BYTES {
                return Err("Direct roster frame exceeds row limit".into());
            }
            writer.write_all(&bytes).map_err(|e| e.to_string())?;
            hash.update(&bytes);
            Ok(())
        };
    for window in windows {
        while current < window.left {
            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                return Err("cancelled".into());
            }
            read(&mut compact, current)?;
            let mut row = read(&mut reader, current)?;
            let discarded = outside_rally_diagnostics(&mut row, current, config)?;
            result.rejected += discarded;
            write(&row, &mut writer, &mut digest)?;
            current += 1;
        }
        if window.right >= frames || window.right - window.left >= 1_000_000 {
            return Err("Rally window exceeds frame limit".into());
        }
        let mut observations = Vec::new();
        let mut eligible = Vec::new();
        let mut total = 0;
        for frame in window.left..=window.right {
            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                return Err("cancelled".into());
            }
            let row = read(&mut compact, frame)?;
            let prepared = direct_frame(&row, frame, config)?;
            total += prepared.candidates.len() + prepared.diagnostics.len();
            if total > 1_000_000 {
                return Err("Rally observation limit exceeded".into());
            }
            eligible.push(direct_seed_indices(
                &prepared,
                filter,
                frame,
                &row["selected_ball"],
            ));
            result.rejected += prepared.diagnostics.len() as u64;
            observations.push(prepared);
        }
        let (plan, diagnostics, seed) = direct_roster_plan(
            &observations,
            &eligible,
            (
                (window.start - window.left) as usize,
                (window.end - window.left) as usize,
            ),
            config,
            filter.is_some(),
            &mut next_id,
            cancel,
        )?;
        for (offset, (prepared, (owners, mut records))) in observations
            .into_iter()
            .zip(plan.into_iter().zip(diagnostics))
            .enumerate()
        {
            let mut row = read(&mut reader, window.left + offset as u64)?;
            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                return Err("cancelled".into());
            }
            let mut canonical = BTreeMap::<u64, Value>::new();
            let mut unmatched = 0;
            for (index, (c, owner)) in prepared.candidates.into_iter().zip(owners).enumerate() {
                let Some(id) = owner else {
                    unmatched += 1;
                    if !records.iter().any(|d| {
                        d["observation_index"].as_u64() == Some(index as u64)
                            || d["query_index"] == json!(c.query_index)
                    }) {
                        records.push(json!({"stage":"rally_roster","reason":"no_supported_roster_slot",
                            "query_index":c.query_index,"bbox_xyxy_norm":c.bbox_xyxy_norm,"score":c.score}));
                    }
                    continue;
                };
                let player = json!({"track_id":id,"detection":c,"measurement_source":"detector_bbox","is_verified_athlete":false});
                if let Some(previous) = canonical.get_mut(&id) {
                    result.merged += 1;
                    let a: [f64; 4] =
                        serde_json::from_value(previous["detection"]["bbox_xyxy_norm"].clone())
                            .map_err(|e| e.to_string())?;
                    let b = c.bbox_xyxy_norm;
                    previous["detection"]["bbox_xyxy_norm"] = json!([
                        a[0].min(b[0]),
                        a[1].min(b[1]),
                        a[2].max(b[2]),
                        a[3].max(b[3])
                    ]);
                    previous["pose_crop_origin"] = json!("combined_track_box");
                    records.push(json!({"stage":"rally_roster","reason":"merged_as_roster_fragment","candidate_track_id":id,
                        "query_index":c.query_index,"bbox_xyxy_norm":b,"score":c.score}));
                } else {
                    canonical.insert(id, player);
                }
            }
            result.ambiguous += records
                .iter()
                .filter(|r| {
                    r["reason"] == "ambiguous_roster_assignment"
                        || r["reason"] == "short_observation_ambiguous_assignment"
                })
                .count() as u64;
            result.detections += canonical.len() as u64;
            result.unmatched += unmatched;
            row["tracked_players"] = json!(canonical.into_values().collect::<Vec<_>>());
            row["rally_roster_window"] = json!(window.left);
            row["player_association"] = json!("direct_rally_roster_v1");
            if let Some(seed) = seed {
                row["rally_roster_seed_frame"] = json!(window.left + seed as u64);
            }
            row["unassigned_rally_boxes"] = json!(unmatched);
            row["ambiguous_detections"] = json!(records
                .iter()
                .filter(|r| r["reason"] == "ambiguous_roster_assignment")
                .count());
            append_filtered_diagnostics(&mut row, records);
            if row["frame_index"].as_u64() != Some(window.left + offset as u64) {
                return Err("Rally plan frame mismatch".into());
            }
            write(&row, &mut writer, &mut digest)?;
        }
        current = window.right + 1;
    }
    while current < frames {
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err("cancelled".into());
        }
        read(&mut compact, current)?;
        let mut row = read(&mut reader, current)?;
        let discarded = outside_rally_diagnostics(&mut row, current, config)?;
        result.rejected += discarded;
        write(&row, &mut writer, &mut digest)?;
        current += 1;
    }
    if reader.line()?.is_some()
        || compact.line()?.is_some()
        || reader.finish() != expected_sha
        || compact.finish() != expected_sha
    {
        return Err("Rally raw observations SHA mismatch".into());
    }
    writer.flush().map_err(|e| e.to_string())?;
    writer.get_ref().sync_all().map_err(|e| e.to_string())?;
    result.sha = format!("{:x}", digest.finalize());
    result.allocated = next_id - 1;
    Ok(result)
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

    fn fixture_slot(
        observation: RosterObservation,
        frame: usize,
        max_gap_frames: u64,
    ) -> RosterSlot {
        RosterSlot::new(
            observation,
            frame,
            observation.id,
            TrackingOptions {
                max_gap_frames,
                ..TrackingOptions::default()
            },
        )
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
            fixture_slot(a, 0, DEFAULT_PLAYER_MAX_GAP_FRAMES),
            fixture_slot(b, 0, DEFAULT_PLAYER_MAX_GAP_FRAMES),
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
        let mut slots = [fixture_slot(a, 0, DEFAULT_PLAYER_MAX_GAP_FRAMES)];
        let mut diagnostics = Vec::new();
        assert_eq!(
            assign_roster_frame_with_short(&[a], &[short], &mut slots, 1, &mut diagnostics),
            vec![Some(1), None]
        );
        assert_eq!(
            diagnostics[0]["reason"],
            "short_observation_overlaps_assigned_box"
        );
        let mut slots = [fixture_slot(a, 0, DEFAULT_PLAYER_MAX_GAP_FRAMES)];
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
        let source = root.join("raw.jsonl");
        let path = root.join("tracks.jsonl");
        let mut bytes = Vec::new();
        for frame in 0..280_u64 {
            let mut players = vec![candidate(frame, [0.15, 0.3, 0.21, 0.4], None)];
            if frame < 20 || frame == 85 || frame >= 148 {
                let x = if frame == 85 { 0.64 } else { 0.62 };
                let mut observed = candidate(frame, [x, 0.3, x + 0.05, 0.4], None);
                observed["query_index"] = json!(1);
                players.push(observed);
            }
            if frame == 85 {
                let mut noise = candidate(frame, [0.85, 0.65, 0.9, 0.75], None);
                noise["query_index"] = json!(2);
                players.push(noise);
            }
            serde_json::to_writer(
                &mut bytes,
                &json!({"frame_index":frame,"raw_player_candidates":players,"tracked_players":[]}),
            )
            .unwrap();
            bytes.push(b'\n');
        }
        fs::write(&source, &bytes).unwrap();
        let scope = rally_scope(vec![(0, 279)]);
        let roster = direct_rally_rosters(
            (&source, &path),
            &format!("{:x}", Sha256::digest(&bytes)),
            280,
            TrackingOptions::default(),
            None,
            &scope,
            None,
        )
        .unwrap();
        let rows: Vec<Value> = fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let at = |frame: usize| {
            rows[frame]["tracked_players"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["detection"]["query_index"] == 1)
                .unwrap()
        };
        let id = at(19)["track_id"].clone();
        assert_eq!(at(148)["track_id"], id);
        assert_eq!(at(85)["track_id"], id);
        assert_eq!(at(85)["detection"]["bbox_xyxy_norm"][0], 0.64);
        assert_eq!(at(85)["measurement_source"], "detector_bbox");
        assert_eq!(rows[85]["tracked_players"].as_array().unwrap().len(), 2);
        assert_eq!(roster.allocated, 2);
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
                fixture_slot(near, prior, DEFAULT_PLAYER_MAX_GAP_FRAMES),
                fixture_slot(far, missing, DEFAULT_PLAYER_MAX_GAP_FRAMES),
            ];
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
    fn rally_roster_uses_measured_box_after_partial_observation() {
        let config = TrackingOptions::default();
        let full = RosterObservation {
            id: 1,
            bbox: [0.50, 0.30, 0.60, 0.45],
            score: 0.9,
        };
        let partial = RosterObservation {
            id: 2,
            bbox: [0.53, 0.30, 0.57, 0.36],
            score: 0.9,
        };
        let next = RosterObservation {
            id: 3,
            bbox: [0.535, 0.30, 0.565, 0.36],
            score: 0.9,
        };
        for reverse in [false, true] {
            let (a, b, c) = if reverse { (2, 1, 0) } else { (0, 1, 2) };
            let mut slots = [RosterSlot::new(full, a, 1, config)];
            slots[0].update(partial, b);
            assert_eq!(
                assign_roster_frame(&[next], &mut slots, c, &mut Vec::new()),
                vec![Some(1)]
            );
        }
    }

    #[test]
    fn roster_fragment_link_requires_measured_support_on_both_sides() {
        let config = TrackingOptions::default();
        let samples = |frames: &[usize], bbox: [f64; 4]| {
            frames
                .iter()
                .map(|&frame| {
                    (
                        frame,
                        RosterObservation {
                            id: frame as u64,
                            bbox,
                            score: 0.9,
                        },
                    )
                })
                .collect::<RosterMeasurements>()
        };
        let a = samples(&[0, 1, 2, 20, 21, 22], [0.40, 0.39, 0.46, 0.46]);
        let b = samples(&[5, 6, 7, 17, 18], [0.42, 0.39, 0.48, 0.46]);
        assert!(roster_fragment_link(&a, &b, config).is_some());
        let mut distinct = b.clone();
        distinct.extend(samples(&[20, 21, 22], [0.65, 0.39, 0.71, 0.46]));
        assert!(roster_fragment_link(&a, &distinct, config).is_none());
        let mut unsupported = b.clone();
        unsupported.extend(samples(&[18, 19], [0.75, 0.39, 0.81, 0.46]));
        assert!(roster_fragment_link(&a, &unsupported, config).is_none());
    }

    #[test]
    fn roster_fragment_link_recovers_clipped_edge_with_shared_gap_limit() {
        let config = TrackingOptions {
            max_gap_frames: DEFAULT_PLAYER_MAX_GAP_FRAMES,
            ..TrackingOptions::default()
        };
        let samples = |start: usize, bbox: [f64; 4]| {
            (start..start + 3)
                .map(|frame| {
                    (
                        frame,
                        RosterObservation {
                            id: frame as u64,
                            bbox,
                            score: 0.9,
                        },
                    )
                })
                .collect::<RosterMeasurements>()
        };
        let old = samples(0, [0.0, 0.50, 0.05, 0.55]);
        let gap = config.max_gap_frames as usize;
        let returned = samples(2 + gap, [0.0, 0.53, 0.02, 0.61]);
        assert!(roster_fragment_link(&old, &returned, config).is_some());
        let too_late = samples(3 + gap, [0.0, 0.53, 0.02, 0.61]);
        assert!(roster_fragment_link(&old, &too_late, config).is_none());
        let other_edge = samples(2 + gap, [0.98, 0.53, 1.0, 0.61]);
        assert!(roster_fragment_link(&old, &other_edge, config).is_none());
    }

    #[test]
    fn roster_links_clipped_server_parts_using_full_rally_observations() {
        let config = TrackingOptions::default();
        let samples = |rows: &[(usize, [f64; 4], f64)]| {
            rows.iter()
                .map(|&(frame, bbox, score)| {
                    (
                        frame,
                        RosterObservation {
                            id: frame as u64,
                            bbox,
                            score,
                        },
                    )
                })
                .collect::<RosterMeasurements>()
        };
        let early = samples(&[
            (0, [0.0, 0.875, 0.064, 0.936], 0.53),
            (1, [0.0, 0.873, 0.064, 0.929], 0.47),
            (2, [0.0, 0.872, 0.057, 0.911], 0.39),
            (3, [0.0, 0.873, 0.041, 0.899], 0.38),
            (4, [0.0, 0.873, 0.031, 0.896], 0.35),
        ]);
        let late = samples(&[
            (4, [0.0, 0.982, 0.080, 1.0], 0.34),
            (5, [0.0, 0.980, 0.082, 1.0], 0.31),
            (6, [0.0, 0.978, 0.083, 1.0], 0.31),
            (15, [0.0, 0.944, 0.106, 1.0], 0.20),
            (18, [0.0, 0.806, 0.132, 1.0], 0.50),
            (19, [0.0, 0.803, 0.159, 1.0], 0.62),
            (20, [0.0, 0.803, 0.175, 1.0], 0.82),
        ]);
        assert!(roster_fragment_link(&early, &late, config).is_some());
        assert!(roster_fragment_link(&late, &early, config).is_some());

        let mut distinct = early.clone();
        distinct.extend(samples(&[
            (18, [0.0, 0.60, 0.08, 0.75], 0.91),
            (19, [0.0, 0.60, 0.08, 0.75], 0.92),
        ]));
        assert!(roster_fragment_link(&distinct, &late, config).is_none());
        let mut unsupported = late.clone();
        unsupported.retain(|&frame, _| frame < 18);
        assert!(roster_fragment_link(&early, &unsupported, config).is_none());
        let mut interior = early.clone();
        for observation in interior.values_mut() {
            observation.bbox[0] += 0.2;
            observation.bbox[2] += 0.2;
        }
        assert!(roster_fragment_link(&interior, &late, config).is_none());
    }

    #[test]
    fn rally_roster_keeps_observed_player_after_partial_box_and_direction_change() {
        let config = TrackingOptions::default();
        let full = RosterObservation {
            id: 1,
            bbox: [0.404, 0.347, 0.451, 0.463],
            score: 0.9,
        };
        let partial = RosterObservation {
            id: 2,
            bbox: [0.396, 0.349, 0.458, 0.402],
            score: 0.9,
        };
        let returned = RosterObservation {
            id: 3,
            bbox: [0.445, 0.394, 0.506, 0.461],
            score: 0.9,
        };
        for reverse in [false, true] {
            let (a, b, c) = if reverse { (20, 18, 11) } else { (11, 13, 20) };
            let mut slots = [RosterSlot::new(full, a, 1, config)];
            slots[0].update(partial, b);
            assert_eq!(
                assign_roster_frame(&[returned], &mut slots, c, &mut Vec::new()),
                vec![Some(1)]
            );
        }
    }

    #[test]
    fn rally_roster_preserves_ids_when_two_players_cross() {
        let config = TrackingOptions::default();
        let observation = |id, x: f64| RosterObservation {
            id,
            bbox: [x, 0.30, x + 0.05, 0.42],
            score: 0.9,
        };
        for reverse in [false, true] {
            let frame = |step| if reverse { 100 - step } else { step };
            let mut slots = [
                RosterSlot::new(observation(1, 0.400), frame(0), 1, config),
                RosterSlot::new(observation(2, 0.475), frame(0), 2, config),
            ];
            for step in 1..=4 {
                let left = observation(10 + step as u64, 0.400 + step as f64 * 0.015);
                let right = observation(20 + step as u64, 0.475 - step as f64 * 0.017);
                let mut diagnostics = Vec::new();
                assert_eq!(
                    assign_roster_frame(&[right, left], &mut slots, frame(step), &mut diagnostics),
                    vec![Some(2), Some(1)],
                    "step={step}, reverse={reverse}: {diagnostics:?}"
                );
            }
        }
    }

    #[test]
    fn rally_roster_waits_for_clear_observations_after_ambiguous_pair() {
        let config = TrackingOptions::default();
        let a = RosterObservation {
            id: 1,
            bbox: [0.36, 0.31, 0.41, 0.42],
            score: 0.9,
        };
        let b = RosterObservation {
            id: 2,
            bbox: [0.418, 0.32, 0.468, 0.43],
            score: 0.9,
        };
        let crossing = [
            RosterObservation {
                id: 3,
                bbox: [0.386, 0.315, 0.442, 0.382],
                score: 0.88,
            },
            RosterObservation {
                id: 4,
                bbox: [0.393, 0.391, 0.435, 0.445],
                score: 0.85,
            },
        ];
        for (start, overlap, reappear) in [(0, 10, 11), (20, 10, 9)] {
            let mut slots = [
                RosterSlot::new(a, start, 1, config),
                RosterSlot::new(b, start, 2, config),
            ];
            assert_eq!(
                assign_roster_frame(&crossing, &mut slots, overlap, &mut Vec::new()),
                vec![None, None]
            );
            assert_eq!(
                assign_roster_frame(&[b, a], &mut slots, reappear, &mut Vec::new()),
                vec![Some(2), Some(1)]
            );
        }
    }

    #[test]
    fn rally_roster_does_not_add_unsupported_fragment_to_matched_box() {
        let config = TrackingOptions::default();
        let a = RosterObservation {
            id: 1,
            bbox: [0.36, 0.31, 0.41, 0.42],
            score: 0.9,
        };
        let neighbor = RosterObservation {
            id: 2,
            bbox: [0.365, 0.369, 0.419, 0.418],
            score: 0.85,
        };
        let mut slots = [RosterSlot::new(a, 0, 1, config)];
        assert_eq!(
            assign_roster_frame(&[a, neighbor], &mut slots, 1, &mut Vec::new()),
            vec![Some(1), None]
        );
        assert_eq!(slots[0].measured_bbox, a.bbox);
    }

    #[test]
    fn rally_roster_recovers_after_observation_gap() {
        let config = TrackingOptions::default();
        let a = RosterObservation {
            id: 1,
            bbox: [0.40, 0.40, 0.45, 0.46],
            score: 0.9,
        };
        let b = RosterObservation {
            id: 2,
            bbox: [0.435, 0.39, 0.48, 0.46],
            score: 0.9,
        };
        let mut slots = [RosterSlot::new(a, 20, 1, config)];
        assert_eq!(
            assign_roster_frame(&[b], &mut slots, 39, &mut Vec::new()),
            vec![Some(1)]
        );
    }

    #[test]
    fn rally_roster_does_not_refresh_missing_slot_from_occupied_fragment() {
        let config = TrackingOptions::default();
        let active = RosterObservation {
            id: 1,
            bbox: [0.55, 0.32, 0.60, 0.44],
            score: 0.9,
        };
        let missing = RosterObservation {
            id: 2,
            bbox: [0.48, 0.34, 0.53, 0.40],
            score: 0.9,
        };
        let fragment = RosterObservation {
            id: 3,
            bbox: [0.55, 0.32, 0.60, 0.40],
            score: 0.38,
        };
        let mut slots = [
            RosterSlot::new(active, 19, 1, config),
            RosterSlot::new(missing, 3, 2, config),
        ];
        let owners = assign_roster_frame(&[active, fragment], &mut slots, 20, &mut Vec::new());
        assert_eq!(owners[0], Some(1));
        assert_ne!(owners[1], Some(2));
        assert_eq!(slots[1].frame, 3);
    }

    #[test]
    fn missing_roster_id_cannot_take_box_explained_by_fresh_trajectory() {
        let config = TrackingOptions::default();
        let missing = RosterObservation {
            id: 1,
            bbox: [0.52, 0.40, 0.57, 0.55],
            score: 0.9,
        };
        let fresh = RosterObservation {
            id: 2,
            bbox: [0.50, 0.40, 0.55, 0.55],
            score: 0.9,
        };
        let moved = RosterObservation {
            id: 3,
            bbox: [0.52, 0.40, 0.57, 0.55],
            score: 0.9,
        };
        let previous = RosterObservation {
            id: 4,
            bbox: [0.50, 0.40, 0.55, 0.55],
            score: 0.9,
        };
        let mut slots = [
            RosterSlot::new(missing, 0, 1, config),
            RosterSlot::new(fresh, 9, 2, config),
        ];
        let owners = assign_roster_frame(&[moved, previous], &mut slots, 10, &mut Vec::new());
        assert_ne!(owners[0], Some(1), "missing ID stole a stable player's box");
        assert_eq!(owners[1], Some(2));
        assert_eq!(slots[0].frame, 0, "missing slot must stay untouched");
        assert_eq!(slots[1].frame, 10);
    }

    #[test]
    fn rally_roster_keeps_adjacent_contained_width_change() {
        let narrow = RosterObservation {
            id: 1,
            bbox: [0.36, 0.37, 0.411, 0.458],
            score: 0.88,
        };
        let wide = RosterObservation {
            id: 2,
            bbox: [0.314, 0.371, 0.45, 0.46],
            score: 0.90,
        };
        for (a, b) in [(narrow, wide), (wide, narrow)] {
            let mut slots = [fixture_slot(a, 200, DEFAULT_PLAYER_MAX_GAP_FRAMES)];
            assert_eq!(
                assign_roster_frame(&[b], &mut slots, 199, &mut Vec::new()),
                vec![Some(a.id)]
            );
        }
        let mut slots = [fixture_slot(narrow, 200, DEFAULT_PLAYER_MAX_GAP_FRAMES)];
        assert_eq!(
            assign_roster_frame(&[wide], &mut slots, 190, &mut Vec::new()),
            vec![None]
        );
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
                let mut slots = [fixture_slot(anchor, start, limit)];
                let assigned =
                    assign_roster_frame(&[observation], &mut slots, end, &mut Vec::new());
                assert_eq!(
                    assigned,
                    vec![((gap as u64) <= limit).then_some(anchor.id)],
                    "gap={gap}, reverse={reverse}"
                );
            }
        }
        let mut slots = [fixture_slot(late, 120, DEFAULT_PLAYER_MAX_GAP_FRAMES)];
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
        let mut slots = [fixture_slot(anchor, 121, DEFAULT_PLAYER_MAX_GAP_FRAMES)];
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
        let mut slots = [fixture_slot(anchor, 120, DEFAULT_PLAYER_MAX_GAP_FRAMES)];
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
            "observed_distance_exceeds_limit"
        );
        let mut slots = [fixture_slot(anchor, 120, DEFAULT_PLAYER_MAX_GAP_FRAMES)];
        let mut diagnostics = Vec::new();
        let result = assign_roster_frame(&[anchor, far], &mut slots, 119, &mut diagnostics);
        assert_eq!(result, vec![Some(2), None]);
        assert_eq!(
            diagnostics[0]["candidates"][0]["reason"],
            "slot_already_assigned"
        );
    }

    fn fixture_direct_plan(
        frames: &[Vec<RosterObservation>],
        court: Option<&CourtTransform>,
    ) -> DirectPlan {
        let config = TrackingOptions::default();
        let scope = rally_scope(vec![(0, frames.len() as u64 - 1)]);
        let filter = court.map(|court| CourtFilter {
            court,
            scope: &scope,
            serve_points: None,
        });
        let prepared = frames
            .iter()
            .enumerate()
            .map(|(frame, row)| {
                let candidates = row
                    .iter()
                    .enumerate()
                    .map(|(i, o)| {
                        let mut value = candidate(frame as u64, o.bbox, None);
                        value["query_index"] = json!(i);
                        value["score"] = json!(o.score);
                        value
                    })
                    .collect::<Vec<_>>();
                direct_frame(
                    &json!({"raw_player_candidates":candidates}),
                    frame as u64,
                    config,
                )
                .unwrap()
            })
            .collect::<Vec<_>>();
        let eligible = prepared
            .iter()
            .enumerate()
            .map(|(frame, row)| {
                direct_seed_indices(row, filter.as_ref(), frame as u64, &Value::Null)
            })
            .collect::<Vec<_>>();
        direct_roster_plan(
            &prepared,
            &eligible,
            (0, frames.len() - 1),
            config,
            court.is_some(),
            &mut 1,
            None,
        )
        .unwrap()
        .0
    }

    #[test]
    fn roster_swap_requires_an_unambiguous_chain_of_observed_boxes() {
        let a = RosterObservation {
            id: 1,
            bbox: [0.40, 0.30, 0.46, 0.40],
            score: 0.9,
        };
        let b = RosterObservation {
            id: 2,
            bbox: [0.40, 0.35, 0.46, 0.45],
            score: 0.9,
        };
        let mut frames = (0..4)
            .map(|_| DirectFrame {
                strong: vec![a, b],
                ..Default::default()
            })
            .collect::<Vec<_>>();
        let mut plan = vec![
            vec![Some(1), Some(2)],
            vec![None, Some(2)],
            vec![Some(2), Some(1)],
            vec![Some(2), Some(1)],
        ];
        let config = TrackingOptions::default();
        assert_eq!(
            recover_roster_pair(&frames, &plan, 2, [1, 2], config),
            Some(vec![(1, 0)])
        );
        frames[1].strong[0].bbox = [0.39, 0.30, 0.45, 0.40];
        frames[1].strong.push(RosterObservation {
            id: 3,
            bbox: [0.41, 0.30, 0.47, 0.40],
            ..a
        });
        plan[1].push(None);
        assert!(recover_roster_pair(&frames, &plan, 2, [1, 2], config).is_none());
        frames[1].strong = vec![b];
        plan[1] = vec![Some(2)];
        assert!(recover_roster_pair(&frames, &plan, 2, [1, 2], config).is_none());
    }

    #[test]
    fn rally_roster_keeps_early_ids_across_a_distorted_pair_at_the_net() {
        let pair = |far, near, a, b| {
            vec![
                RosterObservation {
                    id: 1,
                    bbox: far,
                    score: a,
                },
                RosterObservation {
                    id: 2,
                    bbox: near,
                    score: b,
                },
            ]
        };
        let far = [0.45636, 0.33148, 0.52020, 0.39655];
        let near = [0.45969, 0.37157, 0.49881, 0.42091];
        let mut frames = vec![
            pair(
                [0.468, 0.330, 0.524, 0.397],
                [0.454, 0.380, 0.488, 0.427],
                0.88,
                0.73
            );
            5
        ];
        frames.extend(vec![
            pair(
                [0.461, 0.329, 0.522, 0.395],
                [0.456, 0.378, 0.492, 0.423],
                0.80,
                0.68
            );
            6
        ]);
        frames.push(pair(far, near, 0.75, 0.45));
        frames.push(pair(
            [0.46309, 0.35582, 0.51884, 0.41029],
            [0.46019, 0.37177, 0.50319, 0.45050],
            0.66,
            0.34,
        ));
        frames.extend(vec![
            pair(
                [0.45955, 0.33105, 0.51799, 0.40039],
                [0.46297, 0.37192, 0.49944, 0.41470],
                0.91,
                0.88,
            );
            12
        ]);
        let plan = fixture_direct_plan(&frames, None);
        assert_eq!(plan[0], [Some(2), Some(1)]);

        for (frame, row) in plan.iter().enumerate() {
            assert_eq!(row, &plan[0], "frame {frame}");
        }
    }

    #[test]
    fn rally_roster_keeps_two_overlapping_players_through_a_shared_silhouette() {
        let observation = |id, bbox, score| RosterObservation { id, bbox, score };
        let mut frames = vec![vec![observation(1, [0.37, 0.32, 0.43, 0.42], 0.88)]; 12];
        for step in 0..34 {
            let x = 0.37 - 0.004 * f64::from(step);
            let mut row = vec![
                observation(1, [x, 0.348, x + 0.064, 0.422], 0.88),
                observation(2, [0.372, 0.325, 0.409, 0.389], 0.81),
            ];
            if step == 6 {
                row.push(observation(3, [0.377, 0.363, 0.406, 0.420], 0.39));
            }
            frames.push(row);
        }
        let plan = fixture_direct_plan(&frames, None);
        let last = plan.last().unwrap();
        assert!(last[0].is_some() && last[1].is_some() && last[0] != last[1]);
        for (frame, row) in plan.iter().enumerate().skip(12) {
            assert_eq!(row[..2], last[..2], "frame {frame}");
        }
    }

    #[test]
    fn rally_roster_combines_separated_body_parts_with_temporal_full_box() {
        let court = CourtTransform::new([[0.1, 0.1], [0.9, 0.1], [0.9, 0.9], [0.1, 0.9]]).unwrap();
        let frames = (0..70)
            .map(|frame| {
                let observation = |id, bbox, score| RosterObservation { id, bbox, score };
                let mut row = vec![observation(1, [0.65, 0.30, 0.70, 0.50], 0.95)];
                if (25..45).contains(&frame) {
                    row.push(observation(2, [0.45, 0.30, 0.50, 0.392], 0.89));
                    row.push(observation(3, [0.453, 0.405, 0.497, 0.50], 0.88));
                } else {
                    row.push(observation(2, [0.45, 0.30, 0.50, 0.50], 0.90));
                }
                row
            })
            .collect::<Vec<_>>();
        let owners = fixture_direct_plan(&frames, Some(&court));
        let id = owners[0][1].unwrap();
        for (frame, row) in owners.iter().enumerate() {
            assert_eq!(row[1], Some(id), "frame {frame}");
            if (25..45).contains(&frame) {
                assert_eq!(row[2], Some(id), "fragment at frame {frame}");
            }
            assert_ne!(row[0], Some(id));
        }
    }

    #[test]
    fn rally_roster_merges_three_edge_fragments_before_seeding() {
        let court = CourtTransform::new([[0.01, 0.01], [0.99, 0.01], [0.99, 0.999], [0.01, 0.999]])
            .unwrap();
        let frames = (0..70)
            .map(|frame| {
                let observation = |id, bbox, score| RosterObservation { id, bbox, score };
                let mut row = vec![observation(1, [0.30, 0.30, 0.35, 0.50], 0.95)];
                if (25..45).contains(&frame) {
                    row.push(observation(2, [0.72, 0.81, 0.94, 0.997], 0.89));
                    row.push(observation(3, [0.60, 0.81, 0.78, 0.995], 0.88));
                    row.push(observation(4, [0.60, 0.81, 0.94, 0.997], 0.22));
                } else {
                    row.push(observation(2, [0.60, 0.81, 0.94, 0.997], 0.90));
                }
                row
            })
            .collect::<Vec<_>>();
        let owners = fixture_direct_plan(&frames, Some(&court));
        let id = owners[0][1].unwrap();
        for (frame, row) in owners.iter().enumerate() {
            assert_eq!(row[1], Some(id), "frame {frame}");
            if (25..45).contains(&frame) {
                assert_eq!(row[2], Some(id), "strong fragment at frame {frame}");
                assert_eq!(row[3], Some(id), "weak full box at frame {frame}");
            }
            assert_ne!(row[0], Some(id));
        }
    }

    #[test]
    fn rally_roster_does_not_create_slot_for_two_isolated_fragments() {
        let court = CourtTransform::new([[0.1, 0.1], [0.9, 0.1], [0.9, 0.9], [0.1, 0.9]]).unwrap();
        let frames = (0..70)
            .map(|frame| {
                let observation = |id, bbox, score| RosterObservation { id, bbox, score };
                let mut row = vec![
                    observation(1, [0.2, 0.3, 0.25, 0.5], 0.95),
                    observation(2, [0.4, 0.3, 0.45, 0.5], 0.94),
                ];
                if (25..27).contains(&frame) {
                    row.push(observation(3, [0.7, 0.3, 0.73, 0.35], 0.4));
                }
                row
            })
            .collect::<Vec<_>>();
        let owners = fixture_direct_plan(&frames, Some(&court));
        assert_eq!(owners[25][2], None);
        assert_eq!(owners[26][2], None);
    }

    #[test]
    fn rally_roster_does_not_seed_a_low_score_fragment_between_two_players() {
        let court = CourtTransform::new([[0.1, 0.1], [0.9, 0.1], [0.9, 0.9], [0.1, 0.9]]).unwrap();
        let frames = (0..100)
            .map(|frame| {
                let observation = |id, bbox, score| RosterObservation { id, bbox, score };
                let mut row = vec![
                    observation(1, [0.22, 0.40, 0.27, 0.52], 0.95),
                    observation(2, [0.62, 0.40, 0.67, 0.52], 0.94),
                    observation(3, [0.465, 0.369, 0.510, 0.461], 0.87),
                    observation(4, [0.510, 0.353, 0.566, 0.478], 0.86),
                ];
                if (30..50).contains(&frame) {
                    row.push(observation(5, [0.487, 0.351, 0.522, 0.399], 0.37));
                }
                row
            })
            .collect::<Vec<_>>();
        let owners = fixture_direct_plan(&frames, Some(&court));
        let ids = owners
            .iter()
            .flatten()
            .flatten()
            .copied()
            .collect::<BTreeSet<_>>();
        assert_eq!(ids.len(), 4, "{ids:?}");
        for row in owners {
            assert_ne!(row[2], row[3]);
            assert!(row[2].is_some() && row[3].is_some());
        }
    }

    #[test]
    fn rally_roster_preserves_two_independent_vertically_aligned_players() {
        let frames = (0..60)
            .map(|_| {
                vec![
                    RosterObservation {
                        id: 1,
                        bbox: [0.45, 0.15, 0.50, 0.31],
                        score: 0.93,
                    },
                    RosterObservation {
                        id: 2,
                        bbox: [0.45, 0.33, 0.50, 0.50],
                        score: 0.91,
                    },
                ]
            })
            .collect::<Vec<_>>();
        let owners = fixture_direct_plan(&frames, None);
        for row in owners {
            assert!(row[0].is_some() && row[1].is_some());
            assert_ne!(row[0], row[1]);
        }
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
        let owners = fixture_direct_plan(&frames, None);
        for (frame, assigned) in owners.iter().enumerate() {
            assert_eq!(assigned[0], Some(1));
            assert_eq!(assigned[1], Some(2));
            if (30..45).contains(&frame) {
                assert_eq!(assigned[2], None);
            }
        }
    }

    #[test]
    fn rally_roster_protects_a_continuous_box_from_an_overlapping_partial_player() {
        let visible = RosterObservation {
            id: 1,
            bbox: [0.53, 0.36, 0.59, 0.44],
            score: 0.89,
        };
        let mut frames = (0..5)
            .map(|_| DirectFrame {
                strong: vec![visible],
                ..Default::default()
            })
            .collect::<Vec<_>>();
        frames[2].strong.push(RosterObservation {
            id: 2,
            bbox: [0.55, 0.36, 0.58, 0.39],
            score: 0.46,
        });
        assert_eq!(overlapping_players(&frames, 2), BTreeSet::from([0, 1]));
    }

    #[test]
    fn rally_roster_never_expands_after_a_long_exit_or_short_extra_detection() {
        let court = CourtTransform::new([[0.1, 0.1], [0.9, 0.1], [0.9, 0.9], [0.1, 0.9]]).unwrap();
        let frames = (0..220)
            .map(|frame| {
                let player = |id, x| RosterObservation {
                    id,
                    bbox: [x, 0.3, x + 0.05, 0.55],
                    score: 0.92,
                };
                let mut row = vec![player(1, 0.25)];
                if !(35..185).contains(&frame) {
                    row.push(player(2, 0.5));
                }
                if (12..19).contains(&frame) {
                    row.push(player(3, 0.7));
                }
                row
            })
            .collect::<Vec<_>>();
        let plan = fixture_direct_plan(&frames, Some(&court));
        assert_eq!(plan[12][2], None);
        assert!(plan[0][1].is_some());
        assert_eq!(plan[0][1], plan[219][1]);
        assert!(plan.iter().all(|row| row[0] == plan[0][0]));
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
        let owners = fixture_direct_plan(&frames, Some(&court));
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
        let owners = fixture_direct_plan(&frames, Some(&court));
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
        let source = path.with_extension("raw.jsonl");
        let mut raw = Vec::new();
        for frame in 0..100_u64 {
            let x = 0.25 + frame as f64 * 0.0004;
            let mut players =
                vec![json!({"track_id":2,"detection":candidate(frame,[0.65,0.3,0.70,0.55],None)})];
            if !(50..65).contains(&frame) {
                let id = 1;
                players.push(json!({"track_id":id,"detection":candidate(frame,[x-0.02,0.30,x+0.02,0.52],None)}));
            }
            if (70..85).contains(&frame) {
                players.push(json!({"track_id":9,"detection":candidate(frame,[x-0.015,0.39,x+0.015,0.52],None)}));
            }
            serde_json::to_writer(
                &mut raw,
                &json!({"frame_index":frame,"tracked_players":[],"raw_player_candidates":players.iter().enumerate().map(|(i,p)| {let mut d=p["detection"].clone();d["query_index"]=json!(i);d}).collect::<Vec<_>>()}),
            )
            .unwrap();
            raw.push(b'\n');
        }
        fs::write(&source, &raw).unwrap();
        let sha = format!("{:x}", Sha256::digest(&raw));
        let scope = rally_scope(vec![(0, 99)]);
        let result = direct_rally_rosters(
            (&source, &path),
            &sha,
            100,
            TrackingOptions::default(),
            None,
            &scope,
            None,
        )
        .unwrap();
        assert_eq!(result.allocated, 2);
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
        fs::remove_file(source).unwrap();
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
