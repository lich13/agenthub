//! Which Pi sessions are held by a live `pi` process.
//!
//! Pi has no lock or pid file and only opens a session file while appending, so
//! nothing on disk says who holds a session. Two sources answer instead: status
//! registrations written by the managed extension (`<status_dir>/<pid>.json`,
//! read-only here), and the process table for `pi` processes without one.
use super::PiPaths;
use serde::{Deserialize, Deserializer};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

/// `ps` reports whole seconds and the extension measures its own start a
/// moment after the kernel does, so the two start times never match exactly.
const START_TOLERANCE_MS: i64 = 5_000;
const REGISTRATION_BYTES: u64 = 256 * 1024;
const REGISTRATION_FILES: usize = 20_000;

/// Whether a live `pi` process holds a session. Renaming, deleting, and
/// cleaning a session are allowed only for [`Occupancy::Inactive`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Occupancy {
    Inactive,
    Open,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OccupancyReason {
    /// A valid registration names this session file.
    Registered,
    /// Inferred: the directory's only unregistered process started before the
    /// one session written since then.
    SoleWriter,
    /// An unregistered process runs in the session's directory and cannot be
    /// tied to one session, for example right after resuming without writing.
    UnregisteredProcess,
    /// An unregistered process hides its working directory.
    CwdUnreadable,
    ProcessListUnavailable,
    /// A registration names this file but another session id: the file was
    /// replaced under a running Pi, so neither side can be trusted.
    SessionMismatch,
}

/// One `<status_dir>/<pid>.json` file, schema v1. Unknown fields are ignored.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Registration {
    #[serde(default)]
    v: u32,
    pub pid: u32,
    /// Start of the `pi` process in epoch milliseconds, as the extension saw it.
    #[serde(deserialize_with = "millis")]
    pub started_at_ms: i64,
    #[serde(default)]
    pub session_id: String,
    /// Absolute session file; canonicalized when it exists.
    pub session_file: PathBuf,
    #[serde(default)]
    pub cwd: PathBuf,
    /// `running` between `agent_start` and `agent_settled`, otherwise `idle`.
    #[serde(default)]
    pub state: String,
    /// The last `agent_settled`, cleared when the next run starts.
    #[serde(default)]
    pub settled: Option<RegisteredSettled>,
    /// The dialog currently waiting for the user, if any.
    #[serde(default)]
    pub prompt: Option<RegisteredPrompt>,
    #[serde(default, deserialize_with = "millis")]
    pub updated_at_ms: i64,
    /// The extension runs `pi-hook` when a run settles or a dialog opens.
    /// Registrations of older extensions lack it, and their turns are only
    /// found by scanning.
    #[serde(default)]
    pub wake: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RegisteredSettled {
    #[serde(deserialize_with = "millis")]
    pub at_ms: i64,
    /// Leaf entry id when the run settled; `None` if the extension API hid it.
    #[serde(default)]
    pub leaf_id: Option<String>,
    #[serde(default)]
    pub aborted: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RegisteredPrompt {
    pub id: String,
    /// `confirm`, `select`, `input`, `editor`, or `custom`.
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default, deserialize_with = "millis")]
    pub started_at_ms: i64,
    /// Leaf entry id when the dialog opened; `None` if the extension API hid it.
    #[serde(default)]
    pub leaf_id: Option<String>,
}

impl Registration {
    pub(crate) fn is_running(&self) -> bool {
        self.state == "running"
    }

    /// Its pid is in the process table and started when the extension says.
    fn is_live(&self, processes: &[PiProcess]) -> bool {
        processes.iter().any(|process| {
            process.pid == self.pid
                && process.started_ms.is_some_and(|started| {
                    (started - self.started_at_ms).abs() <= START_TOLERANCE_MS
                })
        })
    }

    /// Which of several processes holding one session speaks for it: a
    /// waiting dialog first, then a running turn, then the latest report.
    fn precedence(&self) -> (bool, bool, i64) {
        (self.prompt.is_some(), self.is_running(), self.updated_at_ms)
    }
}

/// JavaScript writes millisecond times as integers or, after arithmetic on
/// `process.uptime()`, as fractions.
fn millis<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    Ok(f64::deserialize(deserializer)? as i64)
}

/// One live process from the process table.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PiProcess {
    pub pid: u32,
    /// Kernel start time in epoch milliseconds, whole seconds.
    pub started_ms: Option<i64>,
    /// Canonical working directory.
    pub cwd: Option<PathBuf>,
    /// Named `pi` or `pi-rpc`. A row kept only because a registration names
    /// its pid is not, and never counts as an unregistered Pi process.
    pub named: bool,
}

impl crate::platform::NativeProcess for PiProcess {
    fn pid(&self) -> u32 {
        self.pid
    }
    fn set_start_ticks(&mut self, _: Option<u64>) {}
    fn cwd_mut(&mut self) -> &mut Option<PathBuf> {
        &mut self.cwd
    }
    fn open_vnodes_mut(&mut self) -> Option<crate::platform::OpenVnodeSinks<'_>> {
        None
    }
}

/// Pi sets its process title to `pi` (`pi-rpc` for the RPC entry). Linux
/// renames the process with it. macOS keeps the interpreter in `ucomm` and
/// only rewrites the arguments, which until then read `node <launcher>/pi`.
fn is_pi_command(comm: &str, args: &[&str]) -> bool {
    fn base(value: &str) -> &str {
        value.rsplit('/').next().unwrap_or(value)
    }
    let named = |value: &str| matches!(base(value), "pi" | "pi-rpc");
    let interpreter = |value: &str| matches!(base(value), "node" | "bun");
    named(comm)
        || (interpreter(comm)
            && match args {
                [title, ..] if named(title) => true,
                [runtime, launcher, ..] => interpreter(runtime) && named(launcher),
                _ => false,
            })
}

fn started_ms(lstart: &[&str]) -> Option<i64> {
    jiff::civil::DateTime::strptime("%a %b %e %T %Y", lstart.join(" "))
        .ok()
        .and_then(|dt| jiff::tz::Offset::UTC.to_timestamp(dt).ok())
        .map(|ts| ts.as_millisecond())
}

/// Rows of `ps -o pid=,stat=,lstart=,comm=,args=` that are Pi processes or
/// carry a registered pid.
fn parse_process_table(output: &[u8], registered: &HashSet<u32>) -> Option<Vec<PiProcess>> {
    let mut processes = Vec::new();
    for line in String::from_utf8_lossy(output).lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.len() < 8 || fields[1].contains('Z') {
            continue;
        }
        let Ok(pid) = fields[0].parse::<u32>() else {
            continue;
        };
        let named = is_pi_command(fields[7], &fields[8..]);
        if !named && !registered.contains(&pid) {
            continue;
        }
        processes.push(PiProcess {
            pid,
            started_ms: started_ms(&fields[2..7]),
            cwd: None,
            named,
        });
    }
    Some(processes)
}

fn collect(registered: &HashSet<u32>) -> Option<Vec<PiProcess>> {
    let mut processes =
        crate::platform::collect_native_processes(|table| parse_process_table(table, registered))?;
    for process in &mut processes {
        if let Some(canonical) = process.cwd.as_ref().and_then(|cwd| cwd.canonicalize().ok()) {
            process.cwd = Some(canonical);
        }
    }
    Some(processes)
}

#[cfg(test)]
thread_local! {
    static TEST_PROCESSES: std::cell::RefCell<Option<Option<Vec<PiProcess>>>> =
        const { std::cell::RefCell::new(None) };
}

/// Replaces the process table for the current test thread. Tests never read
/// the host's; without an override it is empty.
#[cfg(test)]
pub(crate) fn test_processes(processes: Option<Vec<PiProcess>>) {
    TEST_PROCESSES.with(|slot| *slot.borrow_mut() = Some(processes));
}

fn processes(registered: &HashSet<u32>) -> Option<Vec<PiProcess>> {
    #[cfg(test)]
    {
        let _ = registered;
        TEST_PROCESSES
            .with(|slot| slot.borrow().clone())
            .unwrap_or_else(|| Some(Vec::new()))
    }
    #[cfg(not(test))]
    {
        collect(registered)
    }
}

/// Well-formed registrations of this account. Missing, broken, oversized,
/// linked, or foreign files are skipped.
fn read_registrations(status_dir: &Path) -> Vec<Registration> {
    let mut registrations = Vec::new();
    if !fs::symlink_metadata(status_dir).is_ok_and(|meta| meta.is_dir()) {
        return registrations;
    }
    let Ok(entries) = fs::read_dir(status_dir) else {
        return registrations;
    };
    for entry in entries.flatten().take(REGISTRATION_FILES) {
        let path = entry.path();
        let Some(pid) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".json"))
            .and_then(|stem| stem.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > REGISTRATION_BYTES || !owned_by_this_account(&meta) {
            continue;
        }
        let Some(mut registration) = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Registration>(&bytes).ok())
        else {
            continue;
        };
        if registration.v != 1
            || registration.pid != pid
            || pid <= 1
            || !registration.session_file.is_absolute()
        {
            continue;
        }
        if let Ok(canonical) = registration.session_file.canonicalize() {
            registration.session_file = canonical;
        }
        registrations.push(registration);
    }
    registrations
}

/// A non-root service trusts only registrations written by its own account.
fn owned_by_this_account(meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        let euid = unsafe { libc::geteuid() };
        euid == 0 || meta.uid() == euid
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        true
    }
}

/// What the occupancy rules need to know about one session file.
#[derive(Clone, Debug)]
pub(crate) struct SessionFacts {
    /// Canonical session file path.
    pub path: PathBuf,
    /// Session id from the file header.
    pub session_id: String,
    /// Canonical working directory from the session header.
    pub cwd: Option<PathBuf>,
    pub modified_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SessionActivity {
    pub occupancy: Occupancy,
    pub reason: Option<OccupancyReason>,
    /// The valid registration holding this session, with its reported state.
    pub registration: Option<Registration>,
}

impl SessionActivity {
    fn new(occupancy: Occupancy, reason: Option<OccupancyReason>) -> Self {
        Self {
            occupancy,
            reason,
            registration: None,
        }
    }

    /// Why `action` (改名／删除／清理) is refused, or `None` when it is allowed.
    pub(crate) fn block_reason(&self, action: &str) -> Option<String> {
        Some(match (self.occupancy, self.reason) {
            (Occupancy::Inactive, _) => return None,
            (Occupancy::Open, _) => {
                format!("该会话正在 Pi 中打开，请先退出对应的 Pi 进程后再{action}")
            }
            (Occupancy::Unknown, Some(OccupancyReason::ProcessListUnavailable)) => {
                format!("进程列表不可用，无法确认该会话是否正在 Pi 中打开，暂不能{action}")
            }
            (Occupancy::Unknown, Some(OccupancyReason::CwdUnreadable)) => {
                format!("存在工作目录不可读的 Pi 进程，无法确认该会话是否已打开，暂不能{action}")
            }
            (Occupancy::Unknown, Some(OccupancyReason::SessionMismatch)) => {
                format!("Pi 状态登记与会话文件不一致，无法确认该会话是否已打开，暂不能{action}")
            }
            (Occupancy::Unknown, _) => format!(
                "同工作目录存在未登记的 Pi 进程，无法确认该会话是否已打开，请先退出后再{action}"
            ),
        })
    }
}

/// Maps processes and registrations onto sessions. Pure: every path is
/// compared as given, so callers canonicalize them first.
///
/// 1. Open: a valid registration (live pid, matching start time, session file
///    inside `sessions_root`, same session id) names the session; or the
///    session's directory has exactly one unregistered Pi process and this is
///    the only session written since that process started.
/// 2. Unknown: an unregistered Pi process runs in the session's directory (or
///    hides its directory) and the session was not found open, since that
///    process may have resumed it without writing yet; or a registration names
///    the file under another session id.
/// 3. Inactive: everything else.
pub(crate) fn assess_sessions(
    processes: Option<&[PiProcess]>,
    registrations: &[Registration],
    sessions_root: &Path,
    sessions: &[SessionFacts],
) -> Vec<SessionActivity> {
    let Some(processes) = processes else {
        return sessions
            .iter()
            .map(|_| {
                SessionActivity::new(
                    Occupancy::Unknown,
                    Some(OccupancyReason::ProcessListUnavailable),
                )
            })
            .collect();
    };
    let mut registered_pids = HashSet::new();
    let mut holders: HashMap<&Path, &Registration> = HashMap::new();
    for registration in registrations {
        if !registration.is_live(processes) || !registration.session_file.starts_with(sessions_root)
        {
            continue;
        }
        registered_pids.insert(registration.pid);
        let holder = holders
            .entry(registration.session_file.as_path())
            .or_insert(registration);
        if registration.precedence() > holder.precedence() {
            *holder = registration;
        }
    }
    let unregistered: Vec<&PiProcess> = processes
        .iter()
        .filter(|process| process.named && !registered_pids.contains(&process.pid))
        .collect();
    let hidden_cwd = unregistered.iter().any(|process| process.cwd.is_none());
    sessions
        .iter()
        .map(|session| {
            if let Some(registration) = holders.get(session.path.as_path()) {
                if registration.session_id != session.session_id {
                    return SessionActivity::new(
                        Occupancy::Unknown,
                        Some(OccupancyReason::SessionMismatch),
                    );
                }
                return SessionActivity {
                    occupancy: Occupancy::Open,
                    reason: Some(OccupancyReason::Registered),
                    registration: Some((*registration).clone()),
                };
            }
            let here: Vec<&PiProcess> = unregistered
                .iter()
                .copied()
                .filter(|process| process.cwd.is_some() && process.cwd == session.cwd)
                .collect();
            let inferred = match here.as_slice() {
                [] => None,
                [process] => {
                    let mut written = sessions.iter().filter(|other| {
                        other.cwd == session.cwd
                            && !holders.contains_key(other.path.as_path())
                            && other
                                .modified_ms
                                .zip(process.started_ms)
                                .is_some_and(|(modified, started)| modified >= started)
                    });
                    // The process may have moved on to another session of
                    // this directory without writing to it yet, so only the
                    // sole written session counts as known.
                    match (written.next(), written.next()) {
                        (Some(only), None) if only.path == session.path => {
                            Some(SessionActivity::new(
                                Occupancy::Open,
                                Some(OccupancyReason::SoleWriter),
                            ))
                        }
                        _ => Some(SessionActivity::new(
                            Occupancy::Unknown,
                            Some(OccupancyReason::UnregisteredProcess),
                        )),
                    }
                }
                _ => Some(SessionActivity::new(
                    Occupancy::Unknown,
                    Some(OccupancyReason::UnregisteredProcess),
                )),
            };
            inferred.unwrap_or_else(|| {
                if hidden_cwd {
                    SessionActivity::new(Occupancy::Unknown, Some(OccupancyReason::CwdUnreadable))
                } else {
                    SessionActivity::new(Occupancy::Inactive, None)
                }
            })
        })
        .collect()
}

/// Processes and registrations observed at one moment.
#[derive(Clone)]
pub(crate) struct Snapshot {
    processes: Option<Vec<PiProcess>>,
    registrations: Vec<Registration>,
}

type ReadonlySnapshot = (PathBuf, Snapshot, std::time::Instant);
static READONLY_SNAPSHOT: std::sync::Mutex<Option<ReadonlySnapshot>> = std::sync::Mutex::new(None);

pub(crate) fn evict_idle_cache(max_idle: std::time::Duration) {
    if let Ok(mut guard) = READONLY_SNAPSHOT.lock() {
        if guard
            .as_ref()
            .is_some_and(|(_, _, captured)| captured.elapsed() >= max_idle)
        {
            *guard = None;
            crate::note_cache_eviction();
        }
    }
}

impl Snapshot {
    /// A fresh observation. Every management action uses this one.
    pub(crate) fn capture(paths: &PiPaths) -> Self {
        let registrations = read_registrations(&paths.status_dir);
        let registered = registrations.iter().map(|r| r.pid).collect();
        Self {
            processes: processes(&registered),
            registrations,
        }
    }

    /// For lists and reading: reuses an observation for up to two seconds so
    /// polling does not run `ps` on every request.
    pub(crate) fn capture_readonly(paths: &PiPaths) -> Self {
        if cfg!(test) {
            return Self::capture(paths);
        }
        let fresh = |guard: &Option<ReadonlySnapshot>| {
            guard
                .as_ref()
                .filter(|(dir, _, captured)| {
                    *dir == paths.status_dir
                        && captured.elapsed() < std::time::Duration::from_secs(2)
                })
                .map(|(_, snapshot, _)| snapshot.clone())
        };
        if let Some(snapshot) = READONLY_SNAPSHOT
            .lock()
            .ok()
            .and_then(|guard| fresh(&guard))
        {
            return snapshot;
        }
        let snapshot = Self::capture(paths);
        if let Ok(mut guard) = READONLY_SNAPSHOT.lock() {
            *guard = Some((
                paths.status_dir.clone(),
                snapshot.clone(),
                std::time::Instant::now(),
            ));
        }
        snapshot
    }

    /// Whether a Pi run could end without waking the monitor: the process
    /// list is unavailable, a `pi` process has no live registration, or a
    /// live registration comes from an extension that does not wake it.
    pub(crate) fn wake_gaps(&self) -> bool {
        let Some(processes) = &self.processes else {
            return true;
        };
        let live: Vec<&Registration> = self
            .registrations
            .iter()
            .filter(|registration| registration.is_live(processes))
            .collect();
        live.iter().any(|registration| !registration.wake)
            || processes.iter().any(|process| {
                process.named
                    && !live
                        .iter()
                        .any(|registration| registration.pid == process.pid)
            })
    }

    /// The session file that a live registration inside `sessions_root`
    /// reports for `session_id`, as [`assess_sessions`] picks among several.
    pub(crate) fn registered_session_file(
        &self,
        sessions_root: &Path,
        session_id: &str,
    ) -> Option<&Path> {
        let processes = self.processes.as_deref()?;
        self.registrations
            .iter()
            .filter(|registration| {
                registration.session_id == session_id
                    && registration.is_live(processes)
                    && registration.session_file.starts_with(sessions_root)
            })
            .max_by_key(|registration| registration.precedence())
            .map(|registration| registration.session_file.as_path())
    }

    /// Whether any Pi process is running. Without one, no session needs its
    /// working directory or write time to be judged.
    pub(crate) fn has_pi_processes(&self) -> bool {
        self.processes
            .as_ref()
            .is_some_and(|processes| processes.iter().any(|process| process.named))
    }

    pub(crate) fn assess(
        &self,
        sessions_root: &Path,
        sessions: &[SessionFacts],
    ) -> Vec<SessionActivity> {
        assess_sessions(
            self.processes.as_deref(),
            &self.registrations,
            sessions_root,
            sessions,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STARTED: i64 = 1_790_000_000_000;

    fn process(pid: u32, cwd: Option<&str>, named: bool) -> PiProcess {
        PiProcess {
            pid,
            started_ms: Some(STARTED),
            cwd: cwd.map(PathBuf::from),
            named,
        }
    }

    fn session(name: &str, cwd: &str, modified_ms: i64) -> SessionFacts {
        SessionFacts {
            path: PathBuf::from(format!("/fixture/sessions/--project--/{name}.jsonl")),
            session_id: "fixture".into(),
            cwd: Some(PathBuf::from(cwd)),
            modified_ms: Some(modified_ms),
        }
    }

    fn registration(pid: u32, session: &SessionFacts) -> Registration {
        serde_json::from_value(serde_json::json!({
            "v": 1,
            "pid": pid,
            "startedAtMs": STARTED + 900,
            "sessionId": "fixture",
            "sessionFile": session.path,
            "cwd": session.cwd,
            "state": "running",
            "settled": null,
            "prompt": null,
            "updatedAtMs": STARTED + 2_000,
        }))
        .unwrap()
    }

    fn assess(
        processes: Option<&[PiProcess]>,
        registrations: &[Registration],
        sessions: &[SessionFacts],
    ) -> Vec<(Occupancy, Option<OccupancyReason>)> {
        assess_sessions(
            processes,
            registrations,
            Path::new("/fixture/sessions"),
            sessions,
        )
        .into_iter()
        .map(|activity| (activity.occupancy, activity.reason))
        .collect()
    }

    const INACTIVE: (Occupancy, Option<OccupancyReason>) = (Occupancy::Inactive, None);
    const UNREGISTERED: (Occupancy, Option<OccupancyReason>) = (
        Occupancy::Unknown,
        Some(OccupancyReason::UnregisteredProcess),
    );

    #[test]
    fn sessions_without_any_pi_process_are_inactive() {
        let sessions = [session("a", "/Users/example/project", STARTED + 10)];
        assert_eq!(assess(Some(&[]), &[], &sessions), [INACTIVE]);
        // A process elsewhere, or one kept only for a stale registration, changes nothing.
        let elsewhere = [
            process(10, Some("/Users/example/other"), true),
            process(11, Some("/Users/example/project"), false),
        ];
        assert_eq!(assess(Some(&elsewhere), &[], &sessions), [INACTIVE]);
    }

    #[test]
    fn unavailable_process_list_leaves_every_session_unknown() {
        let sessions = [
            session("a", "/Users/example/project", STARTED),
            session("b", "/Users/example/other", STARTED),
        ];
        let unknown = (
            Occupancy::Unknown,
            Some(OccupancyReason::ProcessListUnavailable),
        );
        assert_eq!(assess(None, &[], &sessions), [unknown, unknown]);
    }

    #[test]
    fn valid_registration_opens_its_session_and_accounts_for_the_process() {
        let sessions = [
            session("a", "/Users/example/project", STARTED - 50_000),
            session("b", "/Users/example/project", STARTED - 60_000),
        ];
        let processes = [process(20, Some("/Users/example/project"), true)];
        let registrations = [registration(20, &sessions[0])];
        let result = assess_sessions(
            Some(&processes),
            &registrations,
            Path::new("/fixture/sessions"),
            &sessions,
        );
        assert_eq!(result[0].occupancy, Occupancy::Open);
        assert_eq!(result[0].reason, Some(OccupancyReason::Registered));
        assert!(result[0].registration.as_ref().unwrap().is_running());
        // The registered process is accounted for, so its neighbour is free.
        assert_eq!(result[1], SessionActivity::new(Occupancy::Inactive, None));
        assert!(result[0]
            .block_reason("删除")
            .unwrap()
            .contains("正在 Pi 中打开"));
        assert_eq!(result[1].block_reason("删除"), None);
    }

    #[test]
    fn registration_is_rejected_for_dead_pid_reused_pid_or_foreign_session_file() {
        let sessions = [session("a", "/Users/example/project", STARTED - 50_000)];
        // No live process with that pid: the stale file is ignored.
        assert_eq!(
            assess(Some(&[]), &[registration(30, &sessions[0])], &sessions),
            [INACTIVE]
        );
        // The pid was reused by a process that started at another time. The
        // row is not a named Pi process, so it does not block either.
        let mut reused = process(30, Some("/Users/example/project"), false);
        reused.started_ms = Some(STARTED + 60_000);
        assert_eq!(
            assess(
                Some(&[reused]),
                &[registration(30, &sessions[0])],
                &sessions
            ),
            [INACTIVE]
        );
        // Start times within the tolerance still match.
        let mut near = process(30, Some("/Users/example/project"), true);
        near.started_ms = Some(STARTED - 4_000);
        assert_eq!(
            assess(Some(&[near]), &[registration(30, &sessions[0])], &sessions)[0].0,
            Occupancy::Open
        );
        // A session file outside the session root is never trusted; the live
        // process then counts as unregistered in its directory.
        let mut outside = registration(30, &sessions[0]);
        outside.session_file = PathBuf::from("/fixture/elsewhere/a.jsonl");
        assert_eq!(
            assess(
                Some(&[process(30, Some("/Users/example/project"), true)]),
                &[outside],
                &sessions
            ),
            [UNREGISTERED]
        );
    }

    #[test]
    fn sole_unregistered_process_opens_the_only_session_written_since_it_started() {
        let sessions = [
            session("written", "/Users/example/project", STARTED + 5_000),
            session("older", "/Users/example/project", STARTED - 5_000),
            session("other-dir", "/Users/example/other", STARTED + 5_000),
        ];
        let processes = [process(40, Some("/Users/example/project"), true)];
        // The process may have resumed `older` after writing `written`, which
        // leaves no trace until its next write, so `older` stays unknown.
        assert_eq!(
            assess(Some(&processes), &[], &sessions),
            [
                (Occupancy::Open, Some(OccupancyReason::SoleWriter)),
                UNREGISTERED,
                INACTIVE
            ]
        );
    }

    #[test]
    fn resumed_session_not_yet_written_stays_unknown() {
        // The process resumed a session but has not appended to any file.
        let sessions = [
            session("resumed", "/Users/example/project", STARTED - 5_000),
            session("older", "/Users/example/project", STARTED - 90_000),
            session("other-dir", "/Users/example/other", STARTED - 5_000),
        ];
        let processes = [process(50, Some("/Users/example/project"), true)];
        assert_eq!(
            assess(Some(&processes), &[], &sessions),
            [UNREGISTERED, UNREGISTERED, INACTIVE]
        );
        let reason = assess_sessions(
            Some(&processes),
            &[],
            Path::new("/fixture/sessions"),
            &sessions,
        )[0]
        .block_reason("改名")
        .unwrap();
        assert!(reason.contains("未登记的 Pi 进程") && reason.ends_with("再改名"));
    }

    #[test]
    fn ambiguous_writers_and_multiple_processes_stay_unknown() {
        let two_written = [
            session("a", "/Users/example/project", STARTED + 1_000),
            session("b", "/Users/example/project", STARTED + 2_000),
        ];
        let one = [process(60, Some("/Users/example/project"), true)];
        assert_eq!(
            assess(Some(&one), &[], &two_written),
            [UNREGISTERED, UNREGISTERED]
        );
        let one_written = [
            session("a", "/Users/example/project", STARTED + 1_000),
            session("b", "/Users/example/project", STARTED - 2_000),
        ];
        let two = [
            process(60, Some("/Users/example/project"), true),
            process(61, Some("/Users/example/project"), true),
        ];
        assert_eq!(
            assess(Some(&two), &[], &one_written),
            [UNREGISTERED, UNREGISTERED]
        );
    }

    #[test]
    fn registered_session_is_not_attributed_to_an_unregistered_neighbour() {
        // One registered process writes `a`; a second, unregistered process
        // resumed `b` without writing. `a` being fresh must not explain it.
        let sessions = [
            session("a", "/Users/example/project", STARTED + 9_000),
            session("b", "/Users/example/project", STARTED - 9_000),
        ];
        let processes = [
            process(70, Some("/Users/example/project"), true),
            process(71, Some("/Users/example/project"), true),
        ];
        let registrations = [registration(70, &sessions[0])];
        assert_eq!(
            assess(Some(&processes), &registrations, &sessions),
            [
                (Occupancy::Open, Some(OccupancyReason::Registered)),
                UNREGISTERED
            ]
        );
    }

    #[test]
    fn unregistered_process_with_hidden_cwd_blocks_unexplained_sessions() {
        let sessions = [session("a", "/Users/example/project", STARTED - 5_000)];
        let hidden = [process(80, None, true)];
        assert_eq!(
            assess(Some(&hidden), &[], &sessions),
            [(Occupancy::Unknown, Some(OccupancyReason::CwdUnreadable))]
        );
        // A missing kernel start time can never prove a write came afterwards.
        let mut undated = process(81, Some("/Users/example/project"), true);
        undated.started_ms = None;
        assert_eq!(assess(Some(&[undated]), &[], &sessions), [UNREGISTERED]);
    }

    #[test]
    fn waiting_then_running_then_latest_registration_speaks_for_a_shared_session() {
        let sessions = [session("a", "/Users/example/project", STARTED)];
        let processes = [
            process(90, Some("/Users/example/project"), true),
            process(91, Some("/Users/example/project"), true),
            process(92, Some("/Users/example/project"), true),
        ];
        let holder = |registrations: &[Registration]| {
            assess_sessions(
                Some(&processes),
                registrations,
                Path::new("/fixture/sessions"),
                &sessions,
            )[0]
            .registration
            .as_ref()
            .unwrap()
            .pid
        };
        let running = registration(90, &sessions[0]);
        let mut idle = registration(91, &sessions[0]);
        idle.state = "idle".into();
        idle.updated_at_ms = STARTED + 9_000;
        // A newer idle report does not hide a run still going elsewhere.
        assert_eq!(holder(&[running.clone(), idle.clone()]), 90);
        let mut waiting = idle.clone();
        waiting.pid = 92;
        waiting.updated_at_ms = STARTED + 1_000;
        waiting.prompt = Some(RegisteredPrompt {
            id: "dialog".into(),
            kind: "confirm".into(),
            title: None,
            started_at_ms: STARTED + 1_000,
            leaf_id: None,
        });
        // An open dialog outranks both, whatever its age.
        assert_eq!(holder(&[running.clone(), idle.clone(), waiting]), 92);
        let mut newer = idle;
        newer.updated_at_ms = STARTED + 10_000;
        let mut older = newer.clone();
        older.pid = 90;
        older.updated_at_ms = STARTED + 9_000;
        assert_eq!(holder(&[older, newer]), 91);
    }

    #[test]
    fn registration_for_another_session_id_leaves_the_file_unknown() {
        let sessions = [session("a", "/Users/example/project", STARTED)];
        let mut replaced = registration(95, &sessions[0]);
        replaced.session_id = "another".into();
        replaced.prompt = Some(RegisteredPrompt {
            id: "dialog".into(),
            kind: "input".into(),
            title: Some("Name?".into()),
            started_at_ms: STARTED + 1_000,
            leaf_id: None,
        });
        let result = assess_sessions(
            Some(&[process(95, Some("/Users/example/project"), true)]),
            &[replaced],
            Path::new("/fixture/sessions"),
            &sessions,
        );
        assert_eq!(result[0].occupancy, Occupancy::Unknown);
        assert_eq!(result[0].reason, Some(OccupancyReason::SessionMismatch));
        assert!(
            result[0].registration.is_none(),
            "its dialog is not reported"
        );
        assert!(result[0].block_reason("删除").unwrap().contains("不一致"));
    }

    #[test]
    fn process_table_keeps_pi_rows_and_registered_pids() {
        let table = concat!(
            "100 S Tue Oct 20 08:00:00 2026 pi pi\n",
            "101 S+ Tue Oct 20 08:00:01 2026 node pi\n",
            "102 S Tue Oct 20 08:00:02 2026 node /opt/homebrew/bin/pi --continue\n",
            "103 S Tue Oct 20 08:00:03 2026 pi-rpc pi-rpc\n",
            "104 S Tue Oct 20 08:00:04 2026 node node /opt/homebrew/bin/pi\n",
            "105 Z Tue Oct 20 08:00:05 2026 pi pi\n",
            "106 S Tue Oct 20 08:00:06 2026 node /fixture/server.js pi\n",
            "107 S Tue Oct 20 08:00:07 2026 vim vim pi\n",
            "108 S Tue Oct 20 08:00:08 2026 node /fixture/embedded.js\n",
            "109 S Tue Oct 20 08:00:09 2026 pip pip install\n",
            "bad S Tue Oct 20 08:00:09 2026 pi pi\n",
        );
        let registered = HashSet::from([108]);
        let rows = parse_process_table(table.as_bytes(), &registered).unwrap();
        assert_eq!(
            rows.iter().map(|p| (p.pid, p.named)).collect::<Vec<_>>(),
            [
                (100, true),
                (101, true),
                (102, true),
                (103, true),
                (104, true),
                (108, false)
            ]
        );
        assert_eq!(
            rows[0].started_ms,
            Some(
                "2026-10-20T08:00:00Z"
                    .parse::<jiff::Timestamp>()
                    .unwrap()
                    .as_millisecond()
            )
        );
    }

    #[test]
    fn live_process_table_is_readable() {
        // The shared collector runs the host `ps`; only its shape is checked.
        let me = std::process::id();
        let rows = collect(&HashSet::from([me])).expect("process table");
        let own = rows.iter().find(|p| p.pid == me).expect("own process row");
        assert!(own.started_ms.is_some());
        assert_eq!(
            own.cwd.as_deref(),
            std::env::current_dir()
                .unwrap()
                .canonicalize()
                .ok()
                .as_deref()
        );
    }

    #[test]
    fn registration_files_are_parsed_leniently_and_broken_ones_skipped() {
        let dir = std::env::temp_dir().join(format!("agenthub-pi-status-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let session_file = dir.join("session.jsonl");
        fs::write(&session_file, "{}\n").unwrap();
        let full = serde_json::json!({
            "v": 1,
            "pid": 4242,
            "startedAtMs": 1_790_000_000_000.75_f64,
            "sessionId": "0190aaaa",
            "sessionFile": session_file,
            "cwd": "/Users/example/project",
            "state": "idle",
            "settled": {"atMs": 1_790_000_005_000_i64, "leafId": "abcd1234", "aborted": false},
            "prompt": {"id": "p1", "kind": "confirm", "title": "Allow?", "startedAtMs": 1_790_000_006_000_i64},
            "updatedAtMs": 1_790_000_006_000_i64,
            "futureField": {"ignored": true},
        });
        fs::write(dir.join("4242.json"), full.to_string()).unwrap();
        // Nullable members and a missing optional tail.
        fs::write(
            dir.join("4243.json"),
            serde_json::json!({
                "v": 1, "pid": 4243, "startedAtMs": 1, "sessionId": "s",
                "sessionFile": "/fixture/sessions/missing.jsonl", "cwd": "/fixture",
                "state": "running", "settled": {"atMs": 2, "leafId": null, "aborted": true},
                "prompt": {"id": "p2", "kind": "input", "title": null, "startedAtMs": 3},
            })
            .to_string(),
        )
        .unwrap();
        fs::write(dir.join("4244.json"), "{ truncated").unwrap();
        fs::write(dir.join("notes.json"), full.to_string()).unwrap();
        // File name and body disagree about the pid.
        fs::write(dir.join("4245.json"), full.to_string()).unwrap();
        let mut unknown_version = full.clone();
        unknown_version["v"] = 2.into();
        unknown_version["pid"] = 4246.into();
        fs::write(dir.join("4246.json"), unknown_version.to_string()).unwrap();
        let mut relative = full.clone();
        relative["pid"] = 4247.into();
        relative["sessionFile"] = "sessions/relative.jsonl".into();
        fs::write(dir.join("4247.json"), relative.to_string()).unwrap();
        std::os::unix::fs::symlink(dir.join("4242.json"), dir.join("4248.json")).unwrap();

        let mut registrations = read_registrations(&dir);
        registrations.sort_by_key(|r| r.pid);
        assert_eq!(
            registrations.iter().map(|r| r.pid).collect::<Vec<_>>(),
            [4242, 4243]
        );
        let first = &registrations[0];
        assert_eq!(first.started_at_ms, 1_790_000_000_000);
        assert_eq!(first.session_file, session_file.canonicalize().unwrap());
        assert!(!first.is_running());
        let settled = first.settled.as_ref().unwrap();
        assert_eq!(
            (settled.at_ms, settled.leaf_id.as_deref(), settled.aborted),
            (1_790_000_005_000, Some("abcd1234"), false)
        );
        let prompt = first.prompt.as_ref().unwrap();
        assert_eq!(
            (
                prompt.id.as_str(),
                prompt.kind.as_str(),
                prompt.title.as_deref()
            ),
            ("p1", "confirm", Some("Allow?"))
        );
        let second = &registrations[1];
        assert!(second.is_running());
        assert_eq!(second.settled.as_ref().unwrap().leaf_id, None);
        assert_eq!(second.prompt.as_ref().unwrap().title, None);
        assert_eq!(second.updated_at_ms, 0);

        assert!(read_registrations(&dir.join("missing")).is_empty());
        let link = dir.join("linked-status");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert!(read_registrations(&link).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn snapshot_reads_registrations_and_test_process_table() {
        let agent = std::env::temp_dir().join(format!("agenthub-pi-snap-{}", uuid::Uuid::new_v4()));
        let paths = PiPaths::at(&agent);
        fs::create_dir_all(paths.sessions.join("--project--")).unwrap();
        fs::create_dir_all(&paths.status_dir).unwrap();
        let file = paths.sessions.join("--project--/a.jsonl");
        fs::write(&file, "{}\n").unwrap();
        let root = paths.sessions.canonicalize().unwrap();
        let facts = SessionFacts {
            path: root.join("--project--/a.jsonl"),
            session_id: "s".into(),
            cwd: Some(PathBuf::from("/Users/example/project")),
            modified_ms: Some(STARTED - 1_000),
        };
        fs::write(
            paths.status_dir.join("777.json"),
            serde_json::json!({
                "v": 1, "pid": 777, "startedAtMs": STARTED, "sessionId": "s",
                "sessionFile": file, "cwd": "/Users/example/project", "state": "idle",
                "settled": null, "prompt": null, "updatedAtMs": STARTED,
            })
            .to_string(),
        )
        .unwrap();
        // Without a live pid the registration alone proves nothing.
        let idle = Snapshot::capture(&paths).assess(&root, std::slice::from_ref(&facts));
        assert_eq!(idle[0].occupancy, Occupancy::Inactive);
        test_processes(Some(vec![process(777, None, true)]));
        let open = Snapshot::capture_readonly(&paths).assess(&root, std::slice::from_ref(&facts));
        assert_eq!(open[0].reason, Some(OccupancyReason::Registered));
        test_processes(None);
        let unknown = Snapshot::capture(&paths).assess(&root, std::slice::from_ref(&facts));
        assert_eq!(
            unknown[0].reason,
            Some(OccupancyReason::ProcessListUnavailable)
        );
        fs::remove_dir_all(agent).unwrap();
    }
}
