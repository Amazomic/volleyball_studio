use serde_json::{json, Value};
use std::{
    collections::HashSet,
    error::Error,
    fs::{self, Metadata},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
type Result<T> = std::result::Result<T, Box<dyn Error>>;
#[derive(Debug, PartialEq, Eq)]
struct Candidate {
    source: PathBuf,
    selection: PathBuf,
    size: u64,
    mtime: u128,
    selection_mtime: u128,
}
struct Plan {
    candidates: Vec<Candidate>,
    active: HashSet<String>,
    cutoff: u128,
}
fn hex_id(s: &str) -> bool {
    s.len() == 32
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn drop_name(s: &str) -> bool {
    let Some((stem, ext)) = s
        .to_ascii_lowercase()
        .rsplit_once('.')
        .map(|(a, b)| (a.to_owned(), b.to_owned()))
    else {
        return false;
    };
    stem.strip_prefix("drop_").is_some_and(hex_id)
        && matches!(
            ext.as_str(),
            "mp4" | "mov" | "mkv" | "avi" | "webm" | "m4v" | "mts"
        )
}
fn no_link(m: &Metadata) -> bool {
    if m.file_type().is_symlink() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    true
}
fn owned_dir(p: &Path) -> Result<()> {
    let m = fs::symlink_metadata(p)?;
    if !no_link(&m) || !m.is_dir() {
        return Err(format!("Unsafe Quick Reel directory: {}", p.display()).into());
    }
    Ok(())
}
fn regular(p: &Path) -> Result<Option<Metadata>> {
    match fs::symlink_metadata(p) {
        Ok(m) if no_link(&m) && m.is_file() => Ok(Some(m)),
        Ok(_) => Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
fn nanos(t: SystemTime) -> Result<u128> {
    Ok(t.duration_since(UNIX_EPOCH)?.as_nanos())
}
fn mtime(m: &Metadata) -> Result<u128> {
    nanos(m.modified()?)
}
fn read_json(p: &Path) -> Result<(Value, Metadata)> {
    let m = regular(p)?
        .filter(|m| m.len() <= 128 * 1024)
        .ok_or_else(|| format!("Unsafe Quick Reel metadata: {}", p.display()))?;
    let bytes = fs::read(p)?;
    if bytes.len() > 128 * 1024 {
        return Err("Quick Reel metadata too large".into());
    }
    Ok((serde_json::from_slice(&bytes)?, m))
}
fn protected(active: &HashSet<String>, source: &Path) -> Result<bool> {
    let target = source.canonicalize()?;
    for p in active {
        let path = Path::new(p);
        if path == source {
            return Ok(true);
        }
        match path.canonicalize() {
            Ok(p)
                if p == target
                    || (cfg!(windows)
                        && p.to_string_lossy()
                            .eq_ignore_ascii_case(&target.to_string_lossy())) =>
            {
                return Ok(true)
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(false)
}

fn plan(root: &Path, sandbox: &Path, id: &str) -> Result<Plan> {
    if root != sandbox.join("quick_reels") {
        return Err(
            "Cleanup allowed ONLY inside canonical isolated Rust Quick Reel sandbox".into(),
        );
    }
    for dir in [
        sandbox.to_path_buf(),
        root.to_path_buf(),
        root.join("uploads"),
        root.join("selections"),
    ] {
        owned_dir(&dir)?;
    }
    if !hex_id(id) {
        return Err("Expected latest Quick Reel UUID".into());
    }
    if read_json(&root.join("latest.json"))?.0["id"] != id {
        return Err("Latest Quick Reel changed; refusing cleanup".into());
    }
    let folder = root.join(id);
    owned_dir(&folder)?;
    let (request, rm) = read_json(&folder.join("request.json"))?;
    if request["id"] != id {
        return Err("Current run metadata mismatch".into());
    }
    let mut active = HashSet::new();
    if let Some(videos) = request.get("videos") {
        for row in videos.as_array().ok_or("Invalid videos")? {
            active.insert(
                row["source"]
                    .as_str()
                    .ok_or("Missing source in current Quick Reel")?
                    .to_owned(),
            );
        }
    }
    let cutoff = mtime(&rm)?;
    let mut entries =
        fs::read_dir(root.join("selections"))?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|e| e.file_name());
    let mut candidates = Vec::new();
    for entry in entries {
        let selection = entry.path();
        if selection.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let Some(stem) = selection
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| hex_id(s))
        else {
            continue;
        };
        if regular(&selection)?.is_none() {
            continue;
        }
        let (record, sm) = read_json(&selection)?;
        if record["id"] != stem || record["display_name"].is_null() {
            continue;
        }
        let Some(source) = record["source"].as_str() else {
            continue;
        };
        let path = Path::new(source);
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if path.parent() != Some(root.join("uploads").as_path())
            || !drop_name(name)
            || active.contains(source)
            || mtime(&sm)? >= cutoff
        {
            continue;
        }
        let Some(meta) = regular(path)? else { continue };
        if protected(&active, path)? {
            continue;
        }
        let modified = mtime(&meta)?;
        if modified >= cutoff
            || record["mtime_ns"].as_u64().map(u128::from) != Some(modified)
            || record["size"].as_u64() != Some(meta.len())
            || record["name"] != name
        {
            continue;
        }
        candidates.push(Candidate {
            source: path.to_owned(),
            selection,
            size: meta.len(),
            mtime: modified,
            selection_mtime: mtime(&sm)?,
        });
    }
    if read_json(&root.join("latest.json"))?.0["id"] != id {
        return Err("Latest run changed while scanning".into());
    }
    Ok(Plan {
        candidates,
        active,
        cutoff,
    })
}
fn execute(root: &Path, sandbox: &Path, id: &str, apply: bool) -> Result<Value> {
    let original = plan(root, sandbox, id)?;
    let mut bytes = 0u64;
    let mut names = Vec::new();
    for c in &original.candidates {
        if apply {
            let current = plan(root, sandbox, id)?;
            if current.cutoff != original.cutoff
                || !current.candidates.contains(c)
                || current
                    .active
                    .contains(c.source.to_str().ok_or("Invalid source path")?)
            {
                return Err("Quick Reel sources changed while cleaning".into());
            }
            if current
                .candidates
                .iter()
                .filter(|v| v.source == c.source)
                .count()
                != 1
            {
                return Err("Multiple selections reference the same upload".into());
            }
            fs::remove_file(&c.source)?;
            fs::remove_file(&c.selection)?;
        }
        bytes = bytes.checked_add(c.size).ok_or("Byte count overflow")?;
        names.push(
            c.source
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or("Invalid filename")?,
        );
    }
    Ok(if apply {
        json!({"mode":"applied","latest_id":id,"protected_current_sources":original.active.len(),"deleted_copies":names,"bytes_reclaimed":bytes})
    } else {
        json!({"mode":"dry-run","latest_id":id,"protected_current_sources":original.active.len(),"candidate_copies":names,"candidate_bytes":bytes})
    })
}
fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let (mut root, mut id, mut apply) = (None, None, false);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--root" => root = Some(PathBuf::from(args.next().ok_or("Missing root")?)),
            "--expected-latest-id" => id = Some(args.next().ok_or("Missing latest ID")?),
            "--apply" => apply = true,
            _ => return Err(format!("Unknown option: {a}").into()),
        }
    }
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .ok_or("Home directory unavailable")?;
    let sandbox = PathBuf::from(home).join(".cache/volley-rust-sandbox");
    let root = std::path::absolute(root.ok_or("--root required")?)?;
    let id = id.ok_or("--expected-latest-id required")?;
    println!(
        "{}",
        serde_json::to_string_pretty(&execute(&root, &sandbox, &id, apply)?)?
    );
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_noncanonical_root() {
        assert!(plan(
            Path::new("other"),
            Path::new("sandbox"),
            "00000000000000000000000000000000"
        )
        .is_err());
    }
    #[test]
    fn accepts_only_upload_names() {
        assert!(drop_name("drop_0123456789abcdef0123456789abcdef.MP4"));
        assert!(!drop_name("drop_0123456789abcdef0123456789abcdef.exe"));
        assert!(!drop_name("../drop_0123456789abcdef0123456789abcdef.mp4"));
    }
    #[test]
    fn dry_run_and_apply_keep_current_original() {
        let base = std::env::temp_dir().join(format!(
            "volley-prune-test-{}-{}",
            std::process::id(),
            nanos(SystemTime::now()).unwrap()
        ));
        let root = base.join("quick_reels");
        let id = "00000000000000000000000000000000";
        let selection_id = "11111111111111111111111111111111";
        for dir in ["uploads", "selections", id] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let name = format!("drop_{selection_id}.mp4");
        let source = root.join("uploads").join(&name);
        fs::write(&source, b"test").unwrap();
        let m = fs::metadata(&source).unwrap();
        let selection = root.join("selections").join(format!("{selection_id}.json"));
        fs::write(&selection,serde_json::to_vec(&json!({"id":selection_id,"source":source.to_str().unwrap(),"display_name":"fixture","name":name,"size":m.len(),"mtime_ns":mtime(&m).unwrap() as u64})).unwrap()).unwrap();
        let earlier = UNIX_EPOCH + std::time::Duration::from_secs(1700000000);
        for p in [&source, &selection] {
            fs::File::options()
                .write(true)
                .open(p)
                .unwrap()
                .set_modified(earlier)
                .unwrap();
        }
        let m = fs::metadata(&source).unwrap();
        fs::write(&selection,serde_json::to_vec(&json!({"id":selection_id,"source":source.to_str().unwrap(),"display_name":"fixture","name":name,"size":m.len(),"mtime_ns":mtime(&m).unwrap() as u64})).unwrap()).unwrap();
        fs::File::options()
            .write(true)
            .open(&selection)
            .unwrap()
            .set_modified(earlier)
            .unwrap();
        let original = root.join("original.mp4");
        fs::write(&original, b"original").unwrap();
        fs::write(root.join("latest.json"), format!("{{\"id\":\"{id}\"}}")).unwrap();
        let request = root.join(id).join("request.json");
        fs::write(&request,serde_json::to_vec(&json!({"id":id,"videos":[{"source":source.to_str().unwrap()},{"source":original.to_str().unwrap()}]})).unwrap()).unwrap();
        assert_eq!(
            execute(&root, &base, id, false).unwrap()["candidate_bytes"],
            0
        );
        fs::write(
            &request,
            serde_json::to_vec(&json!({"id":id,"videos":[{"source":original.to_str().unwrap()}]}))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            execute(&root, &base, id, false).unwrap()["candidate_bytes"],
            4
        );
        assert!(source.exists());
        assert_eq!(
            execute(&root, &base, id, true).unwrap()["bytes_reclaimed"],
            4
        );
        assert!(!source.exists() && !selection.exists() && original.exists());
        fs::remove_dir_all(base).unwrap();
    }
}
