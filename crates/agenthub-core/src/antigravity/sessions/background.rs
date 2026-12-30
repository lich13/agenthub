//! Background commands, and the turn that left them running, as a
//! conversation's own files record them.
use super::annotations::{
    extract_db_user_input_text, wire_field, wire_text, wire_timestamp, wire_varint,
};
use super::cli_meta::inspect_offline_transcript_cached;
use super::*;
use crate::antigravity::{TaskWork, TurnPendingWork};
use crate::file_stamp::{FileStamp, SqliteReadStampPair, StampedCache};
use crate::native_probe::{self, BackgroundWork, NativeStreamSnapshot, NativeTurnEvent};
use std::sync::Arc;

static COMMAND_STEPS_CACHE: StampedCache<SqliteReadStampPair, Arc<Vec<Value>>> =
    StampedCache::new(64, 1024 * 1024);

pub(super) fn evict_idle_command_steps(max_idle: Duration) {
    COMMAND_STEPS_CACHE.evict_idle(max_idle);
}

fn conversation_db(store: &AntigravityPaths, id: &str) -> PathBuf {
    store.conversations_dir().join(format!("{id}.db"))
}

/// Steps of commands that were given a task, and where the user spoke between
/// them, in the app's own JSON form. The database updates them in place, so it
/// also knows of ends nobody was told.
fn command_steps(store: &AntigravityPaths, id: &str) -> Result<Arc<Vec<Value>>> {
    let db_path = conversation_db(store, id);
    let stamp = FileStamp::sqlite_read_pair(&db_path);
    if let Some(cached) = stamp
        .as_ref()
        .and_then(|stamp| COMMAND_STEPS_CACHE.get(&db_path, stamp))
    {
        return Ok(cached);
    }
    let steps = Arc::new(read_command_steps(&db_path)?);
    if let Some(stamp) =
        stamp.filter(|stamp| FileStamp::sqlite_read_pair(&db_path).as_ref() == Some(stamp))
    {
        let weight = 64 + steps.iter().map(json_value_weight).sum::<u64>();
        COMMAND_STEPS_CACHE.insert(db_path, stamp, steps.clone(), weight);
    }
    Ok(steps)
}

fn read_command_steps(db_path: &Path) -> Result<Vec<Value>> {
    let Some(conn) = open_conv_sqlite_readonly(db_path)? else {
        return Ok(Vec::new());
    };
    let columns = crate::db::table_columns(&conn, "steps")?;
    if ![
        "idx",
        "step_type",
        "status",
        "metadata",
        "step_payload",
        "task_details",
    ]
    .iter()
    .all(|name| columns.contains(*name))
    {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT status, metadata, task_details, CASE WHEN step_type = 14 THEN COALESCE(step_payload, X'') END
         FROM steps
         WHERE step_type = 14 OR (task_details IS NOT NULL AND metadata IS NOT NULL)
         ORDER BY idx",
    )?;
    let mut rows = stmt.query([])?;
    let mut steps = Vec::new();
    while let Some(row) = rows.next()? {
        if let Some(input) = row.get::<_, Option<Vec<u8>>>(3)? {
            if extract_db_user_input_text(&input).is_some() {
                steps.push(json!({"type": "CORTEX_STEP_TYPE_USER_INPUT"}));
            }
            continue;
        }
        let status: Option<i64> = row.get(0)?;
        let metadata: Vec<u8> = row.get(1)?;
        let details: Vec<u8> = row.get(2)?;
        let call = wire_field(&metadata, 4);
        let call_text = |number| call.and_then(|call| wire_text(call, number));
        let name = call_text(2).unwrap_or_default();
        if !matches!(name.as_str(), "" | "run_command") {
            continue;
        }
        let time = |blob, number| wire_timestamp(blob, number).map(|at| at.as_millisecond());
        steps.push(json!({
            "status": if status == Some(2) {
                "CORTEX_STEP_STATUS_RUNNING"
            } else {
                "CORTEX_STEP_STATUS_DONE"
            },
            "taskDetails": {
                "id": wire_text(&details, 1),
                "logUri": wire_text(&details, 2),
                "movedToBackgroundAt": time(&details, 8),
            },
            "generic": {"name": name, "arguments": call_text(3)},
            "metadata": {"createdAt": time(&metadata, 1), "completedAt": time(&metadata, 8)},
        }));
    }
    Ok(steps)
}

/// Steps of commands the database still records as running.
pub fn running_command_steps(store: &AntigravityPaths, id: &str) -> Result<Vec<Value>> {
    valid_cascade_id(id)?;
    Ok(command_steps(store, id)?
        .iter()
        .filter(|step| step["status"] == "CORTEX_STEP_STATUS_RUNNING")
        .cloned()
        .collect())
}

/// The commands left running since the user last spoke, from the whole transcript
/// and the states the database keeps for them. See [`TurnPendingWork::task_work`] for
/// `as_of_ms`.
fn offline_task_work(
    store: &AntigravityPaths,
    id: &str,
    now_ms: i64,
    as_of_ms: i64,
) -> Result<TaskWork> {
    let mut work = match inspect_offline_transcript_cached(store, id)? {
        // Every start is in the transcript; most conversations have none open.
        Some(turn) if !turn.tasks.awaits_tasks() => return Ok(TaskWork::Settled),
        Some(turn) => turn.tasks,
        None => TurnPendingWork::default(),
    };
    let from_transcript = work.awaits_tasks();
    for step in command_steps(store, id)?.iter() {
        if from_transcript {
            work.update_task(step);
        } else {
            work.note_task_step(step);
        }
    }
    Ok(work.task_work(&BTreeMap::new(), false, Some(now_ms), Some(as_of_ms)))
}

/// Whether the agent that had the conversation open has quit, and its commands
/// with it. The lock file stays behind; without one nothing is known.
fn owner_exited(store: &AntigravityPaths, id: &str) -> Result<bool> {
    let lock = store.presence_dir().join(format!("{id}.lock"));
    match fs::symlink_metadata(&lock) {
        Ok(_) => Ok(!probe_presence_locked_shared(store, id)?),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err.into()),
    }
}

/// Whether a completion read offline has to wait for a background command.
pub(super) fn offline_completion_is_held(store: &AntigravityPaths, id: &str) -> Result<bool> {
    let now_ms = jiff::Timestamp::now().as_millisecond();
    Ok(
        offline_task_work(store, id, now_ms, now_ms)?.may_wake(Some(now_ms))
            && !owner_exited(store, id)?,
    )
}

/// What became of the commands behind a held completion that was read offline.
pub fn offline_background_work(
    store: &AntigravityPaths,
    id: &str,
    held: &NativeTurnEvent,
) -> Result<BackgroundWork> {
    let scan = scan_offline_store(store, Some(id))?;
    let Some(stream) = scan.streams.first() else {
        ensure!(scan.errors == 0, "无法读取 Antigravity 会话");
        return Ok(BackgroundWork::Superseded);
    };
    if !stream
        .events
        .iter()
        .any(|event| native_probe::same_event(event, held))
    {
        // Even a wake-up without its reply yet is a turn of its own.
        return Ok(if stream.record_count > held.position {
            BackgroundWork::Superseded
        } else {
            BackgroundWork::Running
        });
    }
    if owner_exited(store, id)? {
        return Ok(BackgroundWork::Exited);
    }
    let now_ms = jiff::Timestamp::now().as_millisecond();
    Ok(
        match offline_task_work(store, id, now_ms, held.timestamp_ms)? {
            TaskWork::Running => BackgroundWork::Running,
            TaskWork::Ended(Some(at_ms)) => BackgroundWork::Finished { at_ms },
            TaskWork::Settled | TaskWork::Ended(None) => BackgroundWork::Finished {
                at_ms: held.timestamp_ms,
            },
        },
    )
}

/// The app's stream for `held`, rebuilt from the conversation database once no
/// app is left to ask. It holds the event only while the database still ends
/// with that execution. `None` when the database does not record executions.
pub fn offline_app_stream(
    store: &AntigravityPaths,
    id: &str,
    held: &NativeTurnEvent,
) -> Result<Option<NativeStreamSnapshot>> {
    valid_cascade_id(id)?;
    let Some(conn) = open_conv_sqlite_readonly(&conversation_db(store, id))? else {
        return Ok(None);
    };
    for table in [
        "trajectory_meta",
        "trajectory_metadata_blob",
        "executor_metadata",
    ] {
        if crate::db::table_columns(&conn, table)?.is_empty() {
            return Ok(None);
        }
    }
    let trajectory_id: String = conn.query_row(
        "SELECT trajectory_id FROM trajectory_meta LIMIT 1",
        [],
        |r| r.get(0),
    )?;
    let metadata: Vec<u8> = conn.query_row(
        "SELECT data FROM trajectory_metadata_blob LIMIT 1",
        [],
        |r| r.get(0),
    )?;
    let created = wire_timestamp(&metadata, 2).context("missing Antigravity creation time")?;
    let identity = crate::antigravity::identity(
        id,
        &json!({
            "trajectoryId": trajectory_id,
            "createdTime": protobuf_json_time(created),
            "trajectoryMetadata": {"rootConversationId": wire_text(&metadata, 6).unwrap_or_default()},
        }),
    )?;
    let executor: Vec<u8> = conn.query_row(
        "SELECT data FROM executor_metadata ORDER BY idx DESC LIMIT 1",
        [],
        |r| r.get(0),
    )?;
    let ends_with_held = wire_text(&executor, 9).as_deref() == Some(held.turn_id.as_str())
        && wire_varint(&executor, 3).map(|last| last + 1) == Some(held.position);
    let record_count: u64 =
        conn.query_row("SELECT COALESCE(MAX(idx) + 1, 0) FROM steps", [], |r| {
            r.get(0)
        })?;
    let mut later = conn.prepare("SELECT step_type, metadata FROM steps WHERE idx >= ?1")?;
    let mut later = later.query([held.position])?;
    let mut moved_on = false;
    while let Some(row) = later.next()? {
        let step_type: i64 = row.get(0)?;
        let metadata: Option<Vec<u8>> = row.get(1)?;
        moved_on |= matches!(step_type, 14 | 101)
            || metadata
                .and_then(|metadata| wire_text(&metadata, 12))
                .is_some_and(|execution| execution != held.turn_id);
    }
    let events = if ends_with_held && !moved_on {
        vec![held.clone()]
    } else {
        Vec::new()
    };
    Ok(Some(NativeStreamSnapshot {
        provider: native_probe::NativeProvider::Antigravity,
        session_key: id.into(),
        id: id.into(),
        title: String::new(),
        identity,
        record_count,
        settled_count: record_count,
        events: events.into(),
    }))
}

/// Protobuf's JSON form of a time: as many digits as it needs, in threes.
fn protobuf_json_time(at: jiff::Timestamp) -> String {
    let format = match at.subsec_nanosecond() {
        0 => "%Y-%m-%dT%H:%M:%SZ",
        n if n % 1_000_000 == 0 => "%Y-%m-%dT%H:%M:%S%.3fZ",
        n if n % 1_000 == 0 => "%Y-%m-%dT%H:%M:%S%.6fZ",
        _ => "%Y-%m-%dT%H:%M:%S%.9fZ",
    };
    at.strftime(format).to_string()
}
