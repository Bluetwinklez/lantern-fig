// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Recovery copies, so a crash, a forced quit or a power cut loses at most a few seconds of work.
//!
//! While the app runs, each document with unsaved changes is copied to `Recovery/<pid>/<uid>.figcraft`
//! in the config folder, in the background, at most every [`INTERVAL`] seconds, and the copy goes
//! after the second successful disk save since it first needed a copy, or when the document is
//! closed. A reverted edit can also make its copy unnecessary. The app holds a lock on its folder.
//! At startup, folders whose lock is free belong to runs that ended without closing. Their copies
//! open again as unsaved documents (`file.recover`). Each such copy **stays until this run has its own copy of
//! the document** (or it completes two saves or is closed): until then it can be the only copy on
//! disk, and a run that can't keep copies of its own leaves it for the next start. If any images
//! were left out during restore, the old copy always stays. An emptied
//! recovery folder goes with its last copy. Closing the app normally removes its own copies.
//!
//! A document that is one of your online files has a note beside its copy (`<uid>.online`, written
//! after the copy it describes): the server, the file's id, and who the app was in the file with
//! the last change of the server's it had; never a token. The next start joins that file again
//! as its owner (`collab.recoverFile`) and **keeps the copy until the outcome is known**: the
//! server has everything in it (the copy goes), the copy's own unconfirmed changes were put on
//! top of the server's file and sent, the copy was opened beside the file because both had
//! changed, or the file couldn't be joined and the copy was opened as any other. Whatever a copy
//! became is copied into this run's folder before the old copy is removed. Without the note, or
//! when the file is no longer recorded, the copy opens as any other.

use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

use lantern_fig_engine::branches::{needs_copy, recovery_copy, stamp};
use lantern_fig_engine::Session;
use lantern_fig_format::{EXTENSION, LEGACY_EXTENSION, RecoveryOrigin, is_native_extension};
use serde_json::json;

/// Seconds between copies of a document that keeps changing.
pub const INTERVAL: f64 = 10.0;

/// Recovery copies keep the legacy extension: the recovery folder is shared with older builds, which
/// only look for that one (the new `.lfig` marker stays out of shared stores).
pub(crate) const COPY_EXTENSION: &str = LEGACY_EXTENSION;

const LOCK: &str = "lock";

/// The app's recovery, shared by its frame loop and its services (the panic path).
pub type Shared = Arc<Mutex<Option<Recovery>>>;

pub fn lock(r: &Shared) -> MutexGuard<'_, Option<Recovery>> {
    r.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub struct Recovery {
    dir: PathBuf,
    /// Held while the app runs: a free lock means the run that wrote the folder is gone.
    _lock: File,
    /// What was copied of each document, and the write in flight.
    written: HashMap<u64, Copy>,
    /// Copies dropped while their write was in flight (by document): a helper thread waits for the
    /// write and removes the copy, so the UI thread never waits on a slow write.
    stale: Vec<(u64, JoinHandle<()>)>,
    /// When (UI clock) the next copies are due.
    next: f64,
    /// Copies from earlier runs still needed during recovery.
    waiting: Vec<Waiting>,
}

/// The state of the copy of one document: only a write that succeeded counts as a copy.
#[derive(Default)]
struct Copy {
    /// The successful disk save count when this copy was first requested.
    disk_saves_at_start: u64,
    /// The [`stamp`] whose copy was written.
    done: Option<Vec<u64>>,
    warning: WriteWarning,
    /// The write in flight: the stamp it copies, cancellation signal, and completion handle.
    flight: Option<(Vec<u64>, Arc<AtomicBool>, JoinHandle<bool>)>,
}

#[derive(Default, PartialEq, Eq)]
enum WriteWarning {
    #[default]
    Clear,
    Pending,
    Shown,
}

impl Copy {
    /// Take in the result of the write in flight once it ended; a failed one leaves its revision uncopied.
    fn reap(&mut self) {
        if self.flight.as_ref().is_some_and(|f| f.2.is_finished()) {
            self.join();
        }
    }

    /// Wait for the write in flight and take in its result.
    fn join(&mut self) {
        if let Some((stamp, _, h)) = self.flight.take() {
            self.record(stamp, h.join().unwrap_or(false));
        }
    }

    fn record(&mut self, stamp: Vec<u64>, copied: bool) {
        if copied {
            self.done = Some(stamp);
            self.warning = WriteWarning::Clear;
        } else if self.warning == WriteWarning::Clear {
            self.warning = WriteWarning::Pending;
        }
    }

    /// Whether `stamp` has neither been copied nor is being copied.
    fn pending(&self, stamp: &[u64]) -> bool {
        self.done.as_deref() != Some(stamp) && self.flight.as_ref().is_none_or(|f| f.0 != stamp)
    }
}

/// A dropped copy's removal: when dropped, waits for its write in flight, then removes the copy and
/// its note, so the write can't bring them back.
struct Cleanup {
    flight: Option<JoinHandle<bool>>,
    path: PathBuf,
    note: PathBuf,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(h) = self.flight.take() {
            let _ = h.join();
        }
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_file(&self.note);
    }
}

/// A copy from an earlier run, kept until what it became is safe.
pub struct Waiting {
    until: Until,
    copy: PathBuf,
    /// The lock of the folder it is in: no other start takes the copy meanwhile (none for a copy
    /// left directly in the root by older versions).
    _lock: Option<Arc<File>>,
}

/// What a kept copy waits for.
enum Until {
    /// One of your online files, joined again as this session: its outcome.
    Session(u64),
    /// Opened as document `uid`: this run's own copy of it (or its second save or close).
    Copied(u64),
    /// Unloaded history or a library still needs this file by path as long as the tab is open.
    Source(u64),
    /// Some images did not load, so a replacement cannot cover the original copy.
    ImagesOmitted,
}

/// What [`recover_all`] brought back.
#[derive(Default)]
pub struct Recovered {
    /// Documents opened from their copies.
    pub copies: usize,
    /// The copies kept until what they became is safe ([`Recovery::adopt`]).
    pub waiting: Vec<Waiting>,
    /// Loader warnings grouped by recovered document for startup notifications.
    pub warnings: Vec<String>,
}

impl Recovery {
    /// Take this run's folder under `root` (`None` when it can't be created or locked: no copies).
    /// A crashed run with the same process id may still hold its folder (its copies kept): then
    /// another name is taken.
    pub fn start(root: &Path) -> Option<Self> {
        let pid = std::process::id();
        (0..10).find_map(|n| {
            let dir = root.join(if n == 0 { pid.to_string() } else { format!("{pid}-{n}") });
            std::fs::create_dir_all(&dir).ok()?;
            let lock = lock_folder(&dir).ok()?;
            Some(Self { dir, _lock: lock, written: HashMap::new(), stale: Vec::new(), next: 0.0, waiting: Vec::new() })
        })
    }

    /// Keep earlier runs' copies until what they became is safe.
    pub fn adopt(&mut self, waiting: Vec<Waiting>) {
        self.waiting.extend(waiting);
    }

    /// Show one warning per document until it has a successful write again.
    pub fn take_write_warning(&mut self) -> bool {
        let mut warn = false;
        for copy in self.written.values_mut() {
            if copy.warning == WriteWarning::Pending {
                copy.warning = WriteWarning::Shown;
                warn = true;
            }
        }
        warn
    }

    pub fn writes_in_flight(&self) -> bool {
        self.written.values().any(|copy| copy.flight.is_some())
    }

    /// Copy changed documents and clean up copies once they're no longer needed. Returns how long
    /// until it needs to run again (`None`: nothing pending, an idle window can sleep).
    pub fn tick(&mut self, s: &Session, now: f64) -> Option<f64> {
        self.written.values_mut().for_each(Copy::reap);
        self.reap_stale();
        self.settle(s);
        // A join on its way settles within its timeouts: look again soon. A copy waiting for this
        // run's own is looked at again with the next copies.
        let joining = self.waiting.iter().any(|w| matches!(w.until, Until::Session(_)));
        let settling = if joining {
            Some(0.5)
        } else {
            self.waiting.iter().any(|w| matches!(w.until, Until::Copied(_))).then_some(INTERVAL)
        };
        if now < self.next {
            self.clean_up(s, false);
            return self.pending(s).then_some(self.next - now).or(settling);
        }
        self.write(s, false);
        self.next = now + INTERVAL;
        // A copy that failed is tried again at the next turn, without another edit.
        settling.or(self.pending(s).then_some(INTERVAL))
    }

    /// Whether a document with unsaved changes has a revision that is neither copied nor being copied.
    fn pending(&self, s: &Session) -> bool {
        s.docs.iter().any(|d| needs_copy(s, d) && self.written.get(&d.uid).is_none_or(|w| w.pending(&stamp(s, d))))
    }

    /// Remove earlier runs' copies once what they became is safe: copied here (the write
    /// succeeded), saved twice or closed. An online file's copy goes once its outcome is known and
    /// every document is safe, since which of them it became isn't known.
    pub fn settle(&mut self, s: &Session) {
        let joined = |w: &Waiting| matches!(w.until, Until::Session(id) if !s.live.recovering(id));
        if self.waiting.iter().any(joined) {
            self.write(s, true);
        }
        let all_safe = s.docs.iter().all(|d| !needs_copy(s, d) || self.has_copy(d.uid));
        let (done, waiting): (Vec<Waiting>, Vec<Waiting>) = std::mem::take(&mut self.waiting).into_iter().partition(|w| match w.until {
            Until::Session(_) => joined(w) && all_safe,
            Until::Copied(uid) => s.docs.iter().find(|d| d.uid == uid).is_none_or(|d| {
                (!needs_copy(s, d) && d.disk_saves() != 1) || self.has_copy(uid)
            }),
            Until::Source(uid) => !s.docs.iter().any(|d| d.uid == uid),
            Until::ImagesOmitted => false,
        });
        self.waiting = waiting;
        done.into_iter().for_each(remove_kept);
    }

    /// Whether this run successfully wrote its own copy and has no write in flight.
    fn has_copy(&self, uid: u64) -> bool {
        self.written.get(&uid).is_some_and(|w| w.done.is_some() && w.flight.is_none())
    }

    fn reap_stale(&mut self) {
        for (_, h) in self.stale.extract_if(.., |(_, h)| h.is_finished()) {
            let _ = h.join();
        }
    }

    /// Drop document `uid`'s copy: a write in flight is cancelled, and the copy is removed once it
    /// ended (on a helper thread unless `wait`), so the write can't bring it back.
    fn cancel_in_flight(stale: &mut Vec<(u64, JoinHandle<()>)>, uid: u64, mut w: Copy, path: PathBuf, note: PathBuf, wait: bool) {
        let flight = w.flight.take();
        let finished = flight.as_ref().is_none_or(|f| f.2.is_finished());
        if let Some((_, cancel, _)) = &flight {
            cancel.store(true, Ordering::Release);
        }
        let cleanup = Cleanup { flight: flight.map(|(_, _, h)| h), path, note };
        if wait || finished {
            drop(cleanup);
        // A helper that can't start drops the cleanup, which then runs here.
        } else if let Ok(h) = std::thread::Builder::new().name("recovery-cleanup".into()).spawn(move || drop(cleanup)) {
            stale.push((uid, h));
        }
    }

    fn clean_up(&mut self, s: &Session, wait: bool) {
        for (uid, w) in self.written.extract_if(|uid, w| {
            s.docs.iter().find(|d| d.uid == *uid).is_none_or(|d| !needs_copy(s, d) && d.disk_saves() != w.disk_saves_at_start + 1)
        }) {
            let path = self.dir.join(format!("{uid}.{COPY_EXTENSION}"));
            let note = path.with_extension(ONLINE);
            Self::cancel_in_flight(&mut self.stale, uid, w, path, note, wait);
        }
    }

    /// Copy every document with unsaved changes; `wait`: before returning (after a panic).
    pub fn write(&mut self, s: &Session, wait: bool) {
        self.clean_up(s, wait);
        for d in s.docs.iter().filter(|d| needs_copy(s, d)) {
            let path = self.dir.join(format!("{}.{COPY_EXTENSION}", d.uid));
            let note = path.with_extension(ONLINE);
            // A dropped copy's cleanup would remove the new copy: it ends first.
            if let Some(k) = self.stale.iter().position(|(uid, _)| *uid == d.uid) {
                if !wait && !self.stale[k].1.is_finished() {
                    continue;
                }
                let _ = self.stale.swap_remove(k).1.join();
            }
            let entry = self.written.entry(d.uid).or_insert_with(|| Copy { disk_saves_at_start: d.disk_saves(), ..Copy::default() });
            // An emergency save must copy the newest revision: let the write in flight finish first.
            if wait {
                entry.join();
            } else {
                entry.reap();
            }
            // A write still in flight (for any revision) is waited for; a failed one is tried again.
            let stamp = stamp(s, d);
            if entry.done.as_ref() == Some(&stamp) || entry.flight.is_some() {
                continue;
            }
            let (doc, versions, branches) = recovery_copy(s, d);
            let carried = d.carried().clone();
            let origin = d.path.as_ref().and_then(|path| {
                let images_missing = d.images_lost_saving_to(path).unwrap_or_default();
                let path = std::path::absolute(path).ok()?.into_os_string().into_string().ok()?;
                Some(RecoveryOrigin { path, images_missing })
            }).or_else(|| d.recovery_origin.clone());
            // Which online file it is and what of the server's this very copy has (a line each:
            // the server, the file's id, then the session, client id, last change and the secret the
            // client id resumes with), while it
            // is one. Written after the copy, never before: a note must not promise more of the
            // server's changes than its copy holds.
            let online =
                s.online_of(d.uid).map(|(server, file, at)| format!("{server}\n{file}\n{} {} {} {}", at.session, at.client_id, at.seq, at.secret));
            let cancel = Arc::new(AtomicBool::new(false));
            let cancel_bg = Arc::clone(&cancel);
            let job = move || {
                if cancel_bg.load(Ordering::Acquire) {
                    let _ = std::fs::remove_file(&path);
                    let _ = std::fs::remove_file(&note);
                    return false;
                }
                if let Err(e) = lantern_fig_format::save_file_private(&doc, &path, &versions, &branches, &carried, origin.as_ref()) {
                    log::warn!("recovery copy: {e}");
                    return false;
                }
                if cancel_bg.load(Ordering::Acquire) {
                    let _ = std::fs::remove_file(&path);
                    let _ = std::fs::remove_file(&note);
                    return false;
                }
                let note_result = match online {
                    // The note holds the secret the client resumes with: owner-only, as the copy.
                    Some(text) => lantern_fig_format::write_file_atomic_private(&note, text.as_bytes()).inspect_err(|_| {
                        let _ = std::fs::remove_file(&note);
                    }),
                    None => match std::fs::remove_file(&note) {
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                        result => result,
                    },
                };
                if cancel_bg.load(Ordering::Acquire) {
                    let _ = std::fs::remove_file(&path);
                    let _ = std::fs::remove_file(&note);
                    return false;
                }
                if let Err(e) = note_result {
                    log::warn!("recovery note: {e}");
                    return false;
                }
                true
            };
            // The stamp counts as copied only once its write succeeded.
            if wait {
                entry.record(stamp, job());
            } else {
                match std::thread::Builder::new().name("recovery".into()).spawn(job) {
                    Ok(h) => entry.flight = Some((stamp, cancel, h)),
                    Err(e) => {
                        log::warn!("recovery worker: {e}");
                        entry.record(stamp, false);
                    }
                }
            }
        }
    }

    /// Test hook: pretend a write of `uid` at `revision` is in flight in `writer`.
    #[cfg(test)]
    pub fn hold(&mut self, uid: u64, revision: u64, writer: JoinHandle<bool>) {
        self.written.insert(uid, Copy { flight: Some((vec![revision], Arc::new(AtomicBool::new(false)), writer)), ..Copy::default() });
    }

    /// Test hook: whether a write of `uid` is in flight.
    #[cfg(test)]
    pub fn copying(&self, uid: u64) -> bool {
        self.written.get(&uid).is_some_and(|w| w.flight.is_some())
    }

    /// Quitting: a normal quit ([`finish`](Self::finish)) when the unsaved-changes question was
    /// `asked` or nothing is unsaved. Otherwise (macOS's Quit menu ends the app without asking) the
    /// unsaved documents are copied and the copies stay for the next start, as after a crash.
    pub fn quit(mut self, s: &Session, asked: bool) {
        if asked || !s.docs.iter().any(|d| needs_copy(s, d)) {
            return self.finish();
        }
        // Saved or closed documents' cancelled writes end and are removed first: past the exit
        // their copies would stay and reopen at the next start, as if unsaved.
        for (_, h) in std::mem::take(&mut self.stale) {
            let _ = h.join();
        }
        self.write(s, true);
        self.settle(s);
    }

    /// A normal quit: the documents were saved or their changes discarded on purpose. (Earlier
    /// runs' copies still waiting for their outcome stay for the next start.)
    pub fn finish(self) {
        let Self { dir, _lock, written, stale, waiting, .. } = self;
        // The documents earlier runs' copies became were saved or discarded too.
        waiting.into_iter().filter(|w| matches!(w.until, Until::Copied(_) | Until::Source(_))).for_each(remove_kept);
        // Windows removes a folder only once nothing in it is open: copies being written first.
        for (_, cancel, h) in written.into_values().filter_map(|w| w.flight) {
            cancel.store(true, Ordering::Release);
            let _ = h.join();
        }
        for (_, h) in stale {
            let _ = h.join();
        }
        drop(_lock);
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Remove a kept copy and its note, and its folder with its last copy (while another is kept
/// there, its lock is held).
fn remove_kept(w: Waiting) {
    let _ = std::fs::remove_file(&w.copy);
    let _ = std::fs::remove_file(w.copy.with_extension(ONLINE));
    let last = w._lock.as_ref().is_some_and(|l| Arc::strong_count(l) == 1);
    let dir = w.copy.parent().map(Path::to_path_buf).filter(|_| last);
    drop(w);
    if let Some(dir) = dir {
        let _ = std::fs::remove_file(dir.join(LOCK));
        let _ = std::fs::remove_dir(dir);
    }
}

/// The extension of the note beside the copy of a document that is one of your online files.
const ONLINE: &str = "online";

/// How long the startup waits, once, for folder locks that may free themselves (#334).
#[cfg(unix)]
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_millis(100);

/// Lock the folder `dir` (`WouldBlock` while another process holds it).
fn lock_folder(dir: &Path) -> Result<File, std::fs::TryLockError> {
    let lock = File::options().write(true).create(true).truncate(false).open(dir.join(LOCK)).map_err(std::fs::TryLockError::Error)?;
    lock.try_lock()?;
    Ok(lock)
}

/// The copy at `file` is of one of your online files: join that file again as its owner, keeping
/// the copy to compare with what arrives. The session, or `None` when the copy isn't one (or its
/// file isn't recorded any more, or is open already): then it opens as any other copy.
fn rejoin_online(file: &Path, s: &mut Session) -> Option<u64> {
    let note = std::fs::read_to_string(file.with_extension(ONLINE)).ok()?;
    let mut lines = note.lines().map(str::trim);
    let (server, id, at) = (lines.next()?, lines.next()?, lines.next()?);
    let mut at = at.split(' ').map(|n| n.parse::<u64>().ok());
    let (session, client, seq) = (at.next()??, at.next()??, at.next()??);
    // Absent in notes written before ids had secrets.
    let secret = at.next().flatten().unwrap_or(0);
    let params =
        json!({"path": file.to_string_lossy(), "server": server, "file": id, "session": session, "client": client, "seq": seq, "secret": secret});
    s.execute("collab.recoverFile", &params).ok()?.get("session")?.as_u64()
}

/// [`recover_all`], for a start that keeps nothing waiting: how many documents came back as
/// unsaved copies.
#[cfg(test)]
pub fn recover(root: &Path, s: &mut Session) -> usize {
    recover_all(root, s).copies
}

/// Test hook: wait, up to a deadline, until no folder under `root` looks held. Another test's
/// child between its `fork` and its `exec` can hold an ended run's lock for longer than
/// `LOCK_WAIT` on a loaded machine (#3015).
#[cfg(test)]
pub fn wait_for_ended_runs(root: &Path) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let held =
        || std::fs::read_dir(root).into_iter().flatten().flatten().any(|e| matches!(lock_folder(&e.path()), Err(std::fs::TryLockError::WouldBlock)));
    while held() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Read the copies [`recover_all`] is about to open (on a worker): those of runs that ended, in
/// folders whose lock is free. It decides again which are this start's to open.
pub fn read_ahead(root: &Path, ahead: &mut lantern_fig_engine::cmd::file::ReadAhead) {
    let mut copy = |file: &Path| {
        if file.extension().and_then(std::ffi::OsStr::to_str).is_some_and(is_native_extension) {
            ahead.read_recovery(&file.to_string_lossy());
        }
    };
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let path = entry.path();
        if !path.is_dir() {
            copy(&path);
            continue;
        }
        let Ok(_lock) = lock_folder(&path) else { continue };
        std::fs::read_dir(&path).into_iter().flatten().flatten().for_each(|file| copy(&file.path()));
    }
}

/// Open the copies left by runs that ended without closing (folders under `root` whose lock is
/// free, and copies directly in `root` from older versions) as unsaved documents. Each is kept
/// until this run has its own copy of the document ([`Recovered::waiting`]); a copy of one of your
/// online files, while its file is joined again. A copy that can't be read stays where it is.
pub fn recover_all(root: &Path, s: &mut Session) -> Recovered {
    let mut out = Recovered::default();
    let Ok(entries) = std::fs::read_dir(root) else { return out };
    let mut open = |file: &Path, lock: Option<&Arc<File>>, s: &mut Session| {
        if !file.extension().and_then(std::ffi::OsStr::to_str).is_some_and(is_native_extension) {
            return;
        }
        // One of your online files comes back from its server, its copy kept until then.
        if let Some((session, lock)) = lock.and_then(|l| Some((rejoin_online(file, s)?, l))) {
            out.waiting.push(Waiting { until: Until::Session(session), copy: file.to_path_buf(), _lock: Some(lock.clone()) });
            return;
        }
        let Ok(result) = s.execute("file.recover", &json!({"path": file.to_string_lossy()})) else { return };
        out.copies += 1;
        if let Ok(doc) = s.ds() {
            let warnings: Vec<&str> = result["warnings"].as_array().into_iter().flatten().filter_map(serde_json::Value::as_str).collect();
            if !warnings.is_empty() {
                out.warnings.push(format!("{}: {}", doc.doc.name, warnings.join("\n")));
            }
            let until = if result["imagesOmitted"].as_u64().unwrap_or_default() > 0 {
                Until::ImagesOmitted
            } else if !doc.carried().is_empty() {
                Until::Source(doc.uid)
            } else {
                Until::Copied(doc.uid)
            };
            out.waiting.push(Waiting { until, copy: file.to_path_buf(), _lock: lock.cloned() });
        }
    };
    let (mut free, mut held) = (Vec::new(), Vec::new());
    for e in entries.flatten() {
        let path = e.path();
        if !path.is_dir() {
            open(&path, None, s);
            continue;
        }
        // Still running (another window of the app), or not ours to take.
        match lock_folder(&path) {
            Ok(lock) => free.push((path, lock)),
            Err(std::fs::TryLockError::WouldBlock) => held.push(path),
            Err(_) => {}
        }
    }
    // A child between its `fork` and its `exec` shares the run's open descriptors, and a `flock`
    // lasts while any of them is open, so an ended run's folder can look held for a moment. Wait
    // once, however many folders are held, and try those again (#334). Windows doesn't pass the
    // lock to child processes.
    #[cfg(unix)]
    if !held.is_empty() {
        std::thread::sleep(LOCK_WAIT);
        free.extend(held.into_iter().filter_map(|path| lock_folder(&path).ok().map(|lock| (path, lock))));
    }
    for (path, lock) in free {
        let lock = Arc::new(lock);
        let files: Vec<PathBuf> = std::fs::read_dir(&path).into_iter().flatten().flatten().map(|f| f.path()).collect();
        for f in &files {
            if f.extension().is_some_and(|e| e == "tmp") {
                // A copy cut off mid-write; the one before it is still there.
                let _ = std::fs::remove_file(f);
            } else {
                open(f, Some(&lock), s);
            }
        }
        // The notes go with their copies (one whose copy stays, stays with it).
        for f in files.iter().filter(|f| f.extension().is_some_and(|e| e == ONLINE) && !f.with_extension(EXTENSION).exists() && !f.with_extension(LEGACY_EXTENSION).exists()) {
            let _ = std::fs::remove_file(f);
        }
        // Empty now unless a copy couldn't be read, or is kept (its lock held).
        if Arc::strong_count(&lock) == 1 {
            drop(lock);
            let _ = std::fs::remove_file(path.join(LOCK));
            let _ = std::fs::remove_dir(&path);
        }
    }
    out
}
