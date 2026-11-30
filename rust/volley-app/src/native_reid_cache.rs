//! Single trusted read-through cache for verified native CPU Track ID vectors.
//! The cached data is not a player identity and never merges model spaces.
//! The canonical encoder remains volley-inference::reid_openvino.
use crate::versioned_store;
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
};
use volley_inference::reid_openvino::{DIMENSIONS, MODEL_NAME, PREPROCESS};

const MAX_BYTES: u64 = 256 * 1024 * 1024;
const MAX_FEATURES: usize = crate::native_player_tracks::MAX_TRACKS;
pub(crate) const MAX_CACHE_BATCH_TRACKS: usize = 48;
const SCHEMA: &str = "volley-native-reid-embeddings/1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CacheScope {
    pub project_id: String,
    pub video: String,
    pub replay_id: String,
    pub replay_sha256: String,
    pub model_fingerprint: String,
}
fn is_sha(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
fn is_hex_id(s: &str, count: usize) -> bool {
    s.len() == count
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
fn scope_valid(scope: &CacheScope) -> Result<(), String> {
    if !is_hex_id(&scope.project_id, 12)
        || !is_hex_id(&scope.replay_id, 32)
        || !is_sha(&scope.replay_sha256)
        || !is_sha(&scope.model_fingerprint)
        || scope.video.is_empty()
        || scope.video.len() > 255
        || scope.video == "."
        || scope.video == ".."
        || scope.video.contains('/')
        || scope.video.contains('\\')
    {
        return Err("Invalid ReID cache source/model scope".into());
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CacheDocument {
    schema: String,
    project_id: String,
    video: String,
    replay_id: String,
    source_replay_sha256: String,
    model: String,
    model_fingerprint: String,
    preprocessing: String,
    dimensions: usize,
    /// Unconfirmed vectors; a Track ID here is unique only within replay_id.
    features: BTreeMap<u64, Vec<f32>>,
    // Optional for legacy caches. A rally crop may reuse only an identical
    // measured source frame and box, never a vector from an intermission.
    #[serde(default)]
    crop_provenance: BTreeMap<u64, CropProvenance>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CropProvenance {
    pub frame: u64,
    pub crop: [u32; 4],
    #[serde(default)]
    pub shared_rgb: bool,
}

#[derive(Default)]
pub(crate) struct CacheLookup {
    pub vectors: BTreeMap<u64, Vec<f32>>,
    pub provenance: BTreeMap<u64, CropProvenance>,
    pub invalidated: bool,
}
fn normal_vector(vector: &[f32]) -> bool {
    if vector.len() != DIMENSIONS || vector.iter().any(|v| !v.is_finite()) {
        return false;
    }
    let norm = vector.iter().map(|v| (*v as f64).powi(2)).sum::<f64>();
    norm.is_finite() && (norm - 1.0).abs() < 0.005
}

fn checked_path(root: &Path, scope: &CacheScope, create: bool) -> Result<PathBuf, String> {
    scope_valid(scope)?;
    let base = root.join("projects");
    let project = base.join(&scope.project_id);
    let folder = project.join("native_reid_cache");
    for path in [&base, &project, &folder] {
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err("Unsafe native ReID cache directory".into());
            }
            Ok(_) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && create => {
                fs::create_dir(path).map_err(|e| format!("Create ReID cache folder: {e}"))?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(format!("Check ReID cache directory: {e}")),
        }
    }
    Ok(folder.join(format!("{}.json", scope.replay_id)))
}
fn read_document(path: &Path, scope: &CacheScope) -> Result<CacheLookup, String> {
    let Some(raw) = versioned_store::read_optional_bounded(path, MAX_BYTES)? else {
        return Ok(CacheLookup::default());
    };
    let doc: CacheDocument = serde_json::from_slice(&raw)
        .map_err(|e| format!("Invalid saved native ReID cache: {e}"))?;
    if doc.schema != SCHEMA
        || doc.project_id != scope.project_id
        || doc.video != scope.video
        || doc.replay_id != scope.replay_id
        || doc.model != MODEL_NAME
        || doc.preprocessing != PREPROCESS
        || doc.dimensions != DIMENSIONS
    {
        return Err("ReID cache schema or source owner is not supported".into());
    }
    // Invalidating a *whole* source/model snapshot is safer than trying to
    // translate vectors between different feature spaces.
    if doc.source_replay_sha256 != scope.replay_sha256
        || doc.model_fingerprint != scope.model_fingerprint
    {
        return Ok(CacheLookup {
            vectors: BTreeMap::new(),
            provenance: BTreeMap::new(),
            invalidated: true,
        });
    }
    if doc.features.len() > MAX_FEATURES
        || doc
            .features
            .iter()
            .any(|(id, v)| *id == 0 || !normal_vector(v))
    {
        return Err("Corrupt or unnormalized ReID vector in saved cache".into());
    }
    if doc
        .crop_provenance
        .iter()
        .any(|(id, p)| !doc.features.contains_key(id) || p.crop[2] == 0 || p.crop[3] == 0)
    {
        return Err("Invalid ReID crop provenance".into());
    }
    Ok(CacheLookup {
        vectors: doc.features,
        provenance: doc.crop_provenance,
        invalidated: false,
    })
}
pub(crate) fn read(root: &Path, scope: &CacheScope) -> Result<CacheLookup, String> {
    let file = checked_path(root, scope, false)?;
    read_document(&file, scope)
}
/// Merge only server-computed, normalized vectors. A project lock and on-disk
/// exclusive cache lock preserve concurrent requests. A stale model/source
/// resets the old document; no old vector is carried into the new feature space.
#[cfg(test)]
pub(crate) fn merge(
    root: &Path,
    scope: &CacheScope,
    generated: &[(u64, Vec<f32>)],
) -> Result<usize, String> {
    merge_inner(root, scope, generated, &BTreeMap::new())
}
pub(crate) fn merge_with_crops(
    root: &Path,
    scope: &CacheScope,
    generated: &[(u64, Vec<f32>)],
    crops: &BTreeMap<u64, CropProvenance>,
) -> Result<usize, String> {
    if generated.iter().any(|(id, _)| !crops.contains_key(id)) || crops.len() != generated.len() {
        return Err("Missing ReID source crop provenance".into());
    }
    merge_inner(root, scope, generated, crops)
}
fn merge_inner(
    root: &Path,
    scope: &CacheScope,
    generated: &[(u64, Vec<f32>)],
    crops: &BTreeMap<u64, CropProvenance>,
) -> Result<usize, String> {
    scope_valid(scope)?;
    if generated.is_empty()
        || generated.len() > MAX_CACHE_BATCH_TRACKS
        || generated
            .iter()
            .any(|(id, v)| *id == 0 || !normal_vector(v))
    {
        return Err("Invalid native ReID batch for caching".into());
    }
    let file = checked_path(root, scope, true)?;
    let folder = file.parent().ok_or("ReID cache directory absent")?;
    let lockfile = folder.join(".embeddings.lock");
    if fs::symlink_metadata(&lockfile)
        .ok()
        .is_some_and(|m| m.file_type().is_symlink())
    {
        return Err("Unsafe native ReID cache lock".into());
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lockfile)
        .map_err(|e| format!("Open ReID cache lock: {e}"))?;
    lock.lock_exclusive()
        .map_err(|e| format!("Lock ReID cache: {e}"))?;
    let previous = read_document(&file, scope)?;
    let mut combined = previous.vectors;
    let mut provenance = previous.provenance;
    for (id, vector) in generated {
        if !combined.contains_key(id) && combined.len() >= MAX_FEATURES {
            return Err("Native ReID cache track limit exceeded".into());
        }
        combined.insert(*id, vector.clone());
        if let Some(crop) = crops.get(id) {
            provenance.insert(*id, crop.clone());
        } else {
            provenance.remove(id);
        }
    }
    let n = combined.len();
    let value = serde_json::to_value(CacheDocument {
        schema: SCHEMA.into(),
        project_id: scope.project_id.clone(),
        video: scope.video.clone(),
        replay_id: scope.replay_id.clone(),
        source_replay_sha256: scope.replay_sha256.clone(),
        model: MODEL_NAME.into(),
        model_fingerprint: scope.model_fingerprint.clone(),
        preprocessing: PREPROCESS.into(),
        dimensions: DIMENSIONS,
        features: combined,
        crop_provenance: provenance,
    })
    .map_err(|e| format!("Encode ReID feature cache: {e}"))?;
    versioned_store::write_json_checked(folder, &file, &value, MAX_BYTES)?;
    Ok(n)
}

const MAX_INDEPENDENT_FEATURES: usize = 8192;
const MAX_INDEPENDENT_BYTES: u64 = 96 * 1024 * 1024;
const INDEPENDENT_SCHEMA: &str = "volley-native-reid-independent/1";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct IndependentDocument {
    schema: String,
    scope: CacheScope,
    features: BTreeMap<String, Vec<f32>>,
}

pub(crate) fn independent_key(
    scope: &CacheScope,
    source: &Path,
    stamp: (u64, u128),
    offset: f64,
    frame: u64,
    crop: [u32; 4],
    policy: &str,
) -> String {
    use sha2::{Digest, Sha256};
    let identity = serde_json::json!([
        scope.project_id,
        scope.video,
        scope.replay_id,
        scope.replay_sha256,
        scope.model_fingerprint,
        source,
        stamp.0,
        stamp.1.to_string(),
        offset.to_bits(),
        frame,
        crop,
        policy
    ]);
    let mut hash = Sha256::new();
    hash.update(identity.to_string().as_bytes());
    hash.update(b"\0");
    hash.update(source.as_os_str().as_encoded_bytes());
    format!("{:x}", hash.finalize())
}

pub(crate) struct IndependentCropKeys {
    seek: String,
    shared: String,
}

impl IndependentCropKeys {
    pub(crate) fn new(
        scope: &CacheScope,
        source: &Path,
        stamp: (u64, u128),
        offset: f64,
        frame: u64,
        crop: [u32; 4],
    ) -> Self {
        Self {
            seek: independent_key(scope, source, stamp, offset, frame, crop, "seek_ffmpeg_v1"),
            shared: independent_key(
                scope,
                source,
                stamp,
                offset,
                frame,
                crop,
                "shared_rgb_bilinear_v1",
            ),
        }
    }

    pub(crate) fn cached<'a>(
        &self,
        cache: &'a BTreeMap<String, Vec<f32>>,
    ) -> Option<(&str, &'a Vec<f32>)> {
        cache
            .get(&self.shared)
            .map(|v| (self.shared.as_str(), v))
            .or_else(|| cache.get(&self.seek).map(|v| (self.seek.as_str(), v)))
    }

    pub(crate) fn into_key(self, shared_rgb: bool) -> String {
        if shared_rgb {
            self.shared
        } else {
            self.seek
        }
    }
}

fn independent_path(root: &Path, scope: &CacheScope, create: bool) -> Result<PathBuf, String> {
    Ok(checked_path(root, scope, create)?.with_extension("independent.json"))
}

fn read_independent_document(
    path: &Path,
    scope: &CacheScope,
) -> Result<BTreeMap<String, Vec<f32>>, String> {
    let Some(raw) = versioned_store::read_optional_bounded(path, MAX_INDEPENDENT_BYTES)? else {
        return Ok(BTreeMap::new());
    };
    let Ok(doc) = serde_json::from_slice::<IndependentDocument>(&raw) else {
        return Ok(BTreeMap::new());
    };
    if doc.schema != INDEPENDENT_SCHEMA
        || &doc.scope != scope
        || doc.features.len() > MAX_INDEPENDENT_FEATURES
        || doc
            .features
            .iter()
            .any(|(key, vector)| !is_sha(key) || !normal_vector(vector))
    {
        return Ok(BTreeMap::new());
    }
    Ok(doc.features)
}

pub(crate) fn read_independent(
    root: &Path,
    scope: &CacheScope,
) -> Result<BTreeMap<String, Vec<f32>>, String> {
    read_independent_document(&independent_path(root, scope, false)?, scope)
}

pub(crate) fn merge_independent(
    root: &Path,
    scope: &CacheScope,
    generated: &BTreeMap<String, Vec<f32>>,
) -> Result<(), String> {
    if generated.is_empty() {
        return Ok(());
    }
    if generated
        .iter()
        .any(|(key, vector)| !is_sha(key) || !normal_vector(vector))
    {
        return Err("Invalid independent ReID crop feature".into());
    }
    let file = independent_path(root, scope, true)?;
    let folder = file
        .parent()
        .ok_or("Independent ReID cache directory absent")?;
    let lockfile = folder.join(".independent.lock");
    if fs::symlink_metadata(&lockfile)
        .ok()
        .is_some_and(|m| m.file_type().is_symlink())
    {
        return Err("Unsafe independent ReID cache lock".into());
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lockfile)
        .map_err(|e| format!("Open independent ReID cache lock: {e}"))?;
    lock.lock_exclusive()
        .map_err(|e| format!("Lock independent ReID cache: {e}"))?;
    let mut features = read_independent_document(&file, scope)?;
    features.extend(
        generated
            .iter()
            .map(|(key, vector)| (key.clone(), vector.clone())),
    );
    while features.len() > MAX_INDEPENDENT_FEATURES {
        features.pop_first();
    }
    let doc = IndependentDocument {
        schema: INDEPENDENT_SCHEMA.into(),
        scope: scope.clone(),
        features,
    };
    versioned_store::write_json_checked(
        folder,
        &file,
        &serde_json::to_value(doc).map_err(|e| e.to_string())?,
        MAX_INDEPENDENT_BYTES,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;
    fn folder() -> PathBuf {
        let path = std::env::temp_dir().join(format!("native-reid-cache-{}", Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        path
    }
    fn source() -> CacheScope {
        CacheScope {
            project_id: "123456abcdef".into(),
            video: "match.mp4".into(),
            replay_id: "0123456789abcdef0123456789abcdef".into(),
            replay_sha256: "a".repeat(64),
            model_fingerprint: "b".repeat(64),
        }
    }
    fn vector(channel: usize) -> Vec<f32> {
        let mut result = vec![0.0; DIMENSIONS];
        result[channel] = 1.0;
        result
    }
    #[test]
    fn both_reid_entrypoints_reuse_verified_crop_from_either_provider() {
        let root = folder();
        let scope = source();
        let path = Path::new("match.mp4");
        let stamp = (100, 200);
        let crop = [10, 20, 80, 160];
        let keys = || IndependentCropKeys::new(&scope, path, stamp, 0.0, 30, crop);
        for shared in [true, false] {
            let key = keys().into_key(shared);
            let features = BTreeMap::from([(key.clone(), vector(0))]);
            let expected = keys();
            assert_eq!(expected.cached(&features), Some((key.as_str(), &vector(0))));
            merge_independent(&root, &scope, &features).unwrap();
        }
        let restored = read_independent(&root, &scope).unwrap();
        let shared_key = keys().into_key(true);
        assert_eq!(keys().cached(&restored).unwrap().0, shared_key);
        assert!(IndependentCropKeys::new(&scope, path, stamp, 0.0, 31, crop)
            .cached(&restored)
            .is_none());
        assert!(IndependentCropKeys::new(&scope, path, stamp, 1.0, 30, crop)
            .cached(&restored)
            .is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn independent_features_survive_reload_and_reject_changed_provenance() {
        let root = folder();
        let src = source();
        let path = Path::new("match.mp4");
        let crop = [10, 20, 80, 160];
        let key = independent_key(&src, path, (100, 200), 0.0, 30, crop, "seek_ffmpeg_v1");
        let changed = [
            independent_key(&src, path, (100, 201), 0.0, 30, crop, "seek_ffmpeg_v1"),
            independent_key(&src, path, (100, 200), 1.0, 30, crop, "seek_ffmpeg_v1"),
            independent_key(&src, path, (100, 200), 0.0, 31, crop, "seek_ffmpeg_v1"),
            independent_key(
                &src,
                path,
                (100, 200),
                0.0,
                30,
                [11, 20, 80, 160],
                "seek_ffmpeg_v1",
            ),
            independent_key(
                &src,
                path,
                (100, 200),
                0.0,
                30,
                crop,
                "shared_rgb_bilinear_v1",
            ),
        ];
        assert!(read_independent(&root, &src).unwrap().is_empty());
        merge_independent(&root, &src, &BTreeMap::from([(key.clone(), vector(0))])).unwrap();
        let loaded = read_independent(&root, &src).unwrap();
        assert_eq!(loaded.get(&key), Some(&vector(0)));
        assert!(changed.iter().all(|other| !loaded.contains_key(other)));
        merge_independent(
            &root,
            &src,
            &BTreeMap::from([(changed[0].clone(), vector(1))]),
        )
        .unwrap();
        assert_eq!(read_independent(&root, &src).unwrap().len(), 2);
        let mut stale = src.clone();
        stale.model_fingerprint = "c".repeat(64);
        assert!(read_independent(&root, &stale).unwrap().is_empty());
        stale = src.clone();
        stale.replay_sha256 = "d".repeat(64);
        assert!(read_independent(&root, &stale).unwrap().is_empty());
        assert!(
            merge_independent(&root, &src, &BTreeMap::from([(key, vec![0.0; DIMENSIONS])]))
                .is_err()
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn checked_cache_roundtrip_invalidates_whole_model_or_replay_space() {
        let root = folder();
        let src = source();
        assert!(read(&root, &src).unwrap().vectors.is_empty());
        assert_eq!(merge(&root, &src, &[(7, vector(0))]).unwrap(), 1);
        let saved = read(&root, &src).unwrap();
        assert_eq!(saved.vectors.get(&7), Some(&vector(0)));
        assert!(!saved.invalidated);
        let mut new_model = src.clone();
        new_model.model_fingerprint = "c".repeat(64);
        let stale = read(&root, &new_model).unwrap();
        assert!(stale.vectors.is_empty());
        assert!(stale.invalidated);
        assert_eq!(merge(&root, &new_model, &[(7, vector(1))]).unwrap(), 1);
        assert_eq!(
            read(&root, &new_model).unwrap().vectors.get(&7),
            Some(&vector(1))
        );
        assert!(read(&root, &src).unwrap().invalidated);
        let mut new_replay = src.clone();
        new_replay.replay_sha256 = "d".repeat(64);
        assert!(read(&root, &new_replay).unwrap().invalidated);
        let mut new_run = src.clone();
        new_run.replay_id = "f".repeat(32);
        assert!(read(&root, &new_run).unwrap().vectors.is_empty());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn rally_crop_cache_only_reuses_exact_measured_crop() {
        let root = folder();
        let src = source();
        let first = CropProvenance {
            frame: 120,
            crop: [10, 20, 80, 160],
            shared_rgb: false,
        };
        let second = CropProvenance {
            frame: 220,
            crop: [12, 20, 80, 160],
            shared_rgb: false,
        };
        // Legacy vectors are valid for full-replay grouping but do not claim
        // to identify any particular rally crop.
        merge(&root, &src, &[(7, vector(0))]).unwrap();
        assert!(!read(&root, &src).unwrap().provenance.contains_key(&7));
        let mut crops = BTreeMap::new();
        crops.insert(7, first.clone());
        merge_with_crops(&root, &src, &[(7, vector(1))], &crops).unwrap();
        let cached = read(&root, &src).unwrap();
        assert_eq!(cached.provenance.get(&7), Some(&first));
        assert_ne!(cached.provenance.get(&7), Some(&second));
        assert_eq!(cached.vectors.get(&7), Some(&vector(1)));
        // A legacy overwrite must clear the old crop claim.
        merge(&root, &src, &[(7, vector(0))]).unwrap();
        assert!(!read(&root, &src).unwrap().provenance.contains_key(&7));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reid_cache_merges_but_rejects_forged_or_malformed_vectors() {
        let root = folder();
        let src = source();
        assert!(merge(&root, &src, &[(7, vec![0.0; DIMENSIONS])]).is_err());
        assert!(merge(&root, &src, &[(0, vector(0))]).is_err());
        assert_eq!(merge(&root, &src, &[(7, vector(0))]).unwrap(), 1);
        assert_eq!(merge(&root, &src, &[(8, vector(1))]).unwrap(), 2);
        assert_eq!(read(&root, &src).unwrap().vectors.len(), 2);
        let path = checked_path(&root, &src, false).unwrap();
        let mut raw: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        raw["features"]["7"] = serde_json::json!([0.1, 0.1]);
        fs::write(&path, serde_json::to_vec(&raw).unwrap()).unwrap();
        assert!(read(&root, &src).is_err());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn reid_cache_preserves_more_than_1024_measured_track_vectors() {
        let root = folder();
        let src = source();
        let file = checked_path(&root, &src, true).unwrap();
        let doc = CacheDocument {
            schema: SCHEMA.into(),
            project_id: src.project_id.clone(),
            video: src.video.clone(),
            replay_id: src.replay_id.clone(),
            source_replay_sha256: src.replay_sha256.clone(),
            model: MODEL_NAME.into(),
            model_fingerprint: src.model_fingerprint.clone(),
            preprocessing: PREPROCESS.into(),
            dimensions: DIMENSIONS,
            features: (1..=1024_u64).map(|id| (id, vector(0))).collect(),
            crop_provenance: BTreeMap::new(),
        };
        versioned_store::write_json_checked(
            file.parent().unwrap(),
            &file,
            &serde_json::to_value(doc).unwrap(),
            MAX_BYTES,
        )
        .unwrap();
        let crop = CropProvenance {
            frame: 512,
            crop: [8, 4, 64, 128],
            shared_rgb: false,
        };
        let provenance = BTreeMap::from([(1025_u64, crop.clone())]);
        assert_eq!(
            merge_with_crops(&root, &src, &[(1025, vector(1))], &provenance).unwrap(),
            1025
        );
        let after = read(&root, &src).unwrap();
        assert_eq!(after.vectors.len(), 1025);
        assert_eq!(after.provenance.get(&1025), Some(&crop));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn inference_batch_of_48_cached_with_exact_crop_provenance() {
        let root = folder();
        let src = source();
        let generated = (1..=48_u64)
            .map(|id| (id, vector((id - 1) as usize)))
            .collect::<Vec<_>>();
        let crops = generated
            .iter()
            .map(|(id, _)| {
                (
                    *id,
                    CropProvenance {
                        frame: id * 9,
                        crop: [10, 12, 64, 128],
                        shared_rgb: false,
                    },
                )
            })
            .collect::<BTreeMap<_, _>>();
        assert_eq!(
            merge_with_crops(&root, &src, &generated, &crops).unwrap(),
            48
        );
        let saved = read(&root, &src).unwrap();
        assert_eq!(saved.vectors.len(), 48);
        assert_eq!(saved.provenance, crops);
        let extra = (1..=49_u64)
            .map(|id| (id, vector((id - 1) as usize)))
            .collect::<Vec<_>>();
        let extra_crops = extra
            .iter()
            .map(|(id, _)| {
                (
                    *id,
                    CropProvenance {
                        frame: id * 9,
                        crop: [10, 12, 64, 128],
                        shared_rgb: false,
                    },
                )
            })
            .collect::<BTreeMap<_, _>>();
        assert!(merge_with_crops(&root, &src, &extra, &extra_crops).is_err());
        assert_eq!(read(&root, &src).unwrap().vectors.len(), 48);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn symlink_cache_folder_is_rejected() {
        use std::os::unix::fs::symlink;
        let root = folder();
        let src = source();
        let project = root.join("projects").join(&src.project_id);
        fs::create_dir_all(&project).unwrap();
        symlink(&root, project.join("native_reid_cache")).unwrap();
        assert!(read(&root, &src).is_err());
        assert!(merge(&root, &src, &[(7, vector(0))]).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
