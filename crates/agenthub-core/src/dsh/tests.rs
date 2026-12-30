use super::*;
use serde_json::json;

struct Fixture {
    paths: DshPaths,
}
impl Fixture {
    fn new(ids: &[&str]) -> Self {
        let home = std::env::temp_dir().join(format!("agenthub-dsh-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(home.join("storages/session_projcache/sessions")).unwrap();
        fs::create_dir_all(home.join("sessions/project")).unwrap();
        let f = Self {
            paths: DshPaths { home },
        };
        f.index(json!({"unit":{"name":"workspace","version":2},"global":{"archivedSessionIds":ids,"pinnedSessionIds":["keep"],"unknown":"preserved"},"tables":{"workspaces":{"workspace":{"sessionIds":["root","child","keep","fork"],"title":"Fixture","path":"/fixture"}}}}));
        f
    }
    fn index_path(&self) -> PathBuf {
        self.paths.home.join("storages/workspace.json")
    }
    fn index(&self, value: Value) {
        fs::write(self.index_path(), serde_json::to_vec(&value).unwrap()).unwrap();
    }
    fn read_index(&self) -> Value {
        serde_json::from_slice(&fs::read(self.index_path()).unwrap()).unwrap()
    }
    fn session(&self, id: &str, parent: Option<&str>, subagent: bool, compressed: bool) -> PathBuf {
        let dir = self.paths.home.join("sessions/project").join(id);
        fs::create_dir_all(&dir).unwrap();
        let mut header =
            json!({"type":"session","version":4,"id":id,"createdAt":1,"isSeeded":false});
        if let Some(parent) = parent {
            header["parentSession"] = json!(parent);
        }
        if subagent {
            header["origin"] = json!("subagent");
        }
        let data = format!("{header}\n{{\"type\":\"fixture-event\"}}\n");
        if compressed {
            fs::write(
                dir.join("session.v4.jsonl.zstd"),
                zstd::stream::encode_all(data.as_bytes(), 1).unwrap(),
            )
            .unwrap();
        } else {
            fs::write(dir.join("session.v4.jsonl"), data).unwrap();
        }
        fs::write(dir.join("session.lock"), "fixture lock").unwrap();
        fs::write(
            self.paths
                .home
                .join("storages/session_projcache/sessions")
                .join(format!("{id}.json")),
            "{}",
        )
        .unwrap();
        dir
    }
    fn request(&self, ids: &[&str]) -> DshArchiveDeleteRequest {
        let (plan, _) = preview_with_bytes(&self.paths).unwrap();
        DshArchiveDeleteRequest {
            confirmed: true,
            targets: ids
                .iter()
                .map(|id| DshArchiveSelection {
                    id: (*id).into(),
                    archive_id: plan
                        .candidates
                        .iter()
                        .find(|c| c.id == *id)
                        .map(|c| c.archive_id.clone())
                        .unwrap_or_else(|| (*id).into()),
                })
                .collect(),
        }
    }
    fn execute(&self, ids: &[&str]) -> DshArchiveDeleteResult {
        execute_checked(&self.paths, self.request(ids), || Ok(())).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.paths.home);
    }
}

#[test]
fn removes_archived_tree_and_exact_references_but_preserves_forks_and_shared_data() {
    let f = Fixture::new(&["root"]);
    let root = f.session("root", None, false, false);
    let child = f.session("child", Some("root"), true, true);
    let keep = f.session("keep", None, false, false);
    let fork = f.session("fork", Some("root"), false, true);
    fs::create_dir_all(f.paths.home.join("attachments")).unwrap();
    fs::write(f.paths.home.join("attachments/shared"), "keep").unwrap();
    let (plan, _) = preview_with_bytes(&f.paths).unwrap();
    assert_eq!(
        plan.candidates
            .iter()
            .map(|c| c.id.as_str())
            .collect::<Vec<_>>(),
        ["child", "root"]
    );
    let result = f.execute(&["root", "child", "root"]);
    assert_eq!(result.deleted_threads, 2);
    assert!(result.deleted_bytes > 0);
    assert!(!root.exists() && !child.exists());
    assert!(keep.exists() && fork.exists() && f.paths.home.join("attachments/shared").exists());
    let index = f.read_index();
    assert_eq!(index["global"]["archivedSessionIds"], json!([]));
    assert_eq!(index["global"]["unknown"], "preserved");
    assert_eq!(
        index["tables"]["workspaces"]["workspace"]["sessionIds"],
        json!(["keep", "fork"])
    );
    assert!(!f
        .paths
        .home
        .join("storages/session_projcache/sessions/root.json")
        .exists());
}

#[test]
fn cleanup_takes_side_conversations_along_and_leaves_rewinds_and_unknown_origins() {
    let f = Fixture::new(&["root", "odd"]);
    let mut index = f.read_index();
    index["unit"]["version"] = json!(3);
    let workspace = &mut index["tables"]["workspaces"]["workspace"];
    workspace["defaultEnvironmentId"] = json!("environment");
    workspace.as_object_mut().unwrap().remove("path");
    index["tables"]["environments"] =
        json!({"environment":{"resources":[{"kind":"dir","path":"/fixture"}]}});
    f.index(index);
    let root = f.session("root", None, false, false);
    let with_origin = |id: &str, origin: &str, parent: &str| {
        let dir = f.session(id, Some(parent), true, false);
        let log = dir.join("session.v4.jsonl");
        let text = fs::read_to_string(&log).unwrap();
        let origin = format!("\"origin\":\"{origin}\"");
        fs::write(&log, text.replace("\"origin\":\"subagent\"", &origin)).unwrap();
        dir
    };
    let agent = with_origin("child", "subagent", "root");
    let side = with_origin("side", "side", "child");
    let rewind = with_origin("rewind", "rewind", "root");
    let odd = with_origin("odd", "future", "root");
    let (plan, _) = preview_with_bytes(&f.paths).unwrap();
    let candidates: Vec<_> = plan
        .candidates
        .iter()
        .map(|c| (c.id.as_str(), c.archive_id.as_str(), c.reason.is_some()))
        .collect();
    assert_eq!(
        candidates,
        [
            ("child", "root", false),
            ("odd", "odd", true),
            ("root", "root", false),
            ("side", "root", false),
        ]
    );
    let result = f.execute(&["root", "child", "side", "odd"]);
    assert_eq!(result.deleted_threads, 3);
    assert!(!root.exists() && !agent.exists() && !side.exists());
    assert!(rewind.exists() && odd.exists());
    let index = f.read_index();
    assert_eq!(index["global"]["archivedSessionIds"], json!(["odd"]));
    assert!(index["tables"]["environments"]["environment"].is_object());

    let mut broken = index;
    broken["tables"]["environments"] = json!({});
    f.index(broken);
    assert!(preview_with_bytes(&f.paths).is_err());
}

#[test]
fn restored_targets_are_skipped_and_new_archives_are_not_added_to_execution() {
    let f = Fixture::new(&["root"]);
    let root = f.session("root", None, false, false);
    let new = f.session("new", None, false, false);
    preview_with_bytes(&f.paths).unwrap();
    let mut index = f.read_index();
    index["global"]["archivedSessionIds"] = json!(["new"]);
    f.index(index.clone());
    let result = f.execute(&["root"]);
    assert_eq!(result.items[0].status, "skipped");
    assert!(root.exists() && new.exists());
    assert_eq!(f.read_index(), index);
}

#[test]
fn later_descendants_and_partial_failures_keep_the_archived_root_retryable() {
    let f = Fixture::new(&["root", "other"]);
    f.session("root", None, false, false);
    f.session("other", None, false, false);
    preview_with_bytes(&f.paths).unwrap();
    let child = f.session("child", Some("root"), true, false);
    let result = f.execute(&["root", "other"]);
    assert_eq!(result.deleted_threads, 1);
    assert!(child.exists());
    assert_eq!(
        f.read_index()["global"]["archivedSessionIds"],
        json!(["root"])
    );
    assert_eq!(f.execute(&["root", "child"]).deleted_threads, 2);
}

#[test]
fn corrupt_session_fails_individually_and_missing_files_can_be_cleaned_again() {
    let f = Fixture::new(&["root", "broken", "missing"]);
    f.session("root", None, false, true);
    let broken = f.session("broken", None, false, false);
    fs::write(broken.join("session.v4.jsonl"), "broken\n").unwrap();
    let result = f.execute(&["root", "broken", "missing"]);
    assert_eq!(result.deleted_threads, 2);
    assert_eq!(
        result
            .items
            .iter()
            .find(|i| i.id == "broken")
            .unwrap()
            .status,
        "failed"
    );
    assert_eq!(
        f.read_index()["global"]["archivedSessionIds"],
        json!(["broken"])
    );
    let before = fs::read(f.index_path()).unwrap();
    let meta = fs::metadata(f.index_path()).unwrap();
    f.execute(&["root", "missing"]);
    assert_eq!(before, fs::read(f.index_path()).unwrap());
    assert_eq!(
        meta.modified().unwrap(),
        fs::metadata(f.index_path()).unwrap().modified().unwrap()
    );
}

#[test]
fn running_dsh_or_unconfirmed_or_path_input_never_mutates_storage() {
    let f = Fixture::new(&["root"]);
    let root = f.session("root", None, false, false);
    for (confirmed, id) in [(false, "root"), (true, "../root"), (true, "root")] {
        assert!(execute_checked(
            &f.paths,
            DshArchiveDeleteRequest {
                confirmed,
                targets: vec![DshArchiveSelection {
                    id: id.into(),
                    archive_id: "root".into()
                }]
            },
            || anyhow::bail!("DSH running")
        )
        .is_err());
        assert!(root.exists());
    }
}

#[test]
fn concurrent_index_change_is_preserved_and_reported_for_retry() {
    use std::cell::Cell;
    let f = Fixture::new(&["root"]);
    f.session("root", None, false, false);
    let checks = Cell::new(0);
    let result = execute_checked(&f.paths, f.request(&["root"]), || {
        checks.set(checks.get() + 1);
        if checks.get() == 3 {
            let mut value = f.read_index();
            value["global"]["unknown"] = json!("external edit");
            f.index(value);
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(result.deleted_threads, 0);
    assert_eq!(result.items[0].status, "failed");
    assert_eq!(f.read_index()["global"]["unknown"], "external edit");
    assert_eq!(
        f.read_index()["global"]["archivedSessionIds"],
        json!(["root"])
    );
    assert_eq!(f.execute(&["root"]).deleted_threads, 1);
    assert!(!fs::read_dir(f.paths.home.join("storages"))
        .unwrap()
        .any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".agenthub-index-")));
}

#[test]
fn absent_data_is_empty_and_unknown_or_pending_storage_is_rejected() {
    let f = Fixture::new(&[]);
    let absent = DshPaths {
        home: f.paths.home.join("absent"),
    };
    assert!(preview_with_bytes(&absent).unwrap().0.candidates.is_empty());
    let mut index = f.read_index();
    index["global"]["pendingMutation"] = json!({"fixture":true});
    f.index(index);
    assert!(preview_with_bytes(&f.paths)
        .unwrap_err()
        .to_string()
        .contains("变更未完成"));
    fs::write(f.index_path(), "invalid").unwrap();
    assert!(preview_with_bytes(&f.paths).is_err());
    fs::write(
        f.paths.home.join("cordis.patch.yml"),
        "- id: storage-json\n  config:\n    root: /fixture/custom\n",
    )
    .unwrap();
    assert!(preview_with_bytes(&f.paths)
        .unwrap_err()
        .to_string()
        .contains("自定义持久化"));
}

#[cfg(unix)]
#[test]
fn directory_links_are_never_followed_and_shared_cache_links_remain_protected() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new(&["root"]);
    let outside = f.paths.home.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("keep"), "safe").unwrap();
    symlink(&outside, f.paths.home.join("sessions/project/root")).unwrap();
    assert_eq!(f.execute(&["root"]).deleted_threads, 1);
    assert!(outside.join("keep").exists());
}

#[test]
fn stop_gate_lists_only_the_service_account_for_unprivileged_linux_services() {
    assert_eq!(
        dsh_process_listing_args(true, 1000),
        ["-ww", "-u", "1000", "-o", "command="]
    );
    // Root on Linux and every other platform keep the machine-wide listing.
    for (linux, euid) in [(true, 0), (false, 1000), (false, 0)] {
        assert_eq!(
            dsh_process_listing_args(linux, euid),
            ["-ww", "-axo", "command="]
        );
    }
}

#[test]
fn dsh_process_recognition_distinguishes_native_runtimes_from_shell_text() {
    for command in [
        "/Applications/DeepSeek Harness.app/Contents/MacOS/DeepSeek Harness",
        "dsh --profile headless",
        "node /fixture/node_modules/@deepseek-ai/cli/lib/index.js",
    ] {
        assert!(dsh_command(command));
    }
    for command in [
        "/bin/bash -lc inspect /Applications/DeepSeek Harness.app/Contents/Resources",
        "node /fixture/another-app.js",
        "cargo test dsh",
    ] {
        assert!(!dsh_command(command));
    }
}

#[test]
fn restored_parent_and_newly_archived_child_do_not_reuse_old_confirmation() {
    let f = Fixture::new(&["root"]);
    f.session("root", None, false, false);
    let child = f.session("child", Some("root"), true, false);
    let request = f.request(&["root", "child"]);
    let mut index = f.read_index();
    index["global"]["archivedSessionIds"] = json!(["child"]);
    f.index(index.clone());
    let result = execute_checked(&f.paths, request, || Ok(())).unwrap();
    assert_eq!(result.deleted_threads, 0);
    assert!(child.exists());
    assert_eq!(f.read_index(), index);
}

#[test]
fn concurrent_session_activity_skips_only_the_changed_target() {
    use std::cell::Cell;
    let f = Fixture::new(&["root", "z-last"]);
    let root = f.session("root", None, false, false);
    let later = f.session("z-last", None, false, false);
    let request = f.request(&["root", "z-last"]);
    let checks = Cell::new(0);
    let result = execute_checked(&f.paths, request, || {
        checks.set(checks.get() + 1);
        if checks.get() == 2 {
            use std::io::Write;
            writeln!(
                OpenOptions::new()
                    .append(true)
                    .open(root.join("session.v4.jsonl"))
                    .unwrap(),
                "{{\"type\":\"new-event\"}}"
            )
            .unwrap();
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(result.deleted_threads, 1);
    assert_eq!(result.items[0].status, "skipped");
    assert_eq!(result.items[1].status, "deleted");
    assert!(root.join("session.lock").exists());
    assert!(!later.exists());
    assert_eq!(
        f.read_index()["global"]["archivedSessionIds"],
        json!(["root"])
    );
}

#[cfg(unix)]
#[test]
fn projection_permission_boundary_preserves_child_identity_for_retry() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new(&["root"]);
    f.session("root", None, false, false);
    let child = f.session("child", Some("root"), true, true);
    let cache = f.paths.home.join("storages/session_projcache/sessions");
    fs::rename(&cache, cache.with_file_name("retained")).unwrap();
    symlink(cache.with_file_name("retained"), &cache).unwrap();
    let result = f.execute(&["root", "child"]);
    assert_eq!(result.deleted_threads, 0);
    assert!(child.join("session.v4.jsonl.zstd").exists());
    fs::remove_file(&cache).unwrap();
    fs::rename(cache.with_file_name("retained"), &cache).unwrap();
    assert_eq!(f.execute(&["root", "child"]).deleted_threads, 2);
}

#[test]
fn cleanup_removes_resume_pins_of_exactly_the_deleted_sessions() {
    let f = Fixture::new(&["root"]);
    let root = f.session("root", None, false, false);
    f.session("child", Some("root"), true, false);
    f.session("keep", None, false, false);
    let pins = f.paths.home.join("sessions/resume-pins");
    fs::create_dir_all(pins.join("child")).unwrap();
    for name in ["root", "root.json", "child/pin", "keep.json", "root-2.json"] {
        fs::write(pins.join(name), "pin").unwrap();
    }
    // Pins that cannot be verified keep the session and its index entry.
    let retained = pins.with_file_name("retained");
    fs::rename(&pins, &retained).unwrap();
    std::os::unix::fs::symlink(&retained, &pins).unwrap();
    let blocked = f.execute(&["root", "child"]);
    assert_eq!(blocked.deleted_threads, 0);
    assert!(root.join("session.v4.jsonl").exists());
    fs::remove_file(&pins).unwrap();
    fs::rename(&retained, &pins).unwrap();

    assert_eq!(f.execute(&["root", "child"]).deleted_threads, 2);
    let mut left: Vec<_> = fs::read_dir(&pins)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    assert_eq!(left, ["keep.json", "root-2.json"]);
}

#[test]
fn a_failed_leaf_keeps_every_ancestor_so_a_retry_still_reaches_it() {
    use std::os::unix::fs::PermissionsExt;
    // The grandchild sorts before, between, and after its ancestors.
    for (root, child, leaf) in [("b", "c", "a"), ("a", "c", "b"), ("a", "b", "c")] {
        let f = Fixture::new(&[root]);
        let root_dir = f.session(root, None, false, false);
        let child_dir = f.session(child, Some(root), true, false);
        let leaf_dir = f.session(leaf, Some(child), true, true);
        fs::set_permissions(&leaf_dir, fs::Permissions::from_mode(0o500)).unwrap();
        let failed = f.execute(&[root, child, leaf]);
        fs::set_permissions(&leaf_dir, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(failed.deleted_threads, 0, "{root}{child}{leaf}");
        assert!(failed.items.iter().all(|item| item.status == "failed"));
        assert!(root_dir.exists() && child_dir.exists() && leaf_dir.exists());
        assert_eq!(f.execute(&[root, child, leaf]).deleted_threads, 3);
        assert!(!root_dir.exists() && !child_dir.exists() && !leaf_dir.exists());
    }
}
