//! Recording every file event in the project folder as it arrives, for a study of how
//! researchers work, without the live watcher's filter, debounce or merging.

mod arrival;
mod record;
mod storage;
#[cfg(test)]
mod tests;

use std::env;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use jiff::{Timestamp, Unit};
use notify::{RecommendedWatcher, RecursiveMode, Watcher as _, WatcherKind};

use arrival::{Arrival, RESTART, map, relative, stat};
pub use record::{Entry, EventName, FORMAT, GapReason, Line, Record, StopReason};
use storage::Volumes;
pub use storage::{Storage, StorageKind};

use crate::project::{DIR_NAME, Project, RECORDING_DIR, append_private, write_gitignore};
use crate::watcher::explain;

/// The limit on the recording's size, in MB, unless the user sets another.
pub const DEFAULT_MAX_SIZE_MB: u64 = 2048;
const EVENTS_FILE: &str = "events.jsonl";
/// Held by the recorder while it runs. The system lets go of it when the process ends, also
/// when it crashes.
const LOCK_FILE: &str = "lock";
/// How long a start tries for the lock, which `record status` also holds for a moment.
const LOCK_PATIENCE: Duration = Duration::from_millis(100);
/// Created by `record stop`, which works the same on every system, unlike signals.
const STOP_FILE: &str = "stop";
/// A longer gap between `alive` lines means the computer slept or the recorder was not running.
const ALIVE_EVERY: Duration = Duration::from_secs(60);
const STOP_CHECK_EVERY: Duration = Duration::from_secs(1);
/// How much of the end of the recording `status` reads to find the last line.
const TAIL: u64 = 64 * 1024;

/// The recording of a project folder, in `.fair-witness/recording/`.
#[derive(Debug, Clone)]
pub struct Recording {
    dir: PathBuf,
}

/// Whether a recorder runs, and how far the recording got.
#[derive(Debug)]
pub struct Status {
    pub running: bool,
    /// The size of the recording in bytes, if there is one.
    pub size: Option<u64>,
    /// The last line that reads as one.
    pub last: Option<Line>,
}

impl Recording {
    pub fn of(project: &Project) -> Self {
        Self {
            dir: project.root().join(DIR_NAME).join(RECORDING_DIR),
        }
    }

    pub fn events(&self) -> PathBuf {
        self.dir.join(EVENTS_FILE)
    }

    pub fn status(&self) -> Result<Status> {
        let running = self.running()?;
        let path = self.events();
        let mut file = match File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(Status {
                    running,
                    size: None,
                    last: None,
                });
            }
            Err(e) => return Err(e).with_context(|| format!("could not read {}", path.display())),
        };
        let size = file
            .metadata()
            .with_context(|| format!("could not read {}", path.display()))?
            .len();
        let last = last_line(&mut file, size)
            .with_context(|| format!("could not read {}", path.display()))?;
        Ok(Status {
            running,
            size: Some(size),
            last,
        })
    }

    /// Asks the recorder to stop, which it does within a second. `false` when none runs.
    pub fn request_stop(&self) -> Result<bool> {
        if !self.running()? {
            return Ok(false);
        }
        let path = self.dir.join(STOP_FILE);
        File::create(&path).with_context(|| format!("could not create {}", path.display()))?;
        Ok(true)
    }

    fn running(&self) -> Result<bool> {
        let path = self.dir.join(LOCK_FILE);
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e).with_context(|| format!("could not read {}", path.display())),
        };
        match file.try_lock() {
            Ok(()) => Ok(false),
            Err(fs::TryLockError::WouldBlock) => Ok(true),
            Err(fs::TryLockError::Error(e)) => {
                Err(e).with_context(|| format!("could not lock {}", path.display()))
            }
        }
    }
}

fn last_line(file: &mut File, size: u64) -> io::Result<Option<Line>> {
    file.seek(SeekFrom::Start(size.saturating_sub(TAIL)))?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail)?;
    Ok(tail
        .split(|&byte| byte == b'\n')
        .rev()
        .find_map(|line| serde_json::from_slice(line).ok()))
}

/// Records every file event in a project folder into its `Recording`.
pub struct Recorder {
    root: PathBuf,
    recording: Recording,
    version: String,
    max_size: u64,
    alive_every: Duration,
}

/// A recorder that runs on a thread of its own.
pub struct Running {
    pub stopper: Stopper,
    /// Why the recording ended, once it has.
    pub ended: JoinHandle<Result<StopReason>>,
}

/// Stops a running recorder.
pub struct Stopper(Sender<Message>);

impl Stopper {
    pub fn stop(&self) {
        let _ = self.0.send(Message::Stop);
    }
}

enum Message {
    Arrival(Arrival),
    Stop,
}

/// How the recorder watches every folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Coverage {
    /// inotify watches one folder at a time, and a folder that cannot be watched would stop
    /// notify's recursive walk, so the recorder walks the folders itself.
    PerFolder,
    /// One watch covers the whole tree.
    Recursive,
}

impl Recorder {
    /// `version` is the version of fair-witness, which the start line of each session names.
    pub fn new(root: PathBuf, recording: Recording, version: &str) -> Self {
        Self {
            root,
            recording,
            version: version.to_string(),
            max_size: DEFAULT_MAX_SIZE_MB * 1024 * 1024,
            alive_every: ALIVE_EVERY,
        }
    }

    /// The limit on the size of the whole recording, in bytes.
    pub fn max_size(mut self, bytes: u64) -> Self {
        self.max_size = bytes;
        self
    }

    #[cfg(test)]
    pub(crate) fn alive_every(mut self, every: Duration) -> Self {
        self.alive_every = every;
        self
    }

    /// Takes the lock, writes the start line and watches the project folder, then records on a
    /// thread until stopped.
    pub fn start(self) -> Result<Running> {
        let dir = &self.recording.dir;
        fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
        if let Some(fair_witness) = dir.parent() {
            write_gitignore(fair_witness)?;
        }
        let lock = self.lock()?;
        let stop_file = dir.join(STOP_FILE);
        // A request that came after the last recorder stopped is not for this one.
        remove_if_there(&stop_file)?;
        let root = self
            .root
            .canonicalize()
            .with_context(|| format!("could not find {}", self.root.display()))?;

        let path = self.recording.events();
        let file = append_private(&path)?;
        let mut written = file
            .metadata()
            .with_context(|| format!("could not read {}", path.display()))?
            .len();
        if written >= self.max_size {
            bail!(
                "{} is {} MB, which is its limit of {} MB; move it away, or start again with a \
                 larger --max-size",
                path.display(),
                written / (1024 * 1024),
                self.max_size / (1024 * 1024),
            );
        }
        let mut file = BufWriter::new(file);
        // After a crash in the middle of a line, that line stays one bad line.
        if !ends_a_line(&path, written)? {
            file.write_all(b"\n")
                .with_context(|| format!("could not write {}", path.display()))?;
            written += 1;
        }

        let (sender, receiver) = mpsc::channel();
        let from_notify = sender.clone();
        let config = notify::Config::default().with_follow_symlinks(false);
        // notify calls this on its own thread, which must not call `watch` or it waits on itself.
        let watcher = RecommendedWatcher::new(
            move |result| {
                let _ = from_notify.send(Message::Arrival(Arrival::now(result)));
            },
            config,
        )
        .map_err(|e| anyhow!("could not start watching: {}", explain(e, RESTART).1))?;
        let kind = RecommendedWatcher::kind();
        let coverage = match kind {
            WatcherKind::Inotify => Coverage::PerFolder,
            _ => Coverage::Recursive,
        };

        let session = Timestamp::now();
        let session = session.round(Unit::Millisecond).unwrap_or(session);
        let volumes = Volumes::new(&root);
        let start = Record::Start {
            format: FORMAT,
            version: self.version,
            os: env::consts::OS.to_string(),
            backend: backend(kind).to_string(),
            storage: volumes.root().clone(),
        };
        let mut thread = Thread {
            root,
            coverage,
            watcher,
            writer: Writer {
                path,
                file,
                written,
                max_size: self.max_size,
                session,
            },
            volumes,
            receiver,
            stop_file,
            alive_every: self.alive_every,
            _lock: lock,
        };
        thread.watch_root()?;
        thread.writer.write(session, start)?;
        thread.writer.flush()?;
        let ended = thread::Builder::new()
            .name("recorder".to_string())
            .spawn(move || thread.run())
            .context("could not start the recorder")?;
        Ok(Running {
            stopper: Stopper(sender),
            ended,
        })
    }

    fn lock(&self) -> Result<File> {
        let path = self.recording.dir.join(LOCK_FILE);
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .with_context(|| format!("could not open {}", path.display()))?;
        let deadline = Instant::now() + LOCK_PATIENCE;
        loop {
            match lock.try_lock() {
                Ok(()) => return Ok(lock),
                Err(fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(fs::TryLockError::WouldBlock) => bail!(
                    "a recording of {} is already running; stop it with `fair-witness record stop`",
                    self.root.display()
                ),
                Err(fs::TryLockError::Error(e)) => {
                    return Err(e).with_context(|| format!("could not lock {}", path.display()));
                }
            }
        }
    }
}

fn backend(kind: WatcherKind) -> &'static str {
    match kind {
        WatcherKind::Inotify => "inotify",
        WatcherKind::Fsevent => "fsevents",
        WatcherKind::Kqueue => "kqueue",
        WatcherKind::PollWatcher => "poll",
        WatcherKind::ReadDirectoryChangesWatcher => "read_directory_changes",
        _ => "other",
    }
}

fn remove_if_there(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("could not remove {}", path.display()))
        }
        _ => Ok(()),
    }
}

/// Whether the file at `path`, `size` bytes long, is empty or ends in a line break.
fn ends_a_line(path: &Path, size: u64) -> Result<bool> {
    if size == 0 {
        return Ok(true);
    }
    let mut last = [0];
    File::open(path)
        .and_then(|mut file| {
            file.seek(SeekFrom::Start(size - 1))?;
            file.read_exact(&mut last)
        })
        .with_context(|| format!("could not read {}", path.display()))?;
    Ok(last == *b"\n")
}

/// Writes the lines of one session.
struct Writer {
    path: PathBuf,
    file: BufWriter<File>,
    /// The size of the whole recording, with what is still buffered.
    written: u64,
    max_size: u64,
    session: Timestamp,
}

impl Writer {
    fn write(&mut self, time: Timestamp, record: Record) -> Result<()> {
        let line = Line {
            time,
            session: self.session,
            record,
        };
        let mut bytes = serde_json::to_vec(&line)?;
        bytes.push(b'\n');
        self.file
            .write_all(&bytes)
            .with_context(|| format!("could not write {}", self.path.display()))?;
        self.written += bytes.len() as u64;
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        self.file
            .flush()
            .with_context(|| format!("could not write {}", self.path.display()))
    }

    fn full(&self) -> bool {
        self.written >= self.max_size
    }
}

/// What the recorder's thread owns.
struct Thread {
    root: PathBuf,
    coverage: Coverage,
    watcher: RecommendedWatcher,
    writer: Writer,
    volumes: Volumes,
    receiver: Receiver<Message>,
    stop_file: PathBuf,
    alive_every: Duration,
    _lock: File,
}

impl Thread {
    /// Watches the project folder itself, which has to work for the recording to start.
    fn watch_root(&mut self) -> Result<()> {
        let mode = match self.coverage {
            Coverage::PerFolder => RecursiveMode::NonRecursive,
            Coverage::Recursive => RecursiveMode::Recursive,
        };
        self.watcher.watch(&self.root, mode).map_err(|e| {
            let (folder, cause) = explain(e, RESTART);
            anyhow!(
                "could not watch {}: {cause}",
                folder.as_deref().unwrap_or(&self.root).display()
            )
        })
    }

    fn run(mut self) -> Result<StopReason> {
        let reason = self.record_until_stopped()?;
        self.writer
            .write(Timestamp::now(), Record::Stop { reason })?;
        self.writer.flush()?;
        Ok(reason)
    }

    fn record_until_stopped(&mut self) -> Result<StopReason> {
        if self.coverage == Coverage::PerFolder {
            self.walk(self.root.clone(), false)?;
        }
        let mut next_alive = Instant::now() + self.alive_every;
        let mut next_stop_check = Instant::now() + STOP_CHECK_EVERY;
        loop {
            let wait = next_alive
                .min(next_stop_check)
                .saturating_duration_since(Instant::now());
            let mut message = match self.receiver.recv_timeout(wait) {
                Ok(message) => Some(message),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return Ok(StopReason::Failed),
            };
            while let Some(arrived) = message {
                match arrived {
                    Message::Stop => return Ok(StopReason::Stopped),
                    Message::Arrival(arrival) => self.record(arrival)?,
                }
                if self.writer.full() {
                    return Ok(StopReason::SizeLimit);
                }
                // A burst such as an `npm install` can go on for minutes, and the `alive` lines
                // and a stop request must not wait for its end.
                if Instant::now() >= next_alive.min(next_stop_check) {
                    break;
                }
                message = self.receiver.try_recv().ok();
            }
            self.writer.flush()?;
            let now = Instant::now();
            if now >= next_stop_check {
                if self.stop_file.exists() {
                    remove_if_there(&self.stop_file)?;
                    return Ok(StopReason::Stopped);
                }
                next_stop_check = now + STOP_CHECK_EVERY;
            }
            if now >= next_alive {
                if !self.root.is_dir() {
                    return Ok(StopReason::FolderGone);
                }
                self.writer.write(Timestamp::now(), Record::Alive)?;
                self.writer.flush()?;
                next_alive = now + self.alive_every;
            }
        }
    }

    fn record(&mut self, arrival: Arrival) -> Result<()> {
        let time = arrival.time;
        for (record, walk) in map(&self.root, arrival, &mut self.volumes) {
            self.writer.write(time, record)?;
            if let (Coverage::PerFolder, Some(walk)) = (self.coverage, walk) {
                self.walk(walk.folder, walk.found)?;
            }
        }
        Ok(())
    }

    /// Watches `folder` and every folder in it, each before listing it, so that what is made
    /// in it from then on comes as an event. With `found`, records each path already there.
    fn walk(&mut self, folder: PathBuf, found: bool) -> Result<()> {
        let mut folders = vec![folder];
        while let Some(folder) = folders.pop() {
            let Some(relative_folder) = relative(&self.root, &folder) else {
                continue;
            };
            // A folder that cannot be watched is still listed, so that each folder in it gets a
            // gap of its own, or its watch when only this folder is refused.
            let watched = self.watcher.watch(&folder, RecursiveMode::NonRecursive);
            let refused = watched.is_err();
            if let Err(e) = watched {
                self.writer
                    .write(Timestamp::now(), arrival::gap(&self.root, e))?;
            }
            let entries = match fs::read_dir(&folder) {
                Ok(entries) => entries,
                // The gap for the watch already covers the folder.
                Err(_) if refused => continue,
                Err(e) => {
                    let gap = Record::Gap {
                        reason: GapReason::Unwatched,
                        path: Some(relative_folder),
                        message: format!(
                            "could not list the folder, so its folders go unwatched: {e}"
                        ),
                    };
                    self.writer.write(Timestamp::now(), gap)?;
                    continue;
                }
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    folders.push(path.clone());
                }
                if !found {
                    continue;
                }
                let Some(relative_path) = relative(&self.root, &path) else {
                    continue;
                };
                let stat = stat(&path);
                let record = Record::Event {
                    event: EventName::Found,
                    path: relative_path,
                    entry: stat.entry,
                    size: stat.size,
                    storage: self.volumes.kind(&path, stat.device),
                    tracker: None,
                };
                self.writer.write(Timestamp::now(), record)?;
            }
        }
        Ok(())
    }
}
