pub(crate) const GRAVITY_HALF: f64 = 4.905;

pub fn estimate_spatial_position(
    court: &crate::court_geometry::CourtTransform,
    points: &[crate::motion::BallObservation],
    frame: i64,
) -> Option<[f64; 3]> {
    let projection = court.spatial_projection()?;
    let index = points.binary_search_by_key(&frame, |p| p.frame).ok()?;
    let measured = points[index];
    let estimate = |before| {
        let fits = crate::motion::ground_detector::consistent_contact_fits(
            points,
            frame,
            before,
            &projection,
            [1.0, 1.0],
        )?;
        let [x, y, z, ..] = fits[1];
        (z >= 0.0).then_some([x, y, z])
    };
    let position = match (estimate(true), estimate(false)) {
        (Some(a), Some(b)) => {
            if (a[0] - b[0]).hypot(a[1] - b[1]).hypot(a[2] - b[2]) > 1.0 {
                return None;
            }
            std::array::from_fn(|i| (a[i] + b[i]) * 0.5)
        }
        (Some(a), None) | (None, Some(a)) => a,
        _ => return None,
    };
    let image = court.project_world(position)?;
    ((image[0] - measured.x).hypot(image[1] - measured.y) <= 0.015).then_some(position)
}

pub(crate) fn fit_projected_ballistic_flight(
    projection: &[[f64; 4]; 3],
    observations: impl IntoIterator<Item = (f64, [f64; 2])>,
) -> Option<[f64; 6]> {
    let mut normal = [[0.0; 7]; 6];
    for (t, point) in observations {
        if !t.is_finite() || !point.iter().all(|coordinate| coordinate.is_finite()) {
            return None;
        }
        for (axis, coordinate) in point.iter().copied().enumerate() {
            let q = std::array::from_fn::<_, 4, _>(|j| {
                projection[axis][j] - coordinate * projection[2][j]
            });
            let row = [q[0], q[1], q[2], q[0] * t, q[1] * t, q[2] * t];
            let rhs = -q[3] + q[2] * GRAVITY_HALF * t * t;
            for (i, &a) in row.iter().enumerate() {
                for (j, &b) in row.iter().enumerate() {
                    normal[i][j] += a * b;
                }
                normal[i][6] += a * rhs;
            }
        }
    }
    solve(normal)
}

fn solve(mut rows: [[f64; 7]; 6]) -> Option<[f64; 6]> {
    for pivot in 0..6 {
        let best =
            (pivot..6).max_by(|&a, &b| rows[a][pivot].abs().total_cmp(&rows[b][pivot].abs()))?;
        if rows[best][pivot].abs() < 1e-10 {
            return None;
        }
        rows.swap(pivot, best);
        let divisor = rows[pivot][pivot];
        for value in &mut rows[pivot][pivot..] {
            *value /= divisor;
        }
        let normalized = rows[pivot];
        for (i, row) in rows.iter_mut().enumerate() {
            if i == pivot {
                continue;
            }
            let factor = row[pivot];
            for j in pivot..7 {
                row[j] -= factor * normalized[j];
            }
        }
    }
    let result = rows.map(|row| row[6]);
    result.iter().all(|v| v.is_finite()).then_some(result)
}

#[cfg(test)]
mod spatial_tests {
    use super::*;
    use crate::{court_geometry::CourtTransform, motion::BallObservation};

    #[test]
    fn spatial_position_uses_court_camera_and_rejects_missing_frame() {
        let project = |[x, y, z]: [f64; 3]| {
            let c = 0.84_f64.sqrt();
            let depth = 22.0 + c * x - 0.4 * z;
            [
                0.5 + 1.2 * y / (depth * (16.0 / 9.0)),
                0.5 + 1.2 * (-0.4 * x - c * z) / depth,
            ]
        };
        let corners = [
            [-9.0, -4.5, 0.0],
            [9.0, -4.5, 0.0],
            [9.0, 4.5, 0.0],
            [-9.0, 4.5, 0.0],
        ]
        .map(project);
        let court = CourtTransform::new(corners)
            .unwrap()
            .with_camera_dimensions([1920, 1080]);
        let points: Vec<_> = (0..=60)
            .map(|frame| {
                let t = (frame - 30) as f64 / 30.0;
                let [x, y] = project([1.0 + 2.0 * t, 0.3 + t, 6.0 - GRAVITY_HALF * t * t]);
                BallObservation { frame, x, y }
            })
            .collect();
        let p = estimate_spatial_position(&court, &points, 30).unwrap();
        assert!(
            (p[0] - 1.0).abs() < 1e-6 && (p[1] - 0.3).abs() < 1e-6 && (p[2] - 6.0).abs() < 1e-6
        );
        assert!(estimate_spatial_position(&court, &points, 61).is_none());
        assert!(
            estimate_spatial_position(&CourtTransform::new(corners).unwrap(), &points, 30)
                .is_none()
        );
    }
}
