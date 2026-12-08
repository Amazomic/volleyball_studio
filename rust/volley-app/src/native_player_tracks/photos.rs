use super::*;

const MAX_TRACK_PHOTO_BYTES: u64 = 3_000_000;
type PhotoStamp = ((u64, u128), Option<(u64, u64, i64, i64)>);

fn photo_stamp(path: &Path) -> Result<PhotoStamp, ApiError> {
    let metadata = fs::metadata(path).map_err(|e| storage::bad_request(e.to_string()))?;
    Ok((
        inference_stream::source_stamp(path).map_err(storage::bad_request)?,
        volley_media::preparation::file_change_stamp(path, &metadata),
    ))
}

fn photo_cache_key(
    source: &Path,
    stamp: PhotoStamp,
    replay_sha: &str,
    frame: u64,
    bbox: [f64; 4],
    offset: f64,
) -> Option<String> {
    let change = stamp.1?;
    let key = format!(
        "volley-track-photo/1:{source:?}:{:?}:{change:?}:{replay_sha}:{frame}:{:?}:{}",
        stamp.0,
        bbox.map(f64::to_bits),
        offset.to_bits(),
    );
    Some(format!("{:x}.jpg", Sha256::digest(key.as_bytes())))
}

fn photo_cache_path(project: &Path, replay_id: &str, key: &str) -> Option<PathBuf> {
    let root = project.join("native_track_photos");
    let folder = root.join(replay_id);
    for dir in [&root, &folder] {
        match fs::create_dir(dir) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(_) => return None,
        }
        safe_folder(dir).ok()?;
    }
    Some(folder.join(key))
}

fn valid_photo(bytes: &[u8]) -> bool {
    bytes.len() >= 100
        && bytes.len() as u64 <= MAX_TRACK_PHOTO_BYTES
        && bytes.starts_with(&[0xff, 0xd8])
        && bytes.ends_with(&[0xff, 0xd9])
}

fn read_photo_cache(path: &Path) -> Option<Vec<u8>> {
    versioned_store::read_optional_bounded(path, MAX_TRACK_PHOTO_BYTES)
        .ok()
        .flatten()
        .filter(|bytes| valid_photo(bytes))
}

fn store_photo_cache(path: &Path, bytes: &[u8]) {
    if !valid_photo(bytes) {
        return;
    }
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => return,
        Ok(_) => (),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(_) => return,
    }
    let temp = path.with_file_name(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
}

enum PhotoPlan {
    Cached(Vec<u8>),
    Extract {
        prepared: PathBuf,
        frame: u64,
        crop: [u32; 4],
        stamp: PhotoStamp,
        analysis_offset: f64,
        cache_path: Option<PathBuf>,
    },
}

fn photo_response(bytes: Vec<u8>) -> Result<axum::response::Response, ApiError> {
    use axum::{body::Body, http::header};
    axum::response::Response::builder()
        .header(header::CONTENT_TYPE, "image/jpeg")
        .header(header::CACHE_CONTROL, "private, no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(Body::from(bytes))
        .map_err(|e| storage::internal(format!("Player photo response: {e}")))
}
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhotoQuery {
    pub(super) project_id: String,
    pub(super) video: String,
    pub(super) replay_id: String,
    pub(super) track_id: u64,
    #[serde(default)]
    pub(super) rally_run_id: Option<String>,
    #[serde(default)]
    pub(super) photo_index: usize,
}

fn photo_candidate(track: &Aggregate, index: usize) -> (u64, [f64; 4]) {
    let alternatives = independent_photo_samples(track);
    match index.checked_sub(1) {
        Some(index) if !alternatives.is_empty() => {
            let sample = &alternatives[index % alternatives.len()];
            (sample.frame, sample.bbox)
        }
        _ => (track.best_frame, track.best_box),
    }
}
fn photo_filter([x, y, width, height]: [u32; 4]) -> String {
    format!("crop={width}:{height}:{x}:{y},setsar=1")
}
pub async fn photo(
    State(state): State<Arc<AppState>>,
    Query(query): Query<PhotoQuery>,
) -> Result<axum::response::Response, ApiError> {
    // A photo preview does not mutate project state. Parallel thumbnails must
    // never contend for the exclusive GPU/CPU writer lock. Bound the *entire*
    // source verification + FFmpeg operation with the shared preview semaphore.
    let _permit = state
        .preview_limit
        .acquire()
        .await
        .map_err(|e| storage::internal(format!("Photo decode slot: {e}")))?;
    let plan_state = state.clone();
    let photo_plan = tokio::task::spawn_blocking(move || -> Result<_, ApiError> {
        let inputs = source_for_rallies(
            &plan_state,
            &query.project_id,
            &query.video,
            &query.replay_id,
            query.rally_run_id.as_deref(),
        )?;
        let track = inputs
            .tracks
            .get(&query.track_id)
            .ok_or_else(|| storage::bad_request("Track ID absent from saved CPU replay"))?;
        let plan = preparation::plan_for(&plan_state, &query.project_id, &query.video)?;
        let prepared = plan
            .ready_path()
            .ok_or_else(|| storage::bad_request("Native preview video unavailable"))?;
        let (frame, bbox) = photo_candidate(track, query.photo_index);
        let stamp = photo_stamp(prepared)?;
        let cache_path = if inputs.can_write {
            photo_cache_key(
                prepared,
                stamp,
                &inputs.source_sha,
                frame,
                bbox,
                inputs.analysis_offset_sec,
            )
            .and_then(|key| {
                photo_cache_path(
                    &projects::project_root(&plan_state).join(&query.project_id),
                    &query.replay_id,
                    &key,
                )
            })
        } else {
            None
        };
        if let Some(bytes) = cache_path.as_deref().and_then(read_photo_cache) {
            if photo_stamp(prepared)? == stamp {
                return Ok(PhotoPlan::Cached(bytes));
            }
            return Err(storage::conflict(
                "Source video changed while reading photo cache",
            ));
        }
        let video = volley_media::probe(prepared).map_err(storage::bad_request)?;
        let crop = crop_box(bbox, video.width, video.height).map_err(storage::bad_request)?;
        Ok(PhotoPlan::Extract {
            prepared: prepared.to_path_buf(),
            frame,
            crop,
            stamp,
            analysis_offset: inputs.analysis_offset_sec,
            cache_path,
        })
    })
    .await
    .map_err(|e| storage::internal(format!("Player photo verification task: {e}")))??;
    let (prepared, frame, crop, stamp, analysis_offset, cache_path) = match photo_plan {
        PhotoPlan::Cached(bytes) => return photo_response(bytes),
        PhotoPlan::Extract {
            prepared,
            frame,
            crop,
            stamp,
            analysis_offset,
            cache_path,
        } => (prepared, frame, crop, stamp, analysis_offset, cache_path),
    };
    let time = format!("{:.4}", analysis_offset + frame as f64 / 30.0);
    let vf = photo_filter(crop);
    let mut cmd = tokio::process::Command::new("ffmpeg");
    cmd.args([
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-ss",
        &time,
        "-i",
    ]);
    cmd.arg(&prepared);
    cmd.args([
        "-vf",
        &vf,
        "-frames:v",
        "1",
        "-an",
        "-c:v",
        "mjpeg",
        "-q:v",
        "4",
        "-f",
        "image2pipe",
        "pipe:1",
    ]);
    cmd.kill_on_drop(true);
    let bytes = tokio::time::timeout(
        std::time::Duration::from_secs(35),
        volley_media::ffmpeg_gpu::preferred_video_output(&mut cmd),
    )
    .await
    .map_err(|_| storage::bad_request("Player preview extraction timed out"))?
    .map_err(|e| storage::bad_request(format!("FFmpeg player crop: {e}")))?;
    if !bytes.status.success() || !valid_photo(&bytes.stdout) {
        return Err(storage::bad_request(
            "Unable to render native Track ID photo",
        ));
    }
    if photo_stamp(&prepared)? != stamp {
        return Err(storage::conflict(
            "Source video changed while producing photo preview",
        ));
    }
    let content = bytes.stdout;
    if let Some(path) = cache_path {
        let copy = content.clone();
        let _ = tokio::task::spawn_blocking(move || store_photo_cache(&path, &copy)).await;
    }
    photo_response(content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn photo_cache_key_tracks_media_and_replay_identity() {
        let path = Path::new("source.mp4");
        let stamp = ((100, 200), Some((1, 2, 3, 4)));
        let bbox = [0.1, 0.2, 0.3, 0.4];
        let key = photo_cache_key(path, stamp, "replay", 90, bbox, 0.0).unwrap();
        assert_eq!(
            photo_cache_key(path, stamp, "replay", 90, bbox, 0.0).as_deref(),
            Some(key.as_str())
        );
        assert_ne!(
            photo_cache_key(path, stamp, "other", 90, bbox, 0.0).unwrap(),
            key
        );
        assert_ne!(
            photo_cache_key(path, stamp, "replay", 91, bbox, 0.0).unwrap(),
            key
        );
        assert_ne!(
            photo_cache_key(path, stamp, "replay", 90, bbox, 1.0).unwrap(),
            key
        );
        assert_ne!(
            photo_cache_key(
                path,
                ((100, 200), Some((1, 2, 4, 4))),
                "replay",
                90,
                bbox,
                0.0
            )
            .unwrap(),
            key
        );
        assert_ne!(
            photo_cache_key(path, stamp, "replay", 90, [0.2, 0.2, 0.3, 0.4], 0.0).unwrap(),
            key
        );
        assert!(photo_cache_key(path, ((100, 200), None), "replay", 90, bbox, 0.0).is_none());
    }

    #[test]
    fn track_photo_cache_round_trip_and_corruption() {
        let folder =
            std::env::temp_dir().join(format!("volley-photo-cache-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&folder).unwrap();
        let path = photo_cache_path(&folder, "replay", "photo.jpg").unwrap();
        assert!(read_photo_cache(&path).is_none());
        let mut bytes = vec![0; 128];
        bytes[..2].copy_from_slice(&[0xff, 0xd8]);
        bytes[126..].copy_from_slice(&[0xff, 0xd9]);
        store_photo_cache(&path, &bytes);
        assert_eq!(read_photo_cache(&path), Some(bytes.clone()));
        fs::write(&path, b"corrupt").unwrap();
        assert!(read_photo_cache(&path).is_none());
        store_photo_cache(&path, &bytes);
        assert_eq!(read_photo_cache(&path), Some(bytes));
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn track_photo_filter_preserves_source_crop_resolution() {
        assert_eq!(
            photo_filter([40, 20, 398, 738]),
            "crop=398:738:40:20,setsar=1"
        );
    }
    #[test]
    fn photo_candidates_advance_and_wrap_with_their_own_boxes() {
        let track = Aggregate {
            first: 6,
            last: 18,
            best_frame: 6,
            best_box: [0.1, 0.2, 0.3, 0.4],
            photo_samples: vec![
                PhotoSample {
                    frame: 6,
                    bbox: [0.1, 0.2, 0.3, 0.4],
                },
                PhotoSample {
                    frame: 12,
                    bbox: [0.2, 0.3, 0.4, 0.5],
                },
                PhotoSample {
                    frame: 18,
                    bbox: [0.3, 0.4, 0.5, 0.6],
                },
            ],
            ..Aggregate::default()
        };
        assert_eq!(photo_candidate(&track, 0), (6, [0.1, 0.2, 0.3, 0.4]));
        assert_eq!(photo_candidate(&track, 1), (12, [0.2, 0.3, 0.4, 0.5]));
        assert_eq!(photo_candidate(&track, 2), (18, [0.3, 0.4, 0.5, 0.6]));
        assert_eq!(photo_candidate(&track, 3), (12, [0.2, 0.3, 0.4, 0.5]));
    }
}
