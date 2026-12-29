//! When a conversation last said something. The session list needs it for every
//! session, so it is followed without building the history's events.
use super::{
    history_file, is_system_reminder, leading_native_users, message_parts, native_text,
    record_time, update_text, user_message_key,
};
use anyhow::Result;
use serde_json::Value;
use std::{collections::HashSet, path::Path};

static CACHE: crate::jsonl_cache::JsonlCache<LastMessage> =
    crate::jsonl_cache::JsonlCache::new(crate::resource_limits::GROK_ACTIVITY_CACHE_BYTES)
        .with_entry_limit(crate::resource_limits::CLAUDE_SUMMARY_ENTRIES);

pub(super) fn evict_idle_cache(max_idle: std::time::Duration) {
    CACHE.evict_idle(max_idle);
}

pub(super) fn read(directory: &Path) -> Result<Option<String>> {
    let (path, native) = history_file(directory);
    if !path.exists() {
        return Ok(None);
    }
    CACHE.read(
        &path,
        |_| Ok(0),
        true,
        |state, line, _, _| {
            if let Ok(value) = serde_json::from_slice::<Value>(line) {
                if native {
                    state.push_native(value);
                } else {
                    state.push(&value);
                }
            }
            Ok(())
        },
        |state, info| {
            if info.changed {
                state.settle_user();
                if !native && state.at.is_none() && state.opened_by_user == Some(false) {
                    state.at = leading_native_users(directory)
                        .into_iter()
                        .find_map(|user| user.timestamp);
                }
            }
            Ok(state.at.clone())
        },
        |state| {
            let parts = state.user.as_ref().map_or(0, |user| {
                user.parts
                    .iter()
                    .map(|part| part.to_string().len())
                    .sum::<usize>()
            });
            let updates = state.updates.iter().map(|id| 24 + id.len()).sum::<usize>();
            (256 + parts + updates) as u64
        },
    )
}

#[derive(Default)]
struct LastMessage {
    at: Option<String>,
    /// Whether the first message, tool or plan was the user's.
    opened_by_user: Option<bool>,
    /// The user message being written, chunk by chunk.
    user: Option<UserMessage>,
    updates: HashSet<String>,
}

struct UserMessage {
    key: Option<String>,
    parts: Vec<Value>,
    at: Option<String>,
    /// The conversation's time before it: a message can turn out to be only
    /// context once its envelope closes.
    before: Option<String>,
}

impl LastMessage {
    fn settle_user(&mut self) {
        let Some(user) = &mut self.user else {
            return;
        };
        let parts = Value::Array(std::mem::take(&mut user.parts));
        let message = crate::user_message::parse_user_message("", &parts);
        let shows = !message.text.trim().is_empty() || !message.attachments.is_empty();
        self.at = if shows { &user.at } else { &user.before }.clone();
        if !message.attachments.is_empty() {
            // Nothing later hides an attachment, so its bytes need not stay.
            user.before = user.at.clone();
        } else if let Value::Array(parts) = parts {
            user.parts = parts;
        }
    }

    fn end_user(&mut self) {
        self.settle_user();
        self.user = None;
    }

    fn push_user(&mut self, key: Option<String>, content: Value, at: Option<String>) {
        self.opened_by_user.get_or_insert(true);
        if self.user.as_ref().is_none_or(|user| user.key != key) {
            self.end_user();
        }
        let user = self.user.get_or_insert(UserMessage {
            key,
            parts: Vec::new(),
            at: None,
            before: self.at.clone(),
        });
        user.parts.extend(message_parts(content));
        user.at = at;
    }

    fn push(&mut self, value: &Value) {
        let params = value.get("params").unwrap_or(value);
        let update = params.get("update").unwrap_or(params);
        let kind = update["sessionUpdate"].as_str().unwrap_or_default();
        if kind == "user_message_chunk" {
            if let Some(id) = update["updateId"].as_str() {
                if !self.updates.insert(id.to_owned()) {
                    return;
                }
            }
            let content = update.get("content").cloned().unwrap_or_else(
                || serde_json::json!({"type":"text", "text":update_text(update).unwrap_or_default()}),
            );
            self.push_user(
                user_message_key(params, update),
                content,
                record_time(value),
            );
            return;
        }
        self.end_user();
        match kind {
            "agent_message_chunk" | "thinking" => {
                if update_text(update).is_some_and(|text| !text.trim().is_empty()) {
                    self.at = record_time(value);
                }
            }
            "tool_call" | "tool_call_update" | "plan" => {}
            _ => return,
        }
        self.opened_by_user.get_or_insert(false);
    }

    fn push_native(&mut self, mut value: Value) {
        if is_system_reminder(&value) {
            return;
        }
        let at = record_time(&value);
        let content = value["content"].take();
        match value["type"].as_str() {
            Some("user") => {
                self.end_user();
                self.push_user(None, content, at);
            }
            Some("assistant") => {
                self.end_user();
                if !native_text(&content).trim().is_empty() {
                    self.at = at;
                }
            }
            _ => {}
        }
    }
}
