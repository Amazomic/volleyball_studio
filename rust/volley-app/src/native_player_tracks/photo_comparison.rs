use super::*;
use std::sync::{Mutex, OnceLock};
use tokio::io::AsyncWriteExt;

// Allow full multi-angle albums from several players without rejecting the
// comparison. The 64 MiB source-data bound still applies.
const MAX_COMPARISON_REFERENCE_PHOTOS: usize = 4096;
const MAX_CACHED_REFERENCE_FEATURES: usize = 4096;
const MAX_GLOBAL_FEATURE_CACHE_BYTES: u64 = 8 * 1024 * 1024;
type ReferenceFeatureCache = BTreeMap<(String, String), Vec<f32>>;
static REFERENCE_FEATURES: OnceLock<Mutex<ReferenceFeatureCache>> = OnceLock::new();

fn reference_features() -> &'static Mutex<ReferenceFeatureCache> {
    REFERENCE_FEATURES.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn validated_global_features(
    raw: Option<&[u8]>,
    player_id: &str,
    model: &str,
) -> BTreeMap<String, Vec<f32>> {
    let Some(doc) = raw.and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok()) else {
        return BTreeMap::new();
    };
    if doc["schema"] != "volley-native-player-reid-features/1"
        || doc["player_id"] != player_id
        || doc["model_fingerprint"] != model
    {
        return BTreeMap::new();
    }
    let Some(features) = doc["features"].as_object() else {
        return BTreeMap::new();
    };
    if features.len() > MAX_PLAYER_PHOTOS {
        return BTreeMap::new();
    }
    let mut result = BTreeMap::new();
    for (sha, raw_vector) in features {
        let Ok(vector) = serde_json::from_value::<Vec<f32>>(raw_vector.clone()) else {
            return BTreeMap::new();
        };
        let norm = vector.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>();
        if !valid_sha(sha)
            || vector.len() != volley_inference::reid_openvino::DIMENSIONS
            || vector.iter().any(|v| !v.is_finite())
            || !(0.99..=1.01).contains(&norm)
        {
            return BTreeMap::new();
        }
        result.insert(sha.clone(), vector);
    }
    result
}

pub(super) fn read_global_features(
    state: &AppState,
    player_id: &str,
    model: &str,
) -> Result<BTreeMap<String, Vec<f32>>, ApiError> {
    let folder = checked_reference_folder(state, player_id, false)?;
    let raw = versioned_store::read_optional_bounded(
        &folder.join("reid-features.json"),
        MAX_GLOBAL_FEATURE_CACHE_BYTES,
    )
    .map_err(storage::bad_request)?;
    Ok(validated_global_features(raw.as_deref(), player_id, model))
}

fn save_global_features(
    state: &AppState,
    model: &str,
    photos: &[PhotoInput],
    vectors: &[Vec<f32>],
) -> Result<(), ApiError> {
    if !state.writes_enabled {
        return Ok(());
    }
    let mut by_player = BTreeMap::<String, BTreeMap<String, Vec<f32>>>::new();
    for (photo, vector) in photos.iter().zip(vectors) {
        by_player
            .entry(photo.player_id.clone())
            .or_default()
            .insert(photo.image_sha256.clone(), vector.clone());
    }
    let _guard = reference_features()
        .lock()
        .map_err(|_| storage::internal("Reference ReID cache lock poisoned"))?;
    for (player_id, features) in by_player {
        let folder = checked_reference_folder(state, &player_id, true)?;
        let target = folder.join("reid-features.json");
        let raw = versioned_store::read_optional_bounded(&target, MAX_GLOBAL_FEATURE_CACHE_BYTES)
            .map_err(storage::bad_request)?;
        if validated_global_features(raw.as_deref(), &player_id, model) == features {
            continue;
        }
        let doc = json!({
            "schema":"volley-native-player-reid-features/1",
            "player_id":player_id,
            "model_fingerprint":model,
            "features":features
        });
        versioned_store::write_json_checked(&folder, &target, &doc, MAX_GLOBAL_FEATURE_CACHE_BYTES)
            .map_err(storage::bad_request)?;
    }
    Ok(())
}

pub(super) fn persist_album_features(
    state: &AppState,
    player_id: &str,
    model: &str,
    features: &BTreeMap<String, Vec<f32>>,
) -> Result<(), ApiError> {
    if !state.writes_enabled {
        return Ok(());
    }
    let _guard = reference_features()
        .lock()
        .map_err(|_| storage::internal("Reference ReID cache lock poisoned"))?;
    let folder = checked_reference_folder(state, player_id, true)?;
    let target = folder.join("reid-features.json");
    let raw = versioned_store::read_optional_bounded(&target, MAX_GLOBAL_FEATURE_CACHE_BYTES)
        .map_err(storage::bad_request)?;
    if validated_global_features(raw.as_deref(), player_id, model) != *features {
        versioned_store::write_json_checked(
            &folder,
            &target,
            &json!({
                "schema":"volley-native-player-reid-features/1",
                "player_id":player_id,
                "model_fingerprint":model,
                "features":features,
            }),
            MAX_GLOBAL_FEATURE_CACHE_BYTES,
        )
        .map_err(storage::bad_request)?;
    }
    Ok(())
}

struct PhotoInput {
    player_id: String,
    project_id: String,
    video: String,
    replay_id: String,
    track_id: u64,
    image_sha256: String,
    path: PathBuf,
}

fn exclude_cross_athlete_reference_collisions(photos: &mut Vec<PhotoInput>) {
    let mut owners = BTreeMap::<String, Option<String>>::new();
    for photo in photos.iter() {
        owners
            .entry(photo.image_sha256.clone())
            .and_modify(|owner| {
                if owner.as_deref() != Some(photo.player_id.as_str()) {
                    *owner = None;
                }
            })
            .or_insert_with(|| Some(photo.player_id.clone()));
    }
    photos.retain(|photo| {
        owners
            .get(&photo.image_sha256)
            .is_some_and(|owner| owner.as_deref() == Some(photo.player_id.as_str()))
    });
}

fn comparison_track_count_supported(count: usize) -> bool {
    count <= MAX_TRACKS
}

pub(super) struct Snapshot {
    ctx: Inputs,
    identity: Value,
    pub(super) identity_revision: String,
    pub(super) albums: Vec<(String, String)>,
    photos: Vec<PhotoInput>,
    vectors: BTreeMap<u64, Vec<f32>>,
    pub(super) model: String,
}

pub(super) fn snapshot(state: &AppState, req: &ReidReviewRequest) -> Result<Snapshot, ApiError> {
    let ctx = source_for_rallies(
        state,
        &req.project_id,
        &req.video,
        &req.replay_id,
        req.rally_run_id.as_deref(),
    )?;
    if ctx.source_sha != req.expected_source_sha256 {
        return Err(storage::conflict(
            "CPU replay changed; refresh player gallery",
        ));
    }
    let raw = existing(&ctx.sidecar).map_err(storage::bad_request)?;
    let mut identity = validated(raw.as_deref(), &ctx).map_err(storage::bad_request)?;
    if req.action == "refresh_matches" {
        let full = source(state, &req.project_id, &req.video, &req.replay_id)?;
        preserve_links_for_photo_refresh(state, &full, &mut identity)?;
    }
    let model = volley_inference::reid_openvino::fingerprint(&state.repository_root)
        .map_err(storage::bad_request)?;
    let assigned = identity["assignments"]
        .as_object()
        .ok_or_else(|| storage::bad_request("Invalid assignments"))?;
    let excluded = identity["excluded_ids"]
        .as_array()
        .ok_or_else(|| storage::bad_request("Invalid excluded IDs"))?
        .iter()
        .filter_map(Value::as_u64)
        .collect::<BTreeSet<_>>();
    let eligible = ctx
        .tracks
        .keys()
        .filter(|id| {
            !assigned.contains_key(&id.to_string())
                && !excluded.contains(id)
                && (identity["automatic_binding_policy"] != "preserve_existing_v1"
                    || identity["automatic_assignments"]
                        .get(id.to_string())
                        .is_none())
        })
        .collect::<Vec<_>>();
    if !comparison_track_count_supported(eligible.len()) {
        return Err(storage::bad_request(
            "Comparison exceeds the native Track ID limit",
        ));
    }
    let mut albums = Vec::new();
    let mut photos = Vec::new();
    for player_id in ctx.roster.keys() {
        let folder = checked_reference_folder(state, player_id, false)?;
        let raw =
            versioned_store::read_optional_bounded(&folder.join("index.json"), MAX_REFERENCE_INDEX)
                .map_err(storage::bad_request)?;
        let doc = references_doc(raw.as_deref(), player_id)?;
        albums.push((player_id.clone(), revision(raw.as_deref())));
        let mut seen = BTreeSet::new();
        for row in doc["photos"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| row["reid_active"] != false)
        {
            let sha = row["image_sha256"]
                .as_str()
                .ok_or_else(|| storage::bad_request("Invalid photo checksum"))?;
            if !seen.insert(sha.to_owned()) {
                continue;
            }
            if photos.len() >= MAX_COMPARISON_REFERENCE_PHOTOS {
                return Err(storage::bad_request(
                    "Too many reference photos for one comparison (maximum 4096)",
                ));
            }
            let id = row["id"]
                .as_str()
                .ok_or_else(|| storage::bad_request("Invalid reference ID"))?;
            let path = folder.join(format!("ref-{id}.jpg"));
            let bytes = versioned_store::read_optional_bounded(&path, MAX_PHOTO_BYTES as u64)
                .map_err(storage::bad_request)?
                .ok_or_else(|| storage::conflict("Reference photo missing"))?;
            if bytes.len() < 100
                || !bytes.starts_with(&[0xff, 0xd8])
                || !bytes.ends_with(&[0xff, 0xd9])
                || format!("{:x}", Sha256::digest(&bytes)) != sha
            {
                return Err(storage::conflict("Reference photo checksum mismatch"));
            }
            let field = |name: &str| {
                row[name]
                    .as_str()
                    .filter(|v| !v.is_empty())
                    .map(str::to_owned)
                    .ok_or_else(|| storage::bad_request("Reference photo provenance missing"))
            };
            photos.push(PhotoInput {
                player_id: player_id.clone(),
                project_id: field("project_id")?,
                video: field("video")?,
                replay_id: field("replay_id")?,
                track_id: row["track_id"]
                    .as_u64()
                    .ok_or_else(|| storage::bad_request("Invalid reference track"))?,
                image_sha256: sha.to_owned(),
                path,
            });
        }
    }
    exclude_cross_athlete_reference_collisions(&mut photos);
    Ok(Snapshot {
        ctx,
        identity,
        identity_revision: revision(raw.as_deref()),
        albums,
        photos,
        vectors: BTreeMap::new(),
        model,
    })
}

pub(super) async fn decode(bytes: &[u8]) -> Result<Vec<f32>, ApiError> {
    let mut command = tokio::process::Command::new("ffmpeg");
    command
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-i",
            "pipe:0",
            "-vf",
            "scale=128:256:flags=bilinear,format=bgr24",
            "-frames:v",
            "1",
            "-an",
            "-pix_fmt",
            "bgr24",
            "-f",
            "rawvideo",
            "pipe:1",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .map_err(|e| storage::bad_request(format!("FFmpeg photo decoder: {e}")))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| storage::internal("Photo decoder input unavailable"))?;
    let data = bytes.to_vec();
    let writer = tokio::spawn(async move { stdin.write_all(&data).await });
    let result = tokio::time::timeout(std::time::Duration::from_secs(35), child.wait_with_output())
        .await
        .map_err(|_| storage::bad_request("Photo decoding timed out"))?
        .map_err(|e| storage::bad_request(format!("Photo decoder failed: {e}")))?;
    writer
        .await
        .map_err(|e| storage::internal(format!("Photo decoder input: {e}")))?
        .map_err(|e| storage::bad_request(format!("Photo decoder input: {e}")))?;
    if !result.status.success()
        || result.stdout.len() != volley_inference::reid_openvino::PIXELS * 3
    {
        return Err(storage::bad_request("Cannot decode saved reference photo"));
    }
    volley_inference::reid_openvino::bgr24_to_nchw(&result.stdout).map_err(storage::bad_request)
}

/// Only a competition for the same athlete needs the extra video crops:
/// independent tracklets in different rallies already have one clear owner.
#[cfg(test)]
pub(super) fn contested_photo_tracks(ctx: &Inputs, matches: &Value) -> BTreeSet<u64> {
    let mut owner_tracks = BTreeMap::<&str, Vec<u64>>::new();
    for (id, proposals) in matches.as_object().into_iter().flat_map(|m| m.iter()) {
        let (Ok(track), Some(owner)) = (
            id.parse::<u64>(),
            proposals
                .as_array()
                .and_then(|rows| rows.first())
                .and_then(|row| row["player_id"].as_str()),
        ) else {
            continue;
        };
        if ctx.tracks.contains_key(&track) {
            owner_tracks.entry(owner).or_default().push(track);
        }
    }
    let mut contested = BTreeSet::new();
    for group in owner_tracks.values() {
        for (index, id) in group.iter().enumerate() {
            for other in group.iter().skip(index + 1) {
                if tracks_co_visible(&ctx.tracks[id], &ctx.tracks[other]) {
                    contested.insert(*id);
                    contested.insert(*other);
                }
            }
        }
    }
    contested
}

type IndependentCropCache = BTreeMap<String, Vec<f32>>;

fn independent_features() -> &'static Mutex<IndependentCropCache> {
    static CACHE: OnceLock<Mutex<IndependentCropCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

pub(super) fn strict_visual_identity_groups(
    ctx: &Inputs,
    vectors: &BTreeMap<u64, Vec<f32>>,
    matches: &Value,
) -> Vec<Value> {
    let mut by_player = BTreeMap::<String, Vec<u64>>::new();
    for (&id, vector) in vectors {
        if vector.len() != volley_inference::reid_openvino::DIMENSIONS
            || !ctx.tracks.contains_key(&id)
        {
            continue;
        }
        let Some(rows) = matches[id.to_string()].as_array() else {
            continue;
        };
        let Some(best) = rows.first() else { continue };
        let (Some(player), Some(score)) = (
            best["player_id"].as_str(),
            best["cosine_similarity"].as_f64(),
        ) else {
            continue;
        };
        let competitor = rows
            .iter()
            .skip(1)
            .filter_map(|row| row["cosine_similarity"].as_f64())
            .fold(0.0_f64, f64::max);
        if !ctx.roster.contains_key(player)
            || !score.is_finite()
            || score < 0.65
            || score - competitor < 0.08
        {
            continue;
        }
        by_player.entry(player.to_owned()).or_default().push(id);
    }
    let mut result = Vec::new();
    for (player, mut ids) in by_player {
        ids.sort_by(|a, b| {
            ctx.tracks[b]
                .observed
                .cmp(&ctx.tracks[a].observed)
                .then_with(|| a.cmp(b))
        });
        let mut groups: Vec<Vec<u64>> = Vec::new();
        for id in ids {
            let mut inserted = false;
            for group in &mut groups {
                if group.len() == 200 {
                    continue;
                }
                let compatible = group.iter().all(|other| {
                    if tracks_co_visible(&ctx.tracks[&id], &ctx.tracks[other]) {
                        return false;
                    }
                    let left = &vectors[&id];
                    let right = &vectors[other];
                    left.len() == right.len()
                        && left
                            .iter()
                            .zip(right)
                            .map(|(a, b)| f64::from(*a) * f64::from(*b))
                            .sum::<f64>()
                            >= 0.96
                });
                if compatible {
                    group.push(id);
                    inserted = true;
                    break;
                }
            }
            if !inserted {
                groups.push(vec![id]);
            }
        }
        for mut group in groups {
            if group.len() < 2
                || !group.iter().any(|id| {
                    matches[id.to_string()]
                        .as_array()
                        .and_then(|rows| rows.first())
                        .is_some_and(|row| {
                            row["samples_used"].as_u64() == Some(REID_PHOTOS_PER_TRACK as u64)
                                && row["cosine_similarity"].as_f64().is_some_and(|s| s >= 0.75)
                        })
                })
            {
                continue;
            }
            group.sort_unstable();
            result.push(json!({
                "player_id": player,
                "track_ids": group,
                "policy": "measured_complete_link_cosine_96_v1",
            }));
        }
    }
    result
}

pub(super) async fn compare(
    state: Arc<AppState>,
    headers: HeaderMap,
    req: ReidReviewRequest,
) -> Result<Value, ApiError> {
    compare_with_crops(state, headers, req, None).await
}

pub(super) async fn compare_with_crops(
    state: Arc<AppState>,
    headers: HeaderMap,
    req: ReidReviewRequest,
    shared: Option<&SharedReidCrops>,
) -> Result<Value, ApiError> {
    if req.rally_run_id.as_deref().is_some_and(|id| !opaque_id(id)) {
        return Err(storage::bad_request(
            "Invalid rally run for photo comparison",
        ));
    }
    let progress = super::reference_refresh::RefreshProgress::start(&headers)?;
    let cloned = state.clone();
    let query = req.clone();
    let reid_device = req.reid_device;
    let mut snap = tokio::task::spawn_blocking(move || snapshot(&cloned, &query))
        .await
        .map_err(|e| storage::internal(format!("Photo comparison source: {e}")))??;
    if snap.photos.is_empty() {
        return Ok(json!({
            "schema":"volley-native-player-photo-comparison/1",
            "project_id":snap.ctx.project_id,"replay_id":snap.ctx.replay_id,
            "source_replay_sha256":snap.ctx.source_sha,
            "player_matches":{},"photo_count":0,
            "identity_revision":snap.identity_revision,
            "album_revisions":snap.albums,
            "model_fingerprint":snap.model,
            "photo_sample_policy":PHOTO_SAMPLE_POLICY,
            "auto_assign_enabled":false,"confirmed":false
        }));
    }
    let assigned = snap.identity["assignments"]
        .as_object()
        .ok_or_else(|| storage::bad_request("Invalid assignments"))?;
    let excluded = snap.identity["excluded_ids"]
        .as_array()
        .ok_or_else(|| storage::bad_request("Invalid excluded IDs"))?
        .iter()
        .filter_map(Value::as_u64)
        .collect::<BTreeSet<_>>();
    let ids = snap
        .ctx
        .tracks
        .keys()
        .filter(|id| {
            !assigned.contains_key(&id.to_string())
                && !excluded.contains(id)
                && (snap.identity["automatic_binding_policy"] != "preserve_existing_v1"
                    || snap.identity["automatic_assignments"]
                        .get(id.to_string())
                        .is_none())
        })
        .copied()
        .collect::<Vec<_>>();
    if ids.is_empty() {
        return Ok(
            json!({"schema":"volley-native-player-photo-comparison/1","project_id":snap.ctx.project_id,"replay_id":snap.ctx.replay_id,"source_replay_sha256":snap.ctx.source_sha,"player_matches":{},"photo_count":snap.photos.len(),"identity_revision":snap.identity_revision,"album_revisions":snap.albums,"model_fingerprint":snap.model,"photo_sample_policy":PHOTO_SAMPLE_POLICY,"auto_assign_enabled":false,"confirmed":false}),
        );
    }
    progress.update("compare_tracks", Some((0, ids.len())));
    for chunk in ids.chunks(48) {
        let Json(result) = embeddings_with_crops(
            State(state.clone()),
            headers.clone(),
            Json(EmbeddingRequest {
                project_id: req.project_id.clone(),
                video: req.video.clone(),
                replay_id: req.replay_id.clone(),
                rally_run_id: req.rally_run_id.clone(),
                expected_source_sha256: req.expected_source_sha256.clone(),
                track_ids: chunk.to_vec(),
                // Source crop provenance is now part of the SHA/model-bound
                // cache. Subsequent comparisons reuse exactly the same crop.
                transient: false,
                reid_device: req.reid_device,
            }),
            shared,
        )
        .await?;
        if result["model_fingerprint"] != snap.model {
            return Err(storage::conflict("ReID model changed during comparison"));
        }
        for row in result["features"]
            .as_array()
            .ok_or_else(|| storage::internal("Track features missing"))?
        {
            let id = row["track_id"]
                .as_u64()
                .ok_or_else(|| storage::internal("Track feature ID missing"))?;
            let vector: Vec<f32> = serde_json::from_value(row["vector"].clone())
                .map_err(|_| storage::internal("Invalid track feature"))?;
            if !chunk.contains(&id) || snap.vectors.insert(id, vector).is_some() {
                return Err(storage::internal("Unexpected track feature"));
            }
        }
        if chunk.iter().any(|id| !snap.vectors.contains_key(id)) {
            return Err(storage::internal("Incomplete track features"));
        }
        progress.update("compare_tracks", Some((snap.vectors.len(), ids.len())));
    }
    progress.update("compare_photos", None);
    let _permit = state
        .reid_limit
        .acquire()
        .await
        .map_err(|e| storage::internal(format!("ReID gate: {e}")))?;
    let _preview = state
        .preview_limit
        .acquire()
        .await
        .map_err(|e| storage::internal(format!("Photo decoder gate: {e}")))?;
    // Reuse features for identical saved images and model fingerprints across
    // explicit refresh and auto-link; neither user data nor cache schema changes.
    let mut photo_vectors = vec![None; snap.photos.len()];
    let mut global = BTreeMap::<String, BTreeMap<String, Vec<f32>>>::new();
    for photo in &snap.photos {
        if !global.contains_key(&photo.player_id) {
            global.insert(
                photo.player_id.clone(),
                read_global_features(&state, &photo.player_id, &snap.model)?,
            );
        }
    }
    {
        let cache = reference_features()
            .lock()
            .map_err(|_| storage::internal("Reference ReID cache lock poisoned"))?;
        for (index, photo) in snap.photos.iter().enumerate() {
            photo_vectors[index] = cache
                .get(&(snap.model.clone(), photo.image_sha256.clone()))
                .cloned()
                .or_else(|| {
                    global
                        .get(&photo.player_id)?
                        .get(&photo.image_sha256)
                        .cloned()
                });
        }
    }
    let missing_indices = snap
        .photos
        .iter()
        .enumerate()
        .filter_map(|(index, _)| photo_vectors[index].is_none().then_some(index))
        .collect::<Vec<_>>();
    let mut completed_photos = snap.photos.len() - missing_indices.len();
    progress.update(
        "compare_photos",
        Some((completed_photos, snap.photos.len())),
    );
    if !missing_indices.is_empty() {
        let library = std::env::var("VOLLEY_OPENVINO_C_LIB")
            .map_err(|_| storage::bad_request("Native OpenVINO C runtime is not configured"))?;
        let repo = state.repository_root.clone();
        for batch in missing_indices.chunks(32) {
            let mut inputs = Vec::with_capacity(batch.len());
            for &index in batch {
                let photo = &snap.photos[index];
                let bytes =
                    versioned_store::read_optional_bounded(&photo.path, MAX_PHOTO_BYTES as u64)
                        .map_err(storage::bad_request)?
                        .ok_or_else(|| {
                            storage::conflict("Reference photo missing during encoding")
                        })?;
                inputs.push(decode(&bytes).await?);
            }
            let batch_repo = repo.clone();
            let batch_library = library.clone();
            let inferred =
                tokio::task::spawn_blocking(move || -> Result<Vec<Vec<f32>>, ApiError> {
                    let refs: Vec<&[f32]> = inputs.iter().map(Vec::as_slice).collect();
                    volley_inference::reid_openvino::infer_batch_on(
                        &batch_repo,
                        Path::new(&batch_library),
                        &refs,
                        reid_device,
                    )
                    .map_err(storage::bad_request)
                })
                .await
                .map_err(|e| storage::internal(format!("Photo ReID worker: {e}")))??;
            let mut cache = reference_features()
                .lock()
                .map_err(|_| storage::internal("Reference ReID cache lock poisoned"))?;
            if cache.len() + inferred.len() > MAX_CACHED_REFERENCE_FEATURES {
                cache.clear();
            }
            for (&index, vector) in batch.iter().zip(inferred) {
                cache.insert(
                    (snap.model.clone(), snap.photos[index].image_sha256.clone()),
                    vector.clone(),
                );
                photo_vectors[index] = Some(vector);
            }
            completed_photos += batch.len();
            progress.update(
                "compare_photos",
                Some((completed_photos, snap.photos.len())),
            );
        }
    }
    let vectors = photo_vectors
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| storage::internal("Reference ReID vectors incomplete"))?;
    progress.update("verify_matches", None);
    let check_state = state.clone();
    let check_req = req.clone();
    let current = tokio::task::spawn_blocking(move || snapshot(&check_state, &check_req))
        .await
        .map_err(|e| storage::internal(format!("Photo comparison recheck: {e}")))??;
    if current.identity_revision != snap.identity_revision
        || current.albums != snap.albums
        || current.model != snap.model
        || current.ctx.roster != snap.ctx.roster
        || current.ctx.tracks != snap.ctx.tracks
    {
        return Err(storage::conflict(
            "Player assignments, photo album or ReID model changed during comparison",
        ));
    }
    save_global_features(&state, &snap.model, &snap.photos, &vectors)?;
    let refs = snap
        .photos
        .drain(..)
        .zip(vectors)
        .map(|(p, vector)| PhotoReference {
            player_id: p.player_id,
            project_id: p.project_id,
            video: p.video,
            replay_id: p.replay_id,
            track_id: p.track_id,
            vector,
        })
        .collect::<Vec<_>>();
    let first_pass = photo_match_candidates(&snap.ctx, &snap.identity, &snap.vectors, &refs)
        .map_err(storage::bad_request)?;
    let mut independently_verified = BTreeMap::<u64, BTreeMap<usize, Vec<f32>>>::new();
    let mut cached_inputs = Vec::<(u64, usize, String, u64, [u32; 4])>::new();
    let mut source_for_sampling = None;
    let independent_scope = native_reid_cache::CacheScope {
        project_id: req.project_id.clone(),
        video: req.video.clone(),
        replay_id: req.replay_id.clone(),
        replay_sha256: snap.ctx.source_sha.clone(),
        model_fingerprint: snap.model.clone(),
    };
    let mut shared_inputs = Vec::new();
    if first_pass.as_object().is_some_and(|rows| !rows.is_empty()) {
        let plan = preparation::plan_for(&state, &req.project_id, &req.video)?;
        let source = plan
            .ready_path()
            .ok_or_else(|| storage::bad_request("Prepared Track ID video missing"))?;
        let source_stamp = inference_stream::source_stamp(source).map_err(storage::bad_request)?;
        let video = volley_media::probe(source).map_err(storage::bad_request)?;
        {
            let cache = independent_features()
                .lock()
                .map_err(|_| storage::internal("Independent ReID cache lock poisoned"))?;
            for (&id, track) in &snap.ctx.tracks {
                let high_enough = first_pass[id.to_string()].as_array().is_some_and(|rows| {
                    rows.iter().any(|row| {
                        row["cosine_similarity"]
                            .as_f64()
                            .is_some_and(|score| score >= 0.40)
                    })
                });
                if !high_enough {
                    continue;
                }
                let samples = independent_photo_samples(track);
                if samples.len() != REID_PHOTOS_PER_TRACK - 1 {
                    continue;
                }
                for (index, sample) in samples.into_iter().enumerate() {
                    let Ok(crop) = crop_box(sample.bbox, video.width, video.height) else {
                        continue;
                    };
                    let input = shared.and_then(|buffer| {
                        buffer.get(
                            source,
                            source_stamp,
                            snap.ctx.analysis_offset_sec,
                            sample.frame,
                            crop,
                        )
                    });
                    let policy = if input.is_some() {
                        "shared_rgb_bilinear_v1"
                    } else {
                        "seek_ffmpeg_v1"
                    };
                    let key = native_reid_cache::independent_key(
                        &independent_scope,
                        source,
                        source_stamp,
                        snap.ctx.analysis_offset_sec,
                        sample.frame,
                        crop,
                        policy,
                    );
                    if let Some(vector) = cache.get(&key) {
                        independently_verified
                            .entry(id)
                            .or_default()
                            .insert(index, vector.clone());
                    } else if let Some(input) = input {
                        shared_inputs.push((id, index, key, input));
                    } else {
                        cached_inputs.push((id, index, key, sample.frame, crop));
                    }
                }
            }
        }

        if !cached_inputs.is_empty() || !shared_inputs.is_empty() {
            let root = state.data_root.clone();
            let scope = independent_scope.clone();
            let disk_cache = tokio::task::spawn_blocking(move || {
                native_reid_cache::read_independent(&root, &scope)
            })
            .await
            .map_err(|e| storage::internal(format!("Independent ReID cache read task: {e}")))?
            .map_err(storage::bad_request)?;
            let mut cache = independent_features()
                .lock()
                .map_err(|_| storage::internal("Independent ReID cache lock poisoned"))?;
            if cache.len().saturating_add(disk_cache.len()) > 8192 {
                cache.clear();
            }
            cached_inputs.retain(|(id, index, key, _, _)| {
                if let Some(vector) = disk_cache.get(key) {
                    independently_verified
                        .entry(*id)
                        .or_default()
                        .insert(*index, vector.clone());
                    cache.insert(key.clone(), vector.clone());
                    false
                } else {
                    true
                }
            });
            shared_inputs.retain(|(id, index, key, _)| {
                if let Some(vector) = disk_cache.get(key) {
                    independently_verified
                        .entry(*id)
                        .or_default()
                        .insert(*index, vector.clone());
                    cache.insert(key.clone(), vector.clone());
                    false
                } else {
                    true
                }
            });
        }
        source_for_sampling = Some((source.to_path_buf(), source_stamp));
    }
    if let Some((source, source_stamp)) = source_for_sampling {
        let mut set = tokio::task::JoinSet::new();
        let mut decoded = shared_inputs;
        let total = cached_inputs.len();
        let mut processed = 0;
        progress.update("sample_crops", Some((0, total)));
        for (id, index, key, frame, crop) in cached_inputs {
            let path = source.clone();
            let analysis_offset = snap.ctx.analysis_offset_sec;
            set.spawn(async move {
                (
                    id,
                    index,
                    key,
                    super::embedding_jobs::decode_track_crop(&path, frame, crop, analysis_offset)
                        .await
                        .ok(),
                )
            });
            if set.len() >= 4 {
                if let Some(Ok((id, index, key, Some(input)))) = set.join_next().await {
                    decoded.push((id, index, key, input));
                }
                processed += 1;
                progress.update("sample_crops", Some((processed, total)));
            }
        }
        while let Some(result) = set.join_next().await {
            if let Ok((id, index, key, Some(input))) = result {
                decoded.push((id, index, key, input));
            }
            processed += 1;
            progress.update("sample_crops", Some((processed, total)));
        }
        if !decoded.is_empty() {
            progress.update("sample_features", None);
            let repo = state.repository_root.clone();
            let library = std::env::var("VOLLEY_OPENVINO_C_LIB")
                .map_err(|_| storage::bad_request("Native OpenVINO C runtime is not configured"))?;
            type EncodedFeature = (u64, usize, String, Vec<f32>);
            let inferred =
                tokio::task::spawn_blocking(move || -> Result<Vec<EncodedFeature>, ApiError> {
                    let refs: Vec<&[f32]> = decoded
                        .iter()
                        .map(|(_, _, _, input)| input.as_slice())
                        .collect();
                    let vectors = volley_inference::reid_openvino::infer_batch_on(
                        &repo,
                        Path::new(&library),
                        &refs,
                        reid_device,
                    )
                    .map_err(storage::bad_request)?;
                    Ok(decoded
                        .into_iter()
                        .zip(vectors)
                        .map(|((id, index, key, _), vector)| (id, index, key, vector))
                        .collect())
                })
                .await
                .map_err(|e| storage::internal(format!("ReID independent crop worker: {e}")))??;
            if inference_stream::source_stamp(&source).map_err(storage::bad_request)?
                != source_stamp
                || volley_inference::reid_openvino::fingerprint(&state.repository_root)
                    .map_err(storage::bad_request)?
                    != snap.model
            {
                return Err(storage::conflict(
                    "Video or ReID model changed during independent sampling",
                ));
            }
            if state.writes_enabled {
                let generated = inferred
                    .iter()
                    .map(|(_, _, key, vector)| (key.clone(), vector.clone()))
                    .collect::<BTreeMap<_, _>>();
                let writer = state.clone();
                let scope = independent_scope.clone();
                let rally_run = req.rally_run_id.clone();
                let source_path = source.clone();
                tokio::task::spawn_blocking(move || -> Result<(), ApiError> {
                    let _guard = project_guard::write_guard(&writer, &scope.project_id)?;
                    let current = source_for_rallies(
                        &writer,
                        &scope.project_id,
                        &scope.video,
                        &scope.replay_id,
                        rally_run.as_deref(),
                    )?;
                    if current.source_sha != scope.replay_sha256
                        || inference_stream::source_stamp(&source_path)
                            .map_err(storage::bad_request)?
                            != source_stamp
                        || volley_inference::reid_openvino::fingerprint(&writer.repository_root)
                            .map_err(storage::bad_request)?
                            != scope.model_fingerprint
                    {
                        return Err(storage::conflict(
                            "Independent ReID source changed before cache commit",
                        ));
                    }
                    native_reid_cache::merge_independent(&writer.data_root, &scope, &generated)
                        .map_err(storage::bad_request)
                })
                .await
                .map_err(|e| storage::internal(format!("Independent ReID cache task: {e}")))??;
            }
            let mut cache = independent_features()
                .lock()
                .map_err(|_| storage::internal("Independent ReID cache lock poisoned"))?;
            if cache.len().saturating_add(inferred.len()) > 8192 {
                cache.clear();
            }
            for (id, index, key, vector) in inferred {
                cache.insert(key, vector.clone());
                independently_verified
                    .entry(id)
                    .or_default()
                    .insert(index, vector);
            }
        }
    }
    progress.update("verify_matches", None);
    let multi_samples = independently_verified
        .into_iter()
        .filter_map(|(id, samples)| {
            if samples.len() == REID_PHOTOS_PER_TRACK - 1 {
                Some((id, samples.into_values().collect::<Vec<_>>()))
            } else {
                None
            }
        })
        .collect::<BTreeMap<_, _>>();
    let matches = photo_match_candidates_with_samples(
        &snap.ctx,
        &snap.identity,
        &snap.vectors,
        &multi_samples,
        &refs,
    )
    .map_err(storage::bad_request)?;
    let identity_groups = strict_visual_identity_groups(&snap.ctx, &snap.vectors, &matches);
    Ok(json!({
        "schema":"volley-native-player-photo-comparison/1",
        "project_id":snap.ctx.project_id,
        "replay_id":snap.ctx.replay_id,
        "source_replay_sha256":snap.ctx.source_sha,
        "player_matches":matches,
        "identity_groups":identity_groups,
        "photo_count":refs.len(),
        "independent_photo_checks":multi_samples.len() * (REID_PHOTOS_PER_TRACK - 1),
        "multiframe_track_count":multi_samples.len(),
        "photo_sample_policy":PHOTO_SAMPLE_POLICY,
        "identity_revision":snap.identity_revision,
        "album_revisions":snap.albums,
        "model_fingerprint":snap.model,
        "auto_assign_enabled":false,
        "confirmed":false
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn five_real_observations_are_distributed_over_track_duration() {
        let track = Aggregate {
            first: 0,
            last: 95,
            best_frame: 49,
            best_box: [0.1, 0.2, 0.6, 0.8],
            photo_samples: [0, 16, 33, 49, 71, 86, 95]
                .into_iter()
                .map(|frame| PhotoSample {
                    frame,
                    bbox: [0.1, 0.2, 0.6, 0.8],
                })
                .collect(),
            ..Aggregate::default()
        };
        let samples = independent_photo_samples(&track);
        assert_eq!(
            samples
                .iter()
                .map(|sample| sample.frame)
                .collect::<Vec<_>>(),
            vec![0, 33, 71, 95]
        );
        let short = Aggregate {
            photo_samples: vec![PhotoSample {
                frame: 49,
                bbox: [0.1, 0.2, 0.6, 0.8],
            }],
            ..track
        };
        assert!(independent_photo_samples(&short).is_empty());
    }

    #[test]
    fn player_feature_cache_reuses_only_exact_athlete_model_and_photo_hash() {
        let photo = "a".repeat(64);
        let model = "b".repeat(64);
        let mut unit = vec![0.0_f32; volley_inference::reid_openvino::DIMENSIONS];
        unit[0] = 1.0;
        let value = json!({
            "schema":"volley-native-player-reid-features/1",
            "player_id":"athlete-1",
            "model_fingerprint":model,
            "features":{photo.clone():unit.clone()}
        });
        let encoded = serde_json::to_vec(&value).unwrap();
        let loaded = validated_global_features(Some(&encoded), "athlete-1", &model);
        assert_eq!(loaded.get(&photo), Some(&unit));
        assert!(!loaded.contains_key(&"c".repeat(64)));
        assert!(validated_global_features(Some(&encoded), "athlete-2", &model).is_empty());
        assert!(validated_global_features(Some(&encoded), "athlete-1", &"d".repeat(64)).is_empty());
        let mut malformed = value;
        malformed["features"][&photo] = json!(vec![0.0_f32; 256]);
        assert!(validated_global_features(
            Some(&serde_json::to_vec(&malformed).unwrap()),
            "athlete-1",
            &model
        )
        .is_empty());
    }

    #[test]
    fn full_multi_athlete_photo_albums_fit_in_one_comparison() {
        // Six existing athlete albums with 46+64+48+32+55+64 photos
        // previously failed at the old hard cap of 256.
        let album_capacity = std::hint::black_box(MAX_COMPARISON_REFERENCE_PHOTOS);
        let cache_capacity = std::hint::black_box(MAX_CACHED_REFERENCE_FEATURES);
        assert!(album_capacity >= 46 + 64 + 48 + 32 + 55 + 64);
        assert!(album_capacity >= 12 * MAX_PLAYER_PHOTOS);
        assert!(cache_capacity >= album_capacity);
    }

    #[test]
    fn photo_comparison_accepts_long_rally_track_sets() {
        assert!(comparison_track_count_supported(1025));
        assert!(comparison_track_count_supported(MAX_TRACKS));
        assert!(!comparison_track_count_supported(MAX_TRACKS + 1));
    }

    #[test]
    fn duplicate_image_shared_by_two_athletes_cannot_identify_either() {
        let photo = |player_id: &str, sha: &str| PhotoInput {
            player_id: player_id.to_owned(),
            project_id: "project".into(),
            video: "match.mp4".into(),
            replay_id: "replay".into(),
            track_id: 1,
            image_sha256: sha.to_owned(),
            path: PathBuf::new(),
        };
        let mut refs = vec![
            photo("first", "same"),
            photo("second", "same"),
            photo("first", "good-first"),
            photo("second", "good-second"),
        ];
        exclude_cross_athlete_reference_collisions(&mut refs);
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].image_sha256, "good-first");
        assert_eq!(refs[1].image_sha256, "good-second");
    }

    #[tokio::test]
    async fn saved_jpeg_decodes_to_openvino_input() {
        let image = tokio::process::Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=red:s=16x32",
                "-frames:v",
                "1",
                "-c:v",
                "mjpeg",
                "-f",
                "image2pipe",
                "pipe:1",
            ])
            .output()
            .await
            .unwrap();
        assert!(image.status.success());
        let input = decode(&image.stdout).await.unwrap();
        assert_eq!(input.len(), volley_inference::reid_openvino::PIXELS * 3);
        assert!(input[2 * volley_inference::reid_openvino::PIXELS] > input[0]);
    }
}
