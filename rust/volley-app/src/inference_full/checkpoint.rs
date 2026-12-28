use super::*;
use std::io::{BufRead, BufReader, Seek, SeekFrom};

fn directory_key(identity: &Value) -> Result<String, String> {
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(identity).map_err(|e| e.to_string())?)
    ))
}

pub(super) fn phase1_directory(root: &Path, identity: &Value) -> Result<PathBuf, String> {
    storage::safe_folder(root)?;
    if let Some(run) = root
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| volley_core::contracts::job_id(name))
    {
        let status = storage::read_json(&root.join("status.json"))
            .map_err(|e| format!("{e:?}"))?
            .ok_or("Missing checkpoint owner")?;
        if status["id"] != run
            || status["project_id"] != identity["project"]
            || status["video"] != identity["video"]
        {
            return Err("Invalid checkpoint owner".into());
        }
        let mut scoped = identity.clone();
        if !status["baseline"].is_null() {
            scoped["baseline"] = status["baseline"].clone();
            scoped["pose_inputs"] = status["stage_cache_keys"]["pose"].clone();
            if !scoped["pose_inputs"].is_string() {
                scoped["uncached_run"] = json!(run);
            }
        }
        return shared_phase1_directory(
            root.parent().ok_or("Missing project pipeline root")?,
            &scoped,
        );
    }
    shared_phase1_directory(root, identity)
}

fn shared_phase1_directory(root: &Path, identity: &Value) -> Result<PathBuf, String> {
    phase1_directory_for_version(
        root,
        identity,
        volley_core::ball_interpolation::BALL_STABILIZER_ALGORITHM_VERSION,
        crate::cpu_retrack::TRACK_ASSOCIATION_VERSION,
    )
}

fn phase1_directory_for_version(
    root: &Path,
    identity: &Value,
    stabilizer_version: &str,
    tracking_version: &str,
) -> Result<PathBuf, String> {
    storage::safe_folder(root)?;
    let parent = root.join("phase1_checkpoints");
    if tracking_version == "direct_rally_roster_v44"
        && matches!(
            stabilizer_version,
            "ball_stabilizer_v40" | "ball_stabilizer_v41"
        )
        && parent.try_exists().map_err(|e| e.to_string())?
    {
        storage::safe_folder(&parent)?;
        for build in [
            identity["build"]
                .as_str()
                .ok_or("Missing checkpoint build")?,
            "d7471123ce674c33277a8bad3479d755b90542a0",
            "edcdd2e0f67c112a56fb5a1d54864ea6e9892b07",
        ] {
            let mut legacy = identity.clone();
            legacy["build"] = json!(build);
            let path = parent.join(directory_key(&legacy)?);
            if path.try_exists().map_err(|e| e.to_string())? {
                storage::safe_folder(&path)?;
                if storage::read_json(&path.join("identity.json"))
                    .map_err(|e| format!("{e:?}"))?
                    .as_ref()
                    == Some(&legacy)
                {
                    return Ok(path);
                }
            }
        }
    }
    let mut stable = identity.clone();
    stable["schema"] = json!("volley-phase1-checkpoint/2");
    stable["tracking_version"] = json!(tracking_version);
    stable["stabilizer_version"] = json!(stabilizer_version);
    stable["build"] = Value::Null;
    let key = directory_key(&stable)?;
    stable["build"] = identity["build"].clone();
    open_directory(root, &stable, key, true)
}

pub(super) fn directory(root: &Path, identity: &Value) -> Result<PathBuf, String> {
    open_directory(root, identity, directory_key(identity)?, false)
}

fn open_directory(
    root: &Path,
    identity: &Value,
    key: String,
    versioned: bool,
) -> Result<PathBuf, String> {
    storage::safe_folder(root)?;
    let parent = root.join("phase1_checkpoints");
    let ensure = |path: &Path| match fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => storage::safe_folder(path),
        Err(e) => Err(e.to_string()),
    };
    ensure(&parent)?;
    let path = parent.join(key);
    ensure(&path)?;
    let manifest = path.join("identity.json");
    match storage::read_json(&manifest).map_err(|e| format!("{e:?}"))? {
        Some(mut saved) => {
            if versioned
                && saved["build"].as_str().is_some_and(|sha| {
                    sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())
                })
            {
                saved["build"] = identity["build"].clone();
            }
            if saved != *identity {
                return Err("Phase 1 checkpoint identity mismatch".into());
            }
        }
        None => storage::write_json_atomic(&manifest, identity).map_err(|e| format!("{e:?}"))?,
    }
    Ok(path)
}

pub(crate) fn model_digest(repo: &Path, file: &str) -> Result<String, String> {
    use std::io::Read;
    let mut input = File::open(repo.join("models").join(file))
        .map_err(|e| format!("Open checkpoint model {file}: {e}"))?;
    let mut hash = Sha256::new();
    let mut chunk = vec![0u8; 1024 * 1024];
    loop {
        let len = input.read(&mut chunk).map_err(|e| e.to_string())?;
        if len == 0 {
            break;
        }
        hash.update(&chunk[..len]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

const MAX_CHECKPOINT_ROW: usize = storage::MAX_JSONL_ROW_BYTES * 2 + 4096;
const MAX_CHECKPOINT_FILE: u64 = 64 * 1024 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedWindow {
    first_frame: u64,
    payload: String,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SavedDetection {
    frame_index: u64,
    class_name: String,
    score: f32,
    bbox_xyxy_norm: [f32; 4],
    query_index: Option<usize>,
    touch_probability: Option<f32>,
    head_point_norm: Option<[f32; 2]>,
}

impl SavedDetection {
    pub(super) fn into_raw(self, class: &'static str) -> Result<RawDetection, String> {
        if self.class_name != class {
            return Err("Detector checkpoint class mismatch".into());
        }
        Ok(RawDetection {
            frame_index: self.frame_index,
            class_name: class,
            score: self.score,
            bbox_xyxy_norm: self.bbox_xyxy_norm,
            query_index: self.query_index,
            touch_probability: self.touch_probability,
            head_point_norm: self.head_point_norm,
        })
    }
}

pub(super) struct DetectionJournal {
    file: File,
    reader: Option<BufReader<File>>,
    class: &'static str,
    next_frame: u64,
    valid_bytes: u64,
    pending: bool,
    replayed: Option<Vec<RawDetection>>,
}

impl DetectionJournal {
    pub(super) fn open(folder: &Path, name: &str, class: &'static str) -> Result<Self, String> {
        storage::safe_folder(folder)?;
        let path = folder.join(name);
        let file = match fs::symlink_metadata(&path) {
            Ok(_) => {
                storage::safe_file(folder, name, MAX_CHECKPOINT_FILE)?;
                OpenOptions::new().write(true).read(true).open(&path)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => OpenOptions::new()
                .write(true)
                .read(true)
                .create_new(true)
                .open(&path),
            Err(e) => return Err(format!("Inspect detector checkpoint: {e}")),
        }
        .map_err(|e| format!("Open detector checkpoint: {e}"))?;
        let reader = BufReader::new(File::open(&path).map_err(|e| e.to_string())?);
        Ok(Self {
            file,
            reader: Some(reader),
            class,
            next_frame: 0,
            valid_bytes: 0,
            pending: false,
            replayed: None,
        })
    }

    fn read_line(reader: &mut BufReader<File>) -> Result<Option<Vec<u8>>, String> {
        let mut line = Vec::new();
        loop {
            let chunk = reader.fill_buf().map_err(|e| e.to_string())?;
            if chunk.is_empty() {
                return Ok(None);
            }
            let count = chunk
                .iter()
                .position(|&b| b == b'\n')
                .map_or(chunk.len(), |pos| pos + 1);
            if line.len() + count > MAX_CHECKPOINT_ROW {
                return Err("Detector checkpoint row exceeds limit".into());
            }
            let complete = chunk[count - 1] == b'\n';
            line.extend_from_slice(&chunk[..count]);
            reader.consume(count);
            if complete {
                return Ok(Some(line));
            }
        }
    }

    fn validate(&self, first: u64, records: &[RawDetection]) -> Result<(), String> {
        let end = first
            .checked_add(9)
            .ok_or("Detector checkpoint frame overflow")?;
        if records.iter().any(|row| {
            row.class_name != self.class
                || !(first..end).contains(&row.frame_index)
                || !row.score.is_finite()
                || !row.bbox_xyxy_norm.iter().all(|n| n.is_finite())
                || row.touch_probability.is_some_and(|n| !n.is_finite())
                || row
                    .head_point_norm
                    .is_some_and(|p| !p.iter().all(|n| n.is_finite()))
        }) {
            return Err("Detector checkpoint contains invalid observations".into());
        }
        Ok(())
    }

    pub(super) fn cached(&mut self, first_frame: u64) -> Result<Option<Vec<RawDetection>>, String> {
        if first_frame != self.next_frame || self.pending {
            return Err("Detector checkpoint windows are not contiguous".into());
        }
        let line = self
            .reader
            .as_mut()
            .map(Self::read_line)
            .transpose()?
            .flatten();
        let records = if let Some(line) = line {
            let saved: SavedWindow = serde_json::from_slice(&line)
                .map_err(|e| format!("Corrupt detector checkpoint: {e}"))?;
            if saved.first_frame != first_frame
                || saved.sha256 != format!("{:x}", Sha256::digest(saved.payload.as_bytes()))
            {
                return Err("Detector checkpoint window or checksum mismatch".into());
            }
            let rows: Vec<SavedDetection> = serde_json::from_str(&saved.payload)
                .map_err(|e| format!("Invalid detector checkpoint observations: {e}"))?;
            let records = rows
                .into_iter()
                .map(|row| row.into_raw(self.class))
                .collect::<Result<Vec<_>, String>>()?;
            self.validate(first_frame, &records)?;
            self.valid_bytes += line.len() as u64;
            Some(records)
        } else {
            if self.reader.take().is_some() {
                let len = self.file.metadata().map_err(|e| e.to_string())?.len();
                if len != self.valid_bytes {
                    self.file
                        .set_len(self.valid_bytes)
                        .map_err(|e| format!("Discard incomplete detector window: {e}"))?;
                    self.file.sync_all().map_err(|e| e.to_string())?;
                }
                self.file
                    .seek(SeekFrom::Start(self.valid_bytes))
                    .map_err(|e| e.to_string())?;
            }
            None
        };
        self.pending = true;
        self.replayed = records.clone();
        Ok(records)
    }

    pub(super) fn commit(
        &mut self,
        first_frame: u64,
        records: &[RawDetection],
    ) -> Result<(), String> {
        if !self.pending || first_frame != self.next_frame {
            return Err("Detector checkpoint commit has no matching window".into());
        }
        self.validate(first_frame, records)?;
        if let Some(cached) = self.replayed.take() {
            if cached != records {
                return Err("Replayed detector observations changed".into());
            }
        } else {
            let payload = serde_json::to_string(records).map_err(|e| e.to_string())?;
            let saved = SavedWindow {
                first_frame,
                sha256: format!("{:x}", Sha256::digest(payload.as_bytes())),
                payload,
            };
            let mut line = serde_json::to_vec(&saved).map_err(|e| e.to_string())?;
            line.push(b'\n');
            if line.len() > MAX_CHECKPOINT_ROW
                || self.valid_bytes + line.len() as u64 > MAX_CHECKPOINT_FILE
            {
                return Err("Detector checkpoint exceeds storage limit".into());
            }
            self.file
                .write_all(&line)
                .map_err(|e| format!("Write detector checkpoint: {e}"))?;
            self.file
                .sync_data()
                .map_err(|e| format!("Sync detector checkpoint: {e}"))?;
            self.valid_bytes += line.len() as u64;
        }
        self.next_frame = first_frame
            .checked_add(9)
            .ok_or("Detector checkpoint frame overflow")?;
        self.pending = false;
        Ok(())
    }

    pub(super) fn complete_windows(
        mut self,
        frames: u64,
        cancelled: &AtomicBool,
    ) -> Result<Option<Vec<Vec<RawDetection>>>, String> {
        let mut windows = Vec::new();
        for index in 0..frames / 9 {
            if cancelled.load(Ordering::Acquire) {
                return Err("cancelled".into());
            }
            let first = index * 9;
            let Some(rows) = self.cached(first)? else {
                return Ok(None);
            };
            self.commit(first, &rows)?;
            windows.push(rows);
        }
        self.finish()?;
        Ok(Some(windows))
    }

    pub(super) fn finish(&mut self) -> Result<(), String> {
        if self.pending && self.replayed.is_some() {
            return Err("Detector checkpoint has an unconsumed complete window".into());
        }
        if let Some(reader) = self.reader.as_mut() {
            if Self::read_line(reader)?.is_some() {
                return Err("Detector checkpoint extends beyond the decoded video".into());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compatible_checkpoint_keeps_provenance_and_requires_matching_inputs() {
        let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
        fs::create_dir(&root).unwrap();
        let mut identity = json!({"schema":"volley-phase1-checkpoint/1","build":"edcdd2e0f67c112a56fb5a1d54864ea6e9892b07","stamp":[42,9],"range":[1,2]});
        let saved = directory(&root, &identity).unwrap();
        let manifest = fs::read(saved.join("identity.json")).unwrap();
        identity["build"] = json!("a".repeat(40));
        for version in ["ball_stabilizer_v40", "ball_stabilizer_v41"] {
            assert_eq!(
                phase1_directory_for_version(&root, &identity, version, "direct_rally_roster_v44")
                    .unwrap(),
                saved
            );
            assert_ne!(
                phase1_directory_for_version(
                    &root,
                    &identity,
                    version,
                    crate::cpu_retrack::TRACK_ASSOCIATION_VERSION
                )
                .unwrap(),
                saved
            );
        }
        let current = phase1_directory(&root, &identity).unwrap();
        assert_ne!(current, saved);
        assert_ne!(
            saved,
            phase1_directory_for_version(
                &root,
                &identity,
                "ball_stabilizer_v42",
                "direct_rally_roster_v44"
            )
            .unwrap()
        );
        assert_eq!(fs::read(saved.join("identity.json")).unwrap(), manifest);
        identity["range"] = json!([1, 3]);
        let new = phase1_directory(&root, &identity).unwrap();
        assert_ne!(new, saved);
        assert_ne!(new, current);
        identity["build"] = json!("b".repeat(40));
        assert_eq!(phase1_directory(&root, &identity).unwrap(), new);
        identity["stamp"] = json!([42, 10]);
        assert_ne!(phase1_directory(&root, &identity).unwrap(), new);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unified_checkpoints_require_selected_result_and_pose_inputs() {
        let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let identity = json!({"schema":"volley-phase1-checkpoint/1","build":"a".repeat(40),"project":"abc123def456","video":"match.mp4"});
        let resolve = |baseline: &str, key: &str| {
            let id = Uuid::new_v4().simple().to_string();
            let dir = root.join(&id);
            fs::create_dir_all(&dir).unwrap();
            let status = json!({"id":id,"project_id":identity["project"],"video":identity["video"],"baseline":{"run":baseline.repeat(32)},"stage_cache_keys":{"pose":key.repeat(64)}});
            storage::write_json_atomic(&dir.join("status.json"), &status).unwrap();
            phase1_directory(&dir, &identity).unwrap()
        };
        let original = resolve("a", "b");
        assert_eq!(original.parent().unwrap(), root.join("phase1_checkpoints"));
        assert_eq!(original, resolve("a", "b"));
        assert_ne!(original, resolve("c", "b"));
        assert_ne!(original, resolve("a", "d"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn complete_ball_journal_requires_all_windows_and_valid_checksums() {
        let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
        fs::create_dir(&root).unwrap();
        let name = "ball.jsonl.partial";
        let cancel = AtomicBool::new(false);
        let open = || DetectionJournal::open(&root, name, "ball").unwrap();
        {
            let mut journal = open();
            assert!(journal.cached(0).unwrap().is_none());
            journal.commit(0, &[]).unwrap();
        }
        assert!(open().complete_windows(19, &cancel).unwrap().is_none());
        assert_eq!(
            open().complete_windows(17, &cancel).unwrap().unwrap().len(),
            1
        );
        assert!(open().complete_windows(17, &AtomicBool::new(true)).is_err());
        let file = root.join(name);
        let line = fs::read_to_string(&file).unwrap().replace("[]", "[ ]");
        fs::write(file, line).unwrap();
        assert!(open().complete_windows(17, &cancel).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn checkpoint_replays_completed_windows_including_empty_and_discards_torn_tail() {
        let folder =
            std::env::temp_dir().join(format!("volley-detector-checkpoint-{}", Uuid::new_v4()));
        fs::create_dir(&folder).unwrap();
        let name = "players.jsonl.partial";
        let record = RawDetection {
            frame_index: 4,
            class_name: "player",
            score: 0.7,
            bbox_xyxy_norm: [0.1, 0.2, 0.5, 0.7],
            query_index: Some(0),
            touch_probability: None,
            head_point_norm: None,
        };
        {
            let mut journal = DetectionJournal::open(&folder, name, "player").unwrap();
            assert!(journal.cached(0).unwrap().is_none());
            journal.commit(0, std::slice::from_ref(&record)).unwrap();
            assert!(journal.cached(9).unwrap().is_none());
            journal.commit(9, &[]).unwrap();
        }
        let file = folder.join(name);
        OpenOptions::new()
            .append(true)
            .create(true)
            .open(&file)
            .unwrap()
            .write_all(b"{\"first_frame\":18")
            .unwrap();
        {
            let mut journal = DetectionJournal::open(&folder, name, "player").unwrap();
            assert_eq!(journal.cached(0).unwrap(), Some(vec![record.clone()]));
            journal.commit(0, std::slice::from_ref(&record)).unwrap();
            assert_eq!(journal.cached(9).unwrap(), Some(vec![]));
            journal.commit(9, &[]).unwrap();
            assert!(journal.cached(18).unwrap().is_none());
            journal.commit(18, &[]).unwrap();
        }
        {
            let mut journal = DetectionJournal::open(&folder, name, "player").unwrap();
            assert_eq!(journal.cached(0).unwrap(), Some(vec![record.clone()]));
            journal.commit(0, std::slice::from_ref(&record)).unwrap();
            assert_eq!(journal.cached(9).unwrap(), Some(vec![]));
            journal.commit(9, &[]).unwrap();
            assert_eq!(journal.cached(18).unwrap(), Some(vec![]));
        }
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn checkpoint_rejects_complete_corrupt_rows_and_noncontiguous_frames() {
        let folder =
            std::env::temp_dir().join(format!("volley-detector-checkpoint-{}", Uuid::new_v4()));
        fs::create_dir(&folder).unwrap();
        let name = "players.jsonl.partial";
        fs::write(folder.join(name), b"{}\n").unwrap();
        {
            let mut journal = DetectionJournal::open(&folder, name, "player").unwrap();
            assert!(journal.cached(0).is_err());
        }
        fs::remove_file(folder.join(name)).unwrap();
        {
            let mut journal = DetectionJournal::open(&folder, name, "player").unwrap();
            assert!(journal.cached(9).is_err());
        }
        fs::remove_dir_all(folder).unwrap();
    }
}
