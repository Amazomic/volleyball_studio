//! Lightweight CPU-only line evidence for a fixed volleyball camera.
//! All coordinates are normalized to the decoded image. Low-confidence
//! detections are returned as None, never as fabricated court coordinates.
use crate::court_geometry::{CourtTransform, COURT_LENGTH_M, COURT_WIDTH_M};
use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub struct CourtDetection {
    pub court: [[f64; 2]; 4],
    pub net: Option<[[f64; 2]; 2]>,
    pub confidence: f64,
    pub frames_considered: usize,
    /// At least one boundary was extrapolated rather than directly measured.
    pub inferred: bool,
}

#[derive(Clone, Copy)]
struct Line {
    theta: usize,
    rho: i32,
    votes: u32,
}
const ANGLES: usize = 180;

// A Hough line at 179 degrees has opposite signed rho to one at 0 degrees.
fn parallel_gap(a: Line, b: Line, max_angle: i32) -> Option<i32> {
    let angle = (a.theta as i32 - b.theta as i32).abs();
    if angle > max_angle && angle < 180 - max_angle {
        return None;
    }
    Some(if angle > 90 {
        (a.rho + b.rho).abs()
    } else {
        (a.rho - b.rho).abs()
    })
}

// Match court transform convention: near-left -> far-left -> far-right -> near-right.
fn canonical_court(c: [[f64; 2]; 4]) -> [[f64; 2]; 4] {
    let tl = (0..4)
        .min_by(|&a, &b| (c[a][0] + c[a][1]).total_cmp(&(c[b][0] + c[b][1])))
        .unwrap_or(0);
    let (tr, bl) = if c[(tl + 1) % 4][0] > c[(tl + 3) % 4][0] {
        ((tl + 1) % 4, (tl + 3) % 4)
    } else {
        ((tl + 3) % 4, (tl + 1) % 4)
    };
    [c[bl], c[tl], c[tr], c[(tl + 2) % 4]]
}

fn intersections(a: Line, b: Line, width: f64, height: f64) -> Option<[f64; 2]> {
    let (sa, ca) = (a.theta as f64).to_radians().sin_cos();
    let (sb, cb) = (b.theta as f64).to_radians().sin_cos();
    let det = ca * sb - cb * sa;
    if det.abs() < 0.12 {
        return None;
    }
    let ra = a.rho as f64 * 2.0;
    let rb = b.rho as f64 * 2.0;
    let x = (ra * sb - rb * sa) / det / width;
    let y = (rb * ca - ra * cb) / det / height;
    (x.is_finite() && y.is_finite() && (-0.5..=1.5).contains(&x) && (-0.5..=1.5).contains(&y))
        .then_some([x, y])
}

/// Pixel-space support of one Hough line (from the same chromatic edge mask).
/// Endpoints are evidence extents, not guaranteed physical line endpoints.
fn line_support(line: Line, pixels: &[(f64, f64)]) -> Option<([f64; 2], [f64; 2], usize)> {
    let (sin, cos) = (line.theta as f64).to_radians().sin_cos();
    let distance = line.rho as f64 * 2.0;
    let mut min = [f64::INFINITY; 2];
    let mut max = [f64::NEG_INFINITY; 2];
    let mut count = 0;
    for &(x, y) in pixels {
        if (x * cos + y * sin - distance).abs() > 3.0 {
            continue;
        }
        min[0] = min[0].min(x);
        min[1] = min[1].min(y);
        max[0] = max[0].max(x);
        max[1] = max[1].max(y);
        count += 1;
    }
    (count >= 12).then_some((min, max, count))
}

/// Infer a provisional quadrilateral from a visible far endline and a segment
/// of *one* sideline. No homography is uniquely determined by two lines alone:
/// the missing sideline and near endline use an explicit bounded camera-pitch
/// prior and must be manually confirmed. Never treat inferred geometry as
/// authoritative calibration.
fn infer_partial_court(
    lines: &[Line],
    pixels: &[(f64, f64)],
    width: usize,
    height: usize,
) -> Option<(f64, [[f64; 2]; 4], [usize; 4])> {
    let (w, h) = (width as f64, height as f64);
    let mut best: Option<(f64, [[f64; 2]; 4], [usize; 4])> = None;
    // An endline is roughly horizontal in the standard elevated broadcast
    // view. A sideline normally projects diagonally or close to vertical.
    for (base_index, &base) in lines.iter().enumerate() {
        let (base_sin, base_cos) = (base.theta as f64).to_radians().sin_cos();
        if base_sin.abs() < 0.76 {
            continue;
        }
        let Some((base_min, base_max, base_count)) = line_support(base, pixels) else {
            continue;
        };
        let full_width = base_max[0] - base_min[0];
        if full_width < w * 0.20 || base_count < 20 {
            continue;
        }
        for (side_index, &side) in lines.iter().enumerate() {
            if side_index == base_index {
                continue;
            }
            let (side_sin, side_cos) = (side.theta as f64).to_radians().sin_cos();
            if side_cos.abs() < 0.48 {
                continue;
            }
            let angle = (base.theta as i32 - side.theta as i32).abs();
            if !(24..=156).contains(&angle) {
                continue;
            }
            let Some((side_min, side_max, side_count)) = line_support(side, pixels) else {
                continue;
            };
            let Some(far) = intersections(base, side, w, h) else {
                continue;
            };
            if !(-0.15..=1.15).contains(&far[0]) || !(0.08..=0.75).contains(&far[1]) {
                continue;
            }
            // The painted sideline must continue *towards the camera* from
            // the far corner, not just cross the endline briefly.
            let visible_side = side_max[1] / h - far[1];
            if visible_side < 0.10
                || (side_max[1] - side_min[1]) < 0.12 * h
                || side_count < 18
                || (visible_side < 0.17 && full_width < w * 0.32)
            {
                continue;
            }
            // Only a supported endpoint can anchor the opposite far corner.
            let far_x = far[0] * w;
            let other_x = if (base_max[0] - far_x).abs() >= (base_min[0] - far_x).abs() {
                base_max[0]
            } else {
                base_min[0]
            };
            let far_sep_px = (other_x - far_x).abs();
            if far_sep_px < w * 0.19 || far_sep_px > w * 1.05 {
                continue;
            }
            let other_far = [
                other_x / w,
                ((base.rho as f64 * 2.0 - other_x * base_cos) / base_sin) / h,
            ];
            if !(-0.15..=1.15).contains(&other_far[0]) || !(0.02..=0.82).contains(&other_far[1]) {
                continue;
            }
            // 18m x 9m is the physical prior. Perspective foreshortens
            // longitudinal depth: the ratio is scaled by a moderate camera-
            // pitch coefficient (0.38), with a bounded visible-frame extent.
            let projected_depth =
                (far_sep_px / h * (COURT_LENGTH_M / COURT_WIDTH_M) * 0.38).clamp(0.36, 0.82);
            let near_y = (far[1] + projected_depth)
                .max(side_max[1] / h + 0.025)
                .min(1.12);
            if near_y - far[1] < 0.26 {
                continue;
            }
            // Extend the *observed* sideline exactly, without inventing an
            // angle; infer only the opposite sideline's convergent width.
            let near_y_px = near_y * h;
            let side_near_x = ((side.rho as f64 * 2.0 - near_y_px * side_sin) / side_cos) / w;
            let near_scale = 1.0 + (near_y - far[1]) * 0.45;
            let other_near = [
                side_near_x + (other_far[0] - far[0]) * near_scale,
                near_y + (other_far[1] - far[1]) * near_scale,
            ];
            let proposed = canonical_court([far, other_far, other_near, [side_near_x, near_y]]);
            if CourtTransform::new(proposed).is_err() {
                continue;
            }
            let area = (0..4)
                .map(|i| {
                    let a = proposed[i];
                    let b = proposed[(i + 1) % 4];
                    a[0] * b[1] - b[0] * a[1]
                })
                .sum::<f64>()
                .abs()
                * 0.5;
            if !(0.065..=1.45).contains(&area) {
                continue;
            }
            let score = (base_count + side_count) as f64
                * (far_sep_px / w).sqrt()
                * ((side_max[1] - far[1] * h) / h).clamp(0.15, 0.9);
            if best
                .as_ref()
                .is_none_or(|(best_score, _, _)| score > *best_score)
            {
                best = Some((
                    score,
                    proposed,
                    [base_index, side_index, usize::MAX, usize::MAX],
                ));
            }
        }
    }
    best
}

fn hough_candidates(
    pixels: &[(f64, f64)],
    width: usize,
    height: usize,
    min_votes: u32,
    max_lines: usize,
    rho_window: i32,
) -> Vec<Line> {
    let bins = (width as f64).hypot(height as f64).ceil() as usize + 3;
    let stride = bins * 2 + 1;
    let mut votes = vec![0_u32; ANGLES * stride];
    let trig: Vec<_> = (0..ANGLES)
        .map(|a| (a as f64).to_radians().sin_cos())
        .collect();
    for &(x, y) in pixels {
        for (angle, &(s, c)) in trig.iter().enumerate() {
            let r = ((x * c + y * s) * 0.5).round() as isize + bins as isize;
            if (0..stride as isize).contains(&r) {
                votes[angle * stride + r as usize] += 1;
            }
        }
    }
    let mut lines = Vec::new();
    for _ in 0..max_lines {
        let Some((idx, &count)) = votes.iter().enumerate().max_by_key(|(_, v)| *v) else {
            break;
        };
        if count < min_votes {
            break;
        }
        let theta = idx / stride;
        let rho = (idx % stride) as i32 - bins as i32;
        lines.push(Line {
            theta,
            rho,
            votes: count,
        });
        for da in -4..=4 {
            let raw = theta as i32 + da;
            let a = raw.rem_euclid(180) as usize;
            let center = if !(0..180).contains(&raw) { -rho } else { rho };
            for dr in -rho_window..=rho_window {
                let r = center + dr + bins as i32;
                if (0..stride as i32).contains(&r) {
                    votes[a * stride + r as usize] = 0;
                }
            }
        }
    }
    lines
}

fn tape_pixels(rgb: &[u8], width: usize, height: usize, family: usize) -> Vec<(f64, f64)> {
    let chroma = |i: usize| {
        let [r, g, b] = [rgb[i] as i32, rgb[i + 1] as i32, rgb[i + 2] as i32];
        match family {
            0 => b - r,
            1 => g - r.max(b),
            2 => r - g.max(b),
            _ => r.min(g) - b,
        }
    };
    let mut pixels = Vec::new();
    for y in (2..height - 2).step_by(2) {
        for x in (2..width - 2).step_by(2) {
            let i = (y * width + x) * 3;
            let value = chroma(i);
            if value < if family >= 2 { 35 } else { 12 } {
                continue;
            }
            if family == 0 && rgb[i + 2].saturating_add(12) < rgb[i + 1] {
                continue;
            }
            let d = 8.min(x).min(y).min(width - 1 - x).min(height - 1 - y);
            let neighbor = [i - d * 3, i + d * 3, i - d * width * 3, i + d * width * 3]
                .iter()
                .map(|&j| chroma(j))
                .min()
                .unwrap_or(value);
            if value >= neighbor + 9 {
                pixels.push((x as f64, y as f64));
            }
        }
    }
    pixels
}

fn at_x(line: Line, x: f64, width: f64, height: f64) -> Option<f64> {
    let (s, c) = (line.theta as f64).to_radians().sin_cos();
    (s.abs() > 0.2).then(|| (line.rho as f64 * 2.0 - x * width * c) / (s * height))
}

fn at_y(line: Line, y: f64, width: f64, height: f64) -> Option<f64> {
    let (s, c) = (line.theta as f64).to_radians().sin_cos();
    (c.abs() > 0.2).then(|| (line.rho as f64 * 2.0 - y * height * s) / (c * width))
}

fn observed_net(
    lines: &[Line],
    pixels: &[(f64, f64)],
    court: [[f64; 2]; 4],
    w: f64,
    h: f64,
) -> Option<[[f64; 2]; 2]> {
    let [left, right] = CourtTransform::new(court).ok()?.zones()?.ground_divider;
    let mid_y = (left[1] + right[1]) * 0.5;
    let ground_width = (right[0] - left[0]).abs();
    let slope = (right[1] - left[1]) * h / ((right[0] - left[0]) * w);
    if !slope.is_finite() {
        return None;
    }
    let mut candidates = Vec::new();
    for &line in lines {
        let Some((lo, hi, count)) = line_support(line, pixels) else {
            continue;
        };
        let x0 = lo[0] / w;
        let x1 = hi[0] / w;
        let Some(y0) = at_x(line, x0, w, h) else {
            continue;
        };
        let Some(y1) = at_x(line, x1, w, h) else {
            continue;
        };
        let center = (y0 + y1) * 0.5;
        let line_slope = (y1 - y0) * h / ((x1 - x0) * w);
        if x1 - x0 < ground_width * 0.68
            || x1 - x0 < 0.2
            || center > mid_y + 0.035
            || center < mid_y - 0.30
            || (line_slope - slope).abs() > 0.32
            || x0 > left[0].min(right[0]) + 0.13
            || x1 < left[0].max(right[0]) - 0.13
        {
            continue;
        }
        candidates.push((count, center, [[x0, y0], [x1, y1]]));
    }
    let strongest = candidates.iter().map(|c| c.0).max()?;
    candidates
        .into_iter()
        .filter(|c| c.0 * 3 >= strongest * 2)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|c| c.2)
}

fn line_intersection(a: [[f64; 2]; 2], b: [[f64; 2]; 2]) -> Option<[f64; 2]> {
    let d = [a[1][0] - a[0][0], a[1][1] - a[0][1]];
    let e = [b[1][0] - b[0][0], b[1][1] - b[0][1]];
    let det = d[0] * e[1] - d[1] * e[0];
    if det.abs() < 1e-8 {
        return None;
    }
    let offset = [b[0][0] - a[0][0], b[0][1] - a[0][1]];
    let t = (offset[0] * e[1] - offset[1] * e[0]) / det;
    let point = [a[0][0] + t * d[0], a[0][1] + t * d[1]];
    point
        .iter()
        .all(|v| v.is_finite() && (-0.5..=1.5).contains(v))
        .then_some(point)
}

fn net_ground_line(top: [[f64; 2]; 2], bottom: [[f64; 2]; 2]) -> Option<[[f64; 2]; 2]> {
    const NET_HEIGHT_M: f64 = 2.43;
    const NET_MESH_M: f64 = 1.0;
    let plane = CourtTransform::new([bottom[0], top[0], top[1], bottom[1]]).ok()?;
    let x = -COURT_LENGTH_M / 2.0 - COURT_LENGTH_M * (NET_HEIGHT_M - NET_MESH_M) / NET_MESH_M;
    let ground = [
        plane.floor_to_image([x, -COURT_WIDTH_M / 2.0])?,
        plane.floor_to_image([x, COURT_WIDTH_M / 2.0])?,
    ];
    let top_width = top[1][0] - top[0][0];
    let bottom_width = bottom[1][0] - bottom[0][0];
    let ground_width = ground[1][0] - ground[0][0];
    if !(0.55..=1.45).contains(&(ground_width / bottom_width))
        || !(0.7..=1.3).contains(&(bottom_width / top_width))
        || ground
            .iter()
            .zip(bottom)
            .any(|(g, b)| g[1] <= b[1] || g[1] - b[1] > 0.35 || (g[0] - b[0]).abs() > 0.25)
    {
        return None;
    }
    Some(ground)
}

fn far_from_net_ground(court: [[f64; 2]; 4], ground: [[f64; 2]; 2]) -> Option<[[f64; 2]; 4]> {
    let [nl, fl, fr, nr] = court;
    let ml = line_intersection([nl, fl], ground)?;
    let mr = line_intersection([nr, fr], ground)?;
    let mid_width = mr[0] - ml[0];
    let tape_width = ground[1][0] - ground[0][0];
    let center_offset = ((ml[0] + mr[0]) - (ground[0][0] + ground[1][0])).abs() * 0.5;
    if mid_width < 0.15
        || center_offset > tape_width * 0.12
        || !(0.90..=1.30).contains(&(tape_width / mid_width))
        || ml[1] >= nl[1] - 0.08
        || mr[1] >= nr[1] - 0.08
    {
        return None;
    }
    let half = CourtTransform::new([nl, ml, mr, nr]).ok()?;
    let far_x = COURT_LENGTH_M * 1.5;
    let far = [
        half.floor_to_image([far_x, -COURT_WIDTH_M / 2.0])?,
        half.floor_to_image([far_x, COURT_WIDTH_M / 2.0])?,
    ];
    if far[0][1] >= ml[1] - 0.025
        || far[1][1] >= mr[1] - 0.025
        || far[1][0] - far[0][0] < 0.10
        || far[0][1] < 0.04
        || far[1][1] < 0.04
    {
        return None;
    }
    let result = [nl, far[0], far[1], nr];
    CourtTransform::new(result).ok()?;
    Some(result)
}

#[derive(Clone, Copy)]
struct NetGeometry {
    top: [[f64; 2]; 2],
    ground: [[f64; 2]; 2],
    score: f64,
}

fn net_hypotheses(lines: &[Line], pixels: &[(f64, f64)], w: f64, h: f64) -> Vec<NetGeometry> {
    let tapes: Vec<_> = lines
        .iter()
        .filter_map(|&line| {
            let (lo, hi, count) = line_support(line, pixels)?;
            let (x0, x1) = (lo[0] / w, hi[0] / w);
            let (y0, y1) = (at_x(line, x0, w, h)?, at_x(line, x1, w, h)?);
            let span = x1 - x0;
            let center = (y0 + y1) * 0.5;
            (span >= 0.2
                && (0.06..=0.75).contains(&center)
                && ((y1 - y0) * h / (span * w)).abs() <= 0.35)
                .then_some(([[x0, y0], [x1, y1]], count))
        })
        .collect();
    let mut hypotheses = Vec::new();
    for &(top, top_count) in &tapes {
        let span = top[1][0] - top[0][0];
        let top_y = |x: f64| top[0][1] + (x - top[0][0]) * (top[1][1] - top[0][1]) / span;
        for &(bottom, count) in &tapes {
            let [[x0, y0], [x1, y1]] = bottom;
            if !(0.72..=1.25).contains(&((x1 - x0) / span))
                || (x0 - top[0][0]).abs() > 0.12
                || (x1 - top[1][0]).abs() > 0.12
            {
                continue;
            }
            let (gap0, gap1) = (y0 - top_y(x0), y1 - top_y(x1));
            let gap_ratio = (gap0 + gap1) * 0.5 * h / (span * w);
            if !(0.045..=0.28).contains(&gap_ratio)
                || gap0 < 0.012
                || gap1 < 0.012
                || (gap0 - gap1).abs() > (gap0 + gap1) * 0.22
            {
                continue;
            }
            let Some(ground) = net_ground_line(top, bottom) else {
                continue;
            };
            let slope_error = (gap0 - gap1).abs() * h;
            let score = top_count.min(count) as f64 * span * ((x1 - x0) / span).min(1.0)
                / (1.0 + slope_error / (span * w) * 12.0);
            hypotheses.push(NetGeometry { top, ground, score });
        }
    }
    hypotheses.sort_by(|a, b| b.score.total_cmp(&a.score));
    hypotheses
}

fn best_net_for_court(
    court: [[f64; 2]; 4],
    nets: &[NetGeometry],
) -> Option<(NetGeometry, [[f64; 2]; 4], f64)> {
    let strongest = nets.first()?.score;
    nets.iter()
        .filter_map(|&net| {
            let recovered = far_from_net_ground(court, net.ground)?;
            let [left, right] = CourtTransform::new(recovered).ok()?.zones()?.ground_divider;
            let width = right[0] - left[0];
            let net_width = net.ground[1][0] - net.ground[0][0];
            let center_error = ((left[0] + right[0]) - (net.ground[0][0] + net.ground[1][0])).abs()
                * 0.5
                / net_width;
            let width_error = (net_width / width - 1.08).abs();
            let fit = net.score / strongest / (1.0 + center_error * 8.0 + width_error * 3.0);
            Some((net, recovered, fit))
        })
        .max_by(|a, b| a.2.total_cmp(&b.2))
}

#[derive(Clone, Copy)]
struct ColoredCourt {
    score: f64,
    rank: f64,
    court: [[f64; 2]; 4],
    inferred: bool,
    net: Option<[[f64; 2]; 2]>,
}

fn side_evidence(
    line: Line,
    pixels: &[(f64, f64)],
    height: f64,
    min_span: usize,
) -> Option<(f64, f64, usize)> {
    let (sin, cos) = (line.theta as f64).to_radians().sin_cos();
    let mut bins = [0_usize; 64];
    for &(x, y) in pixels {
        if (x * cos + y * sin - line.rho as f64 * 2.0).abs() <= 3.0 {
            bins[(y / height * 64.0) as usize] += 1;
        }
    }
    let mut groups = Vec::new();
    let mut current: Option<(usize, usize, usize)> = None;
    for (i, &count) in bins.iter().enumerate() {
        if count < 3 {
            continue;
        }
        if let Some((start, end, total)) = current {
            if i - end <= 6 {
                current = Some((start, i, total + count));
                continue;
            }
            groups.push((start, end, total));
        }
        current = Some((i, i, count));
    }
    groups.extend(current);
    let (start, end, count) = groups.into_iter().max_by_key(|g| g.2)?;
    (end - start >= min_span && count >= 12).then_some((
        start as f64 / 64.0,
        (end + 1) as f64 / 64.0,
        count,
    ))
}

fn colored_perimeter(
    pixels: &[(f64, f64)],
    side_pixels: &[(f64, f64)],
    lines: &[Line],
    width: usize,
    height: usize,
    nets: &[NetGeometry],
) -> Option<ColoredCourt> {
    let (w, h) = (width as f64, height as f64);
    let supported: Vec<_> = lines
        .iter()
        .copied()
        .filter_map(|line| {
            let (lo, hi, count) = line_support(line, pixels)?;
            Some((line, lo, hi, count))
        })
        .collect();
    let sides: Vec<_> = supported
        .iter()
        .filter_map(|&(line, _, _, _)| {
            side_evidence(line, side_pixels, h, if nets.is_empty() { 7 } else { 2 })
                .map(|(start, end, count)| (line, start, count, end - start >= 8.0 / 64.0))
        })
        .collect();
    let mut best: Option<ColoredCourt> = None;
    for &(near, nlo, nhi, ncount) in &supported {
        let Some(ny) = at_x(near, 0.5, w, h) else {
            continue;
        };
        if !(0.48..=1.04).contains(&ny) || (nhi[0] - nlo[0]) < w * 0.22 {
            continue;
        }
        for &(left, ly, lcount, lstrong) in &sides {
            let Some(lx) = at_y(left, ny, w, h) else {
                continue;
            };
            if lx > 0.38 {
                continue;
            }
            for &(right, ry, rcount, rstrong) in &sides {
                let Some(rx) = at_y(right, ny, w, h) else {
                    continue;
                };
                if rx < 0.62 {
                    continue;
                }
                let Some(nl) = intersections(near, left, w, h) else {
                    continue;
                };
                let Some(nr) = intersections(near, right, w, h) else {
                    continue;
                };
                if nr[0] - nl[0] < 0.46 || (nl[1] - nr[1]).abs() > 0.22 {
                    continue;
                }

                let full_side_evidence =
                    lstrong && rstrong && (ly - ry).abs() <= 0.18 && ly.max(ry) <= ny - 0.15;
                let far_candidates = supported.iter().filter_map(|&(far, flo, fhi, fcount)| {
                    if !full_side_evidence {
                        return None;
                    }
                    let fy = at_x(far, 0.5, w, h)?;
                    if fy > ny - 0.17
                        || fy < 0.05
                        || (fy - (ly + ry) * 0.5).abs() > 0.15
                        || fhi[0] - flo[0] < w * 0.12
                    {
                        return None;
                    }
                    let fl = intersections(far, left, w, h)?;
                    let fr = intersections(far, right, w, h)?;
                    if fr[0] - fl[0] < 0.15 || fr[0] - fl[0] > nr[0] - nl[0] + 0.12 {
                        return None;
                    }
                    if flo[0] / w < fl[0] - 0.18 || fhi[0] / w > fr[0] + 0.18 {
                        return None;
                    }
                    Some((fl, fr, fcount as f64, false))
                });
                let guide_y = ny - 0.18;
                let inferred = (!nets.is_empty())
                    .then(|| at_y(left, guide_y, w, h).zip(at_y(right, guide_y, w, h)))
                    .flatten()
                    .map(|(x0, x1)| ([x0, guide_y], [x1, guide_y], 0.0, true));
                for (fl, fr, fcount, inferred) in far_candidates.chain(inferred) {
                    if fr[0] - fl[0] < 0.15
                        || fr[0] - fl[0] > nr[0] - nl[0] + 0.12
                        || fl[1].max(fr[1]) > ny - 0.17
                    {
                        continue;
                    }
                    let court = [nl, fl, fr, nr];
                    if CourtTransform::new(court).is_err() {
                        continue;
                    }
                    let paired = best_net_for_court(court, nets);
                    if inferred && paired.is_none() {
                        continue;
                    }
                    let (court, inferred, net, fit) = if let Some((net, recovered, fit)) = paired {
                        let disagreement = (1..=2).any(|i| {
                            (court[i][0] - recovered[i][0]).hypot(court[i][1] - recovered[i][1])
                                > 0.06
                        });
                        let corrected = inferred || disagreement;
                        (
                            if corrected { recovered } else { court },
                            corrected,
                            Some(net.top),
                            fit,
                        )
                    } else {
                        (court, inferred, None, 0.0)
                    };
                    let score = (ncount.min(lcount).min(rcount) as f64 * 2.0
                        + (ncount + lcount + rcount) as f64
                        + if inferred { 0.0 } else { fcount * 2.0 })
                        * (ny - (court[1][1] + court[2][1]) * 0.5)
                        * if inferred { 0.62 } else { 1.0 };
                    let rank = score * (1.0 + 2.0 * fit);
                    if best.as_ref().is_none_or(|b| {
                        (net.is_some() && b.net.is_none())
                            || (net.is_some() == b.net.is_some() && rank > b.rank)
                    }) {
                        best = Some(ColoredCourt {
                            score,
                            rank,
                            court,
                            inferred,
                            net,
                        });
                    }
                }
            }
        }
    }
    best
}

fn detect_colored(rgb: &[u8], width: usize, height: usize) -> Option<CourtDetection> {
    let pixels = tape_pixels(rgb, width, height, 3);
    let lines = if pixels.len() >= 30 && pixels.len() < width * height / 10 {
        hough_candidates(
            &pixels,
            width,
            height,
            (width.min(height) as f64 * 0.035).max(12.0) as u32,
            28,
            4,
        )
    } else {
        Vec::new()
    };
    let nets = net_hypotheses(&lines, &pixels, width as f64, height as f64);
    let mut best: Option<(ColoredCourt, usize)> = None;
    for family in 0..3 {
        let perimeter_pixels = tape_pixels(rgb, width, height, family);
        if perimeter_pixels.len() < 65 || perimeter_pixels.len() > width * height / 10 {
            continue;
        }
        let mut perimeter_lines = hough_candidates(
            &perimeter_pixels,
            width,
            height,
            (width.min(height) as f64 * 0.035).max(12.0) as u32,
            28,
            4,
        );
        let guided_pixels = nets.first().map(|strongest| {
            let [[x0, y0], [x1, y1]] = strongest.ground;
            perimeter_pixels
                .iter()
                .copied()
                .filter(|&(x, y)| {
                    let x = x / width as f64;
                    let floor_y = y0 + (x - x0) * (y1 - y0) / (x1 - x0);
                    y / height as f64 >= floor_y - 0.035
                })
                .collect::<Vec<_>>()
        });
        if let Some(guided) = &guided_pixels {
            let guided_lines = hough_candidates(
                guided,
                width,
                height,
                (width.min(height) as f64 * 0.018).max(10.0) as u32,
                48,
                4,
            );
            for line in guided_lines {
                if !perimeter_lines
                    .iter()
                    .any(|&old| parallel_gap(old, line, 0) == Some(0))
                {
                    perimeter_lines.push(line);
                }
            }
        }
        let side_pixels = guided_pixels.as_deref().unwrap_or(&perimeter_pixels);
        if let Some(candidate) = colored_perimeter(
            &perimeter_pixels,
            side_pixels,
            &perimeter_lines,
            width,
            height,
            &nets,
        ) {
            if best.as_ref().is_none_or(|(b, count)| {
                let both_paired = candidate.net.is_some() == b.net.is_some();
                (candidate.net.is_some() && b.net.is_none())
                    || (both_paired
                        && ((!candidate.inferred && b.inferred)
                            || (candidate.inferred == b.inferred
                                && candidate.rank / perimeter_pixels.len() as f64
                                    > b.rank / *count as f64)))
            }) {
                best = Some((candidate, perimeter_pixels.len()));
            }
        }
    }
    let (candidate, pixel_count) = best?;
    let net = candidate.net.or_else(|| {
        observed_net(
            &lines,
            &pixels,
            candidate.court,
            width as f64,
            height as f64,
        )
    });
    Some(CourtDetection {
        court: candidate.court,
        net,
        confidence: (candidate.score / pixel_count as f64)
            .clamp(0.10, if candidate.inferred { 0.28 } else { 0.95 }),
        frames_considered: 1,
        inferred: candidate.inferred,
    })
}

/// Detect painted court lines; when incomplete, suggest a low-confidence
/// geometry-prior extrapolation rather than requiring four visible boundaries.
pub fn detect_frame(rgb: &[u8], width: usize, height: usize) -> Option<CourtDetection> {
    if width < 96 || height < 72 || rgb.len() != width.checked_mul(height)?.checked_mul(3)? {
        return None;
    }
    if let Some(found) = detect_colored(rgb, width, height) {
        return Some(found);
    }
    let mut pixels = Vec::new();
    // Thin the chromaticity-filtered line mask to avoid thick painted lines
    // generating multiple nearly identical Hough peaks.
    for y in (6..height - 6).step_by(2) {
        for x in (6..width - 6).step_by(2) {
            let i = (y * width + x) * 3;
            let (r, g, b) = (rgb[i], rgb[i + 1], rgb[i + 2]);
            let max = r.max(g).max(b);
            let min = r.min(g).min(b);
            if min < 120 || max - min > 68 {
                continue;
            }
            let left = (y * width + x - 6) * 3;
            let right = (y * width + x + 6) * 3;
            let above = ((y - 6) * width + x) * 3;
            let below = ((y + 6) * width + x) * 3;
            let luma = |offset: usize| {
                (rgb[offset] as u16 + rgb[offset + 1] as u16 + rgb[offset + 2] as u16) / 3
            };
            let local = luma(left)
                .min(luma(right))
                .min(luma(above))
                .min(luma(below));
            if (min as u16) < local + 22 {
                continue;
            }
            pixels.push((x as f64, y as f64));
        }
    }
    if pixels.len() < 65 || pixels.len() > width * height / 6 {
        return None;
    }
    let min_votes = ((width.min(height) as f64) * 0.075).round().max(16.0) as u32;
    let lines = hough_candidates(&pixels, width, height, min_votes, 40, 5);
    if lines.len() < 2 {
        return None;
    }
    let mut best: Option<(f64, [[f64; 2]; 4], [usize; 4])> = None;
    // Select two distinct line families. Require each pair to be spatially
    // separated, each corner to be finite, and a plausible quadrilateral.
    for a in 0..lines.len() {
        for b in a + 1..lines.len() {
            let first = [lines[a], lines[b]];
            let Some(gap) = parallel_gap(first[0], first[1], 32) else {
                continue;
            };
            if gap < 6 {
                continue;
            }
            for c in 0..lines.len() {
                if c == a || c == b {
                    continue;
                }
                for d in c + 1..lines.len() {
                    if d == a || d == b {
                        continue;
                    }
                    let second = [lines[c], lines[d]];
                    let Some(gap) = parallel_gap(second[0], second[1], 32) else {
                        continue;
                    };
                    if gap < 6 {
                        continue;
                    }
                    let cross = (first[0].theta as i32 - second[0].theta as i32).abs();
                    if !(22..=158).contains(&cross) {
                        continue;
                    }
                    let Some(p0) = intersections(first[0], second[0], width as f64, height as f64)
                    else {
                        continue;
                    };
                    let Some(p1) = intersections(first[0], second[1], width as f64, height as f64)
                    else {
                        continue;
                    };
                    let Some(p2) = intersections(first[1], second[1], width as f64, height as f64)
                    else {
                        continue;
                    };
                    let Some(p3) = intersections(first[1], second[0], width as f64, height as f64)
                    else {
                        continue;
                    };
                    let corners = [p0, p1, p2, p3];
                    if CourtTransform::new(corners).is_err() {
                        continue;
                    }
                    let area = (0..4)
                        .map(|k| {
                            let p = corners[k];
                            let q = corners[(k + 1) % 4];
                            p[0] * q[1] - q[0] * p[1]
                        })
                        .sum::<f64>()
                        .abs()
                        * 0.5;
                    if !(0.055..=1.25).contains(&area) {
                        continue;
                    }
                    // Reject implausibly narrow quadrilaterals.
                    let lengths: Vec<f64> = (0..4)
                        .map(|k| {
                            let p = corners[k];
                            let q = corners[(k + 1) % 4];
                            (p[0] - q[0]).hypot(p[1] - q[1])
                        })
                        .collect();
                    if lengths.iter().any(|l| *l < 0.11) {
                        continue;
                    }
                    let offscreen = corners
                        .iter()
                        .flatten()
                        .map(|v| (-*v).max(*v - 1.0).max(0.0))
                        .sum::<f64>();
                    let support = first
                        .iter()
                        .chain(second.iter())
                        .map(|l| l.votes as f64)
                        .sum::<f64>();
                    let score = support * area.sqrt() / (1.0 + offscreen * 3.0);
                    if best.as_ref().is_none_or(|(s, _, _)| score > *s) {
                        best = Some((score, corners, [a, b, c, d]));
                    }
                }
            }
        }
    }
    let inferred = best.is_none();
    let (score, court, selected) = match best {
        Some(found) => found,
        None => infer_partial_court(&lines, &pixels, width, height)?,
    };
    let court = canonical_court(court);
    CourtTransform::new(court).ok()?;
    // An inferred shape must never be presented with full confidence.
    let confidence = if inferred {
        (0.12 + score / pixels.len() as f64 * 0.14).min(0.28)
    } else {
        (score / (pixels.len() as f64 * 0.85)).clamp(0.0, 1.0)
    };
    if confidence < 0.10 {
        return None;
    }
    let net = lines
        .iter()
        .enumerate()
        .filter(|(index, _)| !selected.contains(index))
        .map(|(_, line)| line)
        .filter(|l| (l.theta as i32 - 90).abs() <= 18)
        .filter_map(|l| {
            let t = (l.theta as f64).to_radians();
            let y0 = (l.rho as f64 * 2.0) / (t.sin() * height as f64);
            let y1 = (l.rho as f64 * 2.0 - (width as f64) * t.cos()) / (t.sin() * height as f64);
            let avg = (y0 + y1) * 0.5;
            (avg > 0.10
                && avg < 0.72
                && (y0 - y1).abs() < 0.3
                && (-0.5..=1.5).contains(&y0)
                && (-0.5..=1.5).contains(&y1))
            .then_some((l.votes, [[0.0, y0], [1.0, y1]]))
        })
        .max_by_key(|(votes, _)| *votes)
        .map(|(_, line)| line);
    Some(CourtDetection {
        court,
        net,
        confidence,
        frames_considered: 1,
        inferred,
    })
}

/// Match all cyclic corner rotations and both windings before consensus.
pub fn combine_frames(frames: &[CourtDetection]) -> Option<CourtDetection> {
    combine_frames_with_support(frames, 3)
}

/// Two corroborating frames are usable as a low-confidence *manual* suggestion.
pub fn combine_frames_advisory(frames: &[CourtDetection]) -> Option<CourtDetection> {
    let mut result = combine_frames_with_support(frames, 2)?;
    result.confidence *= 0.65;
    Some(result)
}

fn align_to(reference: [[f64; 2]; 4], candidate: [[f64; 2]; 4]) -> Option<[[f64; 2]; 4]> {
    let mut best: Option<(f64, [[f64; 2]; 4])> = None;
    for reverse in [false, true] {
        for shift in 0..4 {
            let aligned: [[f64; 2]; 4] = std::array::from_fn(|i| {
                candidate[if reverse {
                    (shift + 4 - i) % 4
                } else {
                    (shift + i) % 4
                }]
            });
            let distances: [f64; 4] = std::array::from_fn(|i| {
                (reference[i][0] - aligned[i][0]).hypot(reference[i][1] - aligned[i][1])
            });
            if distances.iter().all(|&d| d < 0.09) {
                let error = distances.iter().sum::<f64>();
                if best.as_ref().is_none_or(|(score, _)| error < *score) {
                    best = Some((error, aligned));
                }
            }
        }
    }
    best.map(|(_, corners)| corners)
}

fn combine_frames_with_support(
    frames: &[CourtDetection],
    min_support: usize,
) -> Option<CourtDetection> {
    if frames.len() < min_support {
        return None;
    }
    let mut best_group: Vec<([[f64; 2]; 4], &CourtDetection)> = Vec::new();
    for reference in frames {
        let group: Vec<_> = frames
            .iter()
            .filter_map(|candidate| {
                align_to(reference.court, candidate.court).map(|aligned| (aligned, candidate))
            })
            .collect();
        if group.len() > best_group.len() {
            best_group = group;
        }
    }
    if best_group.len() < min_support || best_group.len() * 2 < frames.len() {
        return None;
    }
    let mut court = [[0.; 2]; 4];
    for i in 0..4 {
        for j in 0..2 {
            let mut v: Vec<_> = best_group.iter().map(|(c, _)| c[i][j]).collect();
            v.sort_by(f64::total_cmp);
            court[i][j] = v[v.len() / 2];
        }
    }
    let court = canonical_court(court);
    CourtTransform::new(court).ok()?;
    let net_candidates: Vec<_> = best_group.iter().filter_map(|(_, d)| d.net).collect();
    let net = if net_candidates.len() * 2 >= best_group.len() && net_candidates.len() >= 2 {
        let mut supported = Vec::new();
        for reference in &net_candidates {
            let group: Vec<_> = net_candidates
                .iter()
                .filter(|candidate| {
                    reference
                        .iter()
                        .zip(candidate.iter())
                        .all(|(a, b)| (a[0] - b[0]).hypot(a[1] - b[1]) < 0.07)
                })
                .copied()
                .collect();
            if group.len() > supported.len() {
                supported = group;
            }
        }
        if supported.len() >= 2 && supported.len() * 2 >= best_group.len() {
            supported.sort_by(|a, b| a[0][1].total_cmp(&b[0][1]));
            Some(supported[supported.len() / 2])
        } else {
            None
        }
    } else {
        None
    };
    let confidence = best_group.iter().map(|(_, f)| f.confidence).sum::<f64>()
        / best_group.len() as f64
        * (best_group.len() as f64 / frames.len() as f64);
    Some(CourtDetection {
        court,
        net,
        confidence,
        frames_considered: frames.len(),
        inferred: best_group.iter().any(|(_, d)| d.inferred),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn net_geometry_fixture(misleading_far_line: bool, bottom_visible: bool) -> Vec<u8> {
        const W: usize = 360;
        const H: usize = 640;
        let mut rgb = [178, 162, 136].repeat(W * H);
        let mut paint = |a: [i32; 2], b: [i32; 2], color: [u8; 3]| {
            for step in 0..=1000 {
                let x = a[0] + (b[0] - a[0]) * step / 1000;
                let y = a[1] + (b[1] - a[1]) * step / 1000;
                for dy in -2..=2 {
                    for dx in -2..=2 {
                        let (x, y) = (x + dx, y + dy);
                        if x >= 0 && y >= 0 && x < W as i32 && y < H as i32 {
                            let i = (y as usize * W + x as usize) * 3;
                            rgb[i..i + 3].copy_from_slice(&color);
                        }
                    }
                }
            }
        };
        let blue = [48, 86, 126];
        let yellow = [191, 157, 26];
        paint([-70, 610], [430, 610], blue);
        paint([75, 275], [-5, 460], blue);
        paint([285, 275], [365, 460], blue);
        paint([55, 185], [305, 185], yellow);
        if misleading_far_line {
            paint([75, 275], [285, 275], blue);
        }
        if bottom_visible {
            paint([63, 216], [297, 216], yellow);
        }
        rgb
    }

    fn short_sideline_fixture() -> Vec<u8> {
        let mut rgb = net_geometry_fixture(false, true);
        for y in 0..590 {
            for x in 0..360 {
                let i = (y * 360 + x) * 3;
                let visible = if x < 180 {
                    (305..=345).contains(&y)
                } else {
                    (405..=445).contains(&y)
                };
                if rgb[i..i + 3] == [48, 86, 126] && !visible {
                    rgb[i..i + 3].copy_from_slice(&[178, 162, 136]);
                }
            }
        }
        rgb
    }

    #[test]
    fn short_sideline_fragments_at_different_depths_recover_hidden_far_boundary() {
        check_net_geometry(short_sideline_fixture());
    }

    #[test]
    fn net_guidance_excludes_blue_background_structures_from_sideline_search() {
        let mut rgb = short_sideline_fixture();
        for y in 10..145 {
            for x in 3..357 {
                if (y + x / 5) % 17 < 3 || (y + x / 3) % 23 < 3 {
                    let i = (y * 360 + x) * 3;
                    rgb[i..i + 3].copy_from_slice(&[48, 86, 126]);
                }
            }
        }
        check_net_geometry(rgb);
    }

    #[test]
    fn net_ground_rejects_laterally_shifted_sidelines() {
        let ground = [[0.15, 0.40], [0.85, 0.40]];
        let shifted = [[0.05, 0.90], [0.45, 0.20], [1.00, 0.20], [1.05, 0.90]];
        assert!(far_from_net_ground(shifted, ground).is_none());
    }

    #[test]
    fn missing_far_line_is_reconstructed_from_net_plane_not_visible_side_end() {
        check_net_geometry(net_geometry_fixture(false, true));
    }

    #[test]
    fn misleading_cross_line_cannot_override_net_geometry() {
        check_net_geometry(net_geometry_fixture(true, true));
    }

    #[test]
    fn top_tape_alone_cannot_reconstruct_hidden_far_line() {
        let rgb = net_geometry_fixture(false, false);
        assert!(detect_frame(&rgb, 360, 640).is_none());
    }

    fn check_net_geometry(rgb: Vec<u8>) {
        let result =
            detect_frame(&rgb, 360, 640).expect("court supported by three boundaries and net");
        assert!(result.inferred);
        let expected = [
            [-70.0 / 360.0, 610.0 / 640.0],
            [120.0 / 360.0, 170.0 / 640.0],
            [240.0 / 360.0, 170.0 / 640.0],
            [430.0 / 360.0, 610.0 / 640.0],
        ];
        for (got, want) in result.court.iter().zip(expected) {
            assert!(
                (got[0] - want[0]).hypot(got[1] - want[1]) < 0.055,
                "court={:?}",
                result.court
            );
        }
        let zones = CourtTransform::new(result.court).unwrap().zones().unwrap();
        assert!(
            zones
                .ground_divider
                .iter()
                .all(|p| (p[1] - 255.0 / 640.0).abs() < 0.035),
            "{:?}",
            zones.ground_divider
        );
        assert!(result.net.is_some());
    }

    #[test]
    fn fragmented_blue_tape_and_yellow_net_on_sand() {
        const W: usize = 360;
        const H: usize = 640;
        let mut rgb = [178, 162, 136].repeat(W * H);
        let mut paint = |a: [i32; 2], b: [i32; 2], color: [u8; 3], gaps: bool| {
            for step in 0..=1000 {
                if gaps && (step / 110) % 3 == 1 {
                    continue;
                }
                let x = a[0] + (b[0] - a[0]) * step / 1000;
                let y = a[1] + (b[1] - a[1]) * step / 1000;
                for dy in -2..=2 {
                    for dx in -2..=2 {
                        let (x, y) = (x + dx, y + dy);
                        if x >= 0 && y >= 0 && x < W as i32 && y < H as i32 {
                            let i = (y as usize * W + x as usize) * 3;
                            rgb[i..i + 3].copy_from_slice(&color);
                        }
                    }
                }
            }
        };
        let blue = [48, 86, 126];
        paint([103, 210], [257, 210], blue, true);
        paint([103, 210], [-105, 616], blue, true);
        paint([257, 210], [465, 616], blue, true);
        paint([-105, 616], [465, 616], blue, true);
        paint([25, 222], [335, 211], [191, 157, 26], false);
        paint([25, 258], [335, 247], [191, 157, 26], false);
        let result = detect_frame(&rgb, W, H).expect("fragmented colored tape");
        for (actual, expected) in result.court.iter().zip([
            [-105.0 / 360.0, 616.0 / 640.0],
            [103.0 / 360.0, 210.0 / 640.0],
            [257.0 / 360.0, 210.0 / 640.0],
            [465.0 / 360.0, 616.0 / 640.0],
        ]) {
            assert!(
                (actual[0] - expected[0]).hypot(actual[1] - expected[1]) < 0.08,
                "{:?}",
                result.court
            );
        }
        let net = result.net.expect("yellow net");
        assert!(net.iter().all(|p| p[1] < 0.37), "{net:?}");
    }

    #[test]
    fn synthetic_painted_court() {
        const W: usize = 320;
        const H: usize = 180;
        let mut rgb = vec![35u8; W * H * 3];
        let mut line = |x0: i32, y0: i32, x1: i32, y1: i32| {
            for i in 0..=1000 {
                let x = x0 + (x1 - x0) * i / 1000;
                let y = y0 + (y1 - y0) * i / 1000;
                for dy in -1..=1 {
                    for dx in -1..=1 {
                        let xx = x + dx;
                        let yy = y + dy;
                        if xx >= 0 && yy >= 0 && (xx as usize) < W && (yy as usize) < H {
                            let p = (yy as usize * W + xx as usize) * 3;
                            rgb[p..p + 3].fill(245);
                        }
                    }
                }
            }
        };
        line(35, 35, 275, 35);
        line(275, 35, 275, 155);
        line(275, 155, 35, 155);
        line(35, 155, 35, 35);
        line(15, 86, 305, 86); // net top cable, distinct from outer court
        let detection = detect_frame(&rgb, W, H).expect("painted court");
        assert!(
            detection.net.is_some(),
            "separate net cable should be found"
        );
    }
    #[test]
    fn dim_thick_court_lines_survive_higher_resolution() {
        const W: usize = 640;
        const H: usize = 360;
        let mut rgb = vec![40u8; W * H * 3];
        let mut paint = |x0: i32, y0: i32, x1: i32, y1: i32| {
            for i in 0..=1000 {
                let x = x0 + (x1 - x0) * i / 1000;
                let y = y0 + (y1 - y0) * i / 1000;
                for dy in -4..=4 {
                    for dx in -4..=4 {
                        let (xx, yy) = (x + dx, y + dy);
                        if xx >= 0 && yy >= 0 && (xx as usize) < W && (yy as usize) < H {
                            rgb[(yy as usize * W + xx as usize) * 3
                                ..(yy as usize * W + xx as usize) * 3 + 3]
                                .fill(190);
                        }
                    }
                }
            }
        };
        paint(80, 75, 550, 80);
        paint(550, 80, 540, 305);
        paint(540, 305, 75, 305);
        paint(75, 305, 80, 75);
        assert!(detect_frame(&rgb, W, H).is_some());
    }

    #[test]
    fn no_lines_never_invents_a_court() {
        assert!(detect_frame(&vec![0; 320 * 180 * 3], 320, 180).is_none());
    }
    #[test]
    fn far_endline_and_one_sideline_offer_provisional_court() {
        const W: usize = 640;
        const H: usize = 360;
        let mut rgb = vec![38u8; W * H * 3];
        let mut paint = |x0: i32, y0: i32, x1: i32, y1: i32| {
            for step in 0..=1200 {
                let x = x0 + (x1 - x0) * step / 1200;
                let y = y0 + (y1 - y0) * step / 1200;
                for dy in -3..=3 {
                    for dx in -3..=3 {
                        let (xx, yy) = (x + dx, y + dy);
                        if xx >= 0 && yy >= 0 && xx < W as i32 && yy < H as i32 {
                            let offset = (yy as usize * W + xx as usize) * 3;
                            rgb[offset..offset + 3].fill(222);
                        }
                    }
                }
            }
        };
        // No near endline, and no right sideline at all.
        paint(120, 95, 540, 95);
        paint(120, 95, 70, 310);
        let found = detect_frame(&rgb, W, H).expect("one endline plus one sideline");
        assert!(found.inferred, "missing boundaries are extrapolations");
        assert!(found.confidence <= 0.28);
        assert!(CourtTransform::new(found.court).is_ok());
        assert!((found.court[1][1] - 95.0 / H as f64).abs() < 0.09);
        assert!((found.court[2][1] - 95.0 / H as f64).abs() < 0.09);
        assert!(found.court[0][1] > found.court[1][1] + 0.25);
    }

    #[test]
    fn fragmented_far_line_and_short_sideline_remain_usable() {
        const W: usize = 640;
        const H: usize = 360;
        let mut rgb = vec![38u8; W * H * 3];
        let mut paint = |x0: i32, y0: i32, x1: i32, y1: i32| {
            for step in 0..=1000 {
                let x = x0 + (x1 - x0) * step / 1000;
                let y = y0 + (y1 - y0) * step / 1000;
                for dy in -3..=3 {
                    for dx in -3..=3 {
                        let (xx, yy) = (x + dx, y + dy);
                        if xx >= 0 && yy >= 0 && xx < W as i32 && yy < H as i32 {
                            let offset = (yy as usize * W + xx as usize) * 3;
                            rgb[offset..offset + 3].fill(222);
                        }
                    }
                }
            }
        };
        // Players hide the middle section of the baseline, and most of the sideline.
        paint(120, 95, 235, 95);
        paint(320, 95, 540, 95);
        paint(120, 95, 105, 155);
        let found = detect_frame(&rgb, W, H).expect("fragmented line evidence");
        assert!(found.inferred, "missing boundaries must be marked inferred");
    }

    #[test]
    fn single_endline_cannot_define_a_court() {
        const W: usize = 640;
        const H: usize = 360;
        let mut rgb = vec![38u8; W * H * 3];
        for y in 90..96 {
            for x in 60..580 {
                rgb[(y * W + x) * 3..(y * W + x) * 3 + 3].fill(230);
            }
        }
        assert!(detect_frame(&rgb, W, H).is_none());
    }

    #[test]
    fn wrapped_hough_normals_have_signed_rho() {
        let a = Line {
            theta: 0,
            rho: 12,
            votes: 50,
        };
        let same = Line {
            theta: 179,
            rho: -12,
            votes: 50,
        };
        let distinct = Line {
            theta: 179,
            rho: -30,
            votes: 50,
        };
        assert_eq!(parallel_gap(a, same, 10), Some(0));
        assert_eq!(parallel_gap(a, distinct, 10), Some(18));
    }

    #[test]
    fn temporal_consensus_aligns_rotations_and_reverse_winding() {
        let c = [[0.10, 0.78], [0.24, 0.20], [0.79, 0.19], [0.92, 0.82]];
        let sample = |court| CourtDetection {
            court,
            net: Some([[0.0, 0.45], [1.0, 0.46]]),
            confidence: 0.8,
            frames_considered: 1,
            inferred: false,
        };
        let rotated = [c[1], c[2], c[3], c[0]];
        let reversed = [c[0], c[3], c[2], c[1]];
        let result = combine_frames(&[sample(c), sample(rotated), sample(reversed)]).unwrap();
        assert!(result.confidence > 0.7);
        assert_eq!(result.court, c);
        assert!(result.net.is_some());
    }

    #[test]
    fn advisory_requires_two_matching_frames() {
        let c = [[0.1, 0.8], [0.1, 0.2], [0.9, 0.2], [0.9, 0.8]];
        let sample = CourtDetection {
            court: c,
            net: None,
            confidence: 0.75,
            frames_considered: 1,
            inferred: false,
        };
        assert!(combine_frames(&[sample.clone(), sample.clone()]).is_none());
        let advisory = combine_frames_advisory(&[sample.clone(), sample]);
        assert!(advisory.is_some());
        assert!(advisory.unwrap().confidence < 0.75);
    }

    #[test]
    fn consensus_rejects_unsupported_suggestions() {
        let sample = CourtDetection {
            court: [[0.1, 0.1], [0.9, 0.1], [0.9, 0.9], [0.1, 0.9]],
            net: None,
            confidence: 0.8,
            frames_considered: 1,
            inferred: false,
        };
        assert!(combine_frames(&[sample.clone(), sample.clone()]).is_none());
        assert!(combine_frames(&[sample.clone(), sample.clone(), sample]).is_some());
    }
}
