use crate::{
    ball_flight::{fit_projected_ballistic_flight, GRAVITY_HALF},
    ball_interpolation::StabilizedBallMotion,
};

pub const UNDER_NET_VERSION: &str = "calibrated_under_net_crossing_v1";

pub(super) fn first_crossing(
    projection: &[[f64; 4]; 3],
    trajectory: &StabilizedBallMotion,
    start: u64,
    end: u64,
) -> Option<u64> {
    let start = usize::try_from(start).ok()?;
    let end = usize::try_from(end).ok()?;
    if end >= trajectory.points.len()
        || trajectory.interpolated.len() != trajectory.points.len()
        || end.saturating_sub(start) < 18
    {
        return None;
    }
    let mut first = None;
    for left in (start..=end - 18).step_by(3) {
        if first.is_some_and(|frame| left as u64 >= frame) {
            break;
        }
        for span in [18, 24, 30] {
            let right = left + span;
            if right > end {
                continue;
            }
            let points = &trajectory.points[left..=right];
            let inferred = &trajectory.interpolated[left..=right];
            let observed = |i: usize| points[i].filter(|_| !inferred[i]);
            if observed(0).is_none()
                || observed(span).is_none()
                || (0..=span).filter(|&i| observed(i).is_some()).count() * 5 < (span + 1) * 4
                || (0..=span - 3).any(|i| (i..i + 4).all(|j| observed(j).is_none()))
            {
                continue;
            }
            let Some([x, y, z, vx, vy, vz]) = fit_projected_ballistic_flight(
                projection,
                (0..=span).filter_map(|i| Some((i as f64 / 30.0, observed(i)?))),
            ) else {
                continue;
            };
            let duration = span as f64 / 30.0;
            let crossing = -x / vx;
            let height = |t: f64| z + vz * t - GRAVITY_HALF * t * t;
            let final_x = x + vx * duration;
            if !(1.0..=20.0).contains(&vx.abs())
                || vy.abs() > 15.0
                || vz.abs() > 15.0
                || !(0.12..=duration - 0.12).contains(&crossing)
                || x * final_x >= 0.0
                || x.abs() < 0.4
                || final_x.abs() < 0.4
                || x.abs() > 9.5
                || final_x.abs() > 9.5
                || (y + vy * crossing).abs() > 4.4
                || !(0.105..=1.30).contains(&height(crossing))
                || !(0.0..=4.0).contains(&z)
                || !(0.0..=4.0).contains(&height(duration))
            {
                continue;
            }
            let mut sum = 0.0;
            let mut count = 0;
            let mut before = 0;
            let mut after = 0;
            let mut valid = true;
            for i in 0..=span {
                let Some(point) = observed(i) else { continue };
                let t = i as f64 / 30.0;
                let position = [x + vx * t, y + vy * t, height(t), 1.0];
                let projected =
                    projection.map(|row| row.iter().zip(position).map(|(a, b)| a * b).sum::<f64>());
                if projected[2] <= 0.0 {
                    valid = false;
                    break;
                }
                let residual = (projected[0] / projected[2] - point[0])
                    .hypot(projected[1] / projected[2] - point[1]);
                if !residual.is_finite() || residual > 0.025 {
                    valid = false;
                    break;
                }
                sum += residual * residual;
                count += 1;
                before += usize::from(t < crossing);
                after += usize::from(t > crossing);
            }
            if valid && before >= 4 && after >= 4 && (sum / count as f64).sqrt() <= 0.009 {
                let frame = left as u64 + (crossing * 30.0).ceil() as u64;
                first = Some(first.map_or(frame, |previous: u64| previous.min(frame)));
            }
        }
    }
    first
}
