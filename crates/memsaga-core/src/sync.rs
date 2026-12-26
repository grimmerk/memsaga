//! Two-way sync: edits made on the repository side reach the live files.
//! Design and the reasons behind each choice: `docs/two-way-sync.md`.
//!
//! - `Incoming`: repository files newer than their live file, each with its
//!   base (the version both sides last agreed on). `.git/memsaga/incoming.json`.
//! - `Guard`: given to the mirror during a sweep. It refuses to overwrite or
//!   delete a file on the incoming list, and detects a hand edit in the clone
//!   before the mirror would overwrite it (step 1b).
//! - `integrate_remote`: fetch and merge origin, record what it changed (1a).
//! - `settle`: the three-way decision per incoming file (step 2).
//! - `check_remote`: the throttled "did origin move?" question the mod asks (3).

use crate::config::{config_path, Config, Root};
use crate::git::Git;
use crate::mirror::{extra_repo_rel, strip_settings};
use crate::restore::{self, Located};
use crate::roots;
use crate::state::{self, Event, State};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Rebuilt by every sweep; in a merge conflict memsaga keeps its own copy.
pub const GENERATED: [&str; 2] = ["index.md", "paths.json"];

const INCOMING: &str = "incoming.json";
const REMOTE_CHECK: &str = "remote-check.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct IncomingEntry {
    /// Blob id of the agreed version; None when the file did not exist then.
    pub base: Option<String>,
    /// Where the newer version came from: `merge <sha>` or `hand edit`.
    pub from: String,
}

/// Repo-relative path -> entry. Sorted, so the file and the reports are stable.
pub type Incoming = BTreeMap<String, IncomingEntry>;

/// The list; empty when there is none. An unreadable list is an error, never
/// an empty one: the list is what keeps a sweep from overwriting the newer
/// repository files on it with stale live copies.
pub fn load_incoming(state: &State) -> Result<Incoming> {
    let path = state.marker(INCOMING);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Incoming::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    serde_json::from_str(&text).with_context(|| {
        format!(
            "{} is not readable as the incoming list; memsaga will not sweep or sync until it is fixed or removed (removing it lets the next sweep overwrite the repository files it listed)",
            path.display()
        )
    })
}

/// Rewrite entries recorded under a memory directory's live name to its
/// home-relative repository name, so the sweep that renames the directory
/// protects and settles the same files. The waiting repository file moves
/// with its entry: the mirror never writes a protected path, and it prunes
/// the old directory, so a file left there would be lost and settle would
/// read the newer version as deleted. When both names have an entry, the
/// old one is kept: its base is the last version the live file agreed with.
/// Entries of a root missing on this machine stay as they are, as the sweep
/// leaves that root's directories (`memory_renames_pending`).
/// The caller holds the sweep lock. True when anything changed.
pub fn rename_incoming(cfg: &Config, incoming: &mut Incoming) -> Result<bool> {
    let repo = &cfg.repo;
    let renamed: Vec<(String, String)> = incoming
        .keys()
        .filter_map(|k| {
            let parts: Vec<&str> = k.splitn(4, '/').collect();
            let here = cfg
                .roots
                .iter()
                .any(|r| r.label == parts[0] && r.path.is_dir());
            if here && parts.len() >= 3 && parts[1] == crate::roots::MEMORY_DIR {
                let name = crate::roots::repo_name_of_slug(parts[2]);
                if name != parts[2] {
                    let mut new = format!("{}/{}/{}", parts[0], parts[1], name);
                    if let Some(rest) = parts.get(3) {
                        new.push('/');
                        new.push_str(rest);
                    }
                    return Some((k.clone(), new));
                }
            }
            None
        })
        .collect();
    for (old, new) in &renamed {
        let (from, to) = (repo.join(old), repo.join(new));
        if from.symlink_metadata().is_ok() && to.symlink_metadata().is_err() {
            if let Some(dir) = to.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::rename(&from, &to).with_context(|| format!("moving {old} to {new}"))?;
        }
        if let Some(e) = incoming.remove(old) {
            incoming.insert(new.clone(), e);
        }
    }
    Ok(!renamed.is_empty())
}

/// Every copy memsaga wrote into the clone and has not committed yet, as
/// repo-relative path -> blob id: a `diff` preview's copies, and a sweep's
/// own copies until its commit. Such a copy is memsaga's own and not a hand
/// edit, even after the live file has changed again (it then equals neither
/// HEAD nor the live file). One record at the point of writing, instead of a
/// rule per way a copy can be left behind. The file keeps the name it got
/// when only a preview wrote it, so a record from an older binary still reads.
const UNCOMMITTED: &str = "preview.json";

/// Repository paths whose live file this machine has had: the mirror found it,
/// or `restore` or a pull wrote it. Per machine, never pushed. A file that is
/// in scope but missing live counts as deleted only when this record has it;
/// otherwise it was simply never here (a fresh clone, a folder another
/// machine added to the config, a link to a tool this machine lacks), and
/// deleting it would delete it on every machine (grimmerk/memsaga#22).
/// A live file that exists now counts as had without being listed (see
/// `Guard::had_live`), so the record starts empty on every machine, an
/// upgraded one included: nothing in the repository says which of its files
/// a machine ever had, and guessing (all of `HEAD`) is the #22 bug again.
const SEEN: &str = "seen.json";

/// The record; empty when there is none yet.
pub fn load_seen(state: &State) -> BTreeSet<String> {
    std::fs::read_to_string(state.marker(SEEN))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// Add repository paths (absolute or repo-relative) to the record. The caller
/// holds the sweep lock.
pub fn mark_seen<P: AsRef<Path>>(cfg: &Config, state: &State, paths: &[P]) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut seen = load_seen(state);
    let before = seen.len();
    for p in paths {
        let p = p.as_ref();
        let rel = p.strip_prefix(&cfg.repo).unwrap_or(p);
        seen.insert(rel.to_string_lossy().to_string());
    }
    if seen.len() == before && state.marker(SEEN).exists() {
        return Ok(());
    }
    state.write_marker(SEEN, &serde_json::to_string(&seen)?)
}

/// Repository files in scope kept because this machine never had them, as
/// the last sweep found them; `memsaga status` lists them.
const ABSENT: &str = "absent.json";

/// Repository links under which the last sweep mirrored nothing, because the
/// live side has a folder there (grimmerk/memsaga#29); `memsaga status` lists
/// them.
const LINK_OVER_FOLDER: &str = "link-over-folder.json";

pub fn load_absent(state: &State) -> Vec<String> {
    load_list(state, ABSENT)
}

pub fn save_absent(state: &State, absent: &[String]) -> Result<()> {
    save_list(state, ABSENT, absent)
}

pub fn load_link_over_folder(state: &State) -> Vec<String> {
    load_list(state, LINK_OVER_FOLDER)
}

pub fn save_link_over_folder(state: &State, links: &[String]) -> Result<()> {
    save_list(state, LINK_OVER_FOLDER, links)
}

fn load_list(state: &State, name: &str) -> Vec<String> {
    std::fs::read_to_string(state.marker(name))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// Written as the last complete mirror found it; removed when empty.
fn save_list(state: &State, name: &str, list: &[String]) -> Result<()> {
    if list.is_empty() {
        state.remove(name);
        return Ok(());
    }
    state.write_marker(name, &serde_json::to_string(list)?)
}

pub fn load_uncommitted(state: &State) -> BTreeMap<String, String> {
    std::fs::read_to_string(state.marker(UNCOMMITTED))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// Add the files the mirror just wrote. A file whose blob cannot be computed
/// loses any older entry, rather than keep one that no longer describes it.
/// The caller holds the sweep lock.
pub fn record_uncommitted(cfg: &Config, state: &State, written: &[PathBuf]) -> Result<()> {
    let written: Vec<(&PathBuf, String)> = written
        .iter()
        .filter_map(|p| {
            let rel = p.strip_prefix(&cfg.repo).ok()?;
            Some((p, rel.to_string_lossy().to_string()))
        })
        .collect();
    if written.is_empty() {
        return Ok(());
    }
    let git = Git::new(&cfg.repo);
    let paths: Vec<&PathBuf> = written.iter().map(|(p, _)| *p).collect();
    let blobs = hash_many(&git, &paths);
    let mut record = load_uncommitted(state);
    for ((_, rel), blob) in written.into_iter().zip(blobs) {
        match blob {
            Some(b) => record.insert(rel, b),
            None => record.remove(&rel),
        };
    }
    save_uncommitted(state, &record)
}

/// Replace the record. The caller holds the sweep lock.
pub(crate) fn save_uncommitted(state: &State, record: &BTreeMap<String, String>) -> Result<()> {
    if record.is_empty() {
        state.remove(UNCOMMITTED);
        return Ok(());
    }
    state.write_marker(UNCOMMITTED, &serde_json::to_string_pretty(record)?)
}

/// A sweep has committed every copy memsaga wrote (or kept a hand edit made
/// since): the record has done its job. Called only after the commit, so a
/// sweep that fails or is stopped half-way leaves the record for the next
/// one. The caller holds the sweep lock.
pub fn clear_uncommitted(state: &State) {
    state.remove(UNCOMMITTED);
}

/// Does the clone's `rel` hold exactly what memsaga wrote there and has not
/// committed? Content alone decides: a file byte-for-byte equal to
/// memsaga's own copy carries nothing that could tell a hand edit apart, and
/// treating it as memsaga's keeps a `touch` or `git stash pop` from looking
/// like an edit.
fn is_uncommitted_copy(
    record: &BTreeMap<String, String>,
    rel: &str,
    blob: Option<&String>,
) -> bool {
    blob.is_some() && record.get(rel) == blob
}

/// The caller holds the sweep lock. An empty list removes the file.
pub fn save_incoming(state: &State, incoming: &Incoming) -> Result<()> {
    if incoming.is_empty() {
        state.remove(INCOMING);
        return Ok(());
    }
    state.write_marker(INCOMING, &serde_json::to_string_pretty(incoming)?)
}

/// Where the live copy of a repository file is.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// Inside a root (`claude/…`, `claude-work/…`).
    Root(Located),
    /// memsaga's own config file, or one `extra_files` entry.
    Exact(PathBuf),
}

impl Target {
    pub fn live(&self) -> &Path {
        match self {
            Target::Root(l) => &l.live,
            Target::Exact(p) => p,
        }
    }
}

/// `cfg` with the scope of the mirrored config file as this merge left it.
/// When a merge brings both a config that widens the scope and a file only
/// the new scope covers, choosing the incoming files with the old scope would
/// leave that file out for good: never written live, and, with the new config
/// loaded, missing here (grimmerk/memsaga#22). Repository location and roots
/// stay this machine's own.
pub(crate) fn scope_after_merge(cfg: &Config, changed: &[String]) -> Config {
    let mut next = cfg.clone();
    if !changed.iter().any(|f| f == "memsaga/config.toml") {
        return next;
    }
    let Ok(text) = std::fs::read_to_string(cfg.repo.join("memsaga/config.toml")) else {
        return next;
    };
    let Ok(merged) = toml::from_str::<Config>(&text) else {
        return next;
    };
    next.files = merged.files;
    next.dirs = merged.dirs;
    next.extra_files = merged.extra_files;
    next.memory = merged.memory;
    next.exclude = merged.exclude;
    next.exclude_projects = merged.exclude_projects;
    next.exclude_paths = merged.exclude_paths;
    next
}

/// The live location of `repo_rel`, or None for a file that has no live side
/// (`companion/`, `manual/`, the generated index) or is out of scope.
pub fn live_target(cfg: &Config, repo_rel: &str) -> Option<Target> {
    if GENERATED.contains(&repo_rel) {
        return None;
    }
    if repo_rel == "memsaga/config.toml" {
        return Some(Target::Exact(config_path()));
    }
    if repo_rel.starts_with("extra/") {
        return cfg
            .extra_files()
            .into_iter()
            .find(|f| extra_repo_rel(f) == Path::new(repo_rel))
            .map(Target::Exact);
    }
    let label = repo_rel.split('/').next()?;
    if !cfg.roots.iter().any(|r| r.label == label) {
        return None;
    }
    restore::locate(cfg, repo_rel).ok().map(Target::Root)
}

/// The live file as the mirror would store it (`settings.json` without its
/// volatile keys). None when it does not exist or is not a regular file.
pub fn mirror_form(cfg: &Config, target: &Target) -> Option<Vec<u8>> {
    let live = target.live();
    let meta = std::fs::symlink_metadata(live).ok()?;
    if !meta.is_file() {
        return None;
    }
    let bytes = std::fs::read(live).ok()?;
    if is_root_settings(cfg, target) {
        if let Some(s) = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|t| strip_settings(t, &cfg.settings_ignore_keys))
        {
            return Some(s.into_bytes());
        }
    }
    Some(bytes)
}

fn is_root_settings(cfg: &Config, target: &Target) -> bool {
    match target {
        Target::Root(l) => {
            !cfg.settings_ignore_keys.is_empty()
                && l.repo_rel.iter().count() == 2
                && l.repo_rel.file_name() == Some(OsStr::new("settings.json"))
        }
        Target::Exact(_) => false,
    }
}

/// Blob id of `path` at `rev`, or None when it does not exist there.
fn blob_at(git: &Git, rev: &str, path: &str) -> Option<String> {
    let out = git
        .run(&["rev-parse", "-q", "--verify", &format!("{rev}:{path}")])
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn blob_content(git: &Git, id: &str) -> Option<Vec<u8>> {
    let out = git.run(&["cat-file", "blob", id]).ok()?;
    out.status.success().then_some(out.stdout)
}

/// Blob `id` through the shared `cat-file --batch` process, started on first
/// use; one process per blob only if that process fails.
fn read_blob(git: &Git, cat: &mut Option<crate::git::CatFile>, id: &str) -> Option<Vec<u8>> {
    if cat.is_none() {
        *cat = crate::git::CatFile::new(git).ok();
    }
    if let Some(c) = cat.as_mut() {
        match c.read(id) {
            Ok(found) => return found,
            Err(_) => *cat = None,
        }
    }
    blob_content(git, id)
}

/// `settle` saves the list after this many files, so a hook stopped half-way
/// through a long catch-up keeps what it settled.
const SETTLE_SAVE_EVERY: usize = 500;

/// Most files whose change `settle` computes for a notice (files loaded at
/// session start are always computed).
const SETTLE_DIFFS_MAX: usize = 50;

/// Blob id the file's current bytes would have.
fn hash_of(git: &Git, abs: &Path) -> Option<String> {
    let out = git
        .run_os(&[OsStr::new("hash-object"), OsStr::new("--"), abs.as_os_str()])
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// `hash_of` for many files in one git process (`--stdin-paths`), in order.
/// Falls back to one process per file when the batch cannot be used: a path
/// git would read differently from a line (see `batchable`), or a file that
/// vanished (git then stops at it).
pub(crate) fn hash_many(git: &Git, paths: &[&PathBuf]) -> Vec<Option<String>> {
    if paths.iter().all(|p| batchable(p)) {
        if let Some(ids) = hash_batch(git, paths) {
            return ids.into_iter().map(Some).collect();
        }
    }
    paths.iter().map(|p| hash_of(git, p)).collect()
}

/// Can git read `p` back from one line of `--stdin-paths`? Not with a
/// newline or carriage return in it (git drops a trailing `\r`) or a leading
/// `"` (which it unquotes).
fn batchable(p: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let bytes = p.as_os_str().as_bytes();
    !(bytes.contains(&b'\n') || bytes.contains(&b'\r') || bytes.first() == Some(&b'"'))
}

/// One `git hash-object --stdin-paths` for `paths` (all `batchable`); None
/// when it fails as a whole, never one process per file.
fn hash_batch(git: &Git, paths: &[&PathBuf]) -> Option<Vec<String>> {
    use std::os::unix::ffi::OsStrExt;
    let mut input = Vec::new();
    for p in paths {
        input.extend_from_slice(p.as_os_str().as_bytes());
        input.push(b'\n');
    }
    let out = git
        .run_with_input(&["hash-object", "--stdin-paths"], input)
        .ok()?;
    let ids: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_string)
        .collect();
    (out.status.success() && ids.len() == paths.len()).then_some(ids)
}

/// Handed to the mirror for one sweep (step 1b).
pub struct Guard {
    repo: PathBuf,
    /// Start of the previous sweep: a repo file modified later is a candidate
    /// hand edit (memsaga's own copies carry their source's older mtime).
    since: Option<SystemTime>,
    /// Absolute repo paths on the incoming list: never written or deleted.
    protected: BTreeSet<PathBuf>,
    /// Hand edits found during this sweep: repo-relative path -> base.
    found: RefCell<BTreeMap<String, Option<String>>>,
    /// Keys the mirror drops from `settings.json`, to compare like with like.
    settings_ignore_keys: Vec<String>,
    /// Copies memsaga wrote and has not committed (`load_uncommitted`).
    uncommitted: BTreeMap<String, String>,
    /// Repository paths whose live file this machine has had (`load_seen`).
    seen: BTreeSet<String>,
    /// The roots, to find a repository path's live file (`had_live`).
    roots: Vec<Root>,
    /// Paths a removal was refused for because this machine never had them.
    absent: RefCell<BTreeSet<String>>,
    /// What the reconciled `HEAD` holds, read once at the first candidate
    /// (`at_head`).
    head: std::cell::OnceCell<HeadView>,
    /// The commit `lock_reconciled` reconciled: the baseline, not whatever
    /// `HEAD` is by the time a candidate is checked (a commit made by hand
    /// during the sweep is no copy of memsaga's). None before the first
    /// commit.
    reconciled: Option<String>,
}

/// What the guard compares a candidate with, read once at the first
/// candidate of a sweep: `HEAD`'s blob per path, and the blob of every
/// repository file newer than the last sweep, hashed in one git call. Three
/// git processes for a whole sweep instead of two per candidate (a catch-up
/// of 6,700 merged files took a 735 s sweep). The content is hashed, never
/// taken from git's stat cache, which skips files marked assume-unchanged or
/// skip-worktree; a file whose mtime or size changed after the snapshot (an
/// editor saving it during the sweep) is hashed again when it is checked.
struct HeadView {
    /// None when `git ls-tree` failed: each path is then asked on its own.
    blobs: Option<std::collections::HashMap<String, String>>,
    hashed: std::collections::HashMap<PathBuf, (SystemTime, u64, String)>,
}

impl HeadView {
    fn read(git: &Git, repo: &Path, since: SystemTime, head: &str) -> HeadView {
        let blobs = git
            .run_ok(&["ls-tree", "-r", "-z", "--full-tree", head])
            .ok()
            .map(|ids| {
                ids.split('\0')
                    .filter_map(|l| {
                        let (meta, path) = l.split_once('\t')?;
                        let mut parts = meta.split_whitespace();
                        let (_, kind, id) = (parts.next(), parts.next()?, parts.next()?);
                        (kind == "blob").then(|| (path.to_string(), id.to_string()))
                    })
                    .collect()
            });
        let newer: Vec<(PathBuf, SystemTime, u64)> = walkdir::WalkDir::new(repo)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| e.file_name() != ".git")
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file())
            .filter_map(|e| {
                let m = e.metadata().ok()?;
                let t = m.modified().ok()?;
                (t > since).then(|| (e.into_path(), t, m.len()))
            })
            .collect();
        // One batch for the paths git can read from a line; a path it cannot,
        // or a batch that fails (a file removed meanwhile), is left out and
        // hashed on its own if the guard ever asks about it. Never one
        // process per file for the whole repository.
        let batch: Vec<&(PathBuf, SystemTime, u64)> =
            newer.iter().filter(|(p, _, _)| batchable(p)).collect();
        let paths: Vec<&PathBuf> = batch.iter().map(|(p, _, _)| p).collect();
        let hashed = hash_batch(git, &paths)
            .map(|ids| {
                batch
                    .iter()
                    .zip(ids)
                    .map(|((p, t, len), id)| (p.clone(), (*t, *len, id)))
                    .collect()
            })
            .unwrap_or_default();
        HeadView { blobs, hashed }
    }
}

impl Guard {
    /// `locked` proves the caller holds the sweep lock with the recorded
    /// head equal to `HEAD`: the guard's "equal to `HEAD` means memsaga's own
    /// copy" holds only for that commit, which is the guard's baseline.
    pub fn new(
        cfg: &Config,
        since: Option<SystemTime>,
        incoming: &Incoming,
        locked: &crate::recorded::Locked,
    ) -> Guard {
        Guard {
            repo: cfg.repo.clone(),
            since,
            protected: incoming.keys().map(|k| cfg.repo.join(k)).collect(),
            found: RefCell::new(BTreeMap::new()),
            settings_ignore_keys: cfg.settings_ignore_keys.clone(),
            uncommitted: load_uncommitted(&State::new(cfg.state_dir())),
            seen: load_seen(&State::new(cfg.state_dir())),
            roots: cfg.roots.clone(),
            absent: RefCell::new(BTreeSet::new()),
            head: std::cell::OnceCell::new(),
            reconciled: locked.head().map(str::to_string),
        }
    }

    /// `HEAD`'s blob for `rel`, and the blob the repository file `dst` holds
    /// now.
    fn at_head(&self, git: &Git, rel: &str, dst: &Path) -> (Option<String>, Option<String>) {
        let since = self.since.unwrap_or(SystemTime::UNIX_EPOCH);
        let head = self.reconciled.as_deref().unwrap_or("HEAD");
        let view = self
            .head
            .get_or_init(|| HeadView::read(git, &self.repo, since, head));
        let base = match &view.blobs {
            Some(map) => map.get(rel).cloned(),
            None => blob_at(git, head, rel),
        };
        // The file as it is now, read after the view: a write during the
        // view's batch hash (the first candidate's) fails the check and is
        // hashed again instead of matching the snapshot.
        let fresh = std::fs::symlink_metadata(dst).ok();
        let now = match (view.hashed.get(dst), fresh) {
            (Some((t, len, id)), Some(m)) if m.modified().ok() == Some(*t) && m.len() == *len => {
                Some(id.clone())
            }
            _ => hash_of(git, dst),
        };
        (base, now)
    }

    /// Has this machine had the live file of repository path `rel`? Listed in
    /// the record, or there now: a copy removed while its live file exists
    /// (an `exclude` added later) is no file this machine lacks.
    fn had_live(&self, rel: &str) -> bool {
        if self.seen.contains(rel) {
            return true;
        }
        let rel = Path::new(rel);
        let mut comps = rel.components();
        let Some(label) = comps.next() else {
            return false;
        };
        self.roots
            .iter()
            .find(|r| Path::new(&r.label) == Path::new(label.as_os_str()))
            .is_some_and(|r| {
                let live = r.path.join(roots::live_rel_of_repo(comps.as_path()));
                live.symlink_metadata().is_ok()
            })
    }

    /// May the mirror replace the repository file `dst` with the content of
    /// `src` (None when deleting or linking)?
    pub fn allows_write(&self, dst: &Path, src: Option<&Path>) -> bool {
        if self.protected.contains(dst) {
            return false;
        }
        let Ok(meta) = std::fs::symlink_metadata(dst) else {
            return true; // nothing there yet
        };
        if !meta.is_file() {
            return true;
        }
        // Fast path: not modified since the last sweep began, so not a hand
        // edit. The first candidate of a sweep costs three git calls (the
        // HEAD view), a later one none unless it changed since.
        // No sweep yet (a fresh clone): every file is a candidate, so a
        // hand edit made before the first sweep is protected too.
        let since = self.since.unwrap_or(SystemTime::UNIX_EPOCH);
        match meta.modified() {
            Ok(t) if t > since => {}
            _ => return true,
        }
        let Ok(rel) = dst.strip_prefix(&self.repo) else {
            return true;
        };
        let rel = rel.to_string_lossy().to_string();
        let git = Git::new(&self.repo);
        let (base, now) = self.at_head(&git, &rel, dst);
        if base.is_some() && base == now {
            return true; // equal to what memsaga committed (or recorded)
        }
        if is_uncommitted_copy(&self.uncommitted, &rel, now.as_ref()) {
            return true; // memsaga's own uncommitted copy (a preview, a stopped sweep)
        }
        if src.is_some_and(|s| self.is_mirror_of(dst, s)) {
            return true; // memsaga's own copy, e.g. left by a `diff` preview
        }
        self.found.borrow_mut().insert(rel, base);
        false
    }

    /// Does `dst` hold exactly what the mirror would make of `src`?
    fn is_mirror_of(&self, dst: &Path, src: &Path) -> bool {
        let (Ok(d), Ok(s)) = (std::fs::read(dst), std::fs::read(src)) else {
            return false;
        };
        if d == s {
            return true;
        }
        src.file_name() == Some(OsStr::new("settings.json"))
            && std::str::from_utf8(&s)
                .ok()
                .and_then(|t| strip_settings(t, &self.settings_ignore_keys))
                .is_some_and(|stripped| stripped.as_bytes() == d.as_slice())
    }

    /// Is any repository file at or under `path` on the incoming list?
    pub fn protects_under(&self, path: &Path) -> bool {
        self.protected.iter().any(|p| p.starts_with(path))
    }

    /// May the mirror delete `path` (a file, or a directory and everything
    /// under it)? Refused when any file under it is protected or hand-edited.
    pub fn allows_remove(&self, path: &Path) -> bool {
        self.allows_remove_checked(path, true)
    }

    /// `allows_remove` for a copy that moved within the repository: its live
    /// file is still there under the new path, so whether this machine had
    /// the old path does not matter.
    pub fn allows_remove_moved(&self, path: &Path) -> bool {
        self.allows_remove_checked(path, false)
    }

    fn allows_remove_checked(&self, path: &Path, need_seen: bool) -> bool {
        if self.protected.iter().any(|p| p.starts_with(path)) {
            return false;
        }
        let mut ok = true;
        // A link (the second account's `skills`) is one entry: walkdir would
        // otherwise follow it and check the files of the folder it points at.
        for e in walkdir::WalkDir::new(path)
            .follow_links(false)
            .follow_root_links(false)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file() || e.file_type().is_symlink())
        {
            // Check every file, so each hand edit is recorded (and later
            // brought live, not counted as absent).
            if e.file_type().is_file() && !self.allows_write(e.path(), None) {
                ok = false;
                continue;
            }
            // A path this machine never had live is not a deletion here.
            let rel = e.path().strip_prefix(&self.repo).unwrap_or(e.path());
            let rel = rel.to_string_lossy().to_string();
            if need_seen && !self.had_live(&rel) {
                self.absent.borrow_mut().insert(rel);
                ok = false;
            }
        }
        ok
    }

    /// Paths kept because this machine never had them.
    pub fn take_absent(&self) -> Vec<String> {
        std::mem::take(&mut *self.absent.borrow_mut())
            .into_iter()
            .collect()
    }

    /// Hand edits found, as incoming entries.
    pub fn take_found(&self) -> Vec<(String, Option<String>)> {
        std::mem::take(&mut *self.found.borrow_mut())
            .into_iter()
            .collect()
    }
}

/// Add hand edits to the list. An entry already there keeps its base.
pub fn record_hand_edits(incoming: &mut Incoming, found: Vec<(String, Option<String>)>) -> usize {
    let mut added = 0;
    for (rel, base) in found {
        if let std::collections::btree_map::Entry::Vacant(slot) = incoming.entry(rel) {
            slot.insert(IncomingEntry {
                base,
                from: "hand edit".into(),
            });
            added += 1;
        }
    }
    added
}

/// What `integrate_remote` did.
#[derive(Debug, Default)]
pub struct Integrated {
    /// A merge (or fast-forward) brought commits in.
    pub merged: bool,
    /// Live-mapped files the merge changed, now on the incoming list.
    pub files: Vec<String>,
}

/// The merge stopped on files memsaga will not decide alone.
#[derive(Debug)]
pub struct MergeConflict(pub Vec<String>);

impl std::fmt::Display for MergeConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "origin has commits that conflict with local ones in {}; merge aborted, nothing pushed (resolve in the data repository by hand: git pull, fix, commit)",
            self.0.join(", ")
        )
    }
}

impl std::error::Error for MergeConflict {}

pub fn current_branch(git: &Git) -> Result<String> {
    Ok(git
        .run_ok(&["rev-parse", "--abbrev-ref", "HEAD"])?
        .trim()
        .to_string())
}

/// Step 1a: fetch origin and merge its branch when it has commits we lack.
/// Every file the merge changed that has a live side goes on the incoming
/// list with its pre-merge version as base. Takes the sweep lock.
pub fn integrate_remote(cfg: &Config) -> Result<Integrated> {
    integrate_remote_within(cfg, Duration::from_secs(60))
}

/// How long a hook waits for the sweep lock: well inside the hooks' 30 s
/// timeout, so a busy lock makes the hook skip its pull rather than be killed
/// half-way (Claude Code then runs the tool on the file as it is).
pub const HOOK_LOCK_WAIT: Duration = Duration::from_secs(20);

/// `integrate_remote`, waiting at most `wait` for the sweep lock.
pub fn integrate_remote_within(cfg: &Config, wait: Duration) -> Result<Integrated> {
    let git = Git::new(&cfg.repo);
    let state = State::new(cfg.state_dir());
    if !git.has_remote("origin") {
        return Ok(Integrated::default());
    }
    // Reconciled first: a change of HEAD found now is recorded against the
    // HEAD it moved from, before this merge moves HEAD again.
    let mut locked = crate::recorded::lock_reconciled(cfg, &state, wait)?;
    let branch = current_branch(&git)?;
    git.run_ok(&["fetch", "-q", "origin"])?;
    let remote = format!("origin/{branch}");
    if !git
        .run(&["rev-parse", "-q", "--verify", &remote])?
        .status
        .success()
    {
        return Ok(Integrated::default());
    }
    let behind = !git
        .run(&["merge-base", "--is-ancestor", &remote, "HEAD"])?
        .status
        .success();
    if !behind {
        return Ok(Integrated::default());
    }
    let pre = locked
        .head()
        .context("no commit to merge into")?
        .to_string();
    let message = format!("sync: merge {remote}");
    // A merge started by hand while the fetch ran: leave it alone.
    if let Some(reason) = crate::recorded::blocker(cfg) {
        bail!(reason);
    }
    // Unresolved conflicts (a `git stash pop` by hand): git refuses the
    // merge anyway, before touching anything; this only names the reason
    // in memsaga's words (a hook's log, `pull --json`'s merge_error).
    crate::recorded::check_no_conflicts(cfg, &git)?;
    let merge = git.run(&["merge", "--no-edit", "-q", "-m", &message, &remote])?;
    if !merge.status.success() {
        let conflicted: Vec<String> = git
            .run_ok(&["diff", "--name-only", "-z", "--diff-filter=U"])
            .unwrap_or_default()
            .split('\0')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        let only_generated =
            !conflicted.is_empty() && conflicted.iter().all(|f| GENERATED.contains(&f.as_str()));
        if only_generated {
            let resolve = || -> Result<()> {
                let mut args = vec!["checkout", "--ours", "--"];
                args.extend(conflicted.iter().map(String::as_str));
                git.run_ok(&args)?;
                let mut args = vec!["add", "--"];
                args.extend(conflicted.iter().map(String::as_str));
                git.run_ok(&args)?;
                git.run_ok(&["commit", "-q", "--no-edit"])?;
                Ok(())
            };
            if let Err(e) = resolve() {
                // Never leave the repository mid-merge: every later sweep
                // would fail on it.
                let _ = git.run(&["merge", "--abort"]);
                return Err(e.context("resolving a conflict in generated files"));
            }
        } else {
            let _ = git.run(&["merge", "--abort"]);
            if conflicted.is_empty() {
                bail!(
                    "git merge {remote} failed: {}",
                    String::from_utf8_lossy(&merge.stderr).trim()
                );
            }
            return Err(MergeConflict(conflicted).into());
        }
    }
    let merged = git
        .commit_of("HEAD")?
        .context("reading HEAD after the merge")?;
    // Something outside memsaga moved HEAD in the moment since the merge:
    // listing `pre..merged` would read what it dropped as deletions from
    // origin. Nothing is recorded; the next run reconciles from `pre`.
    if !git.is_ancestor(&pre, &merged)? {
        bail!(
            "HEAD moved to {} right after the merge, to a commit that does not contain {}; nothing recorded, the next sweep or sync takes it from there",
            &merged[..8.min(merged.len())],
            &pre[..8.min(pre.len())]
        );
    }
    let head = git.head_short()?;
    // One `git diff --raw` for the whole merge (B's catch-up of ~6,700 files
    // cost one git process per file, and the hook was stopped half-way).
    let mut incoming = load_incoming(&state)?;
    let moved = crate::recorded::record_moves(
        cfg,
        &state,
        &git,
        &mut incoming,
        &pre,
        &pre,
        &merged,
        &format!("merge {head}"),
    )?;
    let files = moved.changed;
    // The list first, then the record: stopped in between, the next run
    // finds HEAD unrecorded and records the same files again.
    save_incoming(&state, &incoming)?;
    locked.advance_to(&git, &merged)?;
    mark_integrated(&state);
    state.append_event(&Event {
        ts: state::now_rfc3339(),
        kind: "merge".into(),
        event: "sync".into(),
        files: files.clone(),
        sha: head,
        message: format!("merged {remote}"),
        ..Default::default()
    })?;
    Ok(Integrated {
        merged: true,
        files,
    })
}

/// How `settle` left one file.
#[derive(Debug, Default, Serialize)]
pub struct Settled {
    /// The repository version was written to the live file.
    pub written: Vec<String>,
    /// Both sides changed different lines; the merged text was written.
    pub merged: Vec<String>,
    /// The repository deleted it and the live file was unchanged: deleted.
    pub deleted: Vec<String>,
    /// Already equal on both sides.
    pub in_step: Vec<String>,
    /// Both sides changed the same lines (or not text): left as they are.
    pub conflicts: Vec<String>,
    /// Not decided now, with the reason (no live location on this machine,
    /// a symlink, an error).
    pub skipped: Vec<(String, String)>,
    /// For each written, merged or deleted file: the change to the live file
    /// as changed lines (`-old` / `+new`), for the notice.
    pub diffs: BTreeMap<String, String>,
}

/// `--take`: settle one file by picking a side.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Take {
    Live,
    Repo,
}

/// Step 2: decide every incoming file (docs/two-way-sync.md, diagram D2).
/// Takes the sweep lock; writes live files atomically.
pub fn settle(cfg: &Config, take: Option<(Take, &str)>) -> Result<Settled> {
    settle_within(cfg, take, Duration::from_secs(60))
}

/// `settle`, waiting at most `wait` for the sweep lock.
pub fn settle_within(cfg: &Config, take: Option<(Take, &str)>, wait: Duration) -> Result<Settled> {
    let git = Git::new(&cfg.repo);
    let state = State::new(cfg.state_dir());
    let _locked = crate::recorded::lock_reconciled(cfg, &state, wait)?;
    // A conflicted repository file would be written live, markers and all.
    crate::recorded::check_no_conflicts(cfg, &git)?;
    let mut incoming = load_incoming(&state)?;
    let mut out = Settled::default();
    let take = match take {
        Some((side, path)) => {
            let rel = repo_rel_of_input(cfg, path)?;
            if !incoming.contains_key(&rel) {
                bail!("{rel} is not waiting to be synced");
            }
            Some((side, rel))
        }
        None => None,
    };
    let keys: Vec<String> = incoming.keys().cloned().collect();
    // Base versions are read through one `git cat-file --batch` process.
    let mut ctx = SettleCtx { cat: None };
    for (i, rel) in keys.into_iter().enumerate() {
        // Progress survives a hook stopped half-way through a long catch-up;
        // what was written is recorded as had first, or a file deleted live
        // before the next sweep would read as one this machine never had.
        if i > 0 && i % SETTLE_SAVE_EVERY == 0 {
            mark_had(cfg, &state, &out)?;
            save_incoming(&state, &incoming)?;
        }
        let entry = incoming[&rel].clone();
        let target = live_target(cfg, &rel);
        let before = target.as_ref().and_then(|t| mirror_form(cfg, t));
        match settle_one(cfg, &git, &state, &mut ctx, &rel, &entry, take.as_ref()) {
            Ok(Outcome::Done(kind)) => {
                incoming.remove(&rel);
                // A notice quotes a few files; one `git diff` per file for a
                // catch-up of thousands would not fit in a hook's time limit.
                if !matches!(kind, Done::InStep)
                    && (out.diffs.len() < SETTLE_DIFFS_MAX || loaded_at_start(&rel))
                {
                    let after = target.as_ref().and_then(|t| mirror_form(cfg, t));
                    out.diffs.insert(
                        rel.clone(),
                        changed_lines(&state, before.as_deref(), after.as_deref()),
                    );
                }
                match kind {
                    Done::Written => out.written.push(rel),
                    Done::Merged => out.merged.push(rel),
                    Done::Deleted => out.deleted.push(rel),
                    Done::InStep => out.in_step.push(rel),
                }
            }
            Ok(Outcome::Conflict) => out.conflicts.push(rel),
            Ok(Outcome::Skip(why)) => out.skipped.push((rel, why)),
            Err(e) => out.skipped.push((rel, format!("{e:#}"))),
        }
    }
    mark_had(cfg, &state, &out)?;
    save_incoming(&state, &incoming)?;
    if !(out.written.is_empty()
        && out.merged.is_empty()
        && out.deleted.is_empty()
        && out.in_step.is_empty())
    {
        // Entries left the list: if the same path waits again later, the
        // reporter must announce it again (its memory is the set of paths).
        state.remove("incoming-reported");
    }
    let touched: Vec<String> = out
        .written
        .iter()
        .chain(&out.merged)
        .chain(&out.deleted)
        .cloned()
        .collect();
    if !touched.is_empty() {
        // The live side changed: the next Stop sweeps and commits it.
        state.write_dirty(&format!(
            "{} sync {} files",
            state::now_rfc3339(),
            touched.len()
        ))?;
        state.append_event(&Event {
            ts: state::now_rfc3339(),
            kind: "pull".into(),
            event: "sync".into(),
            files: touched,
            message: format!(
                "{} written, {} merged, {} deleted, {} conflicts",
                out.written.len(),
                out.merged.len(),
                out.deleted.len(),
                out.conflicts.len()
            ),
            ..Default::default()
        })?;
    }
    Ok(out)
}

/// What a pull wrote, this machine has had (written once, not per file).
fn mark_had(cfg: &Config, state: &State, out: &Settled) -> Result<()> {
    let had: Vec<PathBuf> = out
        .written
        .iter()
        .chain(&out.merged)
        .map(|r| cfg.repo.join(r))
        .collect();
    mark_seen(cfg, state, &had)
}

enum Done {
    Written,
    Merged,
    Deleted,
    InStep,
}

enum Outcome {
    Done(Done),
    Conflict,
    Skip(String),
}

/// What one `settle` shares across its files.
struct SettleCtx {
    /// Base versions, through one `git cat-file --batch` process.
    cat: Option<crate::git::CatFile>,
}

fn settle_one(
    cfg: &Config,
    git: &Git,
    state: &State,
    ctx: &mut SettleCtx,
    rel: &str,
    entry: &IncomingEntry,
    take: Option<&(Take, String)>,
) -> Result<Outcome> {
    let Some(target) = live_target(cfg, rel) else {
        return Ok(Outcome::Skip("no live location on this machine".into()));
    };
    if let Target::Root(loc) = &target {
        let root_exists = cfg
            .roots
            .iter()
            .any(|r| loc.live.starts_with(&r.path) && r.path.is_dir());
        if !root_exists {
            return Ok(Outcome::Skip(
                "its root does not exist on this machine".into(),
            ));
        }
    }
    // Inside a git repository of its own here (one that became one after
    // the entry was recorded): left alone on both sides, so the entry goes.
    if crate::recorded::in_nested_live(cfg, &target) {
        return Ok(Outcome::Done(Done::InStep));
    }
    let repo_path = cfg.repo.join(rel);
    // Under a link in the repository the "repository file" is whatever the
    // link points at, often a live file (grimmerk/memsaga#29).
    if roots::link_above(&cfg.repo, &repo_path).is_some() {
        // `--take live` writes nothing and only drops the entry, so it is
        // the way out of one left by an older version.
        if let Some((Take::Live, which)) = take {
            if which == rel {
                return Ok(Outcome::Done(Done::InStep));
            }
        }
        return Ok(Outcome::Skip("inside a link in the repository".into()));
    }
    // Absent only when the file system says so: another error must not read
    // as a deletion from the repository, which would delete the live file.
    let repo_meta = match std::fs::symlink_metadata(&repo_path) {
        Ok(m) => Some(m),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("reading {}", repo_path.display())),
    };
    if repo_meta.as_ref().is_some_and(|m| !m.is_file()) {
        return Ok(Outcome::Skip("not a regular file in the repository".into()));
    }
    if std::fs::symlink_metadata(target.live()).is_ok_and(|m| !m.is_file()) {
        return Ok(Outcome::Skip("the live path is not a regular file".into()));
    }
    let r = repo_meta.map(|_| std::fs::read(&repo_path)).transpose()?;
    let l = mirror_form(cfg, &target);
    if let Some((side, which)) = take {
        if which == rel {
            return match side {
                Take::Live => Ok(Outcome::Done(Done::InStep)),
                Take::Repo => apply(cfg, &target, &repo_path, r.as_deref()),
            };
        }
    }
    if l == r {
        // Same text; the mode may still differ (a `chmod +x` committed
        // elsewhere): give the live file the repository's executable bit.
        let live = target.live();
        if r.is_some() && live.exists() && executable(live) != executable(&repo_path) {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(live)?.permissions().mode() & 0o777;
            let mode = if executable(&repo_path) {
                mode | 0o111
            } else {
                mode & !0o111
            };
            std::fs::set_permissions(live, std::fs::Permissions::from_mode(mode))?;
            return Ok(Outcome::Done(Done::Written));
        }
        return Ok(Outcome::Done(Done::InStep));
    }
    let b = match &entry.base {
        Some(id) => Some(read_blob(git, &mut ctx.cat, id).context("reading the base version")?),
        None => None,
    };
    if l == b {
        return apply(cfg, &target, &repo_path, r.as_deref());
    }
    // Missing here. Changed elsewhere: the edit wins over a deletion here
    // (written, as a new file is; delete it again if that was meant), whether
    // this machine ever had the file or not. Unchanged elsewhere: only the
    // deletion here is left, and the next sweep takes it as it takes any
    // live deletion (committed when this machine had the file, else kept
    // and listed as absent, §4 of docs/two-way-sync.md).
    if l.is_none()
        && matches!(std::fs::symlink_metadata(target.live()), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
    {
        if r == b {
            return Ok(Outcome::Done(Done::InStep));
        }
        if r.is_some() {
            return apply(cfg, &target, &repo_path, r.as_deref());
        }
    }
    // Both sides changed: a line merge when all three are text.
    let (Some(l), Some(r)) = (l, r) else {
        return Ok(Outcome::Conflict);
    };
    let b = b.unwrap_or_default();
    if [&l, &r, &b].iter().any(|v| v.contains(&0)) {
        return Ok(Outcome::Conflict);
    }
    let union = rel.ends_with("/MEMORY.md") || rel == "MEMORY.md";
    match merge_text(&cfg.repo, state, &l, &b, &r, union)? {
        Some(merged) => {
            write_live(cfg, &target, &merged, executable(&repo_path))?;
            Ok(Outcome::Done(Done::Merged))
        }
        None => Ok(Outcome::Conflict),
    }
}

/// Make the live file equal the repository file (or delete it).
fn apply(cfg: &Config, target: &Target, repo_path: &Path, r: Option<&[u8]>) -> Result<Outcome> {
    match r {
        Some(bytes) => {
            write_live(cfg, target, bytes, executable(repo_path))?;
            Ok(Outcome::Done(Done::Written))
        }
        None => {
            let live = target.live();
            if let Target::Root(_) = target {
                restore::verify_destination(cfg, live)?;
            }
            if std::fs::symlink_metadata(live).is_ok() {
                std::fs::remove_file(live)
                    .with_context(|| format!("deleting {}", live.display()))?;
            }
            Ok(Outcome::Done(Done::Deleted))
        }
    }
}

fn executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
}

/// Atomically replace the live file with `content` (in mirror form: the live
/// `settings.json` keeps its own volatile keys).
fn write_live(cfg: &Config, target: &Target, content: &[u8], executable: bool) -> Result<()> {
    let (dest, content) = match target {
        Target::Root(loc) => {
            let dest = restore::verify_destination(cfg, &loc.live)?;
            let content = if is_root_settings(cfg, target) {
                restore::with_live_ignored_keys(cfg, loc, content.to_vec())
            } else {
                content.to_vec()
            };
            (dest, content)
        }
        Target::Exact(p) => (p.clone(), content.to_vec()),
    };
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = dest.with_file_name(format!(
        ".{}.memsaga-sync-{}",
        dest.file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default(),
        std::process::id()
    ));
    std::fs::write(&tmp, &content).with_context(|| format!("writing {}", tmp.display()))?;
    {
        use std::os::unix::fs::PermissionsExt;
        // Keep a private file private: start from the current live mode, or
        // for a new file from the temp file's, which honours the umask.
        let mode = std::fs::metadata(&dest)
            .or_else(|_| std::fs::metadata(&tmp))
            .map(|m| m.permissions().mode() & 0o777)
            .unwrap_or(0o600);
        // Executable where readable, so a private script stays private.
        let mode = if executable {
            mode | ((mode & 0o444) >> 2)
        } else {
            mode & !0o111
        };
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
    }
    std::fs::rename(&tmp, &dest).with_context(|| format!("writing {}", dest.display()))?;
    Ok(())
}

/// The lines that differ between `old` and `new` (absent = empty), as
/// `-line` / `+line` without diff headers or context: what a notice shows.
fn changed_lines(state: &State, old: Option<&[u8]>, new: Option<&[u8]>) -> String {
    if new.is_none() {
        return "(deleted)".into();
    }
    let pid = std::process::id();
    let a = state.marker(&format!("diff-old-{pid}"));
    let b = state.marker(&format!("diff-new-{pid}"));
    if std::fs::write(&a, old.unwrap_or_default()).is_err()
        || std::fs::write(&b, new.unwrap_or_default()).is_err()
    {
        return String::new();
    }
    let out = std::process::Command::new("git")
        .args(["diff", "--no-index", "--no-color", "-U0", "--"])
        .arg(&a)
        .arg(&b)
        .output();
    let _ = std::fs::remove_file(&a);
    let _ = std::fs::remove_file(&b);
    let Ok(out) = out else {
        return String::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| {
            (l.starts_with('+') || l.starts_with('-'))
                && !l.starts_with("+++")
                && !l.starts_with("---")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `git merge-file`: Some(merged text) when the two sides changed different
/// lines, None on overlapping edits.
fn merge_text(
    repo: &Path,
    state: &State,
    live: &[u8],
    base: &[u8],
    other: &[u8],
    union: bool,
) -> Result<Option<Vec<u8>>> {
    state.ensure()?;
    let pid = std::process::id();
    let paths = ["live", "base", "repo"].map(|n| state.marker(&format!("merge-{n}-{pid}")));
    for (p, bytes) in paths.iter().zip([live, base, other]) {
        std::fs::write(p, bytes)?;
    }
    let mut cmd = std::process::Command::new("git");
    cmd.arg("-C").arg(repo).arg("merge-file").arg("-p");
    if union {
        cmd.arg("--union");
    }
    let out = cmd.args(&paths).output();
    for p in &paths {
        let _ = std::fs::remove_file(p);
    }
    let out = out.context("running git merge-file")?;
    // Exit 0: clean; >0: number of conflicts; <0 (shown as >127): error.
    match out.status.code() {
        Some(0) => Ok(Some(out.stdout)),
        Some(n) if (1..=127).contains(&n) => Ok(None),
        _ => bail!(
            "git merge-file failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ),
    }
}

/// Before reading or writing one file: if its repository copy was edited by
/// hand since the last sweep and is not yet on the incoming list, add it
/// (base = HEAD). Returns whether the file is on the list afterwards.
/// Takes the sweep lock.
pub fn note_hand_edit(cfg: &Config, repo_rel: &str) -> Result<bool> {
    let git = Git::new(&cfg.repo);
    let state = State::new(cfg.state_dir());
    let locked = crate::recorded::lock_reconciled(cfg, &state, HOOK_LOCK_WAIT)?;
    let mut incoming = load_incoming(&state)?;
    if incoming.contains_key(repo_rel) {
        return Ok(true);
    }
    let path = cfg.repo.join(repo_rel);
    if !std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
        return Ok(false);
    }
    // The reconciled commit, not the HEAD of the moment: a commit made by
    // hand since the lock is no copy of memsaga's.
    let base = locked.head().and_then(|head| blob_at(&git, head, repo_rel));
    let now = hash_of(&git, &path);
    if base.is_some() && base == now {
        return Ok(false);
    }
    // What memsaga wrote and has not committed (a preview, a stopped sweep):
    // its own copy, however the live file moved on.
    if is_uncommitted_copy(&load_uncommitted(&state), repo_rel, now.as_ref()) {
        return Ok(false);
    }
    // Equal to the live file: a sweep that stopped before committing, not an edit.
    if let Some(t) = live_target(cfg, repo_rel) {
        if mirror_form(cfg, &t).as_deref() == std::fs::read(&path).ok().as_deref() {
            return Ok(false);
        }
    }
    record_hand_edits(&mut incoming, vec![(repo_rel.to_string(), base)]);
    save_incoming(&state, &incoming)?;
    Ok(true)
}

/// A repo-relative path, a live path or `~/…`, to its repo-relative form.
pub fn repo_rel_of_input(cfg: &Config, input: &str) -> Result<String> {
    if input == "memsaga/config.toml"
        || (input.starts_with("extra/")
            && cfg
                .extra_files()
                .iter()
                .any(|f| extra_repo_rel(f) == Path::new(input)))
    {
        return Ok(input.to_string());
    }
    let p = crate::config::expand_tilde(input);
    if p == config_path() {
        return Ok("memsaga/config.toml".into());
    }
    if p.is_absolute() {
        if let Some(f) = cfg.extra_files().into_iter().find(|f| *f == p) {
            return Ok(extra_repo_rel(&f).to_string_lossy().to_string());
        }
        if let Ok(rel) = p.strip_prefix(&cfg.repo) {
            return Ok(rel.to_string_lossy().to_string());
        }
    }
    Ok(restore::locate(cfg, input)?
        .repo_rel
        .to_string_lossy()
        .to_string())
}

/// What the throttled remote check knows.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct RemoteCheck {
    /// Unix seconds of the last question to origin.
    pub checked_at: u64,
    /// Origin's branch head as last seen.
    pub remote_sha: String,
    /// ETag of the GitHub API answer, for a 304 next time.
    #[serde(default)]
    pub etag: String,
    /// "github-api" or "ls-remote".
    #[serde(default)]
    pub via: String,
    /// Origin has commits the local branch lacks.
    pub moved: bool,
    /// Live-mapped files those commits change: (repo-relative, live path).
    pub changed: Vec<(String, String)>,
    /// The local branch this answer is about; another branch makes it stale.
    #[serde(default)]
    pub branch: String,
}

/// git options that abort an HTTPS transfer stalled below 1 KB/s for 10 s, so
/// a hanging origin cannot hold a hook past its 30 s timeout.
const LOW_SPEED: [&str; 4] = [
    "-c",
    "http.lowSpeedLimit=1000",
    "-c",
    "http.lowSpeedTime=10",
];

/// Step 3's question, throttled across every session on the machine: when
/// another check ran less than `max_age` ago its answer is reused. Otherwise
/// origin's branch head is read (GitHub API with an ETag, else
/// `git ls-remote`), fetched when it is new, and the changed files listed.
pub fn check_remote(cfg: &Config, max_age: Duration) -> Result<RemoteCheck> {
    let git = Git::new(&cfg.repo);
    let state = State::new(cfg.state_dir());
    let cached: RemoteCheck = std::fs::read_to_string(state.marker(REMOTE_CHECK))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let branch = current_branch(&git).unwrap_or_default();
    if cached.checked_at > 0
        && cached.branch == branch
        && now.saturating_sub(cached.checked_at) < max_age.as_secs()
    {
        return Ok(cached);
    }
    if !git.has_remote("origin") {
        return Ok(RemoteCheck::default());
    }
    let (remote_sha, etag, via) = match github_head(&git, &branch, &cached) {
        Some(found) => found,
        None => {
            let reference = format!("refs/heads/{branch}");
            match git.run_ok(&[&LOW_SPEED[..], &["ls-remote", "origin", &reference]].concat()) {
                Ok(out) => {
                    let sha = out
                        .split_whitespace()
                        .next()
                        .unwrap_or_default()
                        .to_string();
                    (sha, String::new(), "ls-remote".to_string())
                }
                Err(e) => {
                    // Origin unreachable: this round says "not moved", so no
                    // hook fails or waits on it; the next window asks again.
                    state.log(&format!("remote check: ls-remote failed: {e:#}"));
                    let check = RemoteCheck {
                        checked_at: now,
                        moved: false,
                        changed: Vec::new(),
                        branch,
                        ..cached
                    };
                    state.write_marker(REMOTE_CHECK, &serde_json::to_string_pretty(&check)?)?;
                    return Ok(check);
                }
            }
        }
    };
    let tracking = format!("origin/{branch}");
    let local_tracking = git
        .run(&["rev-parse", "-q", "--verify", &tracking])
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    if !remote_sha.is_empty() && local_tracking.as_deref() != Some(remote_sha.as_str()) {
        // Origin unreachable for a moment: keep the old tracking ref, so this
        // round says "not moved" instead of failing every hook on the way.
        if let Err(e) = git.run_ok(&[&LOW_SPEED[..], &["fetch", "-q", "origin"]].concat()) {
            state.log(&format!("remote check: fetch failed: {e:#}"));
        }
    }
    let moved = !remote_sha.is_empty()
        && !git
            .run(&["merge-base", "--is-ancestor", &tracking, "HEAD"])?
            .status
            .success();
    let changed = if moved {
        git.run_ok(&["diff", "--name-only", "-z", &format!("HEAD...{tracking}")])?
            .split('\0')
            .filter(|s| !s.is_empty())
            .filter_map(|f| {
                live_target(cfg, f).map(|t| (f.to_string(), t.live().display().to_string()))
            })
            .collect()
    } else {
        Vec::new()
    };
    let check = RemoteCheck {
        checked_at: now,
        remote_sha,
        etag,
        via,
        moved,
        changed,
        branch,
    };
    state.write_marker(REMOTE_CHECK, &serde_json::to_string_pretty(&check)?)?;
    Ok(check)
}

/// Origin's branch head from the GitHub API, when origin is on github.com and
/// `gh` has a token: one request, and a 304 (free, no rate cost) when nothing
/// changed. None means "use git ls-remote instead".
fn github_head(git: &Git, branch: &str, cached: &RemoteCheck) -> Option<(String, String, String)> {
    if std::env::var_os("MEMSAGA_NO_GITHUB_API").is_some() {
        return None;
    }
    let url = git.run_ok(&["remote", "get-url", "origin"]).ok()?;
    let slug = github_slug(url.trim())?;
    let token = std::process::Command::new("gh")
        .args(["auth", "token"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|t| !t.is_empty())?;
    // The token goes in through stdin (`-K -`), never on the command line.
    let mut config = format!("header = \"Authorization: Bearer {token}\"\n");
    if !cached.etag.is_empty() && !cached.remote_sha.is_empty() {
        config.push_str(&format!("header = \"If-None-Match: {}\"\n", cached.etag));
    }
    let mut child = std::process::Command::new("curl")
        .args([
            "-s",
            "-m",
            "5",
            "-D",
            "-",
            "-H",
            "Accept: application/vnd.github.sha",
            "-K",
            "-",
            &format!("https://api.github.com/repos/{slug}/commits/{branch}"),
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    {
        use std::io::Write;
        child.stdin.take()?.write_all(config.as_bytes()).ok()?;
    }
    let out = child.wait_with_output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let (head, body) = text.split_once("\r\n\r\n")?;
    let status = head.lines().next()?.split_whitespace().nth(1)?;
    let etag = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("etag").then(|| v.trim().to_string())
        })
        .unwrap_or_default();
    match status {
        "304" => Some((
            cached.remote_sha.clone(),
            cached.etag.clone(),
            "github-api".into(),
        )),
        "200" => {
            let sha = body.trim().to_string();
            (sha.len() == 40 && sha.chars().all(|c| c.is_ascii_hexdigit()))
                .then(|| (sha, etag, "github-api".into()))
        }
        _ => None,
    }
}

/// `owner/repo` of a github.com remote URL (https or ssh form).
fn github_slug(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://github.com/")
        .or_else(|| url.strip_prefix("git@github.com:"))
        .or_else(|| url.strip_prefix("ssh://git@github.com/"))?;
    let rest = rest.trim_end_matches('/').trim_end_matches(".git");
    let mut parts = rest.split('/');
    let (owner, repo) = (parts.next()?, parts.next()?);
    (parts.next().is_none() && !owner.is_empty() && !repo.is_empty())
        .then(|| format!("{owner}/{repo}"))
}

/// The cached answer of `check_remote`, whatever its age.
fn cached_check(state: &State) -> RemoteCheck {
    std::fs::read_to_string(state.marker(REMOTE_CHECK))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// After a merge: origin's commits are in, so the cached answer no longer
/// says "moved" (otherwise every prompt until the next check would pull).
fn mark_integrated(state: &State) {
    let mut c = cached_check(state);
    if c.checked_at == 0 {
        return;
    }
    c.moved = false;
    c.changed.clear();
    if let Ok(text) = serde_json::to_string_pretty(&c) {
        let _ = state.write_marker(REMOTE_CHECK, &text);
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// How long a check's answer is reused by every session on the machine for
/// reads and prompts: at most one question to origin per minute per machine.
pub const CHECK_MAX_AGE: Duration = Duration::from_secs(60);

/// The same for a Write or Edit of a live-mapped file, which waits for the
/// check: writes are rare, and an edit built on an outdated copy costs a
/// conflict or the other side's change, so the window is kept short.
pub const WRITE_CHECK_MAX_AGE: Duration = Duration::from_secs(10);

/// Start `memsaga pull --check` detached when the cached answer is older than
/// `CHECK_MAX_AGE`, without waiting for it. A marker keeps several sessions
/// from starting one each.
fn refresh_check_in_background(state: &State) {
    let c = cached_check(state);
    if now_secs().saturating_sub(c.checked_at) < CHECK_MAX_AGE.as_secs() {
        return;
    }
    if state
        .mtime("remote-check-started")
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < Duration::from_secs(60))
    {
        return;
    }
    let _ = state.touch("remote-check-started");
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut cmd = std::process::Command::new(exe);
    cmd.args(["pull", "--check"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // SAFETY: setsid only detaches the child from the caller's session; it
    // takes no arguments and touches no shared state.
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let _ = cmd.spawn();
}

/// Merge origin (when it moved) and settle the incoming list: what `memsaga
/// pull` does, inside a hook, so the lock waits are bounded by
/// `HOOK_LOCK_WAIT`. A merge that stops on a conflict is reported, not raised.
pub fn pull_now(cfg: &Config) -> Result<(Option<String>, Settled)> {
    let merge_error = integrate_remote_within(cfg, HOOK_LOCK_WAIT)
        .err()
        .map(|e| format!("{e:#}"));
    Ok((merge_error, settle_within(cfg, None, HOOK_LOCK_WAIT)?))
}

/// Files the session used (Read, Write, Edit), per session id.
fn session_file(state: &State, session: &str) -> Option<PathBuf> {
    let safe: String = session
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    (!safe.is_empty()).then(|| state.marker(&format!("session-files/{safe}")))
}

fn note_session_file(state: &State, session: &str, rel: &str) {
    let Some(p) = session_file(state, session) else {
        return;
    };
    let known = std::fs::read_to_string(&p).unwrap_or_default();
    if known.lines().any(|l| l == rel) {
        return;
    }
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&p)
    {
        let _ = writeln!(f, "{rel}");
    }
}

/// Forget a session's files (SessionEnd).
pub fn forget_session(cfg: &Config, session: &str) {
    if let Some(p) = session_file(&State::new(cfg.state_dir()), session) {
        let _ = std::fs::remove_file(p);
    }
}

/// CLAUDE.md of a root, or a project's MEMORY.md: files Claude Code loads
/// into every session's context without a Read.
fn loaded_at_start(rel: &str) -> bool {
    let parts: Vec<&str> = rel.split('/').collect();
    matches!(
        parts.as_slice(),
        [_, "CLAUDE.md"] | [_, "memory", _, "MEMORY.md"]
    )
}

/// Most changed lines a notice quotes per file; a longer change is named
/// with its size and the model is asked to read the file again.
const NOTICE_DIFF_LINES: usize = 20;

/// The notice for the model: which files changed, what changed in them, and
/// that the current file is the only version that counts from now on (a
/// session that re-read the file once still answered from the copy loaded at
/// start: 2026-10-06).
fn notice(
    cfg: &Config,
    settled: &Settled,
    files: &[String],
    conflicts: &[String],
) -> Option<String> {
    let live = |r: &String| -> String {
        live_target(cfg, r)
            .map(|t| t.live().display().to_string())
            .unwrap_or_else(|| r.clone())
    };
    let mut out = Vec::new();
    for f in files {
        let diff = settled.diffs.get(f).map(String::as_str).unwrap_or_default();
        let lines = diff.lines().count();
        let what = if settled.deleted.contains(f) {
            "It was deleted.".to_string()
        } else if lines == 0 {
            "Read it again to see the change.".to_string()
        } else if lines > NOTICE_DIFF_LINES {
            format!("{lines} lines changed: Read it again before you rely on any part of it.")
        } else {
            format!("What changed (- before, + now):\n{diff}")
        };
        out.push(format!(
            "memsaga: {} was changed elsewhere (another machine, GitHub, or the data repository) and the live file now holds the new text. The copy of it in your context is outdated: from now on the current file is the only version that counts, in answers and in instructions alike. {what}",
            live(f)
        ));
    }
    if !conflicts.is_empty() {
        out.push(format!(
            "memsaga: these files changed both here and elsewhere on the same lines and were left as they are: {}. Tell the user; `memsaga sync` explains how to settle them.",
            conflicts.iter().map(live).collect::<Vec<_>>().join(", ")
        ));
    }
    (!out.is_empty()).then(|| out.join("\n\n"))
}

/// SessionStart (start, `/compact`, `/clear`): CLAUDE.md is already loaded
/// when this runs (measured, docs/two-way-sync.md §7.1), so a pull here
/// updates the files and the returned notice makes the session read them.
pub fn on_session_start(cfg: &Config) -> Result<Option<String>> {
    let state = State::new(cfg.state_dir());
    let check = check_remote(cfg, CHECK_MAX_AGE)?;
    if !check.moved && load_incoming(&state)?.is_empty() && !crate::recorded::unrecorded_move(cfg) {
        return Ok(None);
    }
    let (_, settled) = pull_now(cfg)?;
    let files: Vec<String> = changed_files(&settled)
        .into_iter()
        .filter(|f| loaded_at_start(f))
        .collect();
    Ok(notice(cfg, &settled, &files, &settled.conflicts))
}

/// UserPromptSubmit: once per turn, bring in what origin or a hand edit
/// changed, and name the files this session already used.
pub fn on_prompt(cfg: &Config, session: &str, transcript: &Path) -> Result<Option<String>> {
    let state = State::new(cfg.state_dir());
    refresh_check_in_background(&state);
    // A change of HEAD memsaga did not record (a `git pull` by hand in the
    // data repository) is brought in like a change from origin.
    if !cached_check(&state).moved
        && load_incoming(&state)?.is_empty()
        && !crate::recorded::unrecorded_move(cfg)
    {
        return Ok(None);
    }
    let (_, settled) = pull_now(cfg)?;
    let used: BTreeSet<String> = session_file(&state, session)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    let changed = changed_files(&settled);
    // Files read through Bash (`cat`, `sed`) never pass the Read hook; the
    // transcript names them. Searched only when a pull changed something.
    let named = named_in_transcript(cfg, transcript, &changed);
    let files: Vec<String> = changed
        .into_iter()
        .filter(|f| used.contains(f) || named.contains(f) || loaded_at_start(f))
        .collect();
    Ok(notice(cfg, &settled, &files, &settled.conflicts))
}

/// The files among `rels` whose live path (absolute, or `~/`-relative) the
/// session transcript mentions: read, written or quoted in this session.
fn named_in_transcript(cfg: &Config, transcript: &Path, rels: &[String]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if rels.is_empty() {
        return out;
    }
    let Ok(text) = std::fs::File::open(transcript) else {
        return out;
    };
    let home = dirs::home_dir().map(|h| h.display().to_string());
    // Each way a file can be named, and the file it stands for.
    let mut needles = Vec::new();
    let mut owners = Vec::new();
    for rel in rels {
        let Some(t) = live_target(cfg, rel) else {
            continue;
        };
        let abs = t.live().display().to_string();
        if let Some(h) = &home {
            if let Some(rest) = abs.strip_prefix(h.as_str()) {
                needles.push(format!("~{rest}"));
                owners.push(rel);
            }
        }
        needles.push(abs);
        owners.push(rel);
    }
    if needles.is_empty() {
        return out;
    }
    for (rel, found) in owners
        .into_iter()
        .zip(occurring(text, &needles, SCAN_BLOCK))
    {
        if found {
            out.insert(rel.clone());
        }
    }
    out
}

/// How much of a transcript `occurring` holds in memory at a time.
const SCAN_BLOCK: usize = 1 << 20;

/// For each needle, whether `text` contains it. One pass for all of them: a
/// transcript grows past 100 MB, and a pass per name took the prompt hook over
/// its 30 s limit when another machine had changed about a hundred files.
fn occurring(mut text: impl std::io::Read, needles: &[String], block: usize) -> Vec<bool> {
    let mut found = vec![false; needles.len()];
    let Ok(search) = aho_corasick::AhoCorasick::new(needles) else {
        return found; // only beyond 2^31 states, gigabytes of names
    };
    // A needle that lies across two blocks: the end of the one before, one
    // byte short of the longest needle, stays in front of the next.
    let keep = needles.iter().map(String::len).max().unwrap_or(1).max(1) - 1;
    let mut buf = vec![0; keep + block];
    let mut kept = 0;
    loop {
        let end = match text.read(&mut buf[kept..]) {
            Ok(0) => break,
            Ok(n) => kept + n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        // Overlapping: a name inside another, or sharing its end, counts too.
        for m in search.find_overlapping_iter(&buf[..end]) {
            found[m.pattern().as_usize()] = true;
        }
        kept = keep.min(end);
        buf.copy_within(end - kept..end, 0);
    }
    found
}

fn changed_files(s: &Settled) -> Vec<String> {
    s.written
        .iter()
        .chain(&s.merged)
        .chain(&s.deleted)
        .cloned()
        .collect()
}

/// What a PreToolUse hook answers.
#[derive(Debug, PartialEq)]
pub enum ToolVerdict {
    Allow,
    /// Refuse the call; the model reads the reason.
    Deny(String),
}

/// PreToolUse for Read, Write and Edit of `live`: when this very file changed
/// on origin or in the data repository, bring it in before the tool runs.
/// Anything outside memsaga's scope returns at once.
///
/// A Read never waits for the check itself (a stale answer starts one in the
/// background). A Write or Edit does when the shared answer is older than
/// `CHECK_MAX_AGE` (about 0.5 s, at most once per window): an edit built on an
/// outdated copy would otherwise end in a merge conflict or silently drop the
/// other side's change. A Write that would overwrite text just pulled in, or a
/// write to a file whose change from origin could not be merged, is refused
/// with the reason, so the model reads the file first.
pub fn before_tool(cfg: &Config, session: &str, live: &Path, tool: &str) -> Result<ToolVerdict> {
    let scope = crate::roots::Scope::new(cfg);
    let in_scope = scope.contains(live).is_some()
        || live == config_path()
        || cfg.extra_files().iter().any(|f| f == live);
    if !in_scope {
        return Ok(ToolVerdict::Allow);
    }
    let Ok(rel) = repo_rel_of_input(cfg, &live.to_string_lossy()) else {
        return Ok(ToolVerdict::Allow);
    };
    let writes = tool != "Read";
    match checked_tool(cfg, session, live, tool, &rel, writes) {
        // A write memsaga could not check first might undo a change it has
        // not brought in yet (a hook's error alone lets the call through).
        Err(e) if writes => Ok(ToolVerdict::Deny(format!(
            "memsaga could not bring in changes to {} before this write ({e:#}). Do not write it now: tell the user, who can see why with `memsaga status`.",
            live.display()
        ))),
        other => other,
    }
}

/// `before_tool` for a file in scope.
fn checked_tool(
    cfg: &Config,
    session: &str,
    live: &Path,
    tool: &str,
    rel: &str,
    writes: bool,
) -> Result<ToolVerdict> {
    let rel = rel.to_string();
    let state = State::new(cfg.state_dir());
    note_session_file(&state, session, &rel);
    // A change of HEAD memsaga did not record (a `git pull` or `git commit`
    // by hand) is listed first, even when it left this file nothing to stat
    // (a deletion) or kept its mtime (a mode change).
    if crate::recorded::unrecorded_move(cfg) {
        drop(crate::recorded::lock_reconciled(
            cfg,
            &state,
            HOOK_LOCK_WAIT,
        )?);
    }
    // A hand edit in the clone since the last sweep.
    let repo_copy = cfg.repo.join(&rel);
    let edited = match (
        std::fs::metadata(&repo_copy)
            .and_then(|m| m.modified())
            .ok(),
        state.mtime("last-sweep"),
    ) {
        (Some(t), Some(since)) => t > since,
        _ => false,
    };
    if edited {
        note_hand_edit(cfg, &rel)?;
    }
    let check = if writes {
        check_remote(cfg, WRITE_CHECK_MAX_AGE)?
    } else {
        refresh_check_in_background(&state);
        cached_check(&state)
    };
    let from_origin = check.changed.iter().any(|(f, _)| *f == rel);
    let waiting = from_origin || load_incoming(&state)?.contains_key(&rel);
    if !waiting {
        return Ok(ToolVerdict::Allow);
    }
    let (merge_error, settled) = pull_now(cfg)?;
    // Still waiting after the pull (settle skipped it, say a link in the
    // repository): a Write would go to a live file that is not up to date.
    if writes {
        if let Some((_, why)) = settled.skipped.iter().find(|(f, _)| *f == rel) {
            return Ok(ToolVerdict::Deny(format!(
                "memsaga: {} has a change from elsewhere it could not bring in ({why}). Do not write it now: tell the user, who can run `memsaga sync` to see the reason per file and settle it (`memsaga sync --take live|repo <path>` picks a side).",
                live.display()
            )));
        }
    }
    if !writes {
        // A Read goes ahead either way: on the fresh file, or on the live
        // file as it is when the pull could not settle it (the next prompt's
        // notice reports that).
        return Ok(ToolVerdict::Allow);
    }
    let shown = live.display();
    if let (true, Some(e)) = (from_origin, &merge_error) {
        return Ok(ToolVerdict::Deny(format!(
            "memsaga: {shown} has a change on origin that could not be merged automatically ({e}). Do not write it now: tell the user, who can settle it with `memsaga sync`."
        )));
    }
    if settled.conflicts.contains(&rel) {
        return Ok(ToolVerdict::Deny(format!(
            "memsaga: {shown} changed both here and elsewhere on the same lines. Do not write it now: tell the user, who can settle it with `memsaga sync`."
        )));
    }
    let just_changed = changed_files(&settled).contains(&rel);
    if just_changed && tool == "Write" {
        return Ok(ToolVerdict::Deny(format!(
            "memsaga: {shown} was just updated from elsewhere, so content written from the copy you read earlier would undo that update. Read it again, then make your change on top of the current text."
        )));
    }
    Ok(ToolVerdict::Allow)
}

#[cfg(test)]
mod tests {
    use super::{github_slug, hash_many, hash_of, occurring};
    use crate::git::Git;

    /// Gives out at most `step` bytes per read, as a pipe or a file may.
    struct Slowly<'a>(&'a [u8], usize);

    impl std::io::Read for Slowly<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.1.min(buf.len()).min(self.0.len());
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    #[test]
    fn occurring_finds_what_a_search_for_each_name_finds() {
        // Few letters, so that names often contain, begin or end each other
        // and overlap in the text; tiny blocks and reads, so that they often
        // lie across an edge.
        let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut below = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let (mut hits, mut misses) = (0, 0);
        for case in 0..20_000 {
            let mut word = |longest: usize| -> String {
                let len = 1 + below(longest);
                (0..len).map(|_| ['a', 'b', '/'][below(3)]).collect()
            };
            let text = word(40);
            let needles: Vec<String> = (0..1 + case % 7).map(|_| word(9)).collect();
            let want: Vec<bool> = needles
                .iter()
                .map(|n| text.as_bytes().windows(n.len()).any(|w| w == n.as_bytes()))
                .collect();
            let (block, step) = (1 + below(12), 1 + below(12));
            let got = occurring(Slowly(text.as_bytes(), step), &needles, block);
            assert_eq!(
                got, want,
                "{needles:?} in {text:?}, block {block}, step {step}"
            );
            hits += want.iter().filter(|w| **w).count();
            misses += want.iter().filter(|w| !**w).count();
        }
        assert!(
            hits > 1_000 && misses > 1_000,
            "{hits} hits, {misses} misses"
        );
    }

    #[test]
    fn hash_many_never_hashes_another_file_for_a_path_git_would_read_differently() {
        // `git hash-object --stdin-paths` drops a trailing `\r` from each
        // line, so `note.md\r` would silently be hashed as `note.md`.
        let dir = std::env::temp_dir().join(format!("memsaga-hash-many-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&dir)
            .status()
            .unwrap();
        let plain = dir.join("note.md");
        let cr = dir.join("note.md\r");
        std::fs::write(&plain, "plain\n").unwrap();
        std::fs::write(&cr, "carriage return\n").unwrap();
        let git = Git::new(&dir);
        let got = hash_many(&git, &[&cr, &plain]);
        let want = vec![hash_of(&git, &cr), hash_of(&git, &plain)];
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(got, want);
        assert_ne!(got[0], got[1]);
    }

    #[test]
    fn github_slug_reads_https_and_ssh_remotes() {
        assert_eq!(
            github_slug("https://github.com/grimmerk/memories.git").as_deref(),
            Some("grimmerk/memories")
        );
        assert_eq!(
            github_slug("git@github.com:grimmerk/memories.git").as_deref(),
            Some("grimmerk/memories")
        );
        assert_eq!(github_slug("https://gitlab.com/a/b.git"), None);
        assert_eq!(github_slug("https://github.com/a/b/c"), None);
    }
}
