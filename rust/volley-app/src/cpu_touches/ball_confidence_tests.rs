use super::*;

#[test]
fn postprocessing_removes_every_vballnet_observation_below_67_percent() {
    let mut frames = [0.08, 0.51, 0.66, 0.67, 0.81]
        .into_iter()
        .enumerate()
        .map(|(frame, score)| TouchFrame {
            frame_index: frame as u64,
            players: Vec::new(),
            selected_ball: Some(TouchBall {
                source_model: "vballnet".into(),
                score,
                bbox_xyxy_norm: [0.3, 0.3, 0.32, 0.32],
            }),
        })
        .collect::<Vec<_>>();
    let raw_copy = frames.clone();
    gate_ball_confidence(&mut frames, 0.67);
    assert_eq!(
        frames
            .iter()
            .map(|f| f.selected_ball.is_some())
            .collect::<Vec<_>>(),
        vec![false, false, false, true, true]
    );
    assert!(raw_copy.iter().all(|f| f.selected_ball.is_some()));
}
