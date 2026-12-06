//! Framed business RPC shared by the SSH client and the private service socket.
use anyhow::{ensure, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
pub const SOCKET_PATH: &str = "/run/agenthub-webd/rpc.sock";
const SOCKET_FILE: &str = "rpc.sock";
const RUNTIME_ROOT: &str = "/run";
const RUNTIME_DIRECTORY_PREFIX: &str = "agenthub-webd";

/// Socket the service listens on: inside the runtime directory systemd created for
/// this unit, so every instance on a host owns a separate socket.
pub fn server_socket_path() -> PathBuf {
    server_socket_path_from(std::env::var_os("RUNTIME_DIRECTORY").as_deref())
}

fn server_socket_path_from(runtime_directory: Option<&OsStr>) -> PathBuf {
    // systemd joins several RuntimeDirectory= entries with ':'; the first one is ours.
    runtime_directory
        .and_then(|value| std::env::split_paths(value).next())
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join(SOCKET_FILE))
        .unwrap_or_else(|| PathBuf::from(SOCKET_PATH))
}

/// Socket `rpc-stdio` and `health` connect to: the calling account's own instance
/// when it has one, otherwise the main service.
pub fn client_socket_path() -> PathBuf {
    client_socket_path_in(Path::new(RUNTIME_ROOT), current_account_name().as_deref())
}

fn client_socket_path_in(runtime_root: &Path, account: Option<&str>) -> PathBuf {
    account
        .filter(|name| !name.is_empty() && !name.contains('/'))
        .map(|name| {
            runtime_root
                .join(format!("{RUNTIME_DIRECTORY_PREFIX}-{name}"))
                .join(SOCKET_FILE)
        })
        .filter(|socket| socket.exists())
        .unwrap_or_else(|| {
            runtime_root
                .join(RUNTIME_DIRECTORY_PREFIX)
                .join(SOCKET_FILE)
        })
}

fn current_account_name() -> Option<String> {
    // SAFETY: `geteuid` takes no arguments and cannot fail.
    let uid = unsafe { libc::geteuid() };
    let mut buffer: Vec<libc::c_char> = vec![0; 1024];
    loop {
        let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut result = std::ptr::null_mut();
        // SAFETY: `entry` and `buffer` are writable for the sizes passed, `result`
        // is a valid out-pointer, and all three outlive the call.
        let status = unsafe {
            libc::getpwuid_r(
                uid,
                entry.as_mut_ptr(),
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut result,
            )
        };
        if status == libc::ERANGE && buffer.len() < 1024 * 1024 {
            buffer.resize(buffer.len() * 2, 0);
            continue;
        }
        if status != 0 || result.is_null() {
            return None;
        }
        // SAFETY: a non-null `result` points at `entry`, whose `pw_name` is a
        // NUL-terminated string stored in `buffer`.
        let name = unsafe { std::ffi::CStr::from_ptr((*result).pw_name) };
        return name.to_str().ok().map(str::to_owned);
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    pub command: String,
    pub args: Value,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Response {
    pub id: u64,
    pub result: Option<Value>,
    pub error: Option<String>,
}
pub async fn read<R: AsyncRead + Unpin, T: DeserializeOwned>(reader: &mut R) -> Result<Option<T>> {
    let mut prefix = [0; 4];
    if reader.read(&mut prefix[..1]).await? == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut prefix[1..]).await?;
    let length = u32::from_be_bytes(prefix) as usize;
    ensure!(
        length <= crate::resource_limits::REMOTE_RESPONSE_BYTES,
        "RPC frame exceeds size limit"
    );
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes).await?;
    Ok(Some(serde_json::from_slice(&bytes)?))
}
pub async fn write<W: AsyncWrite + Unpin, T: Serialize>(writer: &mut W, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    ensure!(
        bytes.len() <= crate::resource_limits::REMOTE_RESPONSE_BYTES,
        "RPC frame exceeds size limit"
    );
    writer
        .write_all(&(bytes.len() as u32).to_be_bytes())
        .await?;
    writer.write_all(&bytes).await?;
    writer.flush().await?;
    Ok(())
}

pub async fn write_raw_response<W: AsyncWrite + Unpin>(
    writer: &mut W,
    id: u64,
    result: Option<&serde_json::value::RawValue>,
    error: Option<&str>,
) -> Result<()> {
    if let (Some(raw), None) = (result, error) {
        let prefix = format!("{{\"id\":{id},\"result\":");
        let body = raw.get().as_bytes();
        let suffix = b",\"error\":null}";
        let total = prefix
            .len()
            .saturating_add(body.len())
            .saturating_add(suffix.len());
        ensure!(
            total <= crate::resource_limits::REMOTE_RESPONSE_BYTES,
            "RPC frame exceeds size limit"
        );
        writer.write_all(&(total as u32).to_be_bytes()).await?;
        writer.write_all(prefix.as_bytes()).await?;
        writer.write_all(body).await?;
        writer.write_all(suffix).await?;
        writer.flush().await?;
        return Ok(());
    }
    write(
        writer,
        &Response {
            id,
            result: result.and_then(|r| serde_json::from_str(r.get()).ok()),
            error: error.map(str::to_owned),
        },
    )
    .await
}

pub async fn read_raw_response<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<
    Option<(
        u64,
        Option<Box<serde_json::value::RawValue>>,
        Option<String>,
    )>,
> {
    #[derive(Deserialize)]
    struct RawResponseFrame {
        id: u64,
        result: Option<Box<serde_json::value::RawValue>>,
        error: Option<String>,
    }
    let Some(frame) = read::<_, RawResponseFrame>(reader).await? else {
        return Ok(None);
    };
    Ok(Some((frame.id, frame.result, frame.error)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_socket_follows_the_first_runtime_directory() {
        let resolve = |value: &str| server_socket_path_from(Some(OsStr::new(value)));
        assert_eq!(server_socket_path_from(None), Path::new(SOCKET_PATH));
        assert_eq!(resolve(""), Path::new(SOCKET_PATH));
        assert_eq!(resolve("relative"), Path::new(SOCKET_PATH));
        assert_eq!(resolve("/run/agenthub-webd"), Path::new(SOCKET_PATH));
        assert_eq!(
            resolve("/run/agenthub-webd-fixture"),
            Path::new("/run/agenthub-webd-fixture/rpc.sock")
        );
        assert_eq!(
            resolve("/run/agenthub-webd-fixture:/run/other"),
            Path::new("/run/agenthub-webd-fixture/rpc.sock")
        );
    }

    #[test]
    fn client_socket_prefers_only_the_calling_accounts_instance() {
        let root = std::env::temp_dir().join(format!("agenthub-rpc-{}", uuid::Uuid::new_v4()));
        let main = root.join("agenthub-webd/rpc.sock");
        let own = root.join("agenthub-webd-fixture/rpc.sock");
        let other = root.join("agenthub-webd-example/rpc.sock");
        for socket in [&own, &other] {
            std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
            std::fs::write(socket, b"").unwrap();
        }

        assert_eq!(client_socket_path_in(&root, Some("fixture")), own);
        assert_eq!(client_socket_path_in(&root, Some("example")), other);
        // root (`sudo -n`), the main instance account and unknown accounts use the default.
        for account in [
            Some("root"),
            Some("ubuntu"),
            Some(""),
            Some("../fixture"),
            None,
        ] {
            assert_eq!(client_socket_path_in(&root, account), main);
        }
        std::fs::remove_file(&own).unwrap();
        assert_eq!(client_socket_path_in(&root, Some("fixture")), main);
        assert_eq!(
            client_socket_path_in(Path::new(RUNTIME_ROOT), None),
            Path::new(SOCKET_PATH)
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn current_account_name_matches_the_account_database() {
        let output = std::process::Command::new("id")
            .arg("-un")
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(
            current_account_name().as_deref(),
            Some(String::from_utf8(output.stdout).unwrap().trim())
        );
    }

    #[tokio::test]
    async fn frame_round_trip_and_truncation() {
        let mut bytes = Vec::new();
        write(
            &mut bytes,
            &Request {
                id: 7,
                command: "system.capabilities".into(),
                args: serde_json::json!({}),
            },
        )
        .await
        .unwrap();
        let got: Request = read(&mut bytes.as_slice()).await.unwrap().unwrap();
        assert_eq!(got.id, 7);
        assert!(read::<_, Request>(&mut &bytes[..bytes.len() - 1])
            .await
            .is_err());
        assert!(read::<_, Request>(&mut &[][..]).await.unwrap().is_none());

        let raw_payload =
            serde_json::value::RawValue::from_string("{\"items\":[1,2,3]}".into()).unwrap();
        let mut raw_frame = Vec::new();
        write_raw_response(&mut raw_frame, 42, Some(&raw_payload), None)
            .await
            .unwrap();
        let decoded: Response = read(&mut raw_frame.as_slice()).await.unwrap().unwrap();
        assert_eq!(decoded.id, 42);
        assert_eq!(
            decoded.result,
            Some(serde_json::json!({"items": [1, 2, 3]}))
        );
        assert_eq!(decoded.error, None);
        let (rid, rval, rerr) = read_raw_response(&mut raw_frame.as_slice())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(rid, 42);
        assert_eq!(rval.unwrap().get(), "{\"items\":[1,2,3]}");
        assert_eq!(rerr, None);
    }
}
