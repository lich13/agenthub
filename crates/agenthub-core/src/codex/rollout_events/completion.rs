//! The finished turn a rollout ends with, for the monitor that makes up for a
//! missed Stop hook.
use super::*;

const TAIL_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedTurn {
    pub turn_id: String,
    pub completed_at_ms: i64,
}

/// The thread's last turn, when it ended by itself and nothing followed it. A
/// failed, interrupted, or half-written turn is none, and neither is one a
/// fork copied: only a copy ended before its rollout was created.
pub fn rollout_completed_turn(path: &Path, thread_id: &str) -> Result<Option<CompletedTurn>> {
    // Codex compresses only threads it no longer runs.
    if crate::codex::rollout_file::is_compressed(path) {
        return Ok(None);
    }
    let mut file = crate::file_stamp::open_regular_nofollow(path)?;
    let mut line = Vec::new();
    BufReader::new((&file).take(TAIL_BYTES)).read_until(b'\n', &mut line)?;
    let Some(created_ms) = own_creation_ms(&line, thread_id) else {
        return Ok(None);
    };
    let start = file.metadata()?.len().saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(start))?;
    let mut reader = BufReader::new(file);
    if start > 0 {
        reader.skip_until(b'\n')?;
    }
    let mut last = LastTurn::default();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        let Some(row) = line.strip_suffix(b"\n") else {
            return Ok(None);
        };
        if row.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Ok(value) = serde_json::from_slice(row) else {
            return Ok(None);
        };
        last.push(value);
    }
    Ok(last
        .completed
        .filter(|turn| turn.completed_at_ms > created_ms))
}

fn own_creation_ms(line: &[u8], thread_id: &str) -> Option<i64> {
    let value: Value = serde_json::from_slice(line).ok()?;
    let payload = value.get("payload")?;
    if value["type"] != "session_meta" || payload["id"] != thread_id {
        return None;
    }
    event_time_ms(payload).or_else(|| event_time_ms(&value))
}

#[derive(Default)]
struct LastTurn {
    turn: Option<String>,
    failed: bool,
    completed: Option<CompletedTurn>,
}

impl LastTurn {
    fn push(&mut self, mut value: Value) {
        let previous = self.turn.clone();
        normalize_canonical_turn(&mut value, &mut self.turn);
        let kind = rollout_event_type(&value);
        if previous != self.turn || matches!(kind, "task_started" | "turn_started" | "turn/started")
        {
            self.failed = false;
            self.completed = None;
        }
        match kind {
            "turn_aborted" | "turn/aborted" | "turn_error" => {
                self.failed = true;
                self.completed = None;
            }
            "task_complete" | "turn_completed" | "turn/completed" => {
                self.completed = self.completion(&value).filter(|_| !self.failed);
            }
            _ => {
                if parse_message_event(&value).is_some_and(|message| message.role == "user") {
                    self.completed = None;
                }
            }
        }
    }

    fn completion(&self, value: &Value) -> Option<CompletedTurn> {
        let payload = value.get("payload")?;
        let status = payload
            .get("status")
            .or_else(|| payload.pointer("/turn/status"))
            .and_then(Value::as_str);
        if payload.get("error").is_some_and(|error| !error.is_null())
            || status.is_some_and(|status| !matches!(status, "completed" | "complete" | "success"))
        {
            return None;
        }
        let turn_id = event_turn_id(value).or_else(|| self.turn.clone())?;
        if self.turn.as_ref().is_some_and(|turn| *turn != turn_id) {
            return None;
        }
        Some(CompletedTurn {
            turn_id,
            // Codex records seconds here, and keeps them when a fork copies the turn.
            completed_at_ms: payload.get("completed_at")?.as_i64()?.checked_mul(1_000)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const THREAD: &str = "11111111-1111-4111-8111-111111111111";
    /// 2026-01-01T00:00:00Z
    const CREATED: i64 = 1_767_225_600;

    fn meta(id: &str) -> Value {
        json!({"timestamp":"2026-01-01T00:00:00.500Z","type":"session_meta","payload":{"id":id,"timestamp":"2026-01-01T00:00:00.500Z"}})
    }

    fn started(turn: &str) -> Value {
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":turn}})
    }

    fn complete(turn: &str, at: i64) -> Value {
        json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":turn,"last_agent_message":"done","completed_at":at}})
    }

    fn read(text: &str) -> Option<CompletedTurn> {
        let path =
            std::env::temp_dir().join(format!("agenthub-completed-turn-{}", uuid::Uuid::new_v4()));
        std::fs::write(&path, text).unwrap();
        let turn = rollout_completed_turn(&path, THREAD).unwrap();
        std::fs::remove_file(path).unwrap();
        turn
    }

    fn ending(rows: &[Value]) -> Option<String> {
        let text: String = rows.iter().map(|row| format!("{row}\n")).collect();
        read(&text).map(|turn| turn.turn_id)
    }

    #[test]
    fn a_rollout_ends_with_the_last_turn_it_completed_itself() {
        let done = complete("turn", CREATED + 10);
        let background = json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"turn","item":{"type":"CommandExecution"}}});
        assert_eq!(
            read(&format!("{}\n{done}\n{background}\n", meta(THREAD))),
            Some(CompletedTurn {
                turn_id: "turn".into(),
                completed_at_ms: (CREATED + 10) * 1_000,
            })
        );
        // A sub-agent's result can cause a turn of the main thread.
        let mut caused = done.clone();
        caused["payload"]["root_turn_id"] = json!("elsewhere");
        assert!(ending(&[meta(THREAD), started("turn"), caused]).is_some());
        // The next turn, or the user's next message, is what the thread is at now.
        assert_eq!(
            ending(&[
                meta(THREAD),
                started("turn"),
                done.clone(),
                started("next"),
                complete("next", CREATED + 20)
            ])
            .as_deref(),
            Some("next")
        );
        for later in [
            started("next"),
            json!({"type":"turn_context","payload":{"turn_id":"next"}}),
            json!({"type":"event_msg","payload":{"type":"user_message","message":"fixture"}}),
        ] {
            assert_eq!(
                ending(&[meta(THREAD), started("turn"), done.clone(), later]),
                None
            );
        }
    }

    #[test]
    fn failed_interrupted_copied_and_unfinished_turns_are_no_completion() {
        let with = |key: &str, value: Value| {
            let mut row = complete("turn", CREATED + 10);
            row["payload"][key] = value;
            row
        };
        for row in [
            with("error", json!({"message":"fixture"})),
            with("status", json!("interrupted")),
            with("completed_at", Value::Null),
            // A fork keeps the copied turn's own end, before the fork existed.
            complete("turn", CREATED - 10),
            json!({"type":"event_msg","payload":{"type":"turn_aborted","turn_id":"turn"}}),
        ] {
            assert_eq!(
                ending(&[meta(THREAD), started("turn"), row.clone()]),
                None,
                "{row}"
            );
        }
        let failure = json!({"type":"event_msg","payload":{"type":"error","message":"fixture"}});
        let done = complete("turn", CREATED + 10);
        assert_eq!(
            ending(&[meta(THREAD), started("turn"), failure, done.clone()]),
            None
        );
        assert_eq!(ending(&[meta("other"), done.clone()]), None);
        assert_eq!(ending(std::slice::from_ref(&done)), None);
        assert_eq!(read(&format!("{}\n{done}", meta(THREAD))), None);
        assert_eq!(read(&format!("{}\n{done}\n{{\"type\"", meta(THREAD))), None);
    }

    #[test]
    fn a_turn_longer_than_the_tail_still_ends_the_rollout() {
        let filler =
            json!({"type":"event_msg","payload":{"type":"token_count","fixture":"x".repeat(1024)}});
        let mut text = format!("{}\n{}\n", meta(THREAD), started("turn"));
        while (text.len() as u64) <= TAIL_BYTES {
            text.push_str(&format!("{filler}\n"));
        }
        text.push_str(&format!("{}\n", complete("turn", CREATED + 10)));
        assert_eq!(read(&text).unwrap().turn_id, "turn");
    }
}
