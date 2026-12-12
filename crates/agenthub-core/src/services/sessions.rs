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
        validate(request.provider, request.operation, &request.session_keys)?;
        if request.provider == SessionProvider::Codex
            && request.operation == SessionOperation::Delete
        {
            let items = selected_codex::tree::preview_batch(
                &self.codex,
                &request.session_keys,
                request.include_descendants,
            )
            .into_iter()
            .zip(&request.session_keys)
            .map(|(preview, key)| {
                preview
                    .map(|tree| SessionBatchItem {
                        session_key: key.clone(),
                        id: tree.selected.id,
                        title: tree.selected.title,
                        paths: tree.selected.paths,
                        bytes: tree.selected.bytes,
                        allowed: true,
                        reason: None,
                        fingerprint: Some(tree.selected.fingerprint),
                        descendants: tree.ids.into_iter().filter(|id| id != key).collect(),
                        warnings: tree.warnings,
                    })
                    .unwrap_or_else(|error| {
                        self.blocked_item(request.provider, key, format!("{error:#}"), None)
                    })
            })
            .collect();
            return Ok(SessionBatchPreview {
                provider: request.provider,
                operation: request.operation,
                items,
            });
        }
        let batch = match request.provider {
            SessionProvider::Codex => Some(
                selected_codex::preview_archives(
                    &self.codex,
                    &request.session_keys,
                    request.operation == SessionOperation::Archive,
                )
                .into_iter()
                .map(|preview| {
                    preview.map(|p| SessionBatchItem {
                        session_key: p.id.clone(),
                        id: p.id,
                        title: p.title,
                        paths: p.paths,
                        bytes: p.bytes,
                        allowed: true,
                        reason: None,
                        fingerprint: Some(p.fingerprint),
                        descendants: Vec::new(),
                        warnings: Vec::new(),
                    })
                })
                .collect::<Vec<_>>(),
            ),
            SessionProvider::Antigravity => Some(crate::antigravity::sessions::preview_batch(
                &self.antigravity,
                &request.session_keys,
                request.operation,
                request.include_descendants,
            )),
            SessionProvider::Dsh if request.operation == SessionOperation::Delete => {
                Some(crate::dsh::sessions::preview_delete_batch(
                    &self.dsh,
                    &request.session_keys,
                    request.include_descendants,
                ))
            }
            SessionProvider::Pi => Some(crate::pi::sessions::preview_delete_batch(
                &self.pi,
                &request.session_keys,
            )),
            _ => None,
        };
        if let Some(batch) = batch {
            let items = batch
                .into_iter()
                .zip(&request.session_keys)
                .map(|(item, key)| {
                    item.unwrap_or_else(|error| {
                        self.blocked_item(request.provider, key, format!("{error:#}"), None)
                    })
                })
                .collect();
            return Ok(SessionBatchPreview {
                provider: request.provider,
                operation: request.operation,
                items,
            });
        }
        let grok = (request.provider == SessionProvider::Grok)
            .then(|| grok::DeletionContext::new(&self.grok));
        let claude = (request.provider == SessionProvider::Claude).then(|| {
            let mut context = crate::claude::DeletionContext::new(&self.claude)?;
            context.select_preview(&self.claude, &request.session_keys);
            Ok(context)
        });
        let items = request
            .session_keys
            .iter()
            .map(|key| {
                self.preview_one(
                    request.provider,
                    request.operation,
                    key,
                    request.include_descendants,
                    grok.as_ref(),
                    claude.as_ref(),
                )
                .unwrap_or_else(|error| {
                    self.blocked_item(request.provider, key, format!("{error:#}"), grok.as_ref())
                })
            })
            .collect();
        Ok(SessionBatchPreview {
            provider: request.provider,
            operation: request.operation,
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
        let mut item = SessionBatchItem {
            session_key: key.to_string(),
            id: key.to_string(),
            title: key.to_string(),
            paths: vec![],
            bytes: 0,
            allowed: false,
            reason: Some(reason),
            fingerprint: None,
            descendants: vec![],
            warnings: vec![],
        };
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
                .map(|s| {
                    (
                        s.id,
                        s.title,
                        s.rollout_path.into_iter().collect::<Vec<_>>(),
                    )
                }),
            SessionProvider::Grok => grok
                .map_or_else(
                    || grok::grok_session_summary(&self.grok, key),
                    |context| context.summary(key),
                )
                .ok()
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
        if let Some((id, title, paths)) = summary {
            item.id = id;
            item.title = title;
            item.paths = paths;
            item.bytes = crate::session_delete::size(&item.paths).1;
        }
        item
    }

    fn preview_one(
        &self,
        provider: SessionProvider,
        operation: SessionOperation,
        key: &str,
        include_descendants: bool,
        grok: Option<&grok::DeletionContext>,
        claude: Option<&Result<crate::claude::DeletionContext>>,
    ) -> Result<SessionBatchItem> {
        let mut warnings = Vec::new();
        let (id, title, paths, bytes, fingerprint) = match provider {
            SessionProvider::Grokbot => anyhow::bail!("Grok Bot 仅支持阅读"),
            SessionProvider::Claude => {
                let p = claude
                    .expect("Claude deletion context")
                    .as_ref()
                    .map_err(|error| anyhow::anyhow!("{error:#}"))?
                    .preview(&self.claude, key)?;
                warnings = p.warnings.unwrap_or_default();
                (p.id, p.title, p.paths, p.bytes, p.fingerprint)
            }
            SessionProvider::Codex | SessionProvider::Antigravity | SessionProvider::Pi => {
                unreachable!("provider preview handled as a batch")
            }
            SessionProvider::Grok => {
                let p = grok.map_or_else(
                    || grok::preview_grok_delete(&self.grok, key),
                    |context| context.preview(key),
                )?;
                (p.id, p.title, vec![p.path], p.bytes, p.fingerprint)
            }
            SessionProvider::Dsh => {
                return crate::dsh::sessions::preview_batch_item(
                    &self.dsh,
                    key,
                    operation,
                    include_descendants,
                );
            }
        };
        Ok(SessionBatchItem {
            session_key: key.to_string(),
            id,
            title,
            paths,
            bytes,
            allowed: true,
            reason: None,
            fingerprint: Some(fingerprint),
            descendants: Vec::new(),
            warnings,
        })
    }

    pub fn bulk_execute(&self, request: SessionBatchExecuteRequest) -> Result<SessionBatchResult> {
        let keys = request
            .items
            .iter()
            .map(|item| item.session_key.clone())
            .collect::<Vec<_>>();
        validate(request.provider, request.operation, &keys)?;
        ensure!(
            request.operation != SessionOperation::Delete || request.confirmed,
            "删除需要明确确认"
        );
        if request.operation == SessionOperation::Delete
            && matches!(
                request.provider,
                SessionProvider::Codex | SessionProvider::Claude | SessionProvider::Grok
            )
        {
            return Ok(self.bulk_delete_native(&request));
        }
        // Codex archive/restore verifies its whole batch against one inventory.
        let mut archives = if request.provider == SessionProvider::Codex {
            let targets: Vec<_> = request
                .items
                .iter()
                .map(|item| (item.session_key.as_str(), item.fingerprint.as_str()))
                .collect();
            selected_codex::execute_archives(
                &self.codex,
                &targets,
                request.operation == SessionOperation::Archive,
            )
        } else {
            Vec::new()
        }
        .into_iter();
        // Pi judges every item against one catalog renewed each second.
        let mut pi_batch = crate::pi::sessions::DeleteBatch::new(&self.pi);
        let mut results = Vec::new();
        for item in &request.items {
            let mut result = SessionBatchItemResult {
                session_key: item.session_key.clone(),
                status: "succeeded".into(),
                message: None,
                deleted_ids: vec![],
                residuals: vec![],
            };
            let action = (|| -> Result<()> {
                if matches!(
                    request.provider,
                    SessionProvider::Antigravity | SessionProvider::Dsh | SessionProvider::Pi
                ) {
                    let outcome = match request.provider {
                        SessionProvider::Antigravity => {
                            crate::antigravity::sessions::execute_batch_item(
                                &self.antigravity,
                                &item.session_key,
                                request.operation,
                                &item.descendants,
                                request.include_descendants,
                            )?
                        }
                        SessionProvider::Dsh => crate::dsh::sessions::execute_batch_item(
                            &self.dsh,
                            &item.session_key,
                            request.operation,
                            &item.descendants,
                            request.include_descendants,
                        )?,
                        SessionProvider::Pi => pi_batch.delete(&item.session_key)?,
                        _ => unreachable!(),
                    };
                    result.status = outcome.status;
                    result.deleted_ids = outcome.deleted_ids;
                    result.residuals = outcome.residuals;
                    result.message = outcome.message;
                    return Ok(());
                }
                if request.operation != SessionOperation::Delete {
                    return archives.next().expect("one archive result per item");
                }
                unreachable!("native deletion was handled as a batch")
            })();
            if let Err(error) = action {
                result.status = if request.operation == SessionOperation::Delete {
                    "failed"
                } else {
                    "blocked"
                }
                .into();
                result.message = Some(format!("{error:#}"));
            } else if !result.residuals.is_empty() {
                result.status = "failed".into();
                result
                    .message
                    .get_or_insert_with(|| "部分内容未删除，请查看逐项结果".into());
            }
            results.push(result);
        }
        Ok(SessionBatchResult { items: results })
    }
    fn bulk_delete_native(&self, request: &SessionBatchExecuteRequest) -> SessionBatchResult {
        use selected_codex::tree::DeleteOutcome;
        let outcomes: Vec<Result<DeleteOutcome>> = match request.provider {
            SessionProvider::Claude => crate::claude::execute_claude_delete_batch(
                &self.claude,
                request
                    .items
                    .iter()
                    .map(|item| crate::claude::ClaudeDeleteRequest {
                        session_key: item.session_key.clone(),
                        confirmed: true,
                        fingerprint: item.fingerprint.clone(),
                    })
                    .collect(),
            )
            .into_iter()
            .map(|result| {
                result.map(|result| DeleteOutcome {
                    deleted_ids: if result.deleted {
                        vec![result.session_key]
                    } else {
                        vec![]
                    },
                    residuals: result.residuals,
                    deleted_bytes: result.bytes,
                    error: None,
                })
            })
            .collect(),
            SessionProvider::Grok => grok::execute_grok_delete_batch(
                &self.grok,
                request
                    .items
                    .iter()
                    .map(|item| grok::GrokDeleteRequest {
                        id: item.session_key.clone(),
                        confirmed: true,
                        fingerprint: item.fingerprint.clone(),
                    })
                    .collect(),
            )
            .into_iter()
            .map(|result| {
                result.map(|result| DeleteOutcome {
                    deleted_ids: if result.deleted {
                        vec![result.id]
                    } else {
                        vec![]
                    },
                    residuals: result.residuals,
                    deleted_bytes: result.bytes,
                    error: None,
                })
            })
            .collect(),
            SessionProvider::Codex => {
                let edges = if request.include_descendants {
                    selected_codex::tree::spawn_edges(&self.codex)
                } else {
                    Ok(Default::default())
                };
                let selections: Vec<Result<Vec<String>>> = request
                    .items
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
                                request.include_descendants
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
                let mut results =
                    selected_codex::tree::execute_batch(&self.codex, &valid).into_iter();
                selections
                    .into_iter()
                    .map(|selection| {
                        selection.and_then(|_| {
                            results.next().expect("one result per validated selection")
                        })
                    })
                    .collect()
            }
            _ => unreachable!(),
        };
        SessionBatchResult {
            items: request
                .items
                .iter()
                .zip(outcomes)
                .map(|(item, outcome)| {
                    let mut result = SessionBatchItemResult {
                        session_key: item.session_key.clone(),
                        status: "succeeded".into(),
                        message: None,
                        deleted_ids: vec![],
                        residuals: vec![],
                    };
                    match outcome {
                        Ok(outcome) => {
                            result.deleted_ids = outcome.deleted_ids;
                            result.residuals = outcome.residuals;
                            result.message = outcome.error;
                            if !result.residuals.is_empty() {
                                result.status = "failed".into();
                                result
                                    .message
                                    .get_or_insert_with(|| "部分内容未删除，请查看逐项结果".into());
                            }
                        }
                        Err(error) => {
                            result.status = "failed".into();
                            result.message = Some(format!("{error:#}"));
                        }
                    }
                    result
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delete_accepts_over_one_hundred_targets_and_optional_fingerprints() {
        let root =
            std::env::temp_dir().join(format!("agenthub-bulk-delete-{}", uuid::Uuid::new_v4()));
        let service = SessionUseCases {
            platform: crate::platform::PlatformPaths::desktop_current().unwrap(),
            codex: CodexPaths::new(root.join("codex")),
            grok: GrokPaths {
                home: root.join("grok"),
            },
            claude: crate::claude::ClaudePaths {
                config: root.join("claude"),
                projects: root.join("claude/projects"),
            },
            antigravity: crate::antigravity::sessions::AntigravityPaths::offline(
                root.join("antigravity"),
            ),
            dsh: crate::dsh::DshPaths {
                home: root.join("dsh"),
            },
            pi: crate::pi::PiPaths::at(root.join("pi")),
        };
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
        let service = SessionUseCases {
            platform: crate::platform::PlatformPaths::desktop_current().unwrap(),
            codex: CodexPaths::new(root.join("codex")),
            grok: GrokPaths {
                home: root.join("grok"),
            },
            claude: crate::claude::ClaudePaths {
                config: root.join("claude"),
                projects: root.join("claude/projects"),
            },
            antigravity: crate::antigravity::sessions::AntigravityPaths::offline(
                root.join("antigravity"),
            ),
            dsh: crate::dsh::DshPaths {
                home: root.join("dsh"),
            },
            pi: crate::pi::PiPaths::at(root.join("pi")),
        };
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
        let service = SessionUseCases {
            platform: crate::platform::PlatformPaths::desktop_current().unwrap(),
            codex: CodexPaths::new(root.join("codex")),
            grok: GrokPaths {
                home: root.join("grok"),
            },
            claude: crate::claude::ClaudePaths {
                config: root.join("claude"),
                projects: root.join("claude/projects"),
            },
            antigravity: crate::antigravity::sessions::AntigravityPaths::offline(
                root.join("antigravity"),
            ),
            dsh: crate::dsh::DshPaths {
                home: root.join("dsh"),
            },
            pi: crate::pi::PiPaths::at(root.join("pi")),
        };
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
