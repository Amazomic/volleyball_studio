use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    error::Error,
    fs::File,
    io::{BufRead, BufReader},
    path::Path,
};
type Result<T> = std::result::Result<T, Box<dyn Error>>;
type BBox = [f64; 4];
type Frames = BTreeMap<usize, Vec<BBox>>;
const MAX_GAP: usize = 120;
const WIDTH: f64 = 640.;
const HEIGHT: f64 = 360.;
use volley_core::bbox_iou as iou;
#[derive(Deserialize)]
struct Row {
    frame: usize,
    boxes: Vec<BBox>,
}
fn center(b: BBox) -> [f64; 2] {
    [(b[0] + b[2]) / 2., (b[1] + b[3]) / 2.]
}
fn score(left: (usize, BBox), at: usize, b: BBox) -> Option<f64> {
    let gap = at.checked_sub(left.0)?;
    if gap == 0 || gap > MAX_GAP {
        return None;
    }
    let a = left.1;
    let (ha, hb, wa, wb) = (a[3] - a[1], b[3] - b[1], a[2] - a[0], b[2] - b[0]);
    if [ha, hb, wa, wb].iter().any(|&v| v <= 0.) {
        return None;
    }
    let ratio = (ha / hb).max(hb / ha).max(wa / wb).max(wb / wa);
    if ratio > 1.9 {
        return None;
    }
    let max_move = (0.035 + gap as f64 * 0.005).min(0.32);
    let (c, d) = (center(a), center(b));
    let dist = (c[0] - d[0]).hypot(c[1] - d[1]);
    let overlap = iou(a, b);
    if dist > max_move || (gap > 30 && overlap < 0.18 && dist > 0.055) {
        return None;
    }
    Some(
        0.47 * (1. - dist / max_move).clamp(0., 1.)
            + 0.20 * overlap
            + 0.13 * (1. - (ratio - 1.) / 0.9).clamp(0., 1.),
    )
}
fn pairs(anchors: &[(usize, BBox)], observed: &[BBox], at: usize) -> Vec<(usize, usize)> {
    let scores: Vec<Vec<_>> = anchors
        .iter()
        .map(|&a| observed.iter().map(|&b| score(a, at, b)).collect())
        .collect();
    let mut result = Vec::new();
    for (ai, row) in scores.iter().enumerate() {
        let mut rank: Vec<_> = row
            .iter()
            .enumerate()
            .filter_map(|(j, &s)| s.map(|s| (s, j)))
            .collect();
        rank.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.cmp(&a.1)));
        let Some(&(s, bi)) = rank.first() else {
            continue;
        };
        if s < 0.47 || rank.get(1).is_some_and(|r| s - r.0 < 0.10) {
            continue;
        }
        let reverse: Vec<_> = scores.iter().filter_map(|r| r[bi]).collect();
        if reverse.iter().any(|&v| v > s + 1e-8)
            || reverse.iter().filter(|&&v| v >= s - 0.10).count() > 1
        {
            continue;
        }
        result.push((ai, bi));
    }
    result
}
fn load(path: &Path) -> Result<Frames> {
    let mut out = Frames::new();
    for line in BufReader::new(File::open(path)?).lines() {
        let row: Row = serde_json::from_str(&line?)?;
        let mut distinct = Vec::new();
        for b in row.boxes {
            if distinct.iter().all(|&a| iou(a, b) < 0.60) {
                distinct.push(b);
            }
        }
        out.insert(row.frame, distinct);
    }
    Ok(out)
}
fn reconstruct(samples: &Frames, length: usize) -> (Vec<Vec<BBox>>, usize) {
    let mut frames = vec![Vec::new(); length];
    let mut anchors: Vec<(usize, BBox)> = Vec::new();
    let mut count = 0;
    for (&at, observed) in samples {
        frames[at] = observed.clone();
        anchors.retain(|a| at - a.0 <= MAX_GAP);
        let mut occupied = HashSet::new();
        for (ai, bi) in pairs(&anchors, observed, at) {
            let (prev, a) = anchors[ai];
            let b = observed[bi];
            for (index, row) in frames.iter_mut().enumerate().take(at).skip(prev + 1) {
                let fraction = (index - prev) as f64 / (at - prev) as f64;
                let candidate = std::array::from_fn(|j| a[j] + (b[j] - a[j]) * fraction);
                if candidate
                    .iter()
                    .any(|v| !v.is_finite() || !(0. ..=1.).contains(v))
                    || candidate[2] - candidate[0] < 8. / WIDTH
                    || candidate[3] - candidate[1] < 20. / HEIGHT
                    || row.len() >= 128
                    || row.iter().any(|&v| iou(candidate, v) >= 0.38)
                {
                    continue;
                }
                row.push(candidate);
            }
            anchors[ai] = (at, b);
            occupied.insert(bi);
            count += 1;
        }
        anchors.extend(
            observed
                .iter()
                .enumerate()
                .filter(|(i, _)| !occupied.contains(i))
                .map(|(_, b)| (at, *b)),
        );
    }
    (frames, count)
}
fn round(v: f64, d: i32) -> f64 {
    let s = 10f64.powi(d);
    (v * s).round_ties_even() / s
}
fn percent(n: usize, d: usize) -> Option<f64> {
    (d > 0).then(|| round(100. * n as f64 / d as f64, 2))
}
fn compare(reference: &Frames, predicted: &[Vec<BBox>], ignored: &Frames) -> Value {
    let (
        mut actual_count,
        mut predicted_count,
        mut matched,
        mut complete,
        mut with_gt,
        mut checked,
    ) = (0, 0, 0, 0, 0, 0);
    let mut errors = Vec::new();
    let mut overlaps = Vec::new();
    for (&frame, actual) in reference {
        if ignored.contains_key(&frame) {
            continue;
        }
        checked += 1;
        with_gt += usize::from(!actual.is_empty());
        let inferred = &predicted[frame];
        actual_count += actual.len();
        predicted_count += inferred.len();
        let mut candidates = Vec::new();
        for (ai, &a) in actual.iter().enumerate() {
            for (bi, &b) in inferred.iter().enumerate() {
                candidates.push((iou(a, b), ai, bi));
            }
        }
        candidates.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.cmp(&a.1)).then(b.2.cmp(&a.2)));
        let (mut ua, mut ub) = (HashSet::new(), HashSet::new());
        for (overlap, ai, bi) in candidates {
            if overlap < 0.5 {
                break;
            }
            if ua.contains(&ai) || ub.contains(&bi) {
                continue;
            }
            ua.insert(ai);
            ub.insert(bi);
            matched += 1;
            overlaps.push(overlap);
            let (a, b) = (center(actual[ai]), center(inferred[bi]));
            errors.push(((a[0] - b[0]) * WIDTH).hypot((a[1] - b[1]) * HEIGHT));
        }
        complete += usize::from(ua.len() == actual.len());
    }
    errors.sort_by(f64::total_cmp);
    let n = errors.len();
    json!({"frames_checked":checked,"frames_with_dense_players":with_gt,"dense_boxes":actual_count,
        "interpolated_boxes":predicted_count,"matches_iou_0_5":matched,"missed_dense_boxes":actual_count-matched,
        "unmatched_predicted_boxes":predicted_count-matched,"dense_box_coverage_percent":percent(matched,actual_count),
        "prediction_match_percent":percent(matched,predicted_count),"frames_all_dense_boxes_matched_percent":percent(complete,checked),
        "median_center_error_pixels_matched":(n>0).then(||round((errors[(n-1)/2]+errors[n/2])/2.,2)),
        "p95_center_error_pixels_matched":(n>0).then(||round(errors[(0.95*(n-1) as f64) as usize],2)),
        "mean_iou_matched":(n>0).then(||round(overlaps.iter().sum::<f64>()/n as f64,3))})
}
fn report(folder: &Path) -> Result<Value> {
    let dense = load(&folder.join("stride_1.jsonl"))?;
    let length = dense
        .last_key_value()
        .ok_or("empty dense source")?
        .0
        .checked_add(1)
        .ok_or("frame overflow")?;
    let mut profiles = BTreeMap::new();
    for stride in [1, 2, 5, 10] {
        let sampled = load(&folder.join(format!("stride_{stride}.jsonl")))?;
        if !sampled.keys().copied().eq((0..length).step_by(stride)) {
            return Err(format!("Unexpected sampling frames for {stride}").into());
        }
        for (&frame, boxes) in &sampled {
            let expected = dense.get(&frame).ok_or("missing dense frame")?;
            if boxes.len() != expected.len()
                || boxes
                    .iter()
                    .zip(expected)
                    .any(|(a, b)| a.iter().zip(b).any(|(v, w)| (v - w).abs() > 1e-5))
            {
                return Err(
                    format!("Detector output diverged for stride {stride} at {frame}").into(),
                );
            }
        }
        let (reconstructed, count) = reconstruct(&sampled, length);
        let quality = if stride == 1 {
            json!({"dense_box_coverage_percent":100.0,"prediction_match_percent":100.0})
        } else {
            compare(&dense, &reconstructed, &sampled)
        };
        profiles.insert(stride.to_string(),json!({"detector_frames":sampled.len(),"interpolation_pairs":count,"quality_on_intermediate_frames":quality}));
    }
    Ok(
        json!({"source_frames":length,"fps":30,"dense_observation_count":dense.values().map(Vec::len).sum::<usize>(),"profiles":profiles}),
    )
}
fn main() -> Result<()> {
    let folder = std::env::args_os()
        .nth(1)
        .ok_or("Usage: benchmark_interpolation_quality FOLDER")?;
    let folder = Path::new(&folder);
    let text = serde_json::to_string_pretty(&report(folder)?)?;
    std::fs::write(folder.join("quality.json"), &text)?;
    println!("{text}");
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stationary_box_reconstructed() {
        let b = [0.1, 0.2, 0.2, 0.5];
        let samples = Frames::from([(0, vec![b]), (2, vec![b])]);
        let (frames, count) = reconstruct(&samples, 3);
        assert_eq!(count, 1);
        assert_eq!(frames[1], vec![b]);
        let report = compare(&Frames::from([(1, vec![b])]), &frames, &samples);
        assert_eq!(report["dense_box_coverage_percent"], 100.);
        assert_eq!(report["median_center_error_pixels_matched"], 0.);
    }
    #[test]
    fn ambiguous_pairs_not_interpolated() {
        let b = [0.1, 0.2, 0.2, 0.5];
        assert!(pairs(&[(0, b), (0, b)], &[b], 2).is_empty());
    }
}
