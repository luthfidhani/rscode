//! The disk file watcher: FSEvents through `notify` the way upstream's parcel watcher delivers it, events batched
//! for 75 ms (`FILE_CHANGES_HANDLER_DELAY`), coalesced by watcher.ts `EventCoalescer`, matched against each
//! watch's excludes, and reported with the path the watch was asked for (not its realpath, as `normalizePath`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use notify::event::{EventKind, ModifyKind};

use crate::glob::{self, Glob};
use notify::RecursiveMode;

/// `FileChangeType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeType {
    Updated = 0,
    Added = 1,
    Deleted = 2,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub path: PathBuf,
    pub kind: ChangeType,
}

/// `EventCoalescer.processEvent` and `coalesce`: one event per path (keyed ignoring case, as on macOS), CREATE then
/// DELETE dropped, DELETE then CREATE turned into CHANGE, and no DELETE below a deleted folder.
pub fn coalesce(events: impl IntoIterator<Item = Change>) -> Vec<Change> {
    let mut coalesced: Vec<Option<Change>> = Vec::new();
    let mut by_key: HashMap<String, usize> = HashMap::new();
    for event in events {
        let key = event.path.to_string_lossy().to_lowercase();
        let Some(&index) = by_key.get(&key) else {
            by_key.insert(key, coalesced.len());
            coalesced.push(Some(event));
            continue;
        };
        let existing = coalesced[index].as_mut().expect("a mapped event is kept");
        let renamed_case = existing.path != event.path && event.kind != ChangeType::Updated;
        match (existing.kind, event.kind) {
            _ if renamed_case => {
                by_key.insert(key, coalesced.len());
                coalesced.push(Some(event));
            }
            (ChangeType::Added, ChangeType::Deleted) => {
                coalesced[index] = None;
                by_key.remove(&key);
            }
            (ChangeType::Deleted, ChangeType::Added) => existing.kind = ChangeType::Updated,
            (ChangeType::Added, ChangeType::Updated) => {}
            (_, kind) => existing.kind = kind,
        }
    }
    let events: Vec<Change> = coalesced.into_iter().flatten().collect();
    let mut deleted: Vec<&Change> = events.iter().filter(|event| event.kind == ChangeType::Deleted).collect();
    deleted.sort_by_key(|event| event.path.as_os_str().len());
    let mut deleted_roots: Vec<&Path> = Vec::new();
    for event in deleted {
        if !deleted_roots.iter().any(|root| event.path.starts_with(root)) {
            deleted_roots.push(&event.path);
        }
    }
    let kept_deletes: HashSet<&Path> = deleted_roots.into_iter().collect();
    let mut result: Vec<Change> = events.iter().filter(|event| event.kind == ChangeType::Deleted && kept_deletes.contains(event.path.as_path())).cloned().collect();
    result.extend(events.iter().filter(|event| event.kind != ChangeType::Deleted).cloned());
    result
}

struct Watch {
    root: PathBuf,
    real_root: PathBuf,
    recursive: bool,
    excludes: Vec<Glob>,
    /// Whether the FSEvents stream has the path; a path below a recursive watch's gets its events from that one.
    registered: bool,
    /// The watch failed (baseWatcher.ts `onDidWatchFail`, `suspendWatchRequest`): `poll_suspended` watches it again
    /// once its path is created.
    suspended: bool,
    /// Whether the poller last found the path missing: a suspended watch resumes when it goes from missing to found,
    /// as baseWatcher.ts `doMonitorWithNodeJS`, so a path that exists and cannot be watched waits to be created again.
    missing: bool,
}

impl Watch {
    /// Takes the state `start` left the watch in.
    fn set(&mut self, started: Started) {
        self.registered = started == Started::Registered;
        self.suspended = started.is_suspended();
        self.missing = started == Started::Suspended { missing: true };
    }

    /// The event path below `root`, or `None` when the watch does not cover it.
    fn relative(&self, path: &Path) -> Option<PathBuf> {
        let relative = path.strip_prefix(&self.real_root).or_else(|_| path.strip_prefix(&self.root)).ok()?;
        if !self.recursive && relative.components().count() > 1 {
            return None;
        }
        Some(relative.to_path_buf())
    }

    /// The event path as seen below `root`, or `None` when the watch does not cover it.
    fn covers(&self, path: &Path) -> Option<PathBuf> {
        let relative = self.relative(path)?;
        let relative_path = relative.to_string_lossy();
        if !relative_path.is_empty() && self.excludes.iter().any(|exclude| exclude.is_match(&relative_path)) {
            return None;
        }
        // nodejsWatcherLib.ts `requestResource`: the watched path itself as requested; `join("")` appends a separator.
        Some(if relative_path.is_empty() { self.root.clone() } else { self.root.join(relative) })
    }

    /// As `covers`, for a folder: an exclude of what is inside it keeps it out too (`**/build/**` and `build/`), as
    /// parcel's ignore prunes the folder itself.
    fn covers_folder(&self, path: &Path) -> Option<PathBuf> {
        let relative = self.relative(path)?;
        if is_excluded_folder(&self.excludes, &relative.to_string_lossy()) {
            return None;
        }
        Some(if relative.as_os_str().is_empty() { self.root.clone() } else { self.root.join(relative) })
    }
}

/// Whether `excludes` keep a folder out: the pattern matches its path or what is inside it (`**/build/**` matches
/// `build/`), as parcel's ignore prunes a folder it matches.
fn is_excluded_folder(excludes: &[Glob], relative: &str) -> bool {
    !relative.is_empty() && excludes.iter().any(|exclude| exclude.is_match(relative) || exclude.is_match(&format!("{relative}/")))
}

/// Whether a watch walks the tree itself, one folder at a time: Linux keeps one inotify watch per folder, so notify's
/// recursive walk would spend one on every folder the excludes match (issue 301). Elsewhere a recursive watch is one
/// stream per root (FSEvents, ReadDirectoryChangesW), and an excluded folder costs nothing.
fn one_folder_at_a_time(recursive: bool, excludes: &[Glob]) -> bool {
    recursive && !excludes.is_empty() && cfg!(target_os = "linux")
}

/// notify's watcher; `notify::NullWatcher` while a restart has released the failed one and not made the next.
type Backend = Box<dyn notify::Watcher + Send>;

type Callback = Mutex<Option<Box<dyn Fn(Vec<Change>) + Send>>>;
type OnChanges = Arc<Callback>;

/// `fs.watchFile`'s default interval, which baseWatcher.ts `suspendedWatchRequestPollingInterval` uses.
const SUSPENDED_POLL: Duration = if cfg!(test) { Duration::from_millis(50) } else { Duration::from_millis(5007) };

/// The error of a watch, for the crates that report it without depending on notify.
pub use notify::{Error as WatchError, ErrorKind as WatchErrorKind};

/// fileService.ts `onDidWatchError`: what a watcher of the window reports its errors to. Called on any thread under
/// the watcher's locks: it must not block or call back into the watcher.
pub type OnError = Arc<dyn Fn(&WatchError) + Send + Sync>;

/// fileService.ts `onDidFilesChange` of a window: the changes its workspace watcher (workspaceWatcher.ts) reports, for
/// every part of the window that hears them. Upstream the extension host takes them from there
/// (mainThreadFileSystemEventService.ts forwards `onDidFilesChange` as `$onFileEvent`) instead of watching the
/// workspace again; a second recursive watch of each folder doubled inotify's watches and events.
#[derive(Clone, Default)]
pub struct FileChanges(Arc<Mutex<Subscribers>>);

type Subscriber = Arc<dyn Fn(&[Change]) + Send + Sync>;

#[derive(Default)]
struct Subscribers {
    next: u64,
    listeners: Vec<(u64, Subscriber)>,
    workspace: Weak<Mutex<HashMap<u64, Watch>>>,
}

impl FileChanges {
    /// Associate the window's live recursive watches with the batches it publishes. Neither side owns the other.
    pub fn set_workspace_watcher(&self, watcher: &Watcher) {
        self.0.lock().unwrap().workspace = Arc::downgrade(&watcher.watches);
        if let Some(target) = watcher.restart_target.get() {
            let _ = target.workspace_changes.set(Arc::downgrade(&self.0));
        }
    }

    /// `listener` hears every later `publish` until the subscription drops. An empty batch signals that coverage
    /// may have gone away (parcelWatcher.ts `onDidStop`). It runs on the publisher's thread, the
    /// watcher's: it must not block or call back into the watcher.
    pub fn subscribe(&self, listener: impl Fn(&[Change]) + Send + Sync + 'static) -> FileChangesSubscription {
        let mut subscribers = self.0.lock().unwrap();
        subscribers.next += 1;
        let id = subscribers.next;
        subscribers.listeners.push((id, Arc::new(listener)));
        FileChangesSubscription { changes: Arc::downgrade(&self.0), id }
    }

    pub fn publish(&self, changes: &[Change]) {
        // Called outside the lock: a listener may subscribe or drop a subscription.
        let listeners: Vec<Subscriber> = self.0.lock().unwrap().listeners.iter().map(|(_, listener)| listener.clone()).collect();
        for listener in listeners {
            listener(changes);
        }
    }
}

/// Ends its `FileChanges::subscribe` when dropped.
pub struct FileChangesSubscription {
    changes: Weak<Mutex<Subscribers>>,
    id: u64,
}

impl FileChangesSubscription {
    /// parcelWatcher.ts `subscribe`: only reuse a live registration that delivers this exact path. In particular,
    /// the workspace folder list alone cannot say whether a watch failed, filtered the file or followed a link.
    pub fn covers_file(&self, path: &Path) -> bool {
        let Some(changes) = self.changes.upgrade() else { return false };
        let Some(watches) = changes.lock().unwrap().workspace.upgrade() else { return false };
        let Ok(real) = std::fs::canonicalize(path) else { return false };
        if !real.is_file() {
            return false;
        }
        watches.lock().unwrap().values().any(|watch| watch.registered && watch.recursive && watch.covers(&real).as_deref() == Some(path))
    }
}

impl Drop for FileChangesSubscription {
    fn drop(&mut self) {
        if let Some(changes) = self.changes.upgrade() {
            changes.lock().unwrap().listeners.retain(|(id, _)| *id != self.id);
        }
    }
}

/// Watches folders and files by id; every batch of changes any watch covers goes to the callback, on the watcher's thread.
pub struct Watcher {
    fs_events: Arc<Mutex<Backend>>,
    watches: Arc<Mutex<HashMap<u64, Watch>>>,
    on_changes: OnChanges,
    errors: Arc<Errors>,
    /// The roots of the recursive watches, by id, apart from `watches`: the event handler reads them while `unwatch`
    /// holds `watches` and waits for notify's thread.
    recursive_roots: Arc<RecursiveRoots>,
    /// What notify's handler restarts after an unexpected error (`Handler::watcher`), set once the watcher exists.
    restart_target: Arc<OnceLock<Polled>>,
}

/// A recursive watch's requested root and its realpath: notify names paths below the one it was given, as
/// `Watch::covers` matches both.
type RecursiveRoots = Mutex<HashMap<u64, (PathBuf, PathBuf)>>;

type Errors = Mutex<ErrorReport>;

#[derive(Default)]
struct ErrorReport {
    on_error: Option<OnError>,
    /// parcelWatcher.ts `enospcErrorLogged`.
    limit_reported: bool,
    /// An error without a path, the whole backend's: notify's inotify loop reports a failing read on every turn.
    backend_error_reported: bool,
}

/// The callback and the error handler are dropped here, not on the watcher's thread: a channel sender in them, dropped
/// there, would drop or wake the GPUI foreground task that receives from it off the main thread.
impl Drop for Watcher {
    fn drop(&mut self) {
        self.on_changes.lock().unwrap().take();
        self.errors.lock().unwrap().on_error.take();
        if let Some(target) = self.restart_target.get() {
            target.coverage_changed(true);
        }
    }
}

impl Watcher {
    pub fn new(on_changes: impl Fn(Vec<Change>) + Send + 'static) -> notify::Result<Watcher> {
        let (sender, receiver) = channel::<Change>();
        let watches: Arc<Mutex<HashMap<u64, Watch>>> = Arc::default();
        let errors: Arc<Errors> = Arc::default();
        let recursive_roots: Arc<RecursiveRoots> = Arc::default();
        let restart_target: Arc<OnceLock<Polled>> = Arc::default();
        let handler = Handler { sender, errors: errors.clone(), recursive_roots: recursive_roots.clone(), restarts: Arc::default(), backend: 0, restart_target: restart_target.clone() };
        let fs_events = Arc::new(Mutex::new(notify_backend(handler)?));
        let batch_watches = watches.clone();
        let on_changes: OnChanges = Arc::new(Mutex::new(Some(Box::new(on_changes))));
        let batch_on_changes = on_changes.clone();
        let watcher = Watcher { fs_events, watches, on_changes, errors, recursive_roots, restart_target };
        let polled = watcher.polled();
        let _ = watcher.restart_target.set(polled.clone());
        std::thread::Builder::new().name("file-watcher".into()).spawn(move || deliver_batches(&receiver, &batch_watches, &batch_on_changes, &polled))?;
        Ok(watcher)
    }

    /// fileService.ts `onDidWatchError`: the errors `watch` returns, those met when `unwatch` or the poller registers a
    /// watch again, and those notify meets later; `report` passes a repeated one once.
    pub fn on_error(&self, on_error: OnError) {
        self.errors.lock().unwrap().on_error = Some(on_error);
    }

    pub fn error_handler(&self) -> Option<OnError> {
        self.errors.lock().unwrap().on_error.clone()
    }

    /// `excludes` are glob patterns relative to `path` (`files.watcherExclude`, `IWatchOptions.excludes`). A watch that
    /// fails is kept, suspended, and its error goes to `on_error` (fileService.ts `watch` does not fail either).
    pub fn watch(&mut self, id: u64, path: &Path, recursive: bool, excludes: &[String]) -> notify::Result<()> {
        // parseWatcherPatterns: relative to the watched path, ignoring case as macOS does.
        let excludes: Vec<Glob> = excludes.iter().map(|pattern| glob::parse(pattern, glob::Options { ignore_case: true, ..glob::Options::default() })).collect();
        let real_root = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        // nodejsWatcherLib.ts `doWatchWithExistingWatcher`: notify restarts its one FSEvents stream, resolving every
        // path again, on each watch, so a language server watching thousands of files kept a core busy (issue 116).
        let mut watches = self.watches.lock().unwrap();
        // Every recursive watch, before notify watches: a covered or suspended one may be registered later.
        if recursive {
            self.recursive_roots.lock().unwrap().insert(id, (path.to_path_buf(), real_root.clone()));
        }
        let started = start(&mut self.fs_events.lock().unwrap(), &watches, path, &real_root, recursive, &excludes, &self.errors);
        let mut watch = Watch { root: path.to_path_buf(), real_root, recursive, excludes, registered: false, suspended: false, missing: false };
        watch.set(started);
        watches.insert(id, watch);
        // POLLER is locked before a watcher's watches, never after.
        drop(watches);
        if started.is_suspended() {
            poll_suspended(self.polled())?;
        }
        Ok(())
    }

    /// The requested paths of the watches, in no order.
    pub fn roots(&self) -> Vec<PathBuf> {
        self.watches.lock().unwrap().values().map(|watch| watch.root.clone()).collect()
    }

    pub fn unwatch(&mut self, id: u64) {
        let mut watches = self.watches.lock().unwrap();
        // Under `watches`: `resume_appeared` inserts the root again while it holds them.
        self.recursive_roots.lock().unwrap().remove(&id);
        let Some(watch) = watches.remove(&id) else { return };
        if !watch.registered || watches.values().any(|other| other.registered && other.root == watch.root) {
            return;
        }
        let mut fs_events = self.fs_events.lock().unwrap();
        unwatch_folders(&mut fs_events, &watches, &watch.root, &watch.excludes, watch.recursive);
        // The watches below this one's path get their own place in the stream.
        let mut uncovered: Vec<u64> = watches.iter().filter(|(_, other)| !other.registered && !other.suspended).map(|(id, _)| *id).collect();
        uncovered.sort_by_key(|id| watches[id].real_root.as_os_str().len());
        let mut suspended = false;
        for id in uncovered {
            let other = &watches[&id];
            let started = start(&mut fs_events, &watches, &other.root.clone(), &other.real_root.clone(), other.recursive, &other.excludes, &self.errors);
            // One whose path is gone meanwhile is suspended, as parcelWatcher.ts `removeDuplicateRequests` and
            // nodejsWatcherLib.ts `watch` suspend a request they cannot stat.
            watches.get_mut(&id).expect("listed above").set(started);
            suspended |= started.is_suspended();
        }
        drop(fs_events);
        drop(watches);
        if watch.recursive {
            self.polled().coverage_changed(false);
        }
        if suspended && let Err(error) = poll_suspended(self.polled()) {
            eprintln!("[File Watcher] {error}");
        }
    }

    fn polled(&self) -> Polled {
        if let Some(target) = self.restart_target.get() {
            return target.clone();
        }
        Polled {
            watches: Arc::downgrade(&self.watches),
            workspace_changes: Arc::default(),
            fs_events: Arc::downgrade(&self.fs_events),
            on_changes: Arc::downgrade(&self.on_changes),
            errors: Arc::downgrade(&self.errors),
            recursive_roots: Arc::downgrade(&self.recursive_roots),
        }
    }
}

/// A watcher with suspended watches, held weakly so a dropped watcher leaves the poller.
#[derive(Clone)]
struct Polled {
    watches: Weak<Mutex<HashMap<u64, Watch>>>,
    workspace_changes: Arc<OnceLock<Weak<Mutex<Subscribers>>>>,
    fs_events: Weak<Mutex<Backend>>,
    on_changes: Weak<Callback>,
    errors: Weak<Errors>,
    recursive_roots: Weak<RecursiveRoots>,
}

impl Polled {
    fn coverage_changed(&self, dropped: bool) {
        let Some(changes) = self.workspace_changes.get().and_then(Weak::upgrade) else { return };
        if dropped {
            let mut subscribers = changes.lock().unwrap();
            // A replacement may have already taken over the window's stream.
            if subscribers.workspace.ptr_eq(&self.watches) {
                subscribers.workspace = Weak::new();
            }
        }
        FileChanges(changes).publish(&[]);
    }
}

/// One thread polls the suspended watches of every watcher, as long as one has any.
struct Poller {
    watchers: Vec<Polled>,
    running: bool,
}

static POLLER: Mutex<Poller> = Mutex::new(Poller { watchers: Vec::new(), running: false });

fn poll_suspended(polled: Polled) -> std::io::Result<()> {
    let mut poller = POLLER.lock().unwrap();
    if !poller.watchers.iter().any(|other| other.watches.ptr_eq(&polled.watches)) {
        poller.watchers.push(polled);
    }
    if !poller.running {
        std::thread::Builder::new().name("file-watcher-poll".into()).spawn(run_poller)?;
        poller.running = true;
    }
    Ok(())
}

fn run_poller() {
    loop {
        std::thread::sleep(SUSPENDED_POLL);
        let mut poller = POLLER.lock().unwrap();
        poller.watchers.retain(resume_appeared);
        if poller.watchers.is_empty() {
            poller.running = false;
            return;
        }
    }
}

/// baseWatcher.ts `doMonitorWithNodeJS` and `onMonitoredPathAdded`: a suspended path that is created is reported
/// added and watched again, its errors reported as `watch`'s are (baseWatcher.ts `resumeWatchRequest` goes through
/// `doWatch`). Returns whether the watcher is alive and still has
/// suspended watches.
fn resume_appeared(polled: &Polled) -> bool {
    let (Some(watches), Some(fs_events), Some(on_changes), Some(errors), Some(recursive_roots)) =
        (polled.watches.upgrade(), polled.fs_events.upgrade(), polled.on_changes.upgrade(), polled.errors.upgrade(), polled.recursive_roots.upgrade())
    else {
        return false;
    };
    let mut watches = watches.lock().unwrap();
    let mut appeared = Vec::new();
    for (id, watch) in watches.iter_mut().filter(|(_, watch)| watch.suspended) {
        let missing = std::fs::metadata(&watch.root).is_err();
        if watch.missing && !missing {
            appeared.push(*id);
        }
        watch.missing = missing;
    }
    appeared.sort_by_key(|id| watches[id].root.as_os_str().len());
    let mut fs_events = fs_events.lock().unwrap();
    let mut added = Vec::new();
    for id in appeared {
        // A path a registered recursive watch covers now: that watch has delivered its `Added`.
        if restart_watch(&mut fs_events, &mut watches, id, &errors, &recursive_roots) != Started::Covered {
            added.push(Change { path: watches[&id].root.clone(), kind: ChangeType::Added });
        }
    }
    drop(fs_events);
    let polling = watches.values().any(|watch| watch.suspended);
    drop(watches);
    if !added.is_empty()
        && let Some(on_changes) = &*on_changes.lock().unwrap()
    {
        on_changes(added);
    }
    polling
}

/// Starts a watch again with its path resolved again: baseWatcher.ts `resumeWatchRequest`, and watcher.ts `restart`.
fn restart_watch(fs_events: &mut Backend, watches: &mut HashMap<u64, Watch>, id: u64, errors: &Errors, recursive_roots: &RecursiveRoots) -> Started {
    let watch = &watches[&id];
    let (root, recursive, excludes) = (watch.root.clone(), watch.recursive, watch.excludes.clone());
    let real_root = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let started = start(fs_events, watches, &root, &real_root, recursive, &excludes, errors);
    if recursive {
        recursive_roots.lock().unwrap().insert(id, (root, real_root.clone()));
    }
    let watch = watches.get_mut(&id).expect("listed above");
    watch.real_root = real_root;
    watch.set(started);
    started
}

/// parcelWatcher.ts `onWatchedPathDeleted`: a watch whose own path is deleted is suspended until the path is back.
fn suspend_deleted_root(watches: &mut HashMap<u64, Watch>, path: &Path, fs_events: &Weak<Mutex<Backend>>) -> bool {
    let is_root = |watch: &Watch| watch.registered && (watch.real_root == path || watch.root == path);
    if !watches.values().any(is_root) || !matches!(path.try_exists(), Ok(false)) {
        return false;
    }
    let mut suspended = false;
    for watch in watches.values_mut().filter(|watch| is_root(watch)) {
        if let Some(fs_events) = fs_events.upgrade() {
            let _ = fs_events.lock().unwrap().unwatch(&watch.root);
        }
        watch.registered = false;
        watch.suspended = true;
        watch.missing = true;
        suspended = true;
    }
    suspended
}

/// parcelWatcher.ts `startWatching`: a recursive subscription that fails is `onUnexpectedError`; a path that is not a
/// folder it can stat is not (`isPathValid` fails the watch first, and baseWatcher.ts watches it until it is).
fn failed_watch(error: notify::Error, path: &Path, recursive: bool) -> notify::Error {
    if recursive && path.is_dir() { unexpected(error) } else { error }
}

/// Where `start` left a watch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Started {
    Registered,
    /// A registered recursive watch has the path.
    Covered,
    /// `missing`: the path could not be stat'ed.
    Suspended { missing: bool },
}

impl Started {
    fn is_suspended(self) -> bool {
        matches!(self, Started::Suspended { .. })
    }
}

/// A request as parcelWatcher.ts and nodejsWatcherLib.ts start it; one that fails is suspended (baseWatcher.ts
/// `onDidWatchFail`).
fn start(fs_events: &mut Backend, watches: &HashMap<u64, Watch>, root: &Path, real_root: &Path, recursive: bool, excludes: &[Glob], errors: &Errors) -> Started {
    let metadata = match std::fs::metadata(root) {
        Ok(metadata) => metadata,
        Err(error) => {
            let not_found = error.kind() == std::io::ErrorKind::NotFound;
            // nodejsWatcherLib.ts `watch` logs a stat error other than ENOENT; parcelWatcher.ts only traces a path
            // `isPathValid` cannot stat, and a covered request whose lstat fails (`removeDuplicateRequests`).
            if !recursive && !not_found {
                let error = notify::Error::io(error).add_path(root.into());
                eprintln!("[File Watcher] {}: {error}", root.display());
                report(errors, &error);
            }
            // baseWatcher.ts `doMonitorWithExistingWatcher`: the covering recursive watch reports its creation, no poll.
            // A missing path has no realpath, so its requested path is matched too (`/var` is `/private/var` on macOS).
            let below_recursive = |watch: &Watch| watch.registered && watch.recursive && root.starts_with(&watch.root);
            if not_found && (covered_by_recursive(watches, real_root) || watches.values().any(below_recursive)) {
                return Started::Covered;
            }
            return Started::Suspended { missing: true };
        }
    };
    if covered_by_recursive(watches, real_root) {
        return Started::Covered;
    }
    // parcelWatcher.ts `isPathValid`: a recursive watch of a file.
    if recursive && !metadata.is_dir() {
        return Started::Suspended { missing: false };
    }
    if one_folder_at_a_time(recursive, excludes) {
        return start_filtered(fs_events, watches, root, excludes, errors);
    }
    match register(fs_events, root, recursive, errors) {
        Ok(()) => Started::Registered,
        Err(error) => {
            eprintln!("[File Watcher] {}: {error}", root.display());
            Started::Suspended { missing: false }
        }
    }
}

/// parcelWatcher.ts's inotify backend: the root is watched flat, then every folder below it that the excludes keep, so
/// an excluded folder and its tree take no watch (issue 301).
fn start_filtered(fs_events: &mut Backend, watches: &HashMap<u64, Watch>, root: &Path, excludes: &[Glob], errors: &Errors) -> Started {
    let Err(error) = fs_events.watch(root, RecursiveMode::NonRecursive) else {
        watch_folders(fs_events, watches, root, root, excludes, errors);
        return Started::Registered;
    };
    let error = failed_watch(error, root, true);
    report(errors, &error);
    Started::Suspended { missing: false }
}

/// Watches the folders below `from` (not `from` itself) that `excludes`, relative to `root`, keep, one non-recursive
/// watch each. A watch limit stops the walk, as notify's walk does (`WalkFailure::Abort`); another folder's failure is
/// reported and the walk goes on.
fn watch_folders(fs_events: &mut Backend, watches: &HashMap<u64, Watch>, from: &Path, root: &Path, excludes: &[Glob], errors: &Errors) {
    let mut pending = vec![from.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) => {
                let error = failed_watch(notify::Error::io(error).add_path(dir.clone()), &dir, true);
                report(errors, &error);
                continue;
            }
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else { continue };
            if !file_type.is_dir() {
                continue;
            }
            let Ok(relative) = path.strip_prefix(root) else { continue };
            if is_excluded_folder(excludes, &relative.to_string_lossy()) {
                continue;
            }
            // Another watch's own root keeps its watch.
            if watches.values().any(|watch| watch.registered && watch.root == path) {
                continue;
            }
            match fs_events.watch(&path, RecursiveMode::NonRecursive) {
                Ok(()) => pending.push(path),
                Err(error) => {
                    let error = failed_watch(error, &path, true);
                    report(errors, &error);
                    if is_watch_limit(&error) {
                        return;
                    }
                }
            }
        }
    }
}

/// Watches a folder created below a filtered recursive watch, and the folders below it that its excludes keep:
/// notify adds nothing to a flat watch's new folder (issue 301).
fn watch_created_folder(fs_events: &mut Backend, watches: &HashMap<u64, Watch>, path: &Path, errors: &Errors) {
    if !path.is_dir() {
        return;
    }
    let Some((root, excludes)) = watches
        .values()
        .filter(|watch| watch.registered && one_folder_at_a_time(watch.recursive, &watch.excludes) && watch.covers_folder(path).is_some())
        .max_by_key(|watch| watch.root.as_os_str().len())
        .map(|watch| (watch.root.clone(), watch.excludes.clone()))
    else {
        return;
    };
    if watches.values().any(|watch| watch.registered && watch.root == path) {
        return;
    }
    match fs_events.watch(path, RecursiveMode::NonRecursive) {
        Ok(()) => watch_folders(fs_events, watches, path, &root, &excludes, errors),
        Err(error) => {
            let error = failed_watch(error, path, true);
            report(errors, &error);
        }
    }
}

/// Removes a watch's registrations: its root, and for a filtered recursive watch every folder below it that the
/// excludes keep (issue 301), skipping another watch's roots.
fn unwatch_folders(fs_events: &mut Backend, watches: &HashMap<u64, Watch>, root: &Path, excludes: &[Glob], recursive: bool) {
    let _ = fs_events.unwatch(root);
    if !one_folder_at_a_time(recursive, excludes) {
        return;
    }
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else { continue };
            if !file_type.is_dir() {
                continue;
            }
            let Ok(relative) = path.strip_prefix(root) else { continue };
            if is_excluded_folder(excludes, &relative.to_string_lossy()) {
                continue;
            }
            if watches.values().any(|watch| watch.registered && watch.root == path) {
                continue;
            }
            let _ = fs_events.unwatch(&path);
            pending.push(path);
        }
    }
}

/// parcelWatcher.ts `onUnexpectedError`: the watch limit becomes its `Inotify limit reached (ENOSPC)`, any other error
/// of the backend is tagged `(EUNKNOWN)` for workspaceWatcher.ts.
fn unexpected(mut error: notify::Error) -> notify::Error {
    // Taken before the message: `Display` of an error with paths appends them.
    let paths = std::mem::take(&mut error.paths);
    if is_watch_limit(&error) {
        return notify::Error::generic(RECURSIVE_WATCH_LIMIT).set_paths(paths);
    }
    notify::Error::generic(&format!("Unexpected error: {error} (EUNKNOWN)")).set_paths(paths)
}

/// parcelWatcher.ts `onUnexpectedError`'s message for the watch limit of a recursive watch.
pub const RECURSIVE_WATCH_LIMIT: &str = "Inotify limit reached (ENOSPC)";

/// parcelWatcher.ts `enospcErrorLogged`: the recursive watcher reports the watch limit once; nodejsWatcherLib.ts reports
/// a flat watch's each time.
pub fn is_recursive_watch_limit(error: &WatchError) -> bool {
    matches!(&error.kind, notify::ErrorKind::Generic(message) if message == RECURSIVE_WATCH_LIMIT)
}

/// workspaceWatcher.ts `msg.indexOf('EUNKNOWN') >= 0`.
pub fn is_unexpected(error: &WatchError) -> bool {
    matches!(&error.kind, notify::ErrorKind::Generic(message) if message.contains("(EUNKNOWN)"))
}

/// workspaceWatcher.ts `msg.indexOf('ENOSPC') >= 0`: notify reports inotify's ENOSPC as `MaxFilesWatch`, an io error
/// (`StorageFull`) elsewhere.
pub fn is_watch_limit(error: &WatchError) -> bool {
    match &error.kind {
        notify::ErrorKind::MaxFilesWatch => true,
        notify::ErrorKind::Generic(_) => is_recursive_watch_limit(error),
        notify::ErrorKind::Io(error) => error.kind() == std::io::ErrorKind::StorageFull,
        _ => false,
    }
}

/// Returns false for a recursive watch's limit after the first: notify reports it once per batch of folders created
/// past the limit, parcelWatcher.ts once (`enospcErrorLogged`).
fn report(errors: &Errors, error: &notify::Error) -> bool {
    let mut errors = errors.lock().unwrap();
    if is_recursive_watch_limit(error) && std::mem::replace(&mut errors.limit_reported, true) {
        return false;
    }
    if let Some(on_error) = &errors.on_error {
        on_error(error);
    }
    true
}

/// notify's watch of `root`; a failure is tagged as parcelWatcher.ts `startWatching` does and reported (fileService.ts
/// `onDidWatchError` hears the returned errors too).
fn register(fs_events: &mut Backend, root: &Path, recursive: bool, errors: &Errors) -> notify::Result<()> {
    let Err(error) = fs_events.watch(root, mode(recursive)) else { return Ok(()) };
    let error = failed_watch(error, root, recursive);
    report(errors, &error);
    Err(error)
}

fn mode(recursive: bool) -> RecursiveMode {
    if recursive { RecursiveMode::Recursive } else { RecursiveMode::NonRecursive }
}

/// Parcel's inotify walk uses `lstat` and does not descend into symbolic links (`InotifyBackend.cc`,
/// parcel-bundler/watcher#76). notify follows them unless this is off, so a Wine `dosdevices/z:` link to `/`
/// is watched as the whole disk, including `/proc` symlink loops. The path the watch was asked for is still
/// followed when that path is itself a link. FSEvents ignores the flag.
///
/// It is told only the events the handler takes: creations, removals and modifications, as
/// parcel's inotify backend watches (`IN_CREATE`, `IN_DELETE`, `IN_MODIFY`, `IN_ATTRIB`, the moves and the root's own
/// deletion and move), never an open or a close. notify's default also asks inotify for every open and every close
/// after a write (`Access` events, which `Handler` drops): a `git status` in a watched workspace opened every folder
/// and many files below it, hundreds of events that woke notify's thread for nothing.
fn notify_backend(handler: impl notify::EventHandler) -> notify::Result<Backend> {
    let config = notify::Config::default().with_follow_symlinks(false).with_event_kinds(notify::EventKindMask::CORE);
    let watcher = <notify::RecommendedWatcher as notify::Watcher>::new(handler, config)?;
    Ok(Box::new(watcher))
}

fn covered_by_recursive(watches: &HashMap<u64, Watch>, real_path: &Path) -> bool {
    watches.values().any(|watch| watch.registered && watch.recursive && real_path.starts_with(&watch.real_root))
}

/// watcher.ts `AbstractWatcherClient.MAX_RESTARTS`.
const MAX_RESTARTS: usize = 5;

/// notify's event handler, and what it needs to restart the watcher (watcher.ts `AbstractWatcherClient`).
#[derive(Clone)]
struct Handler {
    sender: Sender<Change>,
    errors: Arc<Errors>,
    recursive_roots: Arc<RecursiveRoots>,
    /// `restartCounter`, over every backend the watcher had; one past `MAX_RESTARTS` once it gave up.
    restarts: Arc<AtomicUsize>,
    /// The restarts before this handler's backend was made.
    backend: usize,
    /// The watcher to restart, set once `Watcher::new` made it.
    restart_target: Arc<OnceLock<Polled>>,
}

impl notify::EventHandler for Handler {
    fn handle_event(&mut self, event: notify::Result<notify::Event>) {
        // notify's inotify loop repeats a failing read every turn, also in a backend a restart has replaced.
        if let Err(error) = &event
            && error.paths.is_empty()
            && self.backend != self.restarts.load(Ordering::SeqCst)
        {
            return;
        }
        if let Some(error) = forward(event, &self.sender, &self.errors, &self.recursive_roots) {
            self.restart_after(&error);
        }
    }
}

impl Handler {
    /// watcher.ts `onError`: a restart, up to `MAX_RESTARTS` times.
    fn restart_after(&self, error: &str) {
        let restarts = self.restarts.fetch_add(1, Ordering::SeqCst) + 1;
        if restarts > MAX_RESTARTS {
            return eprintln!("[File Watcher] gave up attempting to restart watcher after unexpected error: {error}");
        }
        eprintln!("[File Watcher] restarting watcher after unexpected error: {error}");
        let handler = Handler { backend: restarts, ..self.clone() };
        // Off notify's thread, which `unwatch` waits for while it holds the watches.
        if let Err(error) = std::thread::Builder::new().name("file-watcher-restart".into()).spawn(move || handler.restart()) {
            eprintln!("[File Watcher] {error}");
        }
    }

    /// watcher.ts `restart`: a new backend (`init`), then every watch again (`watch(requests)`), the suspended ones too.
    fn restart(&self) {
        let Some(polled) = self.restart_target.get() else { return };
        let (Some(watches), Some(fs_events)) = (polled.watches.upgrade(), polled.fs_events.upgrade()) else { return };
        // `init` disposes the failed watcher before it creates the next (`MutableDisposable.value`): the next may need
        // the inotify instance the failed one holds. notify's drop only asks its thread to stop, so no lock waits. No
        // watch is registered meanwhile, so none is taken as covered by the failed one.
        {
            let mut watches = watches.lock().unwrap();
            drop(std::mem::replace(&mut *fs_events.lock().unwrap(), Box::new(notify::NullWatcher)));
            for watch in watches.values_mut() {
                watch.registered = false;
            }
        }
        // notify closes the failed one's inotify instance on its own thread, once that thread sees the drop. No lock
        // is held meanwhile: a watch made against the `NullWatcher` is started again below with the rest.
        let deadline = Instant::now() + Duration::from_secs(1);
        let next: Backend = loop {
            match notify_backend(self.clone()) {
                Ok(backend) => break backend,
                Err(error) if is_out_of_handles(&error) && Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
                Err(error) => {
                    polled.coverage_changed(false);
                    return eprintln!("[File Watcher] {error}");
                }
            }
        };
        let mut watches = watches.lock().unwrap();
        let mut fs_events = fs_events.lock().unwrap();
        *fs_events = next;
        // Also those started against the `NullWatcher` meanwhile.
        for watch in watches.values_mut() {
            watch.registered = false;
        }
        let mut ids: Vec<u64> = watches.keys().copied().collect();
        ids.sort_by_key(|id| watches[id].real_root.as_os_str().len());
        let mut suspended = false;
        for id in ids {
            suspended |= restart_watch(&mut fs_events, &mut watches, id, &self.errors, &self.recursive_roots).is_suspended();
        }
        drop(fs_events);
        drop(watches);
        if suspended {
            polled.coverage_changed(false);
            if let Err(error) = poll_suspended(polled.clone()) {
                eprintln!("[File Watcher] {error}");
            }
        }
    }
}

/// watcher.ts `canRestart`: not for an error of one request (it stays failed), nor for the system running out of
/// watches or handles (ENOSPC, EMFILE), which needs the system changed first.
fn can_restart(error: &notify::Error) -> bool {
    error.paths.is_empty() && !is_watch_limit(error) && !is_out_of_handles(error)
}

/// watcher.ts `canRestart` `error.indexOf('EMFILE')`.
fn is_out_of_handles(error: &notify::Error) -> bool {
    match &error.kind {
        #[cfg(unix)]
        notify::ErrorKind::Io(error) => error.raw_os_error() == Some(libc::EMFILE),
        notify::ErrorKind::Generic(message) => message.contains("EMFILE"),
        _ => false,
    }
}

/// parcel's FSEvents handling: a create, remove or rename is an add when the path exists afterwards, else a delete.
/// Returns the message of an error that restarts the watcher (watcher.ts `onError`).
fn forward(event: notify::Result<notify::Event>, sender: &Sender<Change>, errors: &Errors, recursive_roots: &RecursiveRoots) -> Option<String> {
    let event = match event {
        Ok(event) => event,
        Err(error) => {
            let repeated = error.paths.is_empty() && std::mem::replace(&mut errors.lock().unwrap().backend_error_reported, true);
            // parcelWatcher.ts `onUnexpectedError` is the recursive watcher's; nodejsWatcherLib.ts only logs the error
            // of a flat watch. An error without a path is the backend's, every watch's.
            let roots = recursive_roots.lock().unwrap();
            let below = |path: &PathBuf| roots.values().any(|(root, real_root)| path.starts_with(root) || path.starts_with(real_root));
            // notify's inotify backend hands the handler the limit only from a recursive watch's walk of a new folder
            // (`add_watch_by_event`), also below the folders a failed recursive watch's walk kept.
            let recursive = matches!(error.kind, notify::ErrorKind::MaxFilesWatch) || (!roots.is_empty() && (error.paths.is_empty() || error.paths.iter().any(below)));
            drop(roots);
            // watcher.ts `onError` hears the recursive watcher's errors (nodejsWatcher.ts has no `onDidError`); a
            // restarted backend's error restarts it again but is not reported again.
            let restart = (recursive && can_restart(&error)).then(|| error.to_string());
            if repeated {
                return restart;
            }
            let error = if recursive { unexpected(error) } else { error };
            if report(errors, &error) {
                eprintln!("[File Watcher] {error}");
            }
            return restart;
        }
    };
    for path in event.paths {
        let kind = match event.kind {
            EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_)) => match path.symlink_metadata().is_ok() {
                true => ChangeType::Added,
                false => ChangeType::Deleted,
            },
            EventKind::Modify(_) => ChangeType::Updated,
            _ => continue,
        };
        let _ = sender.send(Change { path, kind });
    }
    None
}

fn deliver_batches(receiver: &Receiver<Change>, watches: &Mutex<HashMap<u64, Watch>>, on_changes: &OnChanges, polled: &Polled) {
    const DELAY: Duration = Duration::from_millis(75);
    while let Ok(first) = receiver.recv() {
        let mut batch = vec![first];
        let deadline = Instant::now() + DELAY;
        loop {
            match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(change) => batch.push(change),
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        let mut covered = Vec::new();
        let mut deleted_roots: Vec<PathBuf> = Vec::new();
        let mut created_folders = Vec::new();
        {
            let mut watches = watches.lock().unwrap();
            for mut change in batch {
                if suspend_deleted_root(&mut watches, &change.path, &polled.fs_events) {
                    deleted_roots.push(change.path.clone());
                }
                // FSEvents follows a deleted root's removal with a metadata change of it, which would coalesce to a change.
                if deleted_roots.contains(&change.path) {
                    change.kind = ChangeType::Deleted;
                }
                // A filtered recursive watch adds nothing to a new folder by itself: its watches are flat (issue 301).
                if change.kind == ChangeType::Added
                    && watches.values().any(|watch| watch.registered && one_folder_at_a_time(watch.recursive, &watch.excludes) && watch.covers_folder(&change.path).is_some())
                    && change.path.is_dir()
                {
                    created_folders.push(change.path.clone());
                }
                if let Some(path) = watches.values().find_map(|watch| watch.covers(&change.path)) {
                    covered.push(Change { path, kind: change.kind });
                }
            }
            if !created_folders.is_empty()
                && let Some(fs_events) = polled.fs_events.upgrade()
                && let Some(errors) = polled.errors.upgrade()
            {
                let mut fs_events = fs_events.lock().unwrap();
                for path in created_folders {
                    watch_created_folder(&mut fs_events, &watches, &path, &errors);
                }
            }
        }
        if !deleted_roots.is_empty() {
            polled.coverage_changed(false);
            if let Err(error) = poll_suspended(polled.clone()) {
                eprintln!("[File Watcher] {error}");
            }
        }
        let changes = coalesce(covered);
        if !changes.is_empty()
            && let Some(on_changes) = &*on_changes.lock().unwrap()
        {
            on_changes(changes);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;
    use ChangeType::*;
    use notify::EventHandler as _;

    fn change(path: &str, kind: ChangeType) -> Change {
        Change { path: PathBuf::from(path), kind }
    }

    /// A handler for `watcher`'s first backend, as `Watcher::new` gives notify, sending its changes to `sender`.
    fn handler_of(watcher: &Watcher, sender: Sender<Change>) -> Handler {
        Handler { sender, errors: watcher.errors.clone(), recursive_roots: watcher.recursive_roots.clone(), restarts: Arc::default(), backend: 0, restart_target: watcher.restart_target.clone() }
    }

    /// A file read in a watched folder raises nothing in notify's backend; a write still does.
    #[test]
    fn the_backend_hears_writes_not_reads() {
        let dir = std::env::temp_dir().join(format!("rscode-watch-reads-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("read.txt");
        std::fs::write(&file, "content").unwrap();
        let (sender, receiver) = channel::<notify::Result<notify::Event>>();
        let mut backend = notify_backend(sender).unwrap();
        backend.watch(&dir, RecursiveMode::Recursive).unwrap();
        let _ = std::fs::read_dir(&dir).unwrap().count();
        let _ = std::fs::read_to_string(&file).unwrap();
        let written = dir.join("written.txt");
        std::fs::write(&written, "new").unwrap();
        // FSEvents can still report creation of the directory and read.txt. Only the new file
        // marks the end of the read check, and an access event before it fails the test.
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut heard_write = false;
        while let Ok(event) = receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            let event = event.unwrap();
            assert!(!event.kind.is_access(), "unexpected access event: {event:?}");
            if (event.kind.is_create() || event.kind.is_modify()) && event.paths.iter().any(|path| path.ends_with("written.txt")) {
                heard_write = true;
                break;
            }
        }
        drop(backend);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(heard_write, "no change reported for {written:?}");
    }

    #[test]
    fn the_watch_limit_is_enospc() {
        assert!(is_watch_limit(&notify::Error::new(notify::ErrorKind::MaxFilesWatch)));
        assert!(is_watch_limit(&notify::Error::io(std::io::Error::from(std::io::ErrorKind::StorageFull))));
        assert!(!is_watch_limit(&notify::Error::path_not_found()));
        // parcelWatcher.ts `onUnexpectedError`: a recursive watch's limit is still the limit, reported once.
        let recursive = unexpected(notify::Error::new(notify::ErrorKind::MaxFilesWatch));
        assert!(is_watch_limit(&recursive) && is_recursive_watch_limit(&recursive) && !is_unexpected(&recursive));
        assert!(!is_recursive_watch_limit(&notify::Error::new(notify::ErrorKind::MaxFilesWatch)), "a flat watch's");
    }

    #[test]
    fn a_watch_that_fails_reaches_on_error() {
        let (errors, seen) = channel();
        let (sender, batches) = channel();
        let mut watcher = Watcher::new(move |batch| sender.send(batch).unwrap()).unwrap();
        watcher.on_error(Arc::new(move |error: &notify::Error| errors.send(error.to_string()).unwrap()));
        // nodejsWatcherLib.ts `watch`: a path it cannot stat (a NUL byte) is logged and suspended, a missing one only
        // suspended; parcelWatcher.ts `isPathValid` only traces either.
        assert!(watcher.watch(1, Path::new("/nonexistent/fol\0der"), false, &[]).is_ok());
        assert!(watcher.watch(2, Path::new("/nonexistent/folder"), false, &[]).is_ok());
        assert!(watcher.watch(3, Path::new("/nonexistent/fol\0der"), true, &[]).is_ok());
        // parcelWatcher.ts `isPathValid`: a recursive watch of a file.
        let file = std::env::temp_dir().join(format!("files-watch-file-{}", std::process::id()));
        std::fs::write(&file, "").unwrap();
        assert!(watcher.watch(4, &file, true, &[]).is_ok());
        // It exists, so the poller does not take it as created (baseWatcher.ts `doMonitorWithNodeJS`).
        std::thread::sleep(SUSPENDED_POLL * 4);
        assert_eq!(batches.try_iter().flatten().collect::<Vec<_>>(), []);
        std::fs::remove_file(&file).unwrap();
        assert_eq!(seen.try_iter().count(), 1);
        assert!(watcher.watches.lock().unwrap().values().all(|watch| watch.suspended));
    }

    /// The watch limit for real, through the handler `Watcher::new` gives notify: a folder created below a recursive
    /// watch once the limit is reached. Run again inside a user namespace (`unshare -r`), whose
    /// `/proc/sys/user/max_inotify_watches` the test may lower without touching the machine's; skipped where
    /// unprivileged user namespaces are off.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_folder_created_past_the_watch_limit_reaches_on_error() {
        in_a_user_namespace("a_folder_created_past_the_watch_limit_reaches_on_error_in_a_user_namespace");
    }

    /// Runs the ignored test `name` of this module under `unshare -r`, whose `/proc/sys/user` inotify limits it may
    /// lower without touching the machine's; skipped where unprivileged user namespaces are off.
    #[cfg(target_os = "linux")]
    fn in_a_user_namespace(name: &str) {
        if !std::process::Command::new("unshare").args(["-r", "true"]).status().is_ok_and(|status| status.success()) {
            return eprintln!("skipped: no unprivileged user namespace");
        }
        let output = std::process::Command::new("unshare")
            .arg("-r")
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", &format!("watcher::tests::{name}"), "--ignored"])
            .env(UNSHARED, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && stdout.contains("1 passed"), "{stdout}{}", String::from_utf8_lossy(&output.stderr));
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "run by a_folder_created_past_the_watch_limit_reaches_on_error inside a user namespace"]
    fn a_folder_created_past_the_watch_limit_reaches_on_error_in_a_user_namespace() {
        assert!(std::env::var_os(UNSHARED).is_some(), "run only by the test above: it would lower the limit of this user namespace");
        let dir = std::env::temp_dir().join(format!("files-watch-limit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (errors, seen) = channel();
        let mut watcher = Watcher::new(|_| {}).unwrap();
        watcher.on_error(Arc::new(move |error: &notify::Error| _ = errors.send(is_watch_limit(error))));
        watcher.watch(1, &dir, true, &[]).unwrap();
        std::fs::write("/proc/sys/user/max_inotify_watches", "1").unwrap();
        std::fs::create_dir(dir.join("new")).unwrap();
        let limit = seen.recv_timeout(Duration::from_secs(5));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(limit, Ok(true));
    }

    /// A watch that the recursive one covered, whose path is gone once that one ends, is suspended without an error
    /// and watched once the path is back (parcelWatcher.ts `removeDuplicateRequests`, baseWatcher.ts `onDidWatchFail`).
    #[test]
    fn a_covered_watch_whose_path_is_gone_after_unwatch_is_suspended() {
        let dir = std::env::temp_dir().join(format!("files-unwatch-gone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let (errors, seen) = channel();
        let (sender, receiver) = channel();
        let mut watcher = Watcher::new(move |changes| drop(sender.send(changes))).unwrap();
        watcher.on_error(Arc::new(move |error: &notify::Error| errors.send(error.to_string()).unwrap()));
        watcher.watch(1, &dir, true, &[]).unwrap();
        watcher.watch(2, &dir.join("sub"), false, &[]).unwrap();
        // Only the covered folder goes, so the recursive root is not suspended before `unwatch`.
        std::fs::remove_dir(dir.join("sub")).unwrap();
        watcher.unwatch(1);
        assert_eq!(seen.try_iter().collect::<Vec<_>>(), Vec::<String>::new());
        assert!(watcher.watches.lock().unwrap()[&2].suspended);
        std::fs::create_dir(dir.join("sub")).unwrap();
        let wanted = change(dir.join("sub").to_str().unwrap(), Added);
        let mut changes = Vec::new();
        while !changes.contains(&wanted)
            && let Ok(batch) = receiver.recv_timeout(Duration::from_secs(3))
        {
            changes.extend(batch);
        }
        assert!(changes.contains(&wanted), "{changes:?}");
        assert!(watcher.watches.lock().unwrap()[&2].registered);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// baseWatcher.ts `doMonitorWithExistingWatcher`: a watch below a recursive one whose path does not exist is left to
    /// that watch, not polled. Its creation is reported once, by the recursive watch.
    #[test]
    fn a_missing_path_below_a_recursive_watch_is_covered() {
        let dir = std::env::temp_dir().join(format!("files-watch-covered-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (sender, batches) = channel();
        let mut watcher = Watcher::new(move |batch| sender.send(batch).unwrap()).unwrap();
        watcher.watch(1, &dir, true, &[]).unwrap();
        watcher.watch(2, &dir.join("later.txt"), false, &[]).unwrap();
        let (suspended, registered) = { let watches = watcher.watches.lock().unwrap(); (watches[&2].suspended, watches[&2].registered) };
        assert!(!suspended && !registered, "covered by the recursive watch");
        std::fs::write(dir.join("later.txt"), "").unwrap();
        // Past the event batching.
        std::thread::sleep(Duration::from_millis(500));
        let added = Change { path: dir.join("later.txt"), kind: ChangeType::Added };
        let reported = batches.try_iter().flatten().filter(|change| *change == added).count();
        assert_eq!(reported, 1);
        drop(watcher);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// parcelWatcher.ts `startWatching`: a covered recursive watch that cannot be watched once the one covering it
    /// ends is `onUnexpectedError`, as at its first subscription.
    #[cfg(unix)]
    #[test]
    fn a_covered_recursive_watch_that_fails_after_unwatch_reaches_on_error_as_unexpected() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("files-unwatch-denied-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let (errors, seen) = channel();
        let mut watcher = Watcher::new(|_| {}).unwrap();
        watcher.on_error(Arc::new(move |error: &notify::Error| errors.send(is_unexpected(error)).unwrap()));
        watcher.watch(1, &dir, true, &[]).unwrap();
        watcher.watch(2, &dir.join("sub"), true, &[]).unwrap();
        std::fs::set_permissions(dir.join("sub"), std::fs::Permissions::from_mode(0o000)).unwrap();
        watcher.unwatch(1);
        std::fs::set_permissions(dir.join("sub"), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let unexpected: Vec<bool> = seen.try_iter().collect();
        if unexpected.is_empty() && watcher.watches.lock().unwrap()[&2].registered {
            return eprintln!("skipped: a folder without read permission can be watched (root, or FSEvents on macOS)");
        }
        assert_eq!(unexpected, [true]);
        assert!(watcher.watches.lock().unwrap()[&2].suspended);
    }

    /// notify hands the event handler the watch limit only from a recursive watch's walk, also with no recursive root
    /// left (a failed recursive watch's walk keeps its folders); a failing read without a path is reported once.
    #[test]
    fn an_error_after_the_watch_reaches_on_error() {
        let (sender, _receiver) = channel();
        let (errors, seen) = channel();
        let slot = reporting_to(Arc::new(move |error: &notify::Error| errors.send(is_recursive_watch_limit(error)).unwrap()));
        forward(Err(notify::Error::new(notify::ErrorKind::MaxFilesWatch).add_path(PathBuf::from("/a/new"))), &sender, &slot, &Mutex::default());
        assert_eq!(seen.try_recv(), Ok(true));
        forward(Err(notify::Error::io(std::io::Error::other("read failed"))), &sender, &slot, &Mutex::default());
        forward(Err(notify::Error::io(std::io::Error::other("read failed"))), &sender, &slot, &Mutex::default());
        assert_eq!(seen.try_iter().count(), 1);
    }

    /// parcelWatcher.ts `onUnexpectedError`: another error of the backend below a recursive watch, or of the whole
    /// backend, reaches `on_error` as EUNKNOWN; nodejsWatcherLib.ts only logs a flat watch's.
    #[test]
    fn another_error_after_a_recursive_watch_reaches_on_error_as_unexpected() {
        let (sender, _receiver) = channel();
        let (errors, seen) = channel();
        let slot = reporting_to(Arc::new(move |error: &notify::Error| errors.send((is_unexpected(error), error.to_string())).unwrap()));
        let dir = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("files-watch-unexpected-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut watcher = Watcher::new(|_| {}).unwrap();
        watcher.watch(1, &dir, true, &[]).unwrap();
        let roots = watcher.recursive_roots.clone();
        let failed = |path: &Path| notify::Error::io(std::io::Error::other("read failed")).add_path(path.into());
        forward(Err(failed(&dir.join("b"))), &sender, &slot, &roots);
        let (unexpected, message) = seen.try_recv().unwrap();
        assert!(unexpected, "{message}");
        assert_eq!(message, format!("Unexpected error: read failed (EUNKNOWN) about {:?}", [dir.join("b")]));
        forward(Err(notify::Error::io(std::io::Error::other("read failed"))), &sender, &slot, &roots);
        assert!(seen.try_recv().unwrap().0, "the backend's error");
        forward(Err(notify::Error::io(std::io::Error::other("read failed"))), &sender, &slot, &roots);
        assert!(seen.try_recv().is_err(), "the backend's error is reported once");
        forward(Err(failed(Path::new("/c"))), &sender, &slot, &roots);
        assert!(!seen.try_recv().unwrap().0, "a flat watch's error");
        forward(Err(notify::Error::new(notify::ErrorKind::MaxFilesWatch).add_path(dir.join("b"))), &sender, &slot, &roots);
        let (unexpected, message) = seen.try_recv().unwrap();
        assert!(!unexpected && message.contains(RECURSIVE_WATCH_LIMIT), "the limit: {message}");
        forward(Err(notify::Error::new(notify::ErrorKind::MaxFilesWatch).add_path(dir.join("c"))), &sender, &slot, &roots);
        assert!(seen.try_recv().is_err(), "the limit is reported once (parcelWatcher.ts `enospcErrorLogged`)");
        watcher.unwatch(1);
        forward(Err(failed(&dir.join("b"))), &sender, &slot, &roots);
        assert!(!seen.try_recv().unwrap().0, "no recursive watch");
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!is_unexpected(&notify::Error::new(notify::ErrorKind::MaxFilesWatch)));
    }

    /// A recursive watch the unwatched one covered is still a recursive watch for the errors below it.
    #[test]
    fn an_error_below_a_covered_recursive_watch_is_unexpected_after_unwatch() {
        let (sender, _receiver) = channel();
        let (errors, seen) = channel();
        let slot = reporting_to(Arc::new(move |error: &notify::Error| errors.send(is_unexpected(error)).unwrap()));
        let dir = std::env::temp_dir().join(format!("files-watch-covered-error-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let mut watcher = Watcher::new(|_| {}).unwrap();
        watcher.watch(1, &dir, true, &[]).unwrap();
        watcher.watch(2, &dir.join("sub"), true, &[]).unwrap();
        watcher.unwatch(1);
        forward(Err(notify::Error::io(std::io::Error::other("read failed")).add_path(dir.join("sub/b"))), &sender, &slot, &watcher.recursive_roots);
        drop(watcher);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(seen.try_recv(), Ok(true));
    }

    /// An error below a recursive watch asked for through a symlink is EUNKNOWN under either root: notify names the
    /// paths below the one it was given, `canonicalize` the realpath.
    #[cfg(unix)]
    #[test]
    fn an_error_below_a_symlinked_recursive_root_reaches_on_error_as_unexpected() {
        let (sender, _receiver) = channel();
        let (errors, seen) = channel();
        let slot = reporting_to(Arc::new(move |error: &notify::Error| errors.send(is_unexpected(error)).unwrap()));
        let dir = std::env::temp_dir().join(format!("files-watch-symlinked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("real")).unwrap();
        std::os::unix::fs::symlink(dir.join("real"), dir.join("link")).unwrap();
        let mut watcher = Watcher::new(|_| {}).unwrap();
        watcher.watch(1, &dir.join("link"), true, &[]).unwrap();
        let failed = |path: PathBuf| Err(notify::Error::io(std::io::Error::other("read failed")).add_path(path));
        forward(failed(dir.join("link/b")), &sender, &slot, &watcher.recursive_roots);
        forward(failed(std::fs::canonicalize(dir.join("real")).unwrap().join("b")), &sender, &slot, &watcher.recursive_roots);
        drop(watcher);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(seen.try_iter().collect::<Vec<_>>(), [true, true]);
    }

    /// Parcel's inotify backend does not descend into symbolic links (`InotifyBackend.cc`). A link to another
    /// directory, and a link back to the watched directory, stay unfollowed: no events from the target, no
    /// "symbolic link loop".
    #[cfg(target_os = "linux")]
    #[test]
    fn a_recursive_watch_does_not_follow_a_symbolic_link() {
        let root = std::env::temp_dir().join(format!("files-watch-nofollow-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("project");
        let outside = root.join("outside");
        std::fs::create_dir_all(dir.join("real")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("link")).unwrap();
        std::os::unix::fs::symlink(&dir, dir.join("loop")).unwrap();
        let (errors, seen_errors) = channel();
        let (sender, receiver) = channel();
        let mut watcher = Watcher::new(move |changes| drop(sender.send(changes))).unwrap();
        watcher.on_error(Arc::new(move |error: &notify::Error| drop(errors.send(error.to_string()))));
        watcher.watch(1, &dir, true, &[]).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        std::fs::write(outside.join("secret.txt"), "").unwrap();
        std::fs::write(dir.join("real/seen.txt"), "").unwrap();
        let mut seen = Vec::new();
        while let Ok(changes) = receiver.recv_timeout(Duration::from_secs(3)) {
            seen.extend(changes);
            if seen.iter().any(|change| change.path == dir.join("real/seen.txt")) {
                break;
            }
        }
        let errors: Vec<String> = seen_errors.try_iter().collect();
        drop(watcher);
        let _ = std::fs::remove_file(dir.join("loop"));
        let _ = std::fs::remove_dir_all(&root);
        assert!(seen.iter().any(|change| change.path == dir.join("real/seen.txt")), "{seen:?}");
        assert!(!seen.iter().any(|change| change.path.ends_with("secret.txt")), "{seen:?}");
        assert!(!errors.iter().any(|error| error.contains("symbolic link loop")), "{errors:?}");
    }

    /// parcelWatcher.ts `startWatching`: a recursive subscription that fails is `onUnexpectedError`, a flat one is
    /// only logged (nodejsWatcherLib.ts); a path `isPathValid` cannot stat (below a file, ENOTDIR, or below a folder
    /// without access, EACCES) or that is missing is only traced. Each is suspended (baseWatcher.ts `onDidWatchFail`).
    #[cfg(unix)]
    #[test]
    fn a_recursive_watch_that_fails_reaches_on_error_as_unexpected() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("files-watch-denied-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let denied = dir.join("denied");
        std::fs::create_dir_all(denied.join("inner")).unwrap();
        std::fs::write(dir.join("file"), "").unwrap();
        std::fs::set_permissions(&denied, std::fs::Permissions::from_mode(0o000)).unwrap();
        let (errors, seen) = channel();
        let mut watcher = Watcher::new(|_| {}).unwrap();
        watcher.on_error(Arc::new(move |error: &notify::Error| errors.send(is_unexpected(error)).unwrap()));
        let recursive = watcher.watch(1, &denied, true, &[]);
        let flat = watcher.watch(2, &denied, false, &[]);
        let missing = watcher.watch(3, Path::new("/nonexistent/folder"), true, &[]);
        let below_a_file = watcher.watch(4, &dir.join("file/sub"), true, &[]);
        let below_denied = watcher.watch(5, &denied.join("inner"), true, &[]);
        std::fs::set_permissions(&denied, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        if watcher.watches.lock().unwrap()[&1].registered {
            return eprintln!("skipped: a folder without read permission can be watched (root, or FSEvents on macOS)");
        }
        assert!(recursive.is_ok() && flat.is_ok() && missing.is_ok() && below_a_file.is_ok() && below_denied.is_ok());
        assert_eq!(seen.try_iter().collect::<Vec<_>>(), [true, false]);
        assert!(watcher.watches.lock().unwrap().values().all(|watch| watch.suspended));
    }

    /// baseWatcher.ts `resumeWatchRequest`: a suspended recursive watch whose folder appears and cannot be watched
    /// is `onUnexpectedError`, as at its first subscription.
    #[cfg(unix)]
    #[test]
    fn a_suspended_watch_that_fails_once_its_folder_appears_reaches_on_error_as_unexpected() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("files-watch-resume-denied-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (errors, seen) = channel();
        let mut watcher = Watcher::new(|_| {}).unwrap();
        watcher.on_error(Arc::new(move |error: &notify::Error| errors.send(is_unexpected(error)).unwrap()));
        watcher.watch(1, &dir, true, &[]).unwrap();
        // The folder appears without read permission at once, before the poller can see it readable.
        let staged = dir.with_extension("staged");
        let _ = std::fs::remove_dir(&staged);
        std::fs::create_dir(&staged).unwrap();
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o000)).unwrap();
        std::fs::rename(&staged, &dir).unwrap();
        let unexpected = seen.recv_timeout(Duration::from_secs(3));
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        if unexpected.is_err() && watcher.watches.lock().unwrap()[&1].registered {
            return eprintln!("skipped: a folder without read permission can be watched (root, or FSEvents on macOS)");
        }
        assert_eq!(unexpected, Ok(true));
        assert!(watcher.watches.lock().unwrap()[&1].suspended, "suspended again");
    }

    /// baseWatcher.ts `onDidWatchFail`: a watch that fails on a folder that exists is suspended and watched again only
    /// once the folder is created again (`doMonitorWithNodeJS`: from not found to found), not while it stays.
    #[cfg(unix)]
    #[test]
    fn a_watch_that_fails_on_an_existing_folder_resumes_once_the_folder_is_created_again() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("files-watch-fail-existing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        let (sender, receiver) = channel();
        let mut watcher = Watcher::new(move |changes| drop(sender.send(changes))).unwrap();
        let watched = watcher.watch(1, &dir, true, &[]);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        if watcher.watches.lock().unwrap()[&1].registered {
            std::fs::remove_dir_all(&dir).unwrap();
            return eprintln!("skipped: a folder without read permission can be watched (root)");
        }
        assert!(watched.is_ok() && watcher.watches.lock().unwrap()[&1].suspended);
        // Readable now, but it was not created again: several polls later the watch is still suspended.
        std::thread::sleep(SUSPENDED_POLL * 6);
        assert!(watcher.watches.lock().unwrap()[&1].suspended);
        std::fs::remove_dir(&dir).unwrap();
        std::thread::sleep(SUSPENDED_POLL * 3);
        std::fs::create_dir(&dir).unwrap();
        let wanted = change(dir.to_str().unwrap(), Added);
        let mut changes = Vec::new();
        while !changes.contains(&wanted)
            && let Ok(batch) = receiver.recv_timeout(Duration::from_secs(3))
        {
            changes.extend(batch);
        }
        assert!(changes.contains(&wanted), "{changes:?}");
        assert!(watcher.watches.lock().unwrap()[&1].registered);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// watcher.ts `canRestart`: only an error that names no request, and not the watch limit (ENOSPC) or the handle
    /// limit (EMFILE).
    #[test]
    fn only_an_error_of_the_whole_backend_can_restart() {
        let failed = || notify::Error::io(std::io::Error::other("read failed"));
        assert!(can_restart(&failed()));
        assert!(!can_restart(&failed().add_path(PathBuf::from("/a"))));
        assert!(!can_restart(&notify::Error::new(notify::ErrorKind::MaxFilesWatch)));
        #[cfg(unix)]
        assert!(!can_restart(&notify::Error::io(std::io::Error::from_raw_os_error(libc::EMFILE))));
    }

    /// watcher.ts `AbstractWatcherClient.onError`: an unexpected error of the recursive watcher that names no request
    /// restarts it, a new backend with every watch again, up to `MAX_RESTARTS` times; not a flat watcher's
    /// (nodejsWatcher.ts has no `onDidError`). notify's inotify loop repeats a failing read every turn, so the repeats
    /// of one backend restart it once, and the error is reported once.
    #[test]
    fn an_unexpected_error_of_the_backend_restarts_the_watcher() {
        let dir = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("files-watch-restart-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let failed = || Err(notify::Error::io(std::io::Error::other("read failed")));
        let mut flat = Watcher::new(|_| {}).unwrap();
        flat.watch(1, &dir.join("flat.txt"), false, &[]).unwrap();
        let mut handler = handler_of(&flat, channel().0);
        handler.handle_event(failed());
        assert_eq!(handler.restarts.load(Ordering::SeqCst), 0, "a flat watcher's");
        let mut watcher = Watcher::new(|_| {}).unwrap();
        let (errors, seen) = channel();
        watcher.on_error(Arc::new(move |error: &notify::Error| drop(errors.send(error.to_string()))));
        watcher.watch(2, &dir, true, &[]).unwrap();
        let (sender, receiver) = channel();
        let mut handler = handler_of(&watcher, sender);
        for _ in 0..3 {
            handler.handle_event(failed());
        }
        assert_eq!(handler.restarts.load(Ordering::SeqCst), 1);
        for backend in 1..=MAX_RESTARTS {
            Handler { backend, ..handler.clone() }.handle_event(failed());
        }
        assert_eq!(handler.restarts.load(Ordering::SeqCst), MAX_RESTARTS + 1, "gave up");
        // workspaceWatcher.ts offers a reload for the EUNKNOWN.
        assert_eq!(seen.try_iter().collect::<Vec<_>>(), ["Unexpected error: read failed (EUNKNOWN)"]);
        // The backend is the restarted one: its events come through this handler.
        let file = dir.join("after.txt");
        let mut restarted = false;
        for _ in 0..60 {
            std::fs::write(&file, "x").unwrap();
            if let Ok(change) = receiver.recv_timeout(Duration::from_millis(50)) {
                restarted = change.path.starts_with(&dir);
                break;
            }
        }
        drop(watcher);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(restarted);
    }

    /// watcher.ts `init` disposes the failed watcher before it creates the next (`MutableDisposable.value`), so a
    /// restart works with room for one inotify instance. Run again inside a user namespace, where
    /// `/proc/sys/user/max_inotify_instances` may be lowered.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_restart_releases_the_failed_backend_first() {
        in_a_user_namespace("a_restart_releases_the_failed_backend_first_in_a_user_namespace");
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "run by a_restart_releases_the_failed_backend_first inside a user namespace"]
    fn a_restart_releases_the_failed_backend_first_in_a_user_namespace() {
        assert!(std::env::var_os(UNSHARED).is_some(), "run only by the test above: it would lower the limit of this user namespace");
        let dir = std::env::temp_dir().join(format!("files-watch-restart-one-instance-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut watcher = Watcher::new(|_| {}).unwrap();
        watcher.watch(1, &dir, true, &[]).unwrap();
        std::fs::write("/proc/sys/user/max_inotify_instances", "1").unwrap();
        let (sender, receiver) = channel();
        let mut handler = handler_of(&watcher, sender);
        handler.handle_event(Err(notify::Error::io(std::io::Error::other("read failed"))));
        let mut restarted = false;
        for _ in 0..60 {
            std::fs::write(dir.join("after.txt"), "x").unwrap();
            if receiver.recv_timeout(Duration::from_millis(50)).is_ok() {
                restarted = true;
                break;
            }
        }
        drop(watcher);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(restarted);
    }

    /// watcher.ts `restart` watches every request again on a new backend, so a watch that failed on a folder that has
    /// become readable is watched again.
    #[cfg(unix)]
    #[test]
    fn a_restart_watches_a_suspended_watch_again() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("files-watch-restart-suspended-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("denied")).unwrap();
        std::fs::set_permissions(dir.join("denied"), std::fs::Permissions::from_mode(0o000)).unwrap();
        let mut watcher = Watcher::new(|_| {}).unwrap();
        watcher.watch(1, &dir.join("denied"), true, &[]).unwrap();
        std::fs::set_permissions(dir.join("denied"), std::fs::Permissions::from_mode(0o755)).unwrap();
        if watcher.watches.lock().unwrap()[&1].registered {
            std::fs::remove_dir_all(&dir).unwrap();
            return eprintln!("skipped: a folder without read permission can be watched (root)");
        }
        let mut handler = handler_of(&watcher, channel().0);
        handler.handle_event(Err(notify::Error::io(std::io::Error::other("read failed"))));
        let deadline = Instant::now() + Duration::from_secs(3);
        while !watcher.watches.lock().unwrap()[&1].registered && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let registered = watcher.watches.lock().unwrap()[&1].registered;
        drop(watcher);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(registered);
    }

    /// watcher.ts `onError`: once `MAX_RESTARTS` are used up, an error no longer restarts the watcher, so a watch that
    /// failed on a folder that has become readable stays suspended.
    #[cfg(unix)]
    #[test]
    fn a_watcher_that_gave_up_does_not_restart() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("files-watch-gave-up-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("denied")).unwrap();
        std::fs::set_permissions(dir.join("denied"), std::fs::Permissions::from_mode(0o000)).unwrap();
        let mut watcher = Watcher::new(|_| {}).unwrap();
        watcher.watch(1, &dir.join("denied"), true, &[]).unwrap();
        std::fs::set_permissions(dir.join("denied"), std::fs::Permissions::from_mode(0o755)).unwrap();
        if watcher.watches.lock().unwrap()[&1].registered {
            std::fs::remove_dir_all(&dir).unwrap();
            return eprintln!("skipped: a folder without read permission can be watched (root)");
        }
        let handler = handler_of(&watcher, channel().0);
        handler.restarts.store(MAX_RESTARTS, Ordering::SeqCst);
        Handler { backend: MAX_RESTARTS, ..handler }.handle_event(Err(notify::Error::io(std::io::Error::other("read failed"))));
        std::thread::sleep(Duration::from_millis(300));
        let suspended = watcher.watches.lock().unwrap()[&1].suspended;
        drop(watcher);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(suspended);
    }

    fn reporting_to(on_error: OnError) -> Errors {
        Mutex::new(ErrorReport { on_error: Some(on_error), ..Default::default() })
    }

    /// Set by the test that runs the ignored one in a user namespace it made: run directly, also in a rootless
    /// container, it would lower that namespace's `/proc/sys/user/max_inotify_watches`.
    #[cfg(target_os = "linux")]
    const UNSHARED: &str = "RSCODE_TEST_IN_NEW_USER_NAMESPACE";

    /// Cases from src/vs/platform/files/test/common/watcher.test.ts `EventCoalescer`.
    #[test]
    fn coalesces_like_the_event_coalescer() {
        assert_eq!(
            coalesce([change("/a/b.txt", Added), change("/a/b.txt", Deleted), change("/a/c.txt", Deleted), change("/a/c.txt", Added)]),
            [change("/a/c.txt", Updated)]
        );
        assert_eq!(coalesce([change("/a/d.txt", Added), change("/a/d.txt", Updated)]), [change("/a/d.txt", Added)]);
        assert_eq!(
            coalesce([change("/a/f/g.txt", Deleted), change("/a/f", Deleted), change("/a/x.txt", Updated)]),
            [change("/a/f", Deleted), change("/a/x.txt", Updated)]
        );
        assert_eq!(coalesce([change("/a/B.txt", Deleted), change("/a/b.txt", Added)]), [change("/a/B.txt", Deleted), change("/a/b.txt", Added)]);
    }

    #[test]
    fn reports_changes_below_the_requested_path_minus_excludes() {
        let dir = std::env::temp_dir().join(format!("files-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".git/objects")).unwrap();
        let (sender, receiver) = channel();
        let mut watcher = Watcher::new(move |changes| sender.send(changes).unwrap()).unwrap();
        watcher.watch(1, &dir, true, &[".git/objects/**".to_string()]).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        std::fs::write(dir.join(".git/objects/ignored"), "").unwrap();
        std::fs::write(dir.join("seen.txt"), "").unwrap();
        let mut seen = Vec::new();
        while let Ok(changes) = receiver.recv_timeout(Duration::from_secs(3)) {
            seen.extend(changes);
            if seen.iter().any(|change| change.path == dir.join("seen.txt")) {
                break;
            }
        }
        // /var/folders is a link to /private/var/folders; the path comes back as requested.
        assert!(seen.contains(&change(dir.join("seen.txt").to_str().unwrap(), Added)), "{seen:?}");
        // FSEvents may still report the folders made just before the watch; only `.git/objects/**` is excluded.
        assert!(!seen.iter().any(|change| change.path.starts_with(dir.join(".git/objects"))), "{seen:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// parcelWatcher.ts's inotify backend takes no watch of a folder its ignore option excludes (issue 301): with the
    /// user's watch limit nearly spent, the excluded folders do not reach it.
    #[cfg(target_os = "linux")]
    #[test]
    fn excluded_folders_take_no_watch() {
        in_a_user_namespace("excluded_folders_take_no_watch_in_a_user_namespace");
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "run by excluded_folders_take_no_watch inside a user namespace"]
    fn excluded_folders_take_no_watch_in_a_user_namespace() {
        assert!(std::env::var_os(UNSHARED).is_some(), "run only by the test above: it would lower the limit of this user namespace");
        let dir = std::env::temp_dir().join(format!("files-watch-excluded-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for id in 0..20 {
            std::fs::create_dir_all(dir.join(format!("build/{id}/deep"))).unwrap();
        }
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let mut watcher = Watcher::new(|_| {}).unwrap();
        std::fs::write("/proc/sys/user/max_inotify_watches", "10").unwrap();
        watcher.watch(1, &dir, true, &["**/build/**".to_string()]).unwrap();
        let registered = watcher.watches.lock().unwrap()[&1].registered;
        drop(watcher);
        std::fs::remove_dir_all(dir).unwrap();
        assert!(registered, "the root and src fit in the limit; the excluded build folders took no watch");
    }

    // tsserver watches each file it reads: 2000 watches below a workspace folder took seconds of a core.
    #[test]
    fn files_below_a_recursive_watch_do_not_restart_the_stream() {
        let dir = std::env::temp_dir().join(format!("files-watch-many-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for id in 1..=2000 {
            std::fs::write(dir.join(format!("{id}.ts")), "").unwrap();
        }
        let mut watcher = Watcher::new(|_| {}).unwrap();
        watcher.watch(0, &dir, true, &[]).unwrap();
        let start = Instant::now();
        for id in 1..=2000 {
            watcher.watch(id, &dir.join(format!("{id}.ts")), false, &[]).unwrap();
        }
        assert!(start.elapsed() < Duration::from_millis(500), "{:?}", start.elapsed());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_below_a_recursive_watch_keeps_its_events_when_that_watch_goes() {
        let dir = std::env::temp_dir().join(format!("files-watch-covered-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("watched.txt");
        std::fs::write(&file, "").unwrap();
        let (sender, receiver) = channel();
        let mut watcher = Watcher::new(move |changes| sender.send(changes).unwrap()).unwrap();
        watcher.watch(1, &dir, true, &[]).unwrap();
        watcher.watch(2, &file, false, &[]).unwrap();
        assert!(!watcher.watches.lock().unwrap()[&2].registered, "the folder's stream covers the file");
        watcher.unwatch(1);
        assert!(watcher.watches.lock().unwrap()[&2].registered);
        std::thread::sleep(Duration::from_millis(200));
        std::fs::write(&file, "changed").unwrap();
        let mut seen = Vec::new();
        while let Ok(changes) = receiver.recv_timeout(Duration::from_secs(3)) {
            seen.extend(changes);
            if seen.iter().any(|change| change.path == file) {
                break;
            }
        }
        assert!(seen.iter().any(|change| change.path == file), "{seen:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// nodejsWatcherLib.ts `doWatchWithNodeJS`: a watched file's change names the requested path, which a reload reads.
    #[test]
    fn a_watched_file_reports_its_own_path() {
        let dir = std::env::temp_dir().join(format!("files-watch-single-file-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("alone.txt");
        std::fs::write(&file, "").unwrap();
        let (sender, receiver) = channel();
        let mut watcher = Watcher::new(move |changes| sender.send(changes).unwrap()).unwrap();
        watcher.watch(1, &file, false, &[]).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        std::fs::write(&file, "changed").unwrap();
        let mut seen: Vec<Change> = Vec::new();
        while let Ok(changes) = receiver.recv_timeout(Duration::from_secs(3)) {
            seen.extend(changes);
            if seen.iter().any(|change| change.path == file) {
                break;
            }
        }
        // `Path` equality ignores a trailing separator; its file Uri does not. FSEvents may also
        // report the file's creation just before the watch, as the same path.
        std::fs::remove_dir_all(&dir).unwrap();
        let mut delivered: Vec<&OsStr> = seen.iter().map(|change| change.path.as_os_str()).collect();
        delivered.dedup();
        assert_eq!(delivered, [file.as_os_str()]);
    }

    #[test]
    fn only_live_included_workspace_files_can_reuse_the_stream() {
        let dir = std::env::temp_dir().join(format!("files-watch-reuse-{}", std::process::id()));
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        let file = src.join("file.ts");
        let excluded = src.join("excluded.ts");
        let outside = dir.join("outside.ts");
        for path in [&file, &excluded, &outside] {
            std::fs::write(path, "").unwrap();
        }
        let changes = FileChanges::default();
        let subscription = changes.subscribe(|_| {});
        let mut window = Watcher::new(|_| {}).unwrap();
        window.watch(1, &src, true, &["**/excluded.ts".into()]).unwrap();
        changes.set_workspace_watcher(&window);
        assert!(subscription.covers_file(&file));
        assert!(!subscription.covers_file(&src));
        assert!(!subscription.covers_file(&excluded));
        assert!(!subscription.covers_file(&outside));
        assert!(!subscription.covers_file(&src.join("missing.ts")));
        let mut replacement = Watcher::new(|_| {}).unwrap();
        replacement.watch(2, &dir, true, &[]).unwrap();
        changes.set_workspace_watcher(&replacement);
        drop(window);
        assert!(subscription.covers_file(&outside));
        replacement.unwatch(2);
        assert!(!subscription.covers_file(&file));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn file_changes_reach_every_subscriber_until_it_drops() {
        let changes = FileChanges::default();
        let (first, heard_first) = channel::<Vec<Change>>();
        let (second, heard_second) = channel::<Vec<Change>>();
        let first = Mutex::new(first);
        let second = Mutex::new(second);
        let subscription = changes.subscribe(move |batch| first.lock().unwrap().send(batch.to_vec()).unwrap());
        let _kept = changes.subscribe(move |batch| second.lock().unwrap().send(batch.to_vec()).unwrap());
        changes.publish(&[change("/w/a.txt", Updated)]);
        drop(subscription);
        changes.publish(&[change("/w/b.txt", Added)]);
        assert_eq!(heard_first.try_iter().collect::<Vec<_>>(), [vec![change("/w/a.txt", Updated)]]);
        assert_eq!(heard_second.try_iter().collect::<Vec<_>>(), [vec![change("/w/a.txt", Updated)], vec![change("/w/b.txt", Added)]]);
    }

    /// nodejsWatcherLib.ts `onWatchedPathDeleted(requestResource)`: a watched folder's own deletion names the folder.
    #[test]
    fn a_deleted_watched_folder_reports_its_own_path() {
        let dir = std::env::temp_dir().join(format!("files-watch-own-folder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (sender, receiver) = channel();
        let mut watcher = Watcher::new(move |changes| sender.send(changes).unwrap()).unwrap();
        watcher.watch(1, &dir, true, &[]).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        std::fs::remove_dir(&dir).unwrap();
        let mut seen: Vec<Change> = Vec::new();
        while let Ok(changes) = receiver.recv_timeout(Duration::from_secs(3)) {
            seen.extend(changes);
            if seen.iter().any(|change| change.path == dir && change.kind == Deleted) {
                break;
            }
        }
        // FSEvents may also report the folder's creation just before the watch.
        let mut deleted: Vec<&OsStr> = seen.iter().filter(|change| change.kind == Deleted).map(|change| change.path.as_os_str()).collect();
        deleted.dedup();
        assert_eq!(deleted, [dir.as_os_str()]);
    }

    /// A registered watch below a recursive watch that fails partway through notify's inotify walk keeps its events.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_watch_below_a_failed_recursive_watch_keeps_its_events() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("files-watch-failed-walk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a")).unwrap();
        std::fs::create_dir_all(dir.join("denied")).unwrap();
        let (sender, receiver) = channel();
        let mut watcher = Watcher::new(move |changes| sender.send(changes).unwrap()).unwrap();
        watcher.watch(1, &dir.join("a"), false, &[]).unwrap();
        std::fs::set_permissions(dir.join("denied"), std::fs::Permissions::from_mode(0o000)).unwrap();
        watcher.watch(2, &dir, true, &[]).unwrap();
        std::fs::set_permissions(dir.join("denied"), std::fs::Permissions::from_mode(0o755)).unwrap();
        if watcher.watches.lock().unwrap()[&2].registered {
            std::fs::remove_dir_all(&dir).unwrap();
            return eprintln!("skipped: a folder without read permission can be watched (root)");
        }
        std::thread::sleep(Duration::from_millis(200));
        let file = dir.join("a/file.txt");
        std::fs::write(&file, "").unwrap();
        let mut seen = Vec::new();
        while let Ok(changes) = receiver.recv_timeout(Duration::from_secs(3)) {
            seen.extend(changes);
            if seen.iter().any(|change| change.path == file) {
                break;
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(seen.iter().any(|change| change.path == file), "{seen:?}");
    }

    /// baseWatcher.ts `onMonitoredPathAdded`: a folder missing when watched is reported added once it exists, then watched.
    #[test]
    fn a_missing_folder_is_watched_once_it_exists() {
        let dir = std::env::temp_dir().join(format!("files-watch-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (sender, receiver) = channel();
        let mut watcher = Watcher::new(move |changes| sender.send(changes).unwrap()).unwrap();
        watcher.watch(1, &dir, true, &[]).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let mut seen = Vec::new();
        while let Ok(changes) = receiver.recv_timeout(Duration::from_secs(3)) {
            seen.extend(changes);
            if seen.contains(&change(dir.to_str().unwrap(), Added)) {
                break;
            }
        }
        assert!(seen.contains(&change(dir.to_str().unwrap(), Added)), "{seen:?}");
        std::thread::sleep(Duration::from_millis(200));
        std::fs::write(dir.join("later.txt"), "").unwrap();
        while let Ok(changes) = receiver.recv_timeout(Duration::from_secs(3)) {
            seen.extend(changes);
            if seen.iter().any(|change| change.path == dir.join("later.txt")) {
                break;
            }
        }
        assert!(seen.iter().any(|change| change.path == dir.join("later.txt")), "{seen:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// parcelWatcher.test.ts 'deleting watched path without correlation restarts watching'.
    #[test]
    #[cfg_attr(windows, ignore = "skipped on Windows upstream too, flaky there (parcelWatcher.test.ts)")]
    fn a_deleted_folder_is_watched_again_once_it_is_back() {
        let dir = std::env::temp_dir().join(format!("files-watch-deleted-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (sender, receiver) = channel();
        let mut watcher = Watcher::new(move |changes| sender.send(changes).unwrap()).unwrap();
        watcher.watch(1, &dir, true, &[]).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        let wait_for = |seen: &mut Vec<Change>, wanted: &Change| {
            while !seen.contains(wanted)
                && let Ok(changes) = receiver.recv_timeout(Duration::from_secs(3))
            {
                seen.extend(changes);
            }
            assert!(seen.contains(wanted), "{seen:?}");
        };
        let mut seen = Vec::new();
        std::fs::remove_dir(&dir).unwrap();
        wait_for(&mut seen, &change(dir.to_str().unwrap(), Deleted));
        std::fs::create_dir(&dir).unwrap();
        wait_for(&mut seen, &change(dir.to_str().unwrap(), Added));
        std::thread::sleep(Duration::from_millis(200));
        std::fs::write(dir.join("back.txt"), "").unwrap();
        wait_for(&mut seen, &change(dir.join("back.txt").to_str().unwrap(), Added));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
