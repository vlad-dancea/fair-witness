//! Recording every file event in the project folder as it arrives, for a study of how
//! researchers work, without the live watcher's filter, debounce or merging.

mod arrival;
mod line;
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
use jiff::Timestamp;
use notify::{RecommendedWatcher, RecursiveMode, Watcher as _, WatcherKind};

use arrival::{Arrival, Writes, event_record, map, relative};
pub use line::{Entry, EventName, FORMAT, GapReason, Line, Record, StopReason};
use storage::Volumes;
pub use storage::{Storage, StorageKind};

use crate::now;
use crate::project::{DIR_NAME, Project, RECORDING_DIR, append_private, write_gitignore};
use crate::watcher::{counts_as_marker, explain, not_started, stops_watching};

/// The command that starts the recorder again.
const RESTART: &str = "fair-witness record";
/// The limit on the recording's size, in MB, unless the user sets another.
pub const DEFAULT_MAX_SIZE_MB: u64 = 2048;
const MB: u64 = 1024 * 1024;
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
    root: PathBuf,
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
            root: project.root().to_path_buf(),
            dir: project.root().join(DIR_NAME).join(RECORDING_DIR),
        }
    }

    pub fn events(&self) -> PathBuf {
        self.dir.join(EVENTS_FILE)
    }

    /// What to say when the recording has reached its limit of `max_size` MB.
    pub fn size_limit(&self, max_size: u64) -> anyhow::Error {
        size_limit(&self.events(), max_size)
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
        // A shared lock, so that two checks at once do not take each other for a recorder.
        match file.try_lock_shared() {
            Ok(()) => Ok(false),
            Err(fs::TryLockError::WouldBlock) => Ok(true),
            Err(fs::TryLockError::Error(e)) => {
                Err(e).with_context(|| format!("could not lock {}", path.display()))
            }
        }
    }
}

/// Takes the lock on `file`, or says `false` when another process holds it.
fn try_lock(file: &File) -> io::Result<bool> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(fs::TryLockError::WouldBlock) => Ok(false),
        Err(fs::TryLockError::Error(e)) => Err(e),
    }
}

fn size_limit(events: &Path, max_size: u64) -> anyhow::Error {
    anyhow!(
        "{} has reached its limit of {max_size} MB; move it away, or start again with a larger \
         --max-size",
        events.display()
    )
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
    recording: Recording,
    version: String,
    /// In MB.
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
    /// inotify watches one folder at a time, so the recorder walks the folders itself. It lists a
    /// new folder once its watch is in place, and gives a folder it cannot watch a gap.
    PerFolder,
    /// One watch covers the whole tree.
    Recursive,
}

impl Recorder {
    /// `version` is the version of fair-witness, which the start line of each session names.
    pub fn new(recording: Recording, version: &str) -> Self {
        Self {
            recording,
            version: version.to_string(),
            max_size: DEFAULT_MAX_SIZE_MB,
            alive_every: ALIVE_EVERY,
        }
    }

    /// The limit on the size of the whole recording, in MB.
    pub fn max_size(mut self, megabytes: u64) -> Self {
        self.max_size = megabytes;
        self
    }

    // Only the recorder's tests, which run on Linux, write `alive` faster.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn alive_every(mut self, every: Duration) -> Self {
        self.alive_every = every;
        self
    }

    /// Takes the lock, writes the start line, watches every folder in the project folder and
    /// writes a line for each marker in it, then records on a thread until stopped.
    pub fn start(self) -> Result<Running> {
        let (session, stopper) = self.open()?;
        let ended = thread::Builder::new()
            .name("recorder".to_string())
            .spawn(move || session.run())
            .context("could not start the recorder")?;
        Ok(Running { stopper, ended })
    }

    /// Everything `start` does before the recording thread runs.
    fn open(self) -> Result<(Session, Stopper)> {
        let dir = &self.recording.dir;
        fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
        if let Some(fair_witness) = dir.parent() {
            write_gitignore(fair_witness)?;
        }
        let lock = self.lock()?;
        let stop_file = dir.join(STOP_FILE);
        // A request that came after the last recorder stopped is not for this one.
        remove_if_there(&stop_file)?;
        let root = &self.recording.root;
        let root = crate::canonicalize(root)
            .with_context(|| format!("could not find {}", crate::shown(root).display()))?;
        let time = now();
        let writer = Writer::open(self.recording.events(), self.max_size, time)?;

        let (sender, receiver) = mpsc::channel();
        let from_notify = sender.clone();
        let config = notify::Config::default().with_follow_symlinks(false);
        // notify calls this on its own thread, which must not call `watch` or it waits on itself.
        // Windows drops the events that come while this thread is busy, so it only stamps the
        // time.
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

        let volumes = Volumes::new(&root);
        let start = Record::Start {
            format: FORMAT,
            version: self.version,
            os: env::consts::OS.to_string(),
            backend: backend(kind).to_string(),
            storage: volumes.root().clone(),
        };
        let mut session = Session {
            root,
            backend: kind,
            coverage,
            watcher,
            writer,
            volumes,
            receiver,
            stop_file,
            alive_every: self.alive_every,
            _lock: lock,
        };
        session.watch_root()?;
        session.writer.write(time, start)?;
        session.walk(session.root.clone(), Writes::Markers)?;
        session.writer.flush()?;
        Ok((session, Stopper(sender)))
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
        while !try_lock(&lock).with_context(|| format!("could not lock {}", path.display()))? {
            if Instant::now() >= deadline {
                bail!(
                    "a recording of {} is already running; stop it with `fair-witness record stop`",
                    crate::shown(&self.recording.root).display()
                );
            }
            thread::sleep(Duration::from_millis(10));
        }
        Ok(lock)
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
    /// In MB.
    max_size: u64,
    session: Timestamp,
}

impl Writer {
    /// Opens the recording at `path` to append the lines of the session that starts at
    /// `session`, unless the recording has reached `max_size` MB.
    fn open(path: PathBuf, max_size: u64, session: Timestamp) -> Result<Self> {
        let file = append_private(&path)?;
        let mut written = file
            .metadata()
            .with_context(|| format!("could not read {}", path.display()))?
            .len();
        if written >= max_size.saturating_mul(MB) {
            return Err(size_limit(&path, max_size));
        }
        let mut file = BufWriter::new(file);
        // After a crash in the middle of a line, that line stays one bad line.
        if !ends_a_line(&path, written)? {
            file.write_all(b"\n")
                .with_context(|| format!("could not write {}", path.display()))?;
            written += 1;
        }
        Ok(Self {
            path,
            file,
            written,
            max_size,
            session,
        })
    }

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
        self.written >= self.max_size.saturating_mul(MB)
    }
}

/// What one session of recording owns, on the recorder's thread.
struct Session {
    root: PathBuf,
    /// Which of notify's watchers `watcher` is, which sets what an error means.
    backend: WatcherKind,
    coverage: Coverage,
    watcher: RecommendedWatcher,
    writer: Writer,
    volumes: Volumes,
    receiver: Receiver<Message>,
    stop_file: PathBuf,
    alive_every: Duration,
    _lock: File,
}

impl Session {
    /// Watches the project folder itself, which has to work for the recording to start.
    fn watch_root(&mut self) -> Result<()> {
        let mode = match self.coverage {
            Coverage::PerFolder => RecursiveMode::NonRecursive,
            Coverage::Recursive => RecursiveMode::Recursive,
        };
        self.watcher
            .watch(&self.root, mode)
            .map_err(|e| not_started(e, &self.root, RESTART))
    }

    fn run(mut self) -> Result<StopReason> {
        let reason = match self.record_until_stopped() {
            Ok(reason) => reason,
            Err(e) => {
                // The error may be the file's own, so the line is only a try.
                let failed = Record::Stop {
                    reason: StopReason::Failed,
                };
                let _ = self.writer.write(Timestamp::now(), failed);
                let _ = self.writer.flush();
                return Err(e);
            }
        };
        self.writer
            .write(Timestamp::now(), Record::Stop { reason })?;
        self.writer.flush()?;
        Ok(reason)
    }

    fn record_until_stopped(&mut self) -> Result<StopReason> {
        let mut next_alive = Instant::now() + self.alive_every;
        let mut next_stop_check = Instant::now() + STOP_CHECK_EVERY;
        loop {
            if self.writer.full() {
                return Ok(StopReason::SizeLimit);
            }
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
                    self.record_queued()?;
                    return Ok(StopReason::Stopped);
                }
                next_stop_check = now + STOP_CHECK_EVERY;
            }
            if now >= next_alive {
                if !self.root.is_dir() {
                    self.record_queued()?;
                    return Ok(StopReason::FolderGone);
                }
                self.writer.write(Timestamp::now(), Record::Alive)?;
                self.writer.flush()?;
                next_alive = now + self.alive_every;
            }
        }
    }

    /// Records the arrivals still queued from before now, which happened before the stop. A
    /// burst that goes on cannot hold the stop up, since what arrives later is left out.
    fn record_queued(&mut self) -> Result<()> {
        let stop = Timestamp::now();
        while let Ok(Message::Arrival(arrival)) = self.receiver.try_recv() {
            if arrival.time > stop || self.writer.full() {
                break;
            }
            self.record(arrival)?;
        }
        Ok(())
    }

    fn record(&mut self, arrival: Arrival) -> Result<()> {
        let arrival = match arrival.result {
            Err(error) if stops_watching(self.backend, &self.root, &error) => {
                let (_, cause) = explain(error, RESTART);
                bail!(
                    "the system stopped reporting file events in {}: {cause}; start the \
                     recording again with `fair-witness record`",
                    crate::shown(&self.root).display()
                );
            }
            result => Arrival { result, ..arrival },
        };
        let time = arrival.time;
        for (record, walk) in map(&self.root, arrival, &mut self.volumes) {
            self.writer.write(time, record)?;
            if self.writer.full() {
                return Ok(());
            }
            if let (Coverage::PerFolder, Some(walk)) = (self.coverage, walk) {
                self.walk(walk.folder, walk.writes)?;
            }
        }
        Ok(())
    }

    /// Lists `folder` and every folder in it. With `Coverage::PerFolder`, it watches each folder before listing it, so that what is made in it
    /// from then on comes as an event. Stops once the recording is full.
    fn walk(&mut self, folder: PathBuf, writes: Writes) -> Result<()> {
        let mut folders = vec![folder];
        while let Some(folder) = folders.pop() {
            if self.writer.full() {
                return Ok(());
            }
            let Some(relative_folder) = relative(&self.root, &folder) else {
                continue;
            };
            // A folder that cannot be watched is still listed, so that each folder in it gets a
            // gap of its own, or its watch when only this folder is refused. The project folder's
            // own watch is in place before any walk, since the recording cannot start without it,
            // and with `Coverage::Recursive` that watch covers every folder.
            let watched = if folder == self.root || self.coverage == Coverage::Recursive {
                Ok(())
            } else {
                self.watcher.watch(&folder, RecursiveMode::NonRecursive)
            };
            let refused = watched.is_err();
            // A folder removed or replaced since its event has no events left to miss, so it gets
            // no gap, also when notify's error for it names no folder.
            if let Err(e) = watched
                && folder.is_dir()
            {
                self.writer
                    .write(Timestamp::now(), arrival::gap(&self.root, e))?;
            }
            let entries = match fs::read_dir(&folder) {
                Ok(entries) => entries,
                // The gap for the watch already covers the folder.
                Err(_) if refused || !folder.is_dir() => continue,
                Err(e) => {
                    let gap = Record::Gap {
                        reason: GapReason::Unwatched,
                        path: Some(relative_folder),
                        message: format!(
                            "could not list the folder, so events in it may go unseen: {e}"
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
                let record = match writes {
                    Writes::Found => {
                        event_record(&self.root, EventName::Found, &path, &mut self.volumes, None)
                    }
                    Writes::Markers if counts_as_marker(&path) => {
                        relative(&self.root, &path).map(|path| Record::Marker { path })
                    }
                    Writes::Markers | Writes::Nothing => None,
                };
                if let Some(record) = record {
                    if self.writer.full() {
                        return Ok(());
                    }
                    self.writer.write(Timestamp::now(), record)?;
                }
            }
        }
        Ok(())
    }
}
