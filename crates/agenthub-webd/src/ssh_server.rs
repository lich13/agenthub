use crate::state::AppState;
use agenthub_core::services::ssh_rpc::{self, Request, Response};
use anyhow::{Context, Result};
use std::{path::Path, sync::Arc};
use tokio::{
    net::{UnixListener, UnixStream},
    sync::Mutex,
};

pub(crate) async fn proxy() -> Result<()> {
    let stream = UnixStream::connect(ssh_rpc::client_socket_path())
        .await
        .context("AgentHub 服务不可用，请安装或启动服务")?;
    proxy_stream(stream).await
}
async fn proxy_stream(stream: UnixStream) -> Result<()> {
    let (mut input, mut output) = stream.into_split();
    let mut stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let result = tokio::select! {
        result=tokio::io::copy(&mut stdin,&mut output)=>result,
        result=tokio::io::copy(&mut input,&mut stdout)=>result,
    };
    // Tokio's blocking stdin read cannot be cancelled when the service closes.
    // This dedicated proxy owns no application state; exit also releases stdin.
    if let Err(error) = &result {
        eprintln!("SSH proxy: {error}");
    }
    std::process::exit(if result.is_ok() { 0 } else { 1 });
}
pub(crate) async fn health() -> Result<()> {
    let mut stream = UnixStream::connect(ssh_rpc::client_socket_path()).await?;
    ssh_rpc::write(
        &mut stream,
        &Request {
            id: 1,
            command: "system.capabilities".into(),
            args: serde_json::json!({}),
        },
    )
    .await?;
    let response: Response = ssh_rpc::read(&mut stream)
        .await?
        .context("service closed")?;
    anyhow::ensure!(response.error.is_none(), "service health failed");
    println!("ok");
    Ok(())
}
pub(crate) async fn serve(state: AppState) -> Result<()> {
    serve_at(state, &ssh_rpc::server_socket_path()).await
}
async fn serve_at(state: AppState, path: &Path) -> Result<()> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        anyhow::ensure!(
            meta.file_type().is_socket(),
            "service socket path is not a socket"
        );
        anyhow::ensure!(
            UnixStream::connect(path).await.is_err(),
            "AgentHub service is already running"
        );
        std::fs::remove_file(path)?;
    }
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    let mut failing = false;
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            // Waiting clients stay in the backlog, and jobs already running
            // here must not end because one accept failed.
            Err(error) if accept_may_recover(&error) => {
                if !std::mem::replace(&mut failing, true) {
                    tracing::warn!("service socket accept failed, retrying: {error}");
                }
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                continue;
            }
            Err(error) => return Err(error).context("service socket accept failed"),
        };
        failing = false;
        let state = state.clone();
        tokio::spawn(async move {
            let _ = connection(state, stream).await;
        });
    }
}
/// Accept failures caused by the peer or by exhausted resources, which say
/// nothing about the listener itself.
fn accept_may_recover(error: &std::io::Error) -> bool {
    use std::io::ErrorKind;
    const ENFILE: i32 = 23;
    const EMFILE: i32 = 24;
    const ENOBUFS: i32 = if cfg!(target_os = "macos") { 55 } else { 105 };
    matches!(
        error.kind(),
        ErrorKind::ConnectionAborted
            | ErrorKind::ConnectionReset
            | ErrorKind::Interrupted
            | ErrorKind::OutOfMemory
            | ErrorKind::WouldBlock
    ) || matches!(error.raw_os_error(), Some(ENFILE | EMFILE | ENOBUFS))
}

pub(crate) struct OutboundResponse {
    pub id: u64,
    pub result: Option<Box<serde_json::value::RawValue>>,
    pub error: Option<String>,
}

const MAX_CONNECTION_INFLIGHT_REQUESTS: usize = 16;

async fn connection(state: AppState, stream: UnixStream) -> Result<()> {
    let (mut reader, writer) = stream.into_split();
    let writer = Arc::new(Mutex::new(writer));
    let inflight = Arc::new(tokio::sync::Semaphore::new(
        MAX_CONNECTION_INFLIGHT_REQUESTS,
    ));
    while let Some(request) = ssh_rpc::read::<_, Request>(&mut reader).await? {
        let Ok(permit) = inflight.clone().acquire_owned().await else {
            break;
        };
        let state = state.clone();
        let writer = writer.clone();
        // An accepted operation finishes independently of the SSH connection.
        tokio::spawn(async move {
            let _permit = permit;
            let response = dispatch_raw(state, request).await;
            let large_response = response
                .result
                .as_ref()
                .is_some_and(|raw| raw.get().len() > 1024 * 1024);
            {
                let mut guard = writer.lock().await;
                if ssh_rpc::write_raw_response(
                    &mut *guard,
                    response.id,
                    response.result.as_deref(),
                    response.error.as_deref(),
                )
                .await
                .is_err()
                {
                    use tokio::io::AsyncWriteExt;
                    let _ = guard.shutdown().await;
                }
            }
            drop(response);
            if large_response {
                if Arc::strong_count(&writer) <= 2 {
                    agenthub_core::trim_idle_allocator();
                } else {
                    agenthub_core::note_cache_eviction();
                }
            }
        });
    }
    Ok(())
}
pub(crate) async fn dispatch_raw(state: AppState, request: Request) -> OutboundResponse {
    match crate::api::rpc_dispatch::rpc_dispatch(state, request.command, request.args).await {
        Ok(value) => OutboundResponse {
            id: request.id,
            result: Some(value),
            error: None,
        },
        Err(error) => OutboundResponse {
            id: request.id,
            result: None,
            error: Some(agenthub_core::security::redact_output(&error.to_string())),
        },
    }
}
#[cfg(test)]
pub(crate) async fn dispatch(state: AppState, request: Request) -> Response {
    let raw = dispatch_raw(state, request).await;
    Response {
        id: raw.id,
        result: raw.result.and_then(|v| serde_json::from_str(v.get()).ok()),
        error: raw.error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenthub_core::{db::PanelDb, jobs::ProcessCommand};
    use serde_json::json;
    fn state() -> AppState {
        let (config, root) = crate::api::test_support::sandboxed_test_config();
        AppState::new(
            config,
            PanelDb::open_with_secret_box(
                ":memory:",
                agenthub_core::crypto::SecretBox::from_key_material(&"11".repeat(32)).unwrap(),
            )
            .unwrap(),
        )
        .with_test_sandbox(root)
    }
    #[tokio::test]
    async fn proxy_exits_when_service_closes_with_stdin_still_open() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        if let Some(path) = std::env::var_os("AGENTHUB_PROXY_FIXTURE_SOCKET") {
            proxy_stream(UnixStream::connect(path).await.unwrap())
                .await
                .unwrap();
            unreachable!();
        }
        let state = state();
        let path = state.config().codex.home.join("proxy.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "ssh_server::tests::proxy_exits_when_service_closes_with_stdin_still_open",
                "--nocapture",
            ])
            .env("AGENTHUB_PROXY_FIXTURE_SOCKET", &path)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let (mut stream, _) = listener.accept().await.unwrap();
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(b"frame")
                .await
                .unwrap();
            let mut bytes = [0; 5];
            stream.read_exact(&mut bytes).await.unwrap();
            assert_eq!(&bytes, b"frame");
            drop(stream);
            assert!(child.wait().await.unwrap().success());
        })
        .await
        .unwrap();
    }
    #[tokio::test]
    async fn private_socket_dispatches_concurrent_frames_and_keeps_jobs_after_disconnect() {
        let state = state();
        let db = state.db.clone();
        let (mut client, server) = UnixStream::pair().unwrap();
        let server = tokio::spawn(connection(state.clone(), server));
        for (id, command) in [(7, "system.capabilities"), (8, "jobs.list")] {
            ssh_rpc::write(
                &mut client,
                &Request {
                    id,
                    command: command.into(),
                    args: json!({}),
                },
            )
            .await
            .unwrap();
        }
        let mut ids = Vec::new();
        for _ in 0..2 {
            let response: Response = ssh_rpc::read(&mut client).await.unwrap().unwrap();
            assert!(response.error.is_none());
            if response.id == 7 {
                assert_eq!(response.result.unwrap()["api_version"], 2);
            }
            ids.push(response.id);
        }
        ids.sort();
        assert_eq!(ids, vec![7, 8]);
        let job = state
            .jobs
            .start_exclusive_process_job(
                "fixture",
                "fixture",
                ProcessCommand::new("/bin/sh", ["-c", "sleep 0.05; printf 'complete\\n'"]),
                "fixture",
            )
            .unwrap();
        drop(client);
        server.await.unwrap().unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                if db.job(&job).unwrap().unwrap().status != "running" {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(db.job(&job).unwrap().unwrap().output, "complete\n");
        let detail = dispatch(
            state.clone(),
            Request {
                id: 9,
                command: "jobs.detail".into(),
                args: json!({"id":job}),
            },
        )
        .await;
        assert_eq!(detail.result.unwrap()["output"], "complete\n");
        let list = dispatch(
            state,
            Request {
                id: 10,
                command: "jobs.list".into(),
                args: json!({}),
            },
        )
        .await;
        assert!(!list.result.unwrap().to_string().contains("complete"));
    }
    /// The listener runs in a child whose descriptor limit a burst of clients
    /// exhausts, so accept really fails with EMFILE.
    #[tokio::test]
    async fn listener_survives_running_out_of_descriptors() {
        if let Some(path) = std::env::var_os("AGENTHUB_ACCEPT_FIXTURE_SOCKET") {
            serve_at(state(), Path::new(&path)).await.unwrap();
            unreachable!();
        }
        const LIMIT: usize = 64;
        let sandbox = state();
        let path = sandbox.config().codex.home.join("accept.sock");
        let mut child = tokio::process::Command::new("/bin/sh")
            .args(["-c", &format!("ulimit -n {LIMIT}; exec \"$0\" \"$@\"")])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "ssh_server::tests::listener_survives_running_out_of_descriptors",
            ])
            .env("AGENTHUB_ACCEPT_FIXTURE_SOCKET", &path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            while UnixStream::connect(&path).await.is_err() {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            let mut burst = Vec::new();
            while burst.len() < LIMIT {
                burst.push(UnixStream::connect(&path).await.unwrap());
            }
            // Long enough for the listener to meet the limit at least once.
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            assert!(child.try_wait().unwrap().is_none(), "listener exited");
            drop(burst);
            let mut client = UnixStream::connect(&path).await.unwrap();
            ssh_rpc::write(
                &mut client,
                &Request {
                    id: 3,
                    command: "system.capabilities".into(),
                    args: json!({}),
                },
            )
            .await
            .unwrap();
            let response: Response = ssh_rpc::read(&mut client).await.unwrap().unwrap();
            assert_eq!(response.id, 3);
            assert!(response.error.is_none());
        })
        .await
        .unwrap();
    }
    #[tokio::test]
    async fn socket_has_private_permissions_and_unsupported_actions_fail() {
        use std::os::unix::fs::PermissionsExt;
        let state = state();
        let root = state.config().codex.home;
        let path = root.join("rpc.sock");
        let server_state = state.clone();
        let socket = path.clone();
        let server = tokio::spawn(async move { serve_at(server_state, &socket).await });
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while !path.exists() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let response = dispatch(
            state,
            Request {
                id: 1,
                command: "remote.install".into(),
                args: json!({}),
            },
        )
        .await;
        assert!(response.error.is_some());
        server.abort();
        let _ = server.await;
    }
}
