use super::*;

pub(super) const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
const MAX_LOG_ROW: usize = 8192;
const MAX_LOG_PAGE: usize = 150;
pub(super) const MAX_LOG_ENTRIES: usize = 4000;

/// Append-only structured diagnostics. Function calls are not shell commands;
/// external processes are explicitly labelled with their real executable/argv.
pub(super) fn log_entry(
    path: &Path,
    level: &str,
    kind: &str,
    stage: &str,
    message: &str,
    call: Option<Value>,
) -> Result<(), String> {
    let file_path = path.with_file_name("events.jsonl");
    let before = match fs::symlink_metadata(&file_path) {
        Ok(meta) => {
            if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > MAX_LOG_BYTES {
                return Err("Unsafe or oversized pipeline log".into());
            }
            meta.len()
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
        Err(e) => return Err(format!("Read pipeline log metadata: {e}")),
    };
    let timestamp_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| format!("Clock: {e}"))?
        .as_millis();
    let record = json!({
        "timestamp_ms":timestamp_ms,
        "level":level,"kind":kind,"stage":stage,"message":message,
        "call":call
    });
    let bytes = serde_json::to_vec(&record).map_err(|e| format!("Serialize log entry: {e}"))?;
    if bytes.len() > MAX_LOG_ROW || before + bytes.len() as u64 + 1 > MAX_LOG_BYTES {
        return Err("Pipeline log capacity exceeded".into());
    }
    let mut output = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file_path)
        .map_err(|e| format!("Open pipeline log: {e}"))?;
    let mut line = bytes;
    line.push(b'\n');
    output
        .write_all(&line)
        .map_err(|e| format!("Write pipeline log: {e}"))
}
pub(super) fn log_native(
    path: &Path,
    stage: &str,
    function: &str,
    arguments: Value,
) -> Result<(), String> {
    log_entry(
        path,
        "info",
        "invocation",
        stage,
        "Нативный вызов Rust",
        Some(json!({"type":"native_rust","name":function,"arguments":arguments})),
    )
}
pub(super) fn log_event(
    path: &Path,
    stage: &str,
    level: &str,
    message: &str,
) -> Result<(), String> {
    log_entry(path, level, "event", stage, message, None)
}
#[derive(Deserialize)]
pub struct LogQuery {
    pub(super) project_id: String,
    pub(super) id: String,
    #[serde(default)]
    pub(super) after: usize,
}
fn log_rows(state: &AppState, query: &LogQuery) -> ApiResult<Value> {
    if query.after > MAX_LOG_ENTRIES {
        return Err(storage::bad_request("Недопустимый курсор журнала"));
    }
    let root = folder(state, &query.project_id, false)?;
    let status_file = status_path(&root, &query.id)?;
    let status = read(&status_file)?;
    if status["schema"] != SCHEMA
        || status["project_id"] != query.project_id
        || status["id"] != query.id
    {
        return Err(storage::bad_request("Журнал принадлежит другому запуску"));
    }
    let log_file = status_file.with_file_name("events.jsonl");
    let bytes = match fs::symlink_metadata(&log_file) {
        Ok(info) => {
            if info.file_type().is_symlink() || !info.is_file() || info.len() > MAX_LOG_BYTES {
                return Err(storage::bad_request("Журнал анализа повреждён"));
            }
            fs::read(&log_file).map_err(|e| storage::internal(format!("Read pipeline log: {e}")))?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(storage::internal(format!("Check pipeline log: {e}"))),
    };
    let mut entries = Vec::new();
    let mut total = 0usize;
    // An observer may read while the writer is flushing a final row.
    let complete_len = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    for row in bytes[..complete_len].split(|byte| *byte == b'\n') {
        if row.is_empty() {
            continue;
        }
        if total >= MAX_LOG_ENTRIES {
            return Err(storage::bad_request("Слишком длинный журнал"));
        }
        if total >= query.after && entries.len() < MAX_LOG_PAGE {
            let value = serde_json::from_slice::<Value>(row)
                .map_err(|_| storage::bad_request("Нарушена структура журнала"))?;
            entries.push(value);
        }
        total += 1;
    }
    let offset = query.after.min(total) + entries.len();
    Ok(Json(json!({
        "schema":"volley-studio-pipeline-log/1","project_id":query.project_id,
        "id":query.id,"entries":entries,"next_offset":offset,
        "has_more":offset<total
    })))
}

pub async fn log(
    State(state): State<Arc<AppState>>,
    Query(query): Query<LogQuery>,
) -> ApiResult<Value> {
    tokio::task::spawn_blocking(move || log_rows(&state, &query))
        .await
        .map_err(|error| storage::internal(format!("Read pipeline log worker: {error}")))?
}
