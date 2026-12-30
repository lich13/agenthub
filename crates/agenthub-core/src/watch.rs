//! Which files tell that a notification source has something new to read.
//! Watching is a `stat` of each of them; nothing is opened, and links below
//! the source's root are not followed.
use crate::file_stamp::FileStamp;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// Sessions whose files are compared, the most recently written first. An
/// older one shows up through the directories and registrations that change
/// when it is used again, or at the next reconciliation.
const RECENT_SESSIONS: usize = 200;

/// The files of one source, made by reading its directories.
#[derive(Debug, Default)]
pub struct WatchList {
    made_from: Vec<(PathBuf, Option<FileStamp>)>,
    files: Vec<PathBuf>,
}

impl WatchList {
    /// The source's root directory, the one place where a link is followed.
    pub fn root(&mut self, path: &Path) -> PathBuf {
        let root = path.canonicalize().unwrap_or_else(|_| path.into());
        self.depends_on(root.clone());
        root
    }

    /// A directory or file this list depends on: the list is made again once
    /// it changes. Add it before reading it, so that a change in between is
    /// not lost.
    pub fn depends_on(&mut self, path: impl Into<PathBuf>) {
        let path = path.into();
        let now = stamp(&path);
        self.made_from.push((path, now));
    }

    /// A file the source reads. It may not exist yet.
    pub fn file(&mut self, path: impl Into<PathBuf>) {
        self.files.push(path.into());
    }

    /// A small index or registration: it is read, and its content decides
    /// which sessions are recent.
    pub fn index(&mut self, path: impl Into<PathBuf>) {
        let path = path.into();
        self.depends_on(path.clone());
        self.file(path);
    }

    /// The files of each session, of which the most recent sessions are kept.
    pub fn sessions(&mut self, sessions: impl IntoIterator<Item = Vec<PathBuf>>) {
        let mut sessions: Vec<(Option<SystemTime>, Vec<PathBuf>)> = sessions
            .into_iter()
            .map(|files| {
                let written = files.iter().filter_map(|path| stamp(path)?.modified).max();
                (written, files)
            })
            .collect();
        sessions.sort_by_key(|(written, _)| std::cmp::Reverse(*written));
        sessions.truncate(RECENT_SESSIONS);
        self.files
            .extend(sessions.into_iter().flat_map(|(_, files)| files));
    }

    #[cfg(test)]
    pub(crate) fn files(&self) -> std::collections::BTreeSet<PathBuf> {
        self.files.iter().cloned().collect()
    }
}

/// A database and its write-ahead log.
pub fn with_wal(db: &Path) -> [PathBuf; 2] {
    [db.into(), crate::file_stamp::wal_sidecar_path(db)]
}

/// A list together with the state each file was last read in.
#[derive(Debug, Default)]
pub struct Watch {
    made_from: Vec<(PathBuf, Option<FileStamp>)>,
    files: BTreeMap<PathBuf, Option<FileStamp>>,
}

/// The new state of the files that changed. Take it before reading them:
/// whatever is written afterwards then differs from it again.
pub type Changes = Vec<(PathBuf, Option<FileStamp>)>;

impl Watch {
    /// Whether the list has to be made again.
    pub fn outdated(&self) -> bool {
        self.made_from.is_empty() || self.made_from.iter().any(|(path, was)| stamp(path) != *was)
    }

    /// Takes a new list. Files that were on the old one keep their state;
    /// the others count as changed if they exist. A file that was deleted
    /// since counts as changed once.
    pub fn replace(&mut self, list: WatchList) {
        let mut known = std::mem::take(&mut self.files);
        let mut files = list.files;
        files.sort();
        files.dedup();
        self.files = files
            .into_iter()
            .map(|path| {
                let state = known.remove(&path).flatten();
                (path, state)
            })
            .collect();
        known.retain(|path, state| state.is_some() && stamp(path).is_none());
        self.files.append(&mut known);
        self.made_from = list.made_from;
    }

    pub fn changes(&self) -> Changes {
        self.files
            .iter()
            .filter_map(|(path, was)| {
                let now = stamp(path);
                (now != *was).then(|| (path.clone(), now))
            })
            .collect()
    }

    /// The changed files were read in the given state.
    pub fn record(&mut self, changes: Changes) {
        for (path, state) in changes {
            if let Some(entry) = self.files.get_mut(&path) {
                *entry = state;
            }
        }
    }
}

/// The state of whatever is at `path` itself. Reading a database may create
/// an empty `-wal` next to it, and root touches the ctime of an existing one,
/// so neither counts as a change.
fn stamp(path: &Path) -> Option<FileStamp> {
    let stamp = FileStamp::from_metadata(&fs::symlink_metadata(path).ok()?);
    if path.as_os_str().as_encoded_bytes().ends_with(b"-wal") {
        return (stamp.len > 0).then(|| stamp.without_ctime());
    }
    Some(stamp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Self {
            let root =
                std::env::temp_dir().join(format!("agenthub-watch-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn append(path: &Path) {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        file.write_all(b"row\n").unwrap();
    }

    fn list(root: &Path) -> WatchList {
        let mut list = WatchList::default();
        list.depends_on(root);
        list.sessions(
            fs::read_dir(root)
                .unwrap()
                .map(|entry| vec![entry.unwrap().path()]),
        );
        list
    }

    fn paths(changes: &Changes) -> Vec<&Path> {
        changes.iter().map(|(path, _)| path.as_path()).collect()
    }

    #[test]
    fn a_write_during_a_read_is_still_a_change_afterwards() {
        let dir = Dir::new();
        let (a, b) = (dir.0.join("a"), dir.0.join("b"));
        append(&a);
        let mut watch = Watch::default();
        assert!(watch.outdated());
        watch.replace(list(&dir.0));
        assert!(!watch.outdated());
        let changes = watch.changes();
        assert_eq!(paths(&changes), [a.as_path()]);
        // Written while the source reads the state above.
        append(&a);
        watch.record(changes);
        let changes = watch.changes();
        assert_eq!(paths(&changes), [a.as_path()]);
        watch.record(changes);
        assert!(watch.changes().is_empty());

        // A new file needs a new list, which leaves the known one alone.
        append(&b);
        assert!(watch.changes().is_empty());
        assert!(watch.outdated());
        watch.replace(list(&dir.0));
        assert_eq!(paths(&watch.changes()), [b.as_path()]);
        watch.record(watch.changes());

        // A deleted one is reported once, whether or not it is still listed.
        fs::remove_file(&a).unwrap();
        watch.replace(list(&dir.0));
        let changes = watch.changes();
        assert_eq!(paths(&changes), [a.as_path()]);
        watch.record(changes);
        assert!(watch.changes().is_empty());
        watch.replace(list(&dir.0));
        assert!(watch.changes().is_empty());
    }

    #[test]
    fn only_the_most_recently_written_sessions_are_compared() {
        let dir = Dir::new();
        let start = SystemTime::now() - std::time::Duration::from_secs(10_000);
        for n in 0..RECENT_SESSIONS + 5 {
            let file = fs::File::create(dir.0.join(format!("{n:04}"))).unwrap();
            file.set_modified(start + std::time::Duration::from_secs(n as u64))
                .unwrap();
        }
        let mut watch = Watch::default();
        watch.replace(list(&dir.0));
        let changes = watch.changes();
        assert_eq!(changes.len(), RECENT_SESSIONS);
        assert!(!paths(&changes).contains(&dir.0.join("0004").as_path()));
        watch.record(changes);
        // A cold session written again is found by the next list.
        append(&dir.0.join("0000"));
        assert!(watch.changes().is_empty());
        watch.replace(list(&dir.0));
        assert_eq!(paths(&watch.changes()), [dir.0.join("0000").as_path()]);
    }

    #[cfg(unix)]
    #[test]
    fn reading_a_database_is_not_a_change_and_links_are_not_followed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = Dir::new();
        let db = dir.0.join("state.sqlite");
        let wal = dir.0.join("state.sqlite-wal");
        append(&db);
        let mut list = WatchList::default();
        for path in with_wal(&db) {
            list.index(path);
        }
        let target = dir.0.join("target");
        let link = dir.0.join("link");
        append(&target);
        std::os::unix::fs::symlink(&target, &link).unwrap();
        list.file(link);
        let mut watch = Watch::default();
        watch.replace(list);
        watch.record(watch.changes());

        fs::File::create(&wal).unwrap();
        append(&target);
        assert!(!watch.outdated());
        assert!(watch.changes().is_empty());
        append(&wal);
        assert!(watch.outdated());
        watch.record(watch.changes());
        fs::set_permissions(&wal, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(watch.changes().is_empty());
        append(&wal);
        assert_eq!(paths(&watch.changes()), [wal.as_path()]);
    }
}
