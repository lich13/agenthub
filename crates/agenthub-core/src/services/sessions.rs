use crate::{
    codex::{self, CodexPaths},
    grok::{self, GrokPaths},
    selected_codex,
};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, path::PathBuf};

pub const MAX_BATCH_SIZE: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionProvider {
    Codex,
    #[serde(rename = "claude_code")]
    Claude,
    Grok,
    Grokbot,
    Antigravity,
    Dsh,
    Pi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionOperation {
    Archive,
    Restore,
    Delete,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionBatchRequest {
    pub provider: SessionProvider,
    pub operation: SessionOperation,
    pub session_keys: Vec<String>,
    #[serde(default)]
    pub include_descendants: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionBatchItem {
    pub session_key: String,
    pub id: String,
    pub title: String,
    pub paths: Vec<PathBuf>,
    pub bytes: u64,
    pub allowed: bool,
    pub reason: Option<String>,
    pub fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub descendants: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionBatchPreview {
    pub provider: SessionProvider,
    pub operation: SessionOperation,
    pub items: Vec<SessionBatchItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionBatchSelection {
    pub session_key: String,
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default)]
    pub descendants: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionBatchExecuteRequest {
    pub provider: SessionProvider,
    pub operation: SessionOperation,
    pub items: Vec<SessionBatchSelection>,
    #[serde(default)]
    pub confirmed: bool,
    #[serde(default)]
    pub include_descendants: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionBatchItemResult {
    pub session_key: String,
    pub status: String,
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deleted_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub residuals: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionBatchResult {
    pub items: Vec<SessionBatchItemResult>,
}

pub struct SessionUseCases {
    pub platform: crate::platform::PlatformPaths,
    pub codex: CodexPaths,
    pub grok: GrokPaths,
    pub claude: crate::claude::ClaudePaths,
    pub antigravity: crate::antigravity::sessions::AntigravityPaths,
    pub dsh: crate::dsh::DshPaths,
    pub pi: crate::pi::PiPaths,
}

fn validate(provider: SessionProvider, operation: SessionOperation, keys: &[String]) -> Result<()> {
    ensure!(provider != SessionProvider::Grokbot, "Grok Bot 仅支持阅读");
    ensure!(
        !keys.is_empty() && (operation == SessionOperation::Delete || keys.len() <= MAX_BATCH_SIZE),
        "每批请选择 1 至 100 个线程"
    );
    ensure!(
        matches!(
            provider,
            SessionProvider::Codex | SessionProvider::Antigravity | SessionProvider::Dsh
        ) || operation == SessionOperation::Delete,
        "此 provider 不支持归档或恢复"
    );
    let mut unique = HashSet::new();
    for key in keys {
        ensure!(
            !key.trim().is_empty() && !key.chars().any(char::is_control),
            "无效的线程定位键"
        );
        ensure!(unique.insert(key), "同一批次不能重复选择线程");
    }
    Ok(())
}

impl SessionUseCases {
    pub fn attachment_read(
        &self,
        request: crate::user_message::SessionAttachmentRequest,
    ) -> Result<crate::user_message::SessionAttachmentResponse> {
        for value in [
            &request.session_key,
            &request.message_id,
            &request.attachment_id,
        ] {
            ensure!(
                !value.is_empty() && value.len() <= 512 && !value.chars().any(char::is_control),
                "无效的附件定位键"
            );
        }
        if request.root_thread_id.is_some() {
            return match request.provider {
                SessionProvider::Codex => codex::subagents::read_attachment(&self.codex, &request),
                SessionProvider::Antigravity => {
                    crate::antigravity::subagents::read_attachment(&self.antigravity, &request)
                }
                _ => anyhow::bail!("子智能体附件仅支持 Codex 与 Antigravity"),
            };
        }
        let mut message = match request.provider {
            SessionProvider::Grokbot => {
                ensure!(
                    self.platform.kind == crate::platform::PlatformKind::Macos,
                    "Grok Bot 仅限本机"
                );
                crate::grokbot::load_all_events(
                    &crate::grokbot::GrokBotPaths::default_for_user()?,
                    &request.session_key,
                )?
                .iter()
                .filter_map(|e| e.user_message.as_ref())
                .find(|m| m.id == request.message_id)
                .cloned()
            }
            SessionProvider::Claude => {
                return crate::claude::read_attachment(&self.claude, &request);
            }
            SessionProvider::Antigravity => {
                return crate::antigravity::sessions::read_attachment(&self.antigravity, &request);
            }
            SessionProvider::Dsh => {
                return crate::dsh::sessions::read_attachment(&self.dsh, &request);
            }
            SessionProvider::Pi => {
                return crate::pi::sessions::read_attachment(&self.pi, &request);
            }
            SessionProvider::Codex => {
                codex::local_thread_summary(&self.codex, &request.session_key)?
                    .map(|summary| {
                        codex::thread_detail_page_from_summary(summary, false, None, None, None)
                    })
                    .transpose()?
                    .into_iter()
                    .flat_map(|detail| detail.blocks)
                    .filter_map(|block| block.user_message)
                    .find(|message| message.id == request.message_id)
            }
            SessionProvider::Grok => {
                grok::grok_session_detail_without_storage(&self.grok, &request.session_key)?
                    .events
                    .iter()
                    .filter_map(|event| event.user_message.as_ref())
                    .find(|message| message.id == request.message_id)
                    .cloned()
            }
        }
        .ok_or_else(|| anyhow::anyhow!("会话消息已变化或不存在，请刷新会话"))?;
        if request.provider == SessionProvider::Grokbot {
            message.refresh_files(None);
        }
        message.read_attachment(&request.attachment_id)
    }

    pub fn bulk_preview(&self, request: SessionBatchRequest) -> Result<SessionBatchPreview> {
        let SessionBatchRequest {
            provider,
            operation,
            session_keys: keys,
            include_descendants,
        } = request;
        validate(provider, operation, &keys)?;
        let grok =
            (provider == SessionProvider::Grok).then(|| grok::DeletionContext::new(&self.grok));
        let previews: Vec<Result<SessionBatchItem>> = match provider {
            SessionProvider::Grokbot => unreachable!("rejected by validate"),
            SessionProvider::Codex if operation == SessionOperation::Delete => {
                selected_codex::tree::preview_batch(&self.codex, &keys, include_descendants)
                    .into_iter()
                    .zip(&keys)
                    .map(|(preview, key)| {
                        let tree = preview?;
                        let p = tree.selected;
                        Ok(SessionBatchItem {
                            descendants: tree.ids.into_iter().filter(|id| id != key).collect(),
                            warnings: tree.warnings,
                            ..allowed_item(key, p.id, p.title, p.paths, p.bytes, p.fingerprint)
                        })
                    })
                    .collect()
            }
            SessionProvider::Codex => selected_codex::preview_archives(
                &self.codex,
                &keys,
                operation == SessionOperation::Archive,
            )
            .into_iter()
            .zip(&keys)
            .map(|(preview, key)| {
                let p = preview?;
                Ok(allowed_item(
                    key,
                    p.id,
                    p.title,
                    p.paths,
                    p.bytes,
                    p.fingerprint,
                ))
            })
            .collect(),
            SessionProvider::Claude => {
                let context =
                    crate::claude::DeletionContext::new(&self.claude).map(|mut context| {
                        context.select_preview(&self.claude, &keys);
                        context
                    });
                keys.iter()
                    .map(|key| {
                        let context = context
                            .as_ref()
                            .map_err(|error| anyhow::anyhow!("{error:#}"))?;
                        let p = context.preview(&self.claude, key)?;
                        Ok(SessionBatchItem {
                            warnings: p.warnings.unwrap_or_default(),
                            ..allowed_item(key, p.id, p.title, p.paths, p.bytes, p.fingerprint)
                        })
                    })
                    .collect()
            }
            SessionProvider::Grok => {
                let context = grok.as_ref().expect("Grok deletion context");
                keys.iter()
                    .map(|key| {
                        let p = context.preview(key)?;
                        Ok(allowed_item(
                            key,
                            p.id,
                            p.title,
                            vec![p.path],
                            p.bytes,
                            p.fingerprint,
                        ))
                    })
                    .collect()
            }
            SessionProvider::Antigravity => crate::antigravity::sessions::preview_batch(
                &self.antigravity,
                &keys,
                operation,
                include_descendants,
            ),
            SessionProvider::Dsh => crate::dsh::sessions::preview_batch(
                &self.dsh,
                &keys,
                operation,
                include_descendants,
            ),
            SessionProvider::Pi => crate::pi::sessions::preview_delete_batch(&self.pi, &keys),
        };
        let items = previews
            .into_iter()
            .zip(&keys)
            .map(|(item, key)| {
                item.unwrap_or_else(|error| {
                    self.blocked_item(provider, key, format!("{error:#}"), grok.as_ref())
                })
            })
            .collect();
        Ok(SessionBatchPreview {
            provider,
            operation,
            items,
        })
    }

    fn blocked_item(
        &self,
        provider: SessionProvider,
        key: &str,
        reason: String,
        grok: Option<&grok::DeletionContext>,
    ) -> SessionBatchItem {
        let summary = match provider {
            SessionProvider::Grokbot => None,
            SessionProvider::Claude => {
                crate::claude::claude_session_summary_without_storage(&self.claude, key)
                    .ok()
                    .map(|s| (s.id, s.title, vec![s.path]))
            }
            SessionProvider::Codex => codex::local_thread_summary(&self.codex, key)
                .ok()
                .flatten()
                .map(|s| (s.id, s.title, s.rollout_path.into_iter().collect())),
            SessionProvider::Grok => grok
                .and_then(|context| context.summary(key).ok())
                .map(|s| (s.id, s.title, vec![s.path])),
            SessionProvider::Antigravity => {
                crate::antigravity::sessions::session_summary_without_storage(
                    &self.antigravity,
                    key,
                )
                .ok()
                .map(|s| (s.id, s.title, vec![s.path]))
            }
            SessionProvider::Dsh => {
                crate::dsh::sessions::session_summary_without_storage(&self.dsh, key)
                    .ok()
                    .map(|s| (s.id, s.title, vec![s.path]))
            }
            SessionProvider::Pi => {
                crate::pi::sessions::session_summary_without_storage(&self.pi, key)
                    .ok()
                    .map(|s| (s.id, s.title, vec![s.path]))
            }
        };
        let (id, title, paths) =
            summary.unwrap_or_else(|| (key.to_owned(), key.to_owned(), Vec::new()));
        SessionBatchItem {
            session_key: key.to_owned(),
            id,
            title,
            bytes: crate::session_delete::size(&paths).1,
            paths,
            allowed: false,
            reason: Some(reason),
            fingerprint: None,
            descendants: Vec::new(),
            warnings: Vec::new(),
        }
    }

    pub fn bulk_execute(&self, request: SessionBatchExecuteRequest) -> Result<SessionBatchResult> {
        let SessionBatchExecuteRequest {
            provider,
            operation,
            items,
            confirmed,
            include_descendants,
        } = request;
        let keys: Vec<_> = items.iter().map(|item| item.session_key.clone()).collect();
        validate(provider, operation, &keys)?;
        ensure!(
            operation != SessionOperation::Delete || confirmed,
            "删除需要明确确认"
        );
        let results: Vec<Result<SessionBatchItemResult>> = match provider {
            SessionProvider::Grokbot => unreachable!("rejected by validate"),
            SessionProvider::Codex if operation == SessionOperation::Delete => {
                self.delete_codex(&items, include_descendants)
            }
            // Verifies its whole batch against one inventory.
            SessionProvider::Codex => {
                let targets: Vec<_> = items
                    .iter()
                    .map(|item| (item.session_key.as_str(), item.fingerprint.as_str()))
                    .collect();
                selected_codex::execute_archives(
                    &self.codex,
                    &targets,
                    operation == SessionOperation::Archive,
                )
                .into_iter()
                .map(|result| result.map(|()| item_result(Vec::new(), Vec::new(), None)))
                .collect()
            }
            SessionProvider::Claude => {
                let requests = items
                    .iter()
                    .map(|item| crate::claude::ClaudeDeleteRequest {
                        session_key: item.session_key.clone(),
                        confirmed: true,
                        fingerprint: item.fingerprint.clone(),
                    })
                    .collect();
                crate::claude::execute_claude_delete_batch(&self.claude, requests)
                    .into_iter()
                    .map(|result| {
                        let r = result?;
                        let deleted = r.deleted.then_some(r.session_key);
                        Ok(item_result(
                            deleted.into_iter().collect(),
                            r.residuals,
                            None,
                        ))
                    })
                    .collect()
            }
            SessionProvider::Grok => {
                let requests = items
                    .iter()
                    .map(|item| grok::GrokDeleteRequest {
                        id: item.session_key.clone(),
                        confirmed: true,
                        fingerprint: item.fingerprint.clone(),
                    })
                    .collect();
                grok::execute_grok_delete_batch(&self.grok, requests)
                    .into_iter()
                    .map(|result| {
                        let r = result?;
                        let deleted = r.deleted.then_some(r.id);
                        Ok(item_result(
                            deleted.into_iter().collect(),
                            r.residuals,
                            None,
                        ))
                    })
                    .collect()
            }
            SessionProvider::Antigravity => items
                .iter()
                .map(|item| {
                    crate::antigravity::sessions::execute_batch_item(
                        &self.antigravity,
                        &item.session_key,
                        operation,
                        &item.descendants,
                        include_descendants,
                    )
                })
                .collect(),
            SessionProvider::Dsh => {
                let mut batch = crate::dsh::sessions::Batch::new(&self.dsh);
                items
                    .iter()
                    .map(|item| {
                        batch.execute(
                            &item.session_key,
                            operation,
                            &item.descendants,
                            include_descendants,
                        )
                    })
                    .collect()
            }
            SessionProvider::Pi => {
                let mut batch = crate::pi::sessions::DeleteBatch::new(&self.pi);
                keys.iter().map(|key| batch.delete(key)).collect()
            }
        };
        let items = keys
            .into_iter()
            .zip(results)
            .map(|(session_key, result)| match result {
                Ok(mut result) => {
                    result.session_key = session_key;
                    if !result.residuals.is_empty() {
                        result.status = "failed".into();
                        result
                            .message
                            .get_or_insert_with(|| "部分内容未删除，请查看逐项结果".into());
                    }
                    result
                }
                Err(error) => SessionBatchItemResult {
                    session_key,
                    status: if operation == SessionOperation::Delete {
                        "failed"
                    } else {
                        "blocked"
                    }
                    .into(),
                    message: Some(format!("{error:#}")),
                    deleted_ids: Vec::new(),
                    residuals: Vec::new(),
                },
            })
            .collect();
        Ok(SessionBatchResult { items })
    }

    fn delete_codex(
        &self,
        items: &[SessionBatchSelection],
        include_descendants: bool,
    ) -> Vec<Result<SessionBatchItemResult>> {
        let edges = if include_descendants {
            selected_codex::tree::spawn_edges(&self.codex)
        } else {
            Ok(Default::default())
        };
        let selections: Vec<Result<Vec<String>>> = items
            .iter()
            .map(|item| {
                let edges = edges.as_ref().map_err(|e| anyhow::anyhow!("{e:#}"))?;
                let verified: HashSet<_> = selected_codex::tree::descendants_from_edges(
                    edges,
                    std::slice::from_ref(&item.session_key),
                )?
                .into_iter()
                .collect();
                for child in &item.descendants {
                    ensure!(
                        include_descendants
                            && child != &item.session_key
                            && verified.contains(child),
                        "子线程 {child} 不在当前主线程名下，请重新预览"
                    );
                }
                let mut ids = vec![item.session_key.clone()];
                ids.extend(item.descendants.iter().cloned());
                Ok(ids)
            })
            .collect();
        let valid: Vec<_> = selections
            .iter()
            .filter_map(|item| item.as_ref().ok())
            .cloned()
            .collect();
        let mut results = selected_codex::tree::execute_batch(&self.codex, &valid).into_iter();
        selections
            .into_iter()
            .map(|selection| {
                selection?;
                let r = results
                    .next()
                    .expect("one result per validated selection")?;
                Ok(item_result(r.deleted_ids, r.residuals, r.error))
            })
            .collect()
    }
}

fn allowed_item(
    key: &str,
    id: String,
    title: String,
    paths: Vec<PathBuf>,
    bytes: u64,
    fingerprint: String,
) -> SessionBatchItem {
    SessionBatchItem {
        session_key: key.to_owned(),
        id,
        title,
        paths,
        bytes,
        allowed: true,
        reason: None,
        fingerprint: Some(fingerprint),
        descendants: Vec::new(),
        warnings: Vec::new(),
    }
}

/// The caller names the item and marks it failed when residuals are left.
fn item_result(
    deleted_ids: Vec<String>,
    residuals: Vec<String>,
    message: Option<String>,
) -> SessionBatchItemResult {
    SessionBatchItemResult {
        session_key: String::new(),
        status: "succeeded".into(),
        message,
        deleted_ids,
        residuals,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service(root: &std::path::Path) -> SessionUseCases {
        let paths = crate::services::cleanup::UnifiedCleanupPaths::isolated(root);
        SessionUseCases {
            platform: crate::platform::PlatformPaths::desktop_current().unwrap(),
            codex: paths.codex,
            grok: paths.grok,
            claude: paths.claude,
            antigravity: paths.antigravity,
            dsh: paths.dsh,
            pi: paths.pi,
        }
    }

    #[test]
    fn delete_accepts_over_one_hundred_targets_and_optional_fingerprints() {
        let root =
            std::env::temp_dir().join(format!("agenthub-bulk-delete-{}", uuid::Uuid::new_v4()));
        let service = service(&root);
        let keys = (0..101)
            .map(|_| uuid::Uuid::new_v4().to_string())
            .collect::<Vec<_>>();
        let root_session = service.grok.sessions().join("workspace");
        for key in &keys {
            std::fs::create_dir_all(root_session.join(key)).unwrap();
        }
        let preview = service
            .bulk_preview(SessionBatchRequest {
                provider: SessionProvider::Grok,
                operation: SessionOperation::Delete,
                session_keys: keys.clone(),
                include_descendants: false,
            })
            .unwrap();
        assert_eq!(preview.items.len(), 101);
        assert!(preview.items.iter().all(|item| item.allowed));
        let request:SessionBatchExecuteRequest=serde_json::from_value(serde_json::json!({"provider":"grok","operation":"delete","confirmed":true,"items":keys.iter().map(|key|serde_json::json!({"sessionKey":key})).collect::<Vec<_>>()})).unwrap();
        let result = service.bulk_execute(request).unwrap();
        assert!(result.items.iter().all(|item| item.status == "succeeded"));
        assert_eq!(std::fs::read_dir(root_session).unwrap().count(), 0);
        assert!(validate(SessionProvider::Codex, SessionOperation::Archive, &keys).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bulk_execute_rejects_forged_descendants_across_codex_and_antigravity() {
        let root =
            std::env::temp_dir().join(format!("agenthub-forged-desc-{}", uuid::Uuid::new_v4()));
        let service = service(&root);
        let codex_a = uuid::Uuid::new_v4().to_string();
        let codex_b = uuid::Uuid::new_v4().to_string();
        let codex_dir = service.codex.sessions_dir().join("2026/10/29");
        std::fs::create_dir_all(&codex_dir).unwrap();
        let file_a = codex_dir.join(format!("rollout-2026-10-29T00-00-00-{codex_a}.jsonl"));
        let file_b = codex_dir.join(format!("rollout-2026-10-29T00-00-00-{codex_b}.jsonl"));
        std::fs::write(&file_a, "{}\n").unwrap();
        std::fs::write(&file_b, "{}\n").unwrap();

        let forged_codex: SessionBatchExecuteRequest = serde_json::from_value(serde_json::json!({
            "provider": "codex",
            "operation": "delete",
            "confirmed": true,
            "includeDescendants": true,
            "items": [{ "sessionKey": codex_a, "descendants": [codex_b] }]
        }))
        .unwrap();
        let codex_res = service.bulk_execute(forged_codex).unwrap();
        assert_eq!(codex_res.items[0].status, "failed");
        assert!(file_a.exists());
        assert!(file_b.exists());

        let preview = service
            .bulk_preview(SessionBatchRequest {
                provider: SessionProvider::Codex,
                operation: SessionOperation::Delete,
                session_keys: vec![codex_a.clone()],
                include_descendants: true,
            })
            .unwrap();
        assert!(preview.items[0].descendants.is_empty());
        let conn = rusqlite::Connection::open(service.codex.state_db()).unwrap();
        conn.execute_batch("CREATE TABLE threads(id TEXT PRIMARY KEY,parent_thread_id TEXT);")
            .unwrap();
        conn.execute(
            "INSERT INTO threads VALUES(?1,NULL),(?2,?1)",
            rusqlite::params![codex_a, codex_b],
        )
        .unwrap();
        drop(conn);
        let fixed: SessionBatchExecuteRequest = serde_json::from_value(serde_json::json!({
            "provider":"codex","operation":"delete","confirmed":true,"includeDescendants":true,
            "items":[{"sessionKey":codex_a,"descendants":preview.items[0].descendants}]
        }))
        .unwrap();
        let result = service.bulk_execute(fixed).unwrap();
        assert_eq!(result.items[0].status, "succeeded");
        assert_eq!(result.items[0].deleted_ids, vec![codex_a]);
        assert!(!file_a.exists());
        assert!(file_b.exists());

        let ag_a = uuid::Uuid::new_v4().to_string();
        let ag_b = uuid::Uuid::new_v4().to_string();
        std::fs::create_dir_all(service.antigravity.brain_dir().join(&ag_a)).unwrap();
        std::fs::create_dir_all(service.antigravity.brain_dir().join(&ag_b)).unwrap();
        let forged_ag: SessionBatchExecuteRequest = serde_json::from_value(serde_json::json!({
            "provider": "antigravity",
            "operation": "delete",
            "confirmed": true,
            "includeDescendants": true,
            "items": [{ "sessionKey": ag_a, "descendants": [ag_b] }]
        }))
        .unwrap();
        let ag_res = service.bulk_execute(forged_ag).unwrap();
        assert_eq!(ag_res.items[0].status, "failed");
        assert!(service.antigravity.brain_dir().join(&ag_a).exists());
        assert!(service.antigravity.brain_dir().join(&ag_b).exists());

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn codex_archive_batch_blocks_only_the_target_changed_after_preview() {
        let root =
            std::env::temp_dir().join(format!("agenthub-archive-execute-{}", uuid::Uuid::new_v4()));
        let service = service(&root);
        std::fs::create_dir_all(service.codex.sessions_dir()).unwrap();
        let conn = rusqlite::Connection::open(service.codex.state_db()).unwrap();
        conn.execute_batch("CREATE TABLE threads(id TEXT PRIMARY KEY,title TEXT,rollout_path TEXT,source TEXT,status TEXT,archived INTEGER,archived_at INTEGER);").unwrap();
        let ids: Vec<_> = (0..3).map(|_| uuid::Uuid::new_v4().to_string()).collect();
        let mut files = Vec::new();
        for id in &ids {
            let path = service
                .codex
                .sessions_dir()
                .join(format!("rollout-fixture-{id}.jsonl"));
            std::fs::write(
                &path,
                format!(
                    "{}\n{}\n",
                    serde_json::json!({"type":"session_meta","payload":{"id":id}}),
                    serde_json::json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn"}})
                ),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO threads VALUES(?1,'Fixture',?2,'cli','completed',0,NULL)",
                rusqlite::params![id, path.to_str().unwrap()],
            )
            .unwrap();
            files.push(path);
        }
        let preview = service
            .bulk_preview(SessionBatchRequest {
                provider: SessionProvider::Codex,
                operation: SessionOperation::Archive,
                session_keys: ids.clone(),
                include_descendants: false,
            })
            .unwrap();
        assert!(preview.items.iter().all(|item| item.allowed));

        let mut text = std::fs::read_to_string(&files[1]).unwrap();
        text.push_str("{}\n");
        std::fs::write(&files[1], text).unwrap();
        let result = service
            .bulk_execute(SessionBatchExecuteRequest {
                provider: SessionProvider::Codex,
                operation: SessionOperation::Archive,
                items: preview
                    .items
                    .into_iter()
                    .map(|item| SessionBatchSelection {
                        session_key: item.session_key,
                        fingerprint: item.fingerprint.unwrap(),
                        descendants: Vec::new(),
                    })
                    .collect(),
                confirmed: false,
                include_descendants: false,
            })
            .unwrap();

        for (index, (id, item)) in ids.iter().zip(&result.items).enumerate() {
            let changed = index == 1;
            assert_eq!(&item.session_key, id);
            assert_eq!(item.status, if changed { "blocked" } else { "succeeded" });
            assert_eq!(
                item.message.as_deref(),
                changed.then_some("线程或文件已变化，请重新预览")
            );
            let archived: bool = conn
                .query_row("SELECT archived FROM threads WHERE id=?1", [id], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(archived, !changed);
        }
        assert_eq!(result.items.len(), ids.len());
        drop(conn);
        std::fs::remove_dir_all(root).unwrap();
    }
}
