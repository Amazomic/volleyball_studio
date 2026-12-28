use super::*;

type Point = [f64; 2];
const MAX_SHORT_FLIGHT_SPEED: f64 = 0.055;

fn distance(a: Point, b: Point) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

pub(super) fn select_observations(
    samples: &[ScoredBallSample],
    points: &mut [Option<Point>],
    scores: &mut [f32],
) -> Result<Vec<usize>, &'static str> {
    let mut blended = Vec::new();
    let mut competing = std::collections::BTreeMap::<usize, Vec<ScoredBallSample>>::new();
    for &sample in samples {
        let i = sample.frame;
        if i >= points.len() || !sample.confidence.is_finite() || !valid_point(sample.point) {
            return Err("Invalid Ball Stabilizer sample");
        }
        if let Some(point) = points[i] {
            competing
                .entry(i)
                .or_insert_with(|| {
                    vec![ScoredBallSample {
                        frame: i,
                        point,
                        confidence: scores[i],
                    }]
                })
                .push(sample);
        } else {
            points[i] = Some(sample.point);
            scores[i] = sample.confidence;
        }
    }
    for &i in competing.keys() {
        points[i] = None;
    }
    for (&i, candidates) in &competing {
        let start = i.saturating_sub(18);
        let end = (i + 19).min(points.len());
        let nearby = |j: usize| points[j].map(|p| (j as f64 - i as f64, p));
        let anchors = (start..i)
            .rev()
            .filter_map(nearby)
            .take(5)
            .chain((i + 1..end).filter_map(nearby).take(5))
            .collect::<Vec<_>>();
        let prediction = fit_projected_quadratic(anchors.iter().copied())
            .filter(|&fit| {
                anchors.len() >= 4
                    && anchors
                        .iter()
                        .all(|&(t, p)| distance(p, evaluate_projected_flight(fit, t)) < 0.025)
            })
            .map(|fit| fit[0])
            .filter(|&p| valid_point(p));
        let moving_support = |s: &ScoredBallSample| {
            let mut last = s.point;
            let mut step = None;
            for j in i + 1..=i + 5 {
                let Some(pool) = competing.get(&j) else {
                    return false;
                };
                let expected = step.map_or(last, |v: Point| [last[0] + v[0], last[1] + v[1]]);
                let Some(next) = pool
                    .iter()
                    .map(|candidate| candidate.point)
                    .min_by(|&a, &b| distance(a, expected).total_cmp(&distance(b, expected)))
                else {
                    return false;
                };
                if distance(expected, next) > if step.is_some() { 0.015 } else { 0.06 } {
                    return false;
                }
                step = Some([next[0] - last[0], next[1] - last[1]]);
                last = next;
            }
            distance(last, s.point) > 0.025
        };
        let cost = |s: &ScoredBallSample| {
            prediction.map_or_else(
                || if moving_support(s) { -0.02 } else { 0.0 },
                |p| distance(p, s.point).min(0.06),
            ) - 0.012 * f64::from(s.confidence.clamp(0.0, 1.0))
        };
        if let Some(best) = candidates.iter().min_by(|a, b| {
            cost(a)
                .total_cmp(&cost(b))
                .then_with(|| a.point[0].total_cmp(&b.point[0]))
                .then_with(|| a.point[1].total_cmp(&b.point[1]))
        }) {
            points[i] = Some(best.point);
            scores[i] = best.confidence;
            if let Some(predicted) = prediction.filter(|&p| distance(p, best.point) < 0.02) {
                let mut sum = [0.0; 2];
                let mut total = 0.0;
                for sample in candidates {
                    let error = distance(predicted, sample.point);
                    if error >= 0.02 || distance(sample.point, best.point) > 0.018 {
                        continue;
                    }
                    let weight = (0.5 + f64::from(sample.confidence.clamp(0.0, 1.0)))
                        * (1.0 - (error / 0.02).powi(2)).powi(2);
                    sum[0] += weight * sample.point[0];
                    sum[1] += weight * sample.point[1];
                    total += weight;
                }
                let mean = sum.map(|v| v / total);
                if distance(mean, best.point) > 1e-8 {
                    points[i] = Some(mean);
                    blended.push(i);
                }
            }
        }
    }
    Ok(blended)
}

#[derive(Clone, Copy)]
struct Arc {
    start: usize,
    end: usize,
    a: Point,
    b: Point,
    bend: Point,
}

impl Arc {
    fn basis(self, i: usize) -> f64 {
        let t = (i - self.start) as f64 / (self.end - self.start) as f64;
        4.0 * t * (1.0 - t)
    }
    fn at(self, i: usize) -> Point {
        let t = (i - self.start) as f64 / (self.end - self.start) as f64;
        std::array::from_fn(|k| {
            self.a[k] + t * (self.b[k] - self.a[k]) + self.basis(i) * self.bend[k]
        })
    }
    fn refine(self, raw: &[Option<Point>], scores: &[f32]) -> Self {
        let mut arc = self;
        let chord = Self {
            bend: [0.0; 2],
            ..self
        };
        let Self { start, end, .. } = self;
        for _ in 0..2 {
            let mut sum = [0.0; 2];
            let mut weight = 0.0;
            for (i, &sample) in raw.iter().enumerate().take(end).skip(start + 1) {
                let Some(p) = sample else { continue };
                let residual = distance(p, arc.at(i));
                if residual >= 0.03 {
                    continue;
                }
                let w = (1.0 - (residual / 0.03).powi(2)).powi(2)
                    * (0.5 + f64::from(scores[i].clamp(0.0, 1.0)));
                let basis = arc.basis(i);
                let q = chord.at(i);
                for k in 0..2 {
                    sum[k] += w * basis * (p[k] - q[k]);
                }
                weight += w * basis * basis;
            }
            if weight > 0.0 {
                arc.bend = sum.map(|s| s / weight);
            }
        }
        arc
    }
    fn plausible(self) -> bool {
        let scale = 8.0 / ((self.end - self.start) as f64).powi(2);
        (self.bend[0] * scale).abs() <= 0.0015
            && (-0.004..=0.0004).contains(&(self.bend[1] * scale))
    }
}

pub(super) fn reject_isolated_anchors(
    points: &mut [Option<Point>],
    raw: &[Option<Point>],
    max_step: f64,
) {
    let mut rejected = Vec::new();
    for (i, &point) in points.iter().enumerate() {
        let Some(p) = point else { continue };
        if i > 0 && points[i - 1].is_some() || points.get(i + 1).is_some_and(Option::is_some) {
            continue;
        }
        let velocity = |(a, u): (usize, Point), (b, v): (usize, Point)| {
            let dt = b as f64 - a as f64;
            [(v[0] - u[0]) / dt, (v[1] - u[1]) / dt]
        };
        let motion = |source: &[Option<Point>], radius: isize| {
            let side = |direction: isize| {
                let neighbor = |frame: usize| {
                    (1..=radius).find_map(|offset| {
                        let j = frame.checked_add_signed(direction * offset)?;
                        Some((j, source.get(j).copied().flatten()?))
                    })
                };
                let Some(near) = neighbor(i) else {
                    return (None, None);
                };
                let next = neighbor(near.0).map(|far| velocity(near, far));
                (Some(velocity((i, p), near)), next)
            };
            let (incoming, before) = side(-1);
            let (outgoing, after) = side(1);
            [before, incoming, outgoing, after]
        };
        let supported = |steps: [Option<Point>; 4]| {
            steps.windows(2).any(|pair| {
                pair[0].zip(pair[1]).is_some_and(|(a, b)| {
                    a[0].hypot(a[1]).max(b[0].hypot(b[1])) <= max_step
                        && distance(a, b) <= MAX_ENDPOINT_VELOCITY_MISMATCH
                })
            })
        };
        let steps = motion(points, FLIGHT_FIT_WINDOW as isize + 1);
        if supported(steps) {
            continue;
        }
        let fast = steps
            .into_iter()
            .flatten()
            .any(|v| v[0].hypot(v[1]) > MAX_SHORT_FLIGHT_SPEED);
        if fast || !supported(motion(raw, 4)) {
            rejected.push(i);
        }
    }
    for i in rejected {
        points[i] = None;
    }
}

pub(super) fn estimate_gap(
    motion: &mut StabilizedBallMotion,
    raw: &[Option<Point>],
    scores: &[f32],
    left: usize,
    right: usize,
    settings: BallStabilizerSettings,
) -> bool {
    let (Some(a), Some(b)) = (motion.points[left], motion.points[right]) else {
        return false;
    };
    let chord = Arc {
        start: left,
        end: right,
        a,
        b,
        bend: [0.; 2],
    };
    let arc = chord.refine(raw, scores);
    let mut support = 0;
    let mut previous = a;
    for (i, p) in raw.iter().enumerate().take(right + 1).skip(left + 1) {
        let q = arc.at(i);
        if !valid_point(q)
            || distance(previous, q) > settings.max_step_fraction.min(MAX_DISPLACEMENT_PER_FRAME)
        {
            return false;
        }
        previous = q;
        if i < right && p.is_some_and(|p| distance(p, q) <= 0.022) {
            support += 1;
        }
    }
    let missing = right - left - 1;
    if missing > 2 * FLIGHT_FIT_WINDOW && arc.bend[1] > -0.015 {
        return false;
    }
    if support < 3 || support * 3 < missing || !arc.plausible() {
        let span = (right - left) as f64;
        let step = [(b[0] - a[0]) / span, (b[1] - a[1]) / span];
        let speed = step[0].hypot(step[1]);
        let incoming = left
            .checked_sub(1)
            .and_then(|i| motion.points[i])
            .map(|p| [a[0] - p[0], a[1] - p[1]]);
        let outgoing = motion
            .points
            .get(right + 1)
            .copied()
            .flatten()
            .map(|p| [p[0] - b[0], p[1] - b[1]]);
        if distance(a, b) > MAX_DISPLACEMENT_PER_FRAME
            && !incoming
                .into_iter()
                .chain(outgoing)
                .any(|v| distance(v, step) <= MAX_ENDPOINT_VELOCITY_MISMATCH.min(speed * 0.5))
        {
            return false;
        }
        if speed > MAX_SHORT_FLIGHT_SPEED
            && incoming.into_iter().chain(outgoing).all(|v| {
                v[0] * step[0] + v[1] * step[1] < speed * (speed - MAX_ENDPOINT_VELOCITY_MISMATCH)
            })
        {
            return false;
        }
        if let Some((incoming, outgoing)) = incoming.zip(outgoing) {
            if incoming[0] * outgoing[0] >= 0.0
                && (step[0] - incoming[0])
                    .abs()
                    .min((step[0] - outgoing[0]).abs())
                    > 0.012
            {
                return false;
            }
        }
        return missing <= MAX_MISSING_BALL_FRAMES;
    }
    for i in left + 1..right {
        motion.points[i] = Some(arc.at(i));
        motion.interpolated[i] = true;
        motion.flight_refined_frames.push(i);
    }
    true
}

fn best_arc(
    raw: &[Option<Point>],
    scores: &[f32],
    left: usize,
    right: usize,
    settings: BallStabilizerSettings,
) -> Option<Arc> {
    let mut best = None;
    let mut best_score = 0.0;
    let max_step = settings.max_step_fraction.min(0.065);
    for start in left..=left + 3 {
        for end in right - 3..=right {
            if end <= start + 5 {
                continue;
            }
            let (Some(a), Some(b)) = (raw[start], raw[end]) else {
                continue;
            };
            if distance(a, raw[left]?) > max_step * (start - left) as f64
                || distance(b, raw[right]?) > max_step * (right - end) as f64
            {
                continue;
            }
            if start > left && !raw[start + 1].is_some_and(|p| distance(p, a) < 0.025)
                || end < right && !raw[end - 1].is_some_and(|p| distance(p, b) < 0.025)
            {
                continue;
            }
            let chord = Arc {
                start,
                end,
                a,
                b,
                bend: [0.0; 2],
            };
            for seed in start + 2..end - 1 {
                let Some(p) = raw[seed] else { continue };
                let base = chord.at(seed);
                let mut arc = Arc {
                    bend: std::array::from_fn(|k| (p[k] - base[k]) / chord.basis(seed)),
                    ..chord
                };
                if !arc.plausible() {
                    continue;
                }
                arc = arc.refine(raw, scores);
                if !arc.plausible()
                    || (end - start > 2 * settings.max_gap_frames && arc.bend[1] > -0.015)
                    || distance(a, b).max(distance(a, arc.at((start + end) / 2))) < 0.035
                {
                    continue;
                }
                let mut last = start;
                let mut support = 0;
                let mut score = 0.0;
                let valid = (start + 1..=end).all(|i| {
                    let q = arc.at(i);
                    if !valid_point(q)
                        || distance(arc.at(i - 1), q) > max_step
                        || i - last > settings.max_gap_frames + 1
                    {
                        return false;
                    }
                    if let Some(p) = raw[i] {
                        let error = distance(p, q);
                        if error <= 0.022 {
                            last = i;
                            support += 1;
                            score += (1.0 - (error / 0.022).powi(2))
                                * (0.6 + f64::from(scores[i].clamp(0.0, 1.0)));
                        }
                    }
                    true
                });
                if !valid || support < 6 || support * 3 < end - start || last != end {
                    continue;
                }
                score -= 0.2 * ((start - left) + (right - end)) as f64;
                if score > best_score {
                    best_score = score;
                    best = Some(arc);
                }
            }
        }
    }
    best
}

fn outgoing_arc(raw: &[Option<Point>], arc: Arc, step: f64) -> Option<Arc> {
    let start = arc.end;
    let end = start + 11;
    let window = raw.get(start..=end)?;
    let chord = Arc {
        start,
        end,
        a: arc.b,
        b: raw[end]?,
        bend: [0.0; 2],
    };
    let mut sum = [0.0; 2];
    let mut weight = 0.0;
    for (offset, &p) in window.iter().enumerate() {
        let i = start + offset;
        let q = chord.at(i);
        let point = p?;
        if distance(point, q) > 0.03 {
            return None;
        }
        let basis = chord.basis(i);
        for k in 0..2 {
            sum[k] += basis * (point[k] - q[k]);
        }
        weight += basis * basis;
    }
    let out = Arc {
        bend: sum.map(|s| s / weight),
        ..chord
    };
    let prior = arc.at(start - 1);
    let next = out.at(start + 1);
    let change = distance(next, [2.0 * arc.b[0] - prior[0], 2.0 * arc.b[1] - prior[1]]);
    if !out.plausible()
        || change < 0.009
        || distance(arc.b, out.b) < 0.035
        || !(start + 1..=end).all(|i| {
            distance(out.at(i), out.at(i - 1)) <= step
                && valid_point(out.at(i))
                && raw[i].is_some_and(|p| distance(p, out.at(i)) <= 0.022)
        })
    {
        return None;
    }
    Some(out)
}

fn short_flight(
    points: &[Option<Point>],
    left: usize,
    right: usize,
    settings: BallStabilizerSettings,
) -> Option<Arc> {
    if right - left > settings.max_gap_frames + 1 || right - left > 7 {
        return None;
    }
    let chord = Arc {
        start: left,
        end: right,
        a: points[left]?,
        b: points[right]?,
        bend: [0.0; 2],
    };
    let speed = distance(chord.a, chord.b) / (right - left) as f64;
    if !(0.003..=settings.max_step_fraction.min(MAX_SHORT_FLIGHT_SPEED)).contains(&speed) {
        return None;
    }
    let start = left - 3;
    let end = right + 3;
    let fit = fit_projected_quadratic(
        (start..=end).filter_map(|i| points[i].map(|p| ((i - start) as f64, p))),
    )?;
    let at = |i: usize| evaluate_projected_flight(fit, (i - start) as f64);
    if (start..=end).any(|i| points[i].is_some_and(|p| distance(p, at(i)) > 0.012))
        || distance(at(left), chord.a) > 0.008
        || distance(at(right), chord.b) > 0.008
    {
        return None;
    }
    let duration = (right - left) as f64;
    let arc = Arc {
        bend: fit[2].map(|v| -v * duration * duration / 4.0),
        ..chord
    };
    if !arc.plausible()
        || (left + 1..=right).any(|i| {
            !valid_point(arc.at(i))
                || distance(arc.at(i - 1), arc.at(i)) > settings.max_step_fraction
        })
    {
        return None;
    }
    Some(arc)
}

pub(super) fn recover_flights(
    raw: &[Option<Point>],
    points: &mut [Option<Point>],
    scores: &[f32],
    settings: BallStabilizerSettings,
) -> Vec<usize> {
    let mut refined = Vec::new();
    let mut prev = None;
    for right in 0..points.len() {
        if points[right].is_none() {
            continue;
        }
        let Some(left) = prev.replace(right) else {
            continue;
        };
        if points[left] != raw[left]
            || points[right] != raw[right]
            || right - left < 2
            || right - left > 4 * settings.max_gap_frames + 1
            || left < 3
            || right + 3 >= points.len()
            || points[left - 3..=left]
                .iter()
                .chain(&points[right..=right + 3])
                .any(Option::is_none)
        {
            continue;
        }
        let Some(arc) = short_flight(points, left, right, settings).or_else(|| {
            if right - left < 7 {
                return None;
            }
            best_arc(raw, scores, left, right, settings)
        }) else {
            continue;
        };
        let outgoing = if arc.end < right
            && points
                .get(right..=arc.end + 11)
                .is_some_and(|w| w.iter().all(Option::is_some))
        {
            outgoing_arc(raw, arc, settings.max_step_fraction)
        } else {
            None
        };
        for i in arc.start..=arc.end {
            let q = arc.at(i);
            if let Some(p) = raw[i].filter(|&p| distance(p, q) <= 0.005) {
                points[i] = Some(p);
            } else {
                points[i] = Some(q);
                refined.push(i);
            }
        }
        if let Some(out) = outgoing {
            for i in out.start + 1..out.end {
                let q = out.at(i);
                if raw[i].is_some_and(|p| distance(p, q) > 0.0005) {
                    points[i] = Some(q);
                    refined.push(i);
                }
            }
        }
    }
    refined
}

pub(super) fn smooth_flights(
    raw: &[Option<Point>],
    scores: &[f32],
    points: &mut [Option<Point>],
    synthetic: &mut [bool],
    settings: BallStabilizerSettings,
) -> Vec<usize> {
    const R: usize = 10;
    let protected = projected_flight_boundaries(points);
    let mut updates = Vec::new();
    for center in R..points.len().saturating_sub(R) {
        let start = center - R;
        let end = center + R;
        if !protected[center] {
            let window = center - 5..=center + 5;
            let samples = || {
                window.clone().filter_map(|i| {
                    let p = raw[i]?;
                    (distance(p, points[i]?) < 0.02).then_some((
                        i as f64 - center as f64,
                        p,
                        0.5 + f64::from(scores[i].clamp(0., 1.)),
                    ))
                })
            };
            if samples().count() == 11
                && distance(raw[center - 5].unwrap(), raw[center + 5].unwrap()) > 0.025
            {
                if let Some(fit) = weighted_quadratic(samples()) {
                    let mut previous = [0.; 2];
                    let mut reversals = 0;
                    let smooth = samples().all(|(t, p, _)| {
                        let q = evaluate_projected_flight(fit, t);
                        let error = [p[0] - q[0], p[1] - q[1]];
                        if error[0] * previous[0] + error[1] * previous[1] < -0.003_f64.powi(2) {
                            reversals += 1;
                        }
                        previous = error;
                        valid_point(q) && distance(p, q) < 0.013
                    });
                    if smooth
                        && reversals >= 7
                        && fit[2][0].abs() <= 0.00055
                        && (-0.0002..=0.00175).contains(&fit[2][1])
                        && [center - 1, center + 1].iter().all(|&i| {
                            distance(points[i].unwrap(), fit[0]) <= settings.max_step_fraction
                        })
                    {
                        updates.push((center, fit[0]));
                        continue;
                    }
                }
            }
        }
        if protected[center - 4..=center + 4].iter().any(|&v| v)
            || synthetic[center]
            || points[start..=end].iter().any(Option::is_none)
        {
            continue;
        }
        let Some(old) = points[center] else { continue };
        if distance(points[start].unwrap(), points[end].unwrap()) < 0.06 {
            continue;
        }
        let samples = || {
            (start..=end).filter_map(|i| {
                let p = raw[i]?;
                (distance(p, points[i]?) < 0.02).then_some((
                    i as f64 - center as f64,
                    p,
                    0.5 + f64::from(scores[i].clamp(0.0, 1.0)),
                ))
            })
        };
        if samples().count() < 18 {
            continue;
        }
        let Some(mut fit) = weighted_quadratic(samples()) else {
            continue;
        };
        for _ in 0..2 {
            let Some(next) = weighted_quadratic(samples().map(|(t, p, w)| {
                let residual = distance(p, evaluate_projected_flight(fit, t));
                (t, p, w / (1.0 + (residual / 0.009).powi(2)))
            })) else {
                break;
            };
            fit = next;
        }
        let kink = (center - 7..=center + 7).any(|i| {
            let (Some(a), Some(b), Some(c)) = (points[i - 3], points[i], points[i + 3]) else {
                return true;
            };
            let before = [b[0] - a[0], b[1] - a[1]];
            let after = [c[0] - b[0], c[1] - b[1]];
            let dot = before[0] * after[0] + before[1] * after[1];
            let change = [
                after[0] - before[0] - 18.0 * fit[2][0],
                after[1] - before[1] - 18.0 * fit[2][1],
            ];
            (dot < 0.7 * before[0].hypot(before[1]) * after[0].hypot(after[1])
                || before[0].hypot(before[1]).min(after[0].hypot(after[1])) < 0.004)
                && change[0].hypot(change[1]) > 0.014
        });
        if kink {
            continue;
        }
        let estimate = fit[0];
        if !(0.0015..=0.012).contains(&distance(old, estimate))
            || fit[2][0].abs() > 0.00055
            || !(0.00005..=0.00175).contains(&fit[2][1])
            || !(start..=end).all(|i| {
                let p = evaluate_projected_flight(fit, i as f64 - center as f64);
                valid_point(p) && points[i].is_some_and(|q| distance(p, q) <= 0.013)
            })
            || [center - 1, center + 1]
                .iter()
                .any(|&i| distance(points[i].unwrap(), estimate) > settings.max_step_fraction)
        {
            continue;
        }
        updates.push((center, estimate));
    }
    updates
        .into_iter()
        .map(|(i, p)| {
            points[i] = Some(p);
            synthetic[i] = true;
            i
        })
        .collect()
}

pub(super) fn refine_inferred_flights(
    raw: &[Option<Point>],
    points: &mut [Option<Point>],
    synthetic: &[bool],
    settings: BallStabilizerSettings,
) -> Vec<usize> {
    let mut refined = Vec::new();
    let mut left = 0;
    for end in 0..points.len() {
        if synthetic[end] {
            continue;
        }
        let start = left;
        left = end;
        if end - start < 7
            || end - start > FLIGHT_FIT_WINDOW + 1
            || points[start..=end]
                .iter()
                .chain(&raw[start..=end])
                .any(Option::is_none)
        {
            continue;
        }
        let a = points[start].unwrap();
        let b = points[end].unwrap();
        if distance(a, b) > 0.03 {
            continue;
        }
        let chord = Arc {
            start,
            end,
            a,
            b,
            bend: [0.0; 2],
        };
        let Some(apex) = (start + 2..end - 2)
            .filter(|&i| {
                let p = raw[i].unwrap();
                let q = raw[i + 1].unwrap();
                distance(p, q) < 0.008
                    && distance(p, points[i].unwrap()) < 0.025
                    && distance(q, points[i + 1].unwrap()) < 0.025
            })
            .min_by(|&i, &j| {
                (raw[i].unwrap()[1] + raw[i + 1].unwrap()[1])
                    .total_cmp(&(raw[j].unwrap()[1] + raw[j + 1].unwrap()[1]))
            })
        else {
            continue;
        };
        let height = (raw[apex].unwrap()[1] + raw[apex + 1].unwrap()[1]) * 0.5;
        let error = height - (points[apex].unwrap()[1] + points[apex + 1].unwrap()[1]) * 0.5;
        if height >= a[1].min(b[1])
            || !(-0.012..-0.002).contains(&error)
            || chord.basis(apex) < 0.65
        {
            continue;
        }
        let shift = error * 0.5 / chord.basis(apex);
        let at = |i: usize| {
            let [x, y] = points[i].unwrap();
            [x, y + shift * chord.basis(i)]
        };
        if !(start + 1..end).all(|i| {
            let p = at(i);
            let before = at(i - 1);
            let after = at(i + 1);
            valid_point(p)
                && distance(before, p).max(distance(after, p)) <= settings.max_step_fraction
                && (-0.002..=0.005).contains(&(after[1] + before[1] - 2.0 * p[1]))
        }) {
            continue;
        }
        for (i, p) in points.iter_mut().enumerate().take(end).skip(start + 1) {
            if let Some(p) = p {
                p[1] += shift * chord.basis(i);
                refined.push(i);
            }
        }
    }
    refined
}
