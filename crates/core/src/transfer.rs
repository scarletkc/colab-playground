//! Files copied between this computer and a runtime ([`crate::backend::Backend::transfer_file`]).
//!
//! `colab upload` and `colab download` move a file as one request to the runtime's Jupyter
//! server, which bounds its size, refuses some paths and rewrites notebooks
//! (`docs/COLAB_NOTES.md`, "`colab upload` and `colab download`"). So the CLI only ever carries
//! parts, to and from a folder of the transfer's own on the runtime, and code run there puts a
//! file together or takes it apart. Every part is compared by its SHA-256, and a file takes its
//! place at the destination only once it is whole: a transfer that fails or is cancelled leaves
//! what was there.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf, is_separator};
use std::sync::{Mutex, MutexGuard, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::cli::classify_failure;
use crate::error::{Error, ErrorKind, Result};
use crate::host::{ScriptOutput, names_a_stream, share_like};
use crate::vm::CODE_WORKDIR;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// From this computer to the runtime.
    Upload,
    /// From the runtime to this computer.
    Download,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileTransfer {
    pub direction: Direction,
    /// The file on this computer, by its absolute path. A download to a folder that is there
    /// goes into it, under the file's own name, once [`FileTransfer::look`] has resolved that.
    pub local: PathBuf,
    /// The file on the runtime, by its absolute path ([`remote_path`]). An upload to a folder
    /// that is there goes into it, under the local file's name.
    pub remote: String,
    /// Replace a file that is at the destination already; without it that is refused.
    pub overwrite: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferProgress {
    /// The file on the runtime, once a folder given for an upload is resolved.
    pub remote: String,
    pub bytes: u64,
    pub transferred: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferOutcome {
    pub remote: String,
    pub bytes: u64,
    /// SHA-256 of the whole file, in hex.
    pub sha256: String,
}

/// A transfer whose side on this computer was looked at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Looked {
    pub file: FileTransfer,
    /// The size of the file that is at `file.local`: the one to upload, or the one a download
    /// replaces. `None`: no file is there.
    pub local_bytes: Option<u64>,
}

impl FileTransfer {
    /// Refuses what this computer's side does not allow, before anything is asked of the runtime,
    /// and names the file where a download was given a folder. [`crate::backend::Backend::transfer_file`]
    /// checks again: it can start later. A path on a disk or a share that does not answer keeps
    /// this waiting.
    pub fn look(mut self) -> Result<Looked> {
        let local_bytes = match self.direction {
            Direction::Upload => Some(size_of(&self.local)?),
            Direction::Download => {
                if fs::metadata(&self.local).is_ok_and(|found| found.is_dir()) {
                    self.local = self.local.join(name_here(&self.remote)?);
                } else if self.local.to_string_lossy().ends_with(is_separator) {
                    return Err(problem(ErrorKind::FileNotFound, self.local.display()));
                }
                if let Some(name) = self.local.file_name().filter(|name| names_a_stream(name)) {
                    return Err(no_name_here(&name.to_string_lossy()));
                }
                let replaced = replaces(&self.local, self.overwrite)?;
                let folder = folder_of(&self.local)?;
                let found = fs::metadata(folder).map_err(|error| local_error(folder, &error))?;
                if !found.is_dir() {
                    return Err(problem(ErrorKind::FileNotFound, folder.display()));
                }
                replaced
            }
        };
        Ok(Looked {
            file: self,
            local_bytes,
        })
    }
}

/// The name of the runtime's file `remote`, if a file here can have it: a name from there can hold
/// what is a path on this computer.
fn name_here(remote: &str) -> Result<&str> {
    let name = remote
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default();
    let mut parts = Path::new(name).components();
    match (parts.next(), parts.next()) {
        (Some(Component::Normal(only)), None) if only == name => Ok(name),
        _ => Err(no_name_here(name)),
    }
}

fn no_name_here(name: &str) -> Error {
    Error::invalid(
        "local",
        format!("{name:?} is no file name on this computer, so name the file to write"),
    )
}

/// `given` as an absolute path on the runtime: a relative one starts at Colab's folder, where
/// code runs too, and not at `/`, where the CLI starts it.
pub fn remote_path(given: &str) -> Result<String> {
    if given.trim().is_empty() || given.contains('\0') {
        return Err(Error::invalid("remote", "not a path on the runtime"));
    }
    Ok(if given.starts_with('/') {
        given.to_owned()
    } else {
        format!("{CODE_WORKDIR}/{given}")
    })
}

// ---- the parts

/// The CLI's request timeouts leave 30 s to send a whole request body, so this decides the
/// slowest connection an upload still works on (about 3 Mbit/s with base64's third on top).
pub(crate) const UPLOAD_PART: usize = 8 * 1024 * 1024;
pub(crate) const DOWNLOAD_PART: usize = 16 * 1024 * 1024;
/// Parts that wait on the runtime at once, which is the room a transfer takes there on top of
/// the file.
pub(crate) const PARTS_AT_ONCE: usize = 8;

pub(crate) fn sha256(bytes: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(bytes);
    hex(hash)
}

fn hex(hash: Sha256) -> String {
    let digest: [u8; 32] = hash.finalize().into();
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

// ---- this computer's side

fn problem(kind: ErrorKind, path: impl std::fmt::Display) -> Error {
    Error::new(kind).with("path", path)
}

fn local_error(path: &Path, error: &io::Error) -> Error {
    if error.kind() == io::ErrorKind::NotFound {
        problem(ErrorKind::FileNotFound, path.display())
    } else {
        Error::new(ErrorKind::Io).detail(format!("{}: {error}", path.display()))
    }
}

fn changed(path: impl std::fmt::Display) -> Error {
    Error::new(ErrorKind::TransferFailed)
        .with("path", path)
        .detail("the file changed while it was being copied")
}

/// The size of the file at `path`, which has to be one. Asked before it is opened too: opening a
/// named pipe would wait for someone to write to it.
fn size_of(path: &Path) -> Result<u64> {
    let found = fs::metadata(path).map_err(|error| local_error(path, &error))?;
    if !found.is_file() {
        return Err(problem(ErrorKind::NotAFile, path.display()));
    }
    Ok(found.len())
}

/// The size of the file that a copy to `path` replaces, or `None` when nothing is there.
fn replaces(path: &Path, overwrite: bool) -> Result<Option<u64>> {
    match size_of(path) {
        Ok(_) if !overwrite => Err(problem(ErrorKind::FileExists, path.display())),
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.is(ErrorKind::FileNotFound) => {
            // A link that leads nowhere is something to lose too.
            match fs::symlink_metadata(path) {
                Ok(_) => Err(problem(ErrorKind::NotAFile, path.display())),
                Err(_) => Ok(None),
            }
        }
        Err(error) => Err(error),
    }
}

fn folder_of(path: &Path) -> Result<&Path> {
    path.parent()
        .ok_or_else(|| problem(ErrorKind::NotAFile, path.display()))
}

/// A file on this computer, read to where it ended when the transfer began.
pub(crate) struct Source {
    path: PathBuf,
    file: File,
    bytes: u64,
    modified: Option<SystemTime>,
    read: u64,
    parts: usize,
    hash: Sha256,
}

impl Source {
    pub(crate) fn open(path: &Path) -> Result<Source> {
        let failed = |error: io::Error| local_error(path, &error);
        size_of(path)?;
        let file = File::open(path).map_err(failed)?;
        let found = file.metadata().map_err(failed)?;
        Ok(Source {
            path: path.to_owned(),
            file,
            bytes: found.len(),
            modified: found.modified().ok(),
            read: 0,
            parts: 0,
            hash: Sha256::new(),
        })
    }

    pub(crate) fn bytes(&self) -> u64 {
        self.bytes
    }

    pub(crate) fn read(&self) -> u64 {
        self.read
    }

    /// The next part: `most` bytes, or what is left.
    pub(crate) fn next_part(&mut self, most: usize) -> Result<Vec<u8>> {
        let wanted = (self.bytes - self.read).min(most as u64);
        let mut part = Vec::with_capacity(wanted as usize);
        (&mut self.file)
            .take(wanted)
            .read_to_end(&mut part)
            .map_err(|error| local_error(&self.path, &error))?;
        if part.len() as u64 != wanted {
            return Err(changed(self.path.display()));
        }
        self.read += wanted;
        self.parts += 1;
        self.hash.update(&part);
        Ok(part)
    }

    /// The SHA-256 of what was read. A file read in several parts must not have been written to
    /// in between, or the copy would be of no version of it; one part is read in one go.
    pub(crate) fn finish(&self) -> Result<String> {
        let modified = fs::metadata(&self.path).and_then(|found| found.modified());
        if self.parts > 1 && modified.ok() != self.modified {
            return Err(changed(self.path.display()));
        }
        Ok(hex(self.hash.clone()))
    }
}

/// The name of the file that a copy grows in, beside the destination: on the same disk, so that
/// it can take the destination's place in one step.
pub(crate) fn growing_name(transfer: &str) -> String {
    format!(".{transfer}.part")
}

/// How long quitting waits for the files of unfinished downloads to go. A network drive that no
/// longer answers can hold up a removal for good.
const REMOVED_WITHIN: Duration = Duration::from_secs(2);

/// What the downloads of a backend share.
#[derive(Debug, Default)]
pub(crate) struct Downloads {
    /// The files they are still growing. Quitting the app ends its process without waiting for
    /// them, so whoever quits removes them.
    unfinished: Mutex<BTreeSet<PathBuf>>,
    /// Held while a file takes its place, so that no other one replaces the name it has claimed.
    placing: Mutex<()>,
}

impl Downloads {
    fn unfinished(&self) -> MutexGuard<'_, BTreeSet<PathBuf>> {
        self.unfinished
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn remove_unfinished(&self) {
        let files = std::mem::take(&mut *self.unfinished());
        if files.is_empty() {
            return;
        }
        let (done, removed) = mpsc::channel();
        thread::spawn(move || {
            for file in files {
                let _ = fs::remove_file(file);
            }
            let _ = done.send(());
        });
        let _ = removed.recv_timeout(REMOVED_WITHIN);
    }
}

/// A file on this computer that is being written.
pub(crate) struct Destination<'a> {
    downloads: &'a Downloads,
    path: PathBuf,
    growing: PathBuf,
    /// `None` once it is written.
    file: Option<File>,
    in_place: bool,
    overwrite: bool,
    hash: Sha256,
}

impl Destination<'_> {
    /// `transfer` tells this transfer from any other.
    pub(crate) fn create<'a>(
        path: &Path,
        overwrite: bool,
        transfer: &str,
        downloads: &'a Downloads,
    ) -> Result<Destination<'a>> {
        replaces(path, overwrite)?;
        let folder = folder_of(path)?;
        let growing = folder.join(growing_name(transfer));
        let file = File::options()
            .write(true)
            .create_new(true)
            .open(&growing)
            .map_err(|error| local_error(folder, &error))?;
        // Before anything is in it: a file only its owner may read stays that way throughout.
        share_like(&file, path);
        downloads.unfinished().insert(growing.clone());
        Ok(Destination {
            downloads,
            path: path.to_owned(),
            growing,
            file: Some(file),
            in_place: false,
            overwrite,
            hash: Sha256::new(),
        })
    }

    pub(crate) fn write(&mut self, bytes: &[u8]) -> Result<()> {
        if let Some(file) = &mut self.file {
            file.write_all(bytes)
                .map_err(|error| local_error(&self.growing, &error))?;
        }
        self.hash.update(bytes);
        Ok(())
    }

    /// Puts the file in its place and tells its SHA-256.
    pub(crate) fn finish(mut self) -> Result<String> {
        let failed = |error| local_error(&self.path, &error);
        if let Some(file) = self.file.take() {
            file.sync_all().map_err(failed)?;
        }
        let downloads = self.downloads;
        let _placing = downloads
            .placing
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // Asked again: a transfer can take long enough for a file to appear there.
        replaces(&self.path, self.overwrite)?;
        let replaced = fs::metadata(&self.path).map(|found| found.permissions());
        // Taking the name fails when something has it, where a rename would replace it.
        if !self.overwrite {
            File::create_new(&self.path).map_err(|error| match error.kind() {
                io::ErrorKind::AlreadyExists => problem(ErrorKind::FileExists, self.path.display()),
                _ => failed(error),
            })?;
        }
        if let Err(error) = fs::rename(&self.growing, &self.path) {
            if !self.overwrite {
                let _ = fs::remove_file(&self.path);
            }
            return Err(failed(error));
        }
        self.in_place = true;
        if let Ok(permissions) = replaced {
            let _ = fs::set_permissions(&self.path, permissions);
        }
        Ok(hex(self.hash.clone()))
    }
}

impl Drop for Destination<'_> {
    fn drop(&mut self) {
        // Closed first: Windows keeps an open file.
        self.file = None;
        if !self.in_place {
            let _ = fs::remove_file(&self.growing);
        }
        self.downloads.unfinished().remove(&self.growing);
    }
}

// ---- the runtime's side: code run there with `colab exec`, given everything by its environment
//
// Each prints an object: `problem` in it says why nothing more was done. Only the last call of
// an upload touches the destination. Every one can be sent again after an answer that got lost.

/// The transfer's own folder on the runtime. Its name is not hidden, since Jupyter refuses a
/// path with a hidden folder in it.
pub(crate) const ENV_STAGE: &str = "CPG_FILE_STAGE";
pub(crate) const ENV_PATH: &str = "CPG_FILE_PATH";
/// The local file's name, for an upload to a folder.
pub(crate) const ENV_NAME: &str = "CPG_FILE_NAME";
/// The size of the whole file.
pub(crate) const ENV_SIZE: &str = "CPG_FILE_SIZE";
/// The SHA-256 of the whole file.
pub(crate) const ENV_SHA256: &str = "CPG_FILE_SHA256";
/// `1`: a file that is at the destination is replaced.
pub(crate) const ENV_OVERWRITE: &str = "CPG_FILE_OVERWRITE";
/// Where in the file the parts of this call start.
pub(crate) const ENV_OFFSET: &str = "CPG_FILE_OFFSET";
/// The SHA-256 of each part that waits in the folder, in order, separated by commas.
pub(crate) const ENV_PARTS: &str = "CPG_FILE_PARTS";
/// What told the file apart when its first parts were read; empty before that.
pub(crate) const ENV_STAMP: &str = "CPG_FILE_STAMP";
pub(crate) const ENV_PART_BYTES: &str = "CPG_FILE_PART_BYTES";
pub(crate) const ENV_PARTS_AT_ONCE: &str = "CPG_FILE_PARTS_AT_ONCE";

/// The file of part `index` in the transfer's folder.
pub(crate) fn part_name(index: usize) -> String {
    format!("part-{index}")
}

/// Resolves an upload's destination and refuses one that cannot be written, before anything is
/// sent.
pub(crate) const PREPARE_UPLOAD: &str = r#"import json, os, shutil
def _cpg_path(given):
    # A link before ".." leads elsewhere than the text says, so only the disk can tell.
    return (given.rstrip("/") or "/") if ".." in given.split("/") else os.path.normpath(given)
def _cpg_prepare(stage, given, name, size, overwrite):
    path = _cpg_path(given)
    if os.path.isdir(path):
        path = os.path.join(path, name)
    elif given.endswith("/"):
        return {"problem": "missing", "path": path}
    folder = os.path.dirname(path)
    if not os.path.isdir(folder):
        return {"problem": "missing", "path": folder}
    if os.path.lexists(path):
        if not os.path.isfile(path):
            return {"problem": "not_a_file", "path": path}
        if not overwrite:
            return {"problem": "exists", "path": path}
    os.makedirs(stage, mode=0o700, exist_ok=True)
    free = shutil.disk_usage(stage).free
    if free < size:
        return {"problem": "failed", "path": path,
                "detail": "the runtime's disk has %d bytes free, and the file is %d" % (free, size)}
    return {"path": path}
try:
    _r = _cpg_prepare(os.environ.pop("CPG_FILE_STAGE"), os.environ.pop("CPG_FILE_PATH"),
                      os.environ.pop("CPG_FILE_NAME"), int(os.environ.pop("CPG_FILE_SIZE")),
                      os.environ.pop("CPG_FILE_OVERWRITE") == "1")
except OSError as _e:
    _r = {"problem": "failed", "detail": str(_e)}
print("__CPG_RESULT__ " + json.dumps(_r))
"#;

/// Adds the parts that wait in the transfer's folder to the file that grows there. Nothing grows
/// beside the destination: a transfer that the app can no longer clean up after, as when the
/// account was switched, would leave it there, and in Google Drive for good.
pub(crate) const APPEND_UPLOAD: &str = r#"import hashlib, json, os
def _cpg_append(stage, offset, parts):
    with open(os.path.join(stage, "whole"), "r+b" if offset else "wb") as whole:
        if whole.seek(0, 2) < offset:
            return {"problem": "failed", "detail": "the runtime lost what was sent before"}
        whole.seek(offset)
        whole.truncate()
        for i, digest in enumerate(parts):
            with open(os.path.join(stage, "part-%d" % i), "rb") as part:
                data = part.read()
            if hashlib.sha256(data).hexdigest() != digest:
                return {"problem": "failed", "detail": "a part arrived damaged"}
            whole.write(data)
    return {}
try:
    _r = _cpg_append(os.environ.pop("CPG_FILE_STAGE"), int(os.environ.pop("CPG_FILE_OFFSET")),
                     [p for p in os.environ.pop("CPG_FILE_PARTS").split(",") if p])
except OSError as _e:
    _r = {"problem": "failed", "detail": str(_e)}
print("__CPG_RESULT__ " + json.dumps(_r))
"#;

/// Puts the whole file in its place, in one step also where that is on another disk. Without
/// `CPG_FILE_OVERWRITE` the name is claimed first, which fails when something has it: what came
/// there since the last look is not replaced. Nor can another upload take the claimed name: the
/// runtime's kernel runs one call at a time.
///
/// Its folder goes only once the file is in its place. A call after an answer that got lost knows
/// by that, and by what the file there holds: something else may have emptied `/tmp`.
pub(crate) const PLACE_UPLOAD: &str = r#"import hashlib, json, os, shutil
def _cpg_at(bytes):
    # `colab exec` gives up on code that prints nothing for long.
    print("at byte %d" % bytes, flush=True)
def _cpg_sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as file:
        for data in iter(lambda: file.read(64 * 1024 * 1024), b""):
            digest.update(data)
            _cpg_at(file.tell())
    return digest.hexdigest()
def _cpg_place(stage, path, size, sha256, overwrite):
    if not os.path.isdir(stage) and os.path.isfile(path) and _cpg_sha256(path) == sha256:
        return {}
    whole, folder = os.path.join(stage, "whole"), os.path.dirname(path)
    if os.path.getsize(whole) != size:
        return {"problem": "failed", "detail": "%d of %d bytes arrived" % (os.path.getsize(whole), size)}
    there = os.path.lexists(path)
    if there and not os.path.isfile(path):
        return {"problem": "not_a_file", "path": path}
    if there and not overwrite:
        return {"problem": "exists", "path": path}
    ready, left = whole, []
    try:
        if os.stat(folder).st_dev != os.stat(stage).st_dev:
            ready = os.path.join(folder, "." + os.path.basename(stage) + ".part")
            fd = os.open(ready, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
            left.append(ready)
            with open(whole, "rb") as source, os.fdopen(fd, "wb") as copy:
                while True:
                    data = source.read(64 * 1024 * 1024)
                    if not data:
                        break
                    copy.write(data)
                    _cpg_at(copy.tell())
        try:
            shutil.copymode(path if there else whole, ready)
        except OSError:
            pass  # not every mounted disk keeps modes
        if not overwrite:
            try:
                os.close(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600))
            except FileExistsError:
                return {"problem": "exists", "path": path}
            left.append(path)
        os.replace(ready, path)
        left = []
    finally:
        for file in left:
            try:
                os.remove(file)
            except OSError:
                pass
    shutil.rmtree(stage, ignore_errors=True)
    return {}
try:
    _r = _cpg_place(os.environ.pop("CPG_FILE_STAGE"), os.environ.pop("CPG_FILE_PATH"),
                    int(os.environ.pop("CPG_FILE_SIZE")), os.environ.pop("CPG_FILE_SHA256"),
                    os.environ.pop("CPG_FILE_OVERWRITE") == "1")
except OSError as _e:
    _r = {"problem": "failed", "detail": str(_e)}
print("__CPG_RESULT__ " + json.dumps(_r))
"#;

/// Copies the next parts of a file into the transfer's folder. A file that one call reads whole
/// may be written to meanwhile, as a log is; one that takes several must stay as it was, or the
/// copy would be of no version of it.
pub(crate) const STAGE_DOWNLOAD: &str = r#"import hashlib, json, os, stat
def _cpg_path(given):
    # A link before ".." leads elsewhere than the text says, so only the disk can tell.
    return (given.rstrip("/") or "/") if ".." in given.split("/") else os.path.normpath(given)
def _cpg_stage(stage, path, offset, stamp, part_bytes, most):
    def look():
        st = os.stat(path)
        return st, "%d-%d-%d" % (st.st_ino, st.st_size, st.st_mtime_ns)
    path = _cpg_path(path)
    try:
        st, now = look()
    except (FileNotFoundError, NotADirectoryError):
        return {"problem": "missing", "path": path}
    if not stat.S_ISREG(st.st_mode):
        return {"problem": "not_a_file", "path": path}
    if stamp and stamp != now:
        return {"problem": "changed", "path": path}
    os.makedirs(stage, mode=0o700, exist_ok=True)
    parts, left = [], min(st.st_size - offset, part_bytes * most)
    with open(path, "rb") as source:
        source.seek(offset)
        while left > 0:
            data = source.read(min(left, part_bytes))
            if not data:
                return {"problem": "changed", "path": path}
            with open(os.path.join(stage, "part-%d" % len(parts)), "wb") as part:
                part.write(data)
            parts.append(hashlib.sha256(data).hexdigest())
            left -= len(data)
    if st.st_size > part_bytes * most and look()[1] != now:
        return {"problem": "changed", "path": path}
    return {"path": path, "size": st.st_size, "stamp": now, "parts": parts}
try:
    _r = _cpg_stage(os.environ.pop("CPG_FILE_STAGE"), os.environ.pop("CPG_FILE_PATH"),
                    int(os.environ.pop("CPG_FILE_OFFSET")), os.environ.pop("CPG_FILE_STAMP"),
                    int(os.environ.pop("CPG_FILE_PART_BYTES")), int(os.environ.pop("CPG_FILE_PARTS_AT_ONCE")))
except OSError as _e:
    _r = {"problem": "failed", "detail": str(_e)}
print("__CPG_RESULT__ " + json.dumps(_r))
"#;

/// Removes what a transfer left on the runtime.
pub(crate) const DISCARD: &str = r#"import json, os, shutil
shutil.rmtree(os.environ.pop("CPG_FILE_STAGE"), ignore_errors=True)
print("__CPG_RESULT__ " + json.dumps({}))
"#;

/// The answer of a snippet above, or the problem it names.
pub(crate) fn check_reply(reply: Value) -> Result<Value> {
    let text = |key: &str| reply.get(key).and_then(Value::as_str).unwrap_or_default();
    let kind = match text("problem") {
        "" => return Ok(reply),
        "missing" => ErrorKind::FileNotFound,
        "not_a_file" => ErrorKind::NotAFile,
        "exists" => ErrorKind::FileExists,
        "changed" => return Err(changed(text("path"))),
        _ => ErrorKind::TransferFailed,
    };
    let mut error = Error::new(kind).detail(text("detail"));
    if !text("path").is_empty() {
        error = error.with("path", text("path"));
    }
    Err(error)
}

/// The path that [`PREPARE_UPLOAD`] resolved.
pub(crate) fn parse_prepared(reply: &Value) -> Result<String> {
    reply
        .get("path")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| Error::new(ErrorKind::Parse).detail("no path in the runtime's answer"))
}

/// What [`STAGE_DOWNLOAD`] put into the transfer's folder.
#[derive(Debug, Deserialize)]
pub(crate) struct Staged {
    pub path: String,
    pub size: u64,
    pub stamp: String,
    pub parts: Vec<String>,
}

pub(crate) fn parse_staged(reply: Value) -> Result<Staged> {
    Ok(serde_json::from_value(reply)?)
}

// ---- what the CLI says about a part that did not arrive

/// The most of the CLI's own words that an error keeps.
const FAILURE_KEPT: usize = 300;

/// Why `colab upload` or `colab download` failed. The CLI puts the address it asked into what it
/// prints, with the runtime's proxy token in it, and that token opens the runtime to anyone. So
/// an error never carries the CLI's output, only [`cleaned`] words from it.
pub(crate) fn cli_failure(out: &ScriptOutput) -> Error {
    let kind = match classify_failure(out).kind {
        ErrorKind::Other => ErrorKind::TransferFailed,
        known => known,
    };
    let error = Error::new(kind).detail(cleaned(&format!("{}\n{}", out.stdout, out.stderr)));
    match out.code {
        Some(code) => error.with("exit_code", code),
        None => error,
    }
}

/// The one line of the CLI's output that says what failed, up to where an address can start.
/// Nothing is searched for and blanked out: a token in a form nobody thought of would get past
/// that, and a long line comes wrapped anywhere, inside the token too. What is not known to be
/// free of one is left out.
pub(crate) fn cleaned(output: &str) -> String {
    let says = |line: &&str| {
        let exception = line.split_once(':').is_some_and(|(name, _)| {
            ["Error", "Exception", "Timeout"]
                .iter()
                .any(|end| name.ends_with(end))
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_'))
        });
        line.starts_with("[colab] ") || exception
    };
    let Some(line) = output.lines().map(str::trim).rfind(says) else {
        return String::new();
    };
    let lower = line.to_ascii_lowercase();
    let end = [" for url", " with url", "://", "?", "token"]
        .iter()
        .filter_map(|address| lower.find(address))
        .min()
        .unwrap_or(line.len());
    line[..end].chars().take(FAILURE_KEPT).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "eyJhbGciOiJFUzI1NiJ9.c2VjcmV0.c2ln";

    fn failed(stdout: &str, stderr: &str) -> ScriptOutput {
        ScriptOutput {
            code: Some(1),
            stdout: stdout.into(),
            stderr: stderr.into(),
            killed: false,
        }
    }

    #[test]
    fn a_failure_of_the_cli_never_carries_the_proxy_token() {
        let address = format!(
            "https://8080-m-s-1-b.us-west1.prod.r.colab.dev/api/contents/tmp/part-0?authuser=0&colab-runtime-proxy-token={TOKEN}"
        );
        let query =
            format!("/api/contents/tmp/part-0?authuser=0&colab-runtime-proxy-token={TOKEN}");
        let half = TOKEN.len() / 2;
        let cases = [
            (
                failed(
                    &format!(
                        "[colab] Upload failed: 500 Server Error: Internal Server Error for url: {address}"
                    ),
                    "",
                ),
                ErrorKind::TransferFailed,
                "[colab] Upload failed: 500 Server Error: Internal Server Error",
            ),
            (
                failed(
                    &format!(
                        "[colab] Download failed: HTTPSConnectionPool(host='8080-m-s-1-b.us-west1.prod.r.colab.dev', port=443): Max retries exceeded with url: {query} (Caused by NewConnectionError('refused'))"
                    ),
                    "",
                ),
                ErrorKind::TransferFailed,
                "[colab] Download failed: HTTPSConnectionPool(host='8080-m-s-1-b.us-west1.prod.r.colab.dev', port=443): Max retries exceeded",
            ),
            (
                failed(
                    &format!("[colab] Upload failed: Invalid URL '{address}'"),
                    "",
                ),
                ErrorKind::TransferFailed,
                "[colab] Upload failed: Invalid URL 'https",
            ),
            // A traceback, wrapped inside the token and with the local variables of its frames.
            (
                failed(
                    "",
                    &format!(
                        "╭─ Traceback ─╮\n│ token = '{TOKEN}' │\n╰─────────────╯\nConnectionError: HTTPSConnectionPool(host='x', port=443): Max retries exceeded with url: \n/api/contents/tmp/part-0?colab-runtime-proxy-token={}\n{}: refused",
                        &TOKEN[..half],
                        &TOKEN[half..],
                    ),
                ),
                ErrorKind::Http,
                "ConnectionError: HTTPSConnectionPool(host='x', port=443): Max retries exceeded",
            ),
            // Nothing in it is known to be safe.
            (
                failed(&format!("went wrong at {address}"), &format!("{TOKEN}\n")),
                ErrorKind::TransferFailed,
                "",
            ),
            (
                failed("[colab] Session 'box' not found.", ""),
                ErrorKind::SessionGone,
                "[colab] Session 'box' not found.",
            ),
            // The releases after 0.8.1 leave the address out themselves.
            (
                failed(
                    "[colab] Upload failed: HTTP 413 Payload Too Large for PUT tmp/part-0",
                    "",
                ),
                ErrorKind::TransferFailed,
                "[colab] Upload failed: HTTP 413 Payload Too Large for PUT tmp/part-0",
            ),
        ];
        for (out, kind, detail) in cases {
            let error = cli_failure(&out);
            assert_eq!(error.detail, detail);
            assert_eq!(error.kind, kind, "{detail}");
            assert_eq!(error.param("exit_code"), Some("1"));
            let shown = format!(
                "{error} {error:?} {}",
                serde_json::to_string(&error).unwrap()
            );
            assert!(!shown.contains(&TOKEN[..8]), "{shown}");
            assert!(!shown.contains(&TOKEN[half..]), "{shown}");
        }
    }

    #[test]
    fn a_relative_remote_path_starts_where_code_runs() {
        assert_eq!(remote_path("out/a.csv").unwrap(), "/content/out/a.csv");
        assert_eq!(remote_path("/tmp/a.csv").unwrap(), "/tmp/a.csv");
        for bad in ["", "  ", "a\0b"] {
            assert!(remote_path(bad).unwrap_err().is(ErrorKind::InvalidInput));
        }
    }

    #[test]
    fn problems_on_the_runtime_are_typed() {
        for (problem, kind) in [
            ("missing", ErrorKind::FileNotFound),
            ("not_a_file", ErrorKind::NotAFile),
            ("exists", ErrorKind::FileExists),
            ("changed", ErrorKind::TransferFailed),
            ("failed", ErrorKind::TransferFailed),
        ] {
            let reply =
                serde_json::json!({"problem": problem, "path": "/content/x", "detail": "why"});
            let error = check_reply(reply).unwrap_err();
            assert_eq!(error.kind, kind);
            assert_eq!(error.param("path"), Some("/content/x"));
            assert!(!error.detail.is_empty());
        }
        assert!(check_reply(serde_json::json!({"path": "/content/x"})).is_ok());
    }

    #[test]
    fn this_computers_side_is_looked_at_before_a_transfer() {
        let dir = tempfile::tempdir().unwrap();
        let here = dir.path();
        fs::write(here.join("in.csv"), "a,b\n").unwrap();
        let look = |direction, local: PathBuf, remote: &str, overwrite| {
            let file = FileTransfer {
                direction,
                local,
                remote: remote.into(),
                overwrite,
            };
            file.look()
        };
        let up = |local| look(Direction::Upload, local, "/content", false);
        assert_eq!(up(here.join("in.csv")).unwrap().local_bytes, Some(4));
        assert!(up(here.join("no")).unwrap_err().is(ErrorKind::FileNotFound));
        assert!(up(here.to_owned()).unwrap_err().is(ErrorKind::NotAFile));

        let down = |local, remote, overwrite| look(Direction::Download, local, remote, overwrite);
        let into = down(here.to_owned(), "/content/out.csv", false).unwrap();
        assert_eq!(into.file.local, here.join("out.csv"));
        assert_eq!(into.local_bytes, None);
        let named = down(here.join("new"), "/content/out.csv", false).unwrap();
        assert_eq!(named.file.local, here.join("new"));
        let over = down(here.to_owned(), "/content/in.csv", true).unwrap();
        assert_eq!(over.local_bytes, Some(4), "what it replaces");
        for (local, remote, kind) in [
            (here.to_owned(), "/content/in.csv", ErrorKind::FileExists),
            (here.join("no/x"), "/content/x", ErrorKind::FileNotFound),
            (here.join("no/"), "/content/x", ErrorKind::FileNotFound),
            (here.to_owned(), "/content/..", ErrorKind::InvalidInput),
            (here.to_owned(), "/", ErrorKind::InvalidInput),
        ] {
            let error = down(local, remote, false).unwrap_err();
            assert_eq!(error.kind, kind, "{remote}");
        }

        // A name that Linux allows, and that Windows takes for a part of another file.
        for (local, remote) in [
            (here.to_owned(), "/content/log-12:30.txt"),
            (here.join("log-12:30.txt"), "/content/log.txt"),
        ] {
            let looked = down(local, remote, true);
            if cfg!(windows) {
                let error = looked.unwrap_err();
                assert!(error.is(ErrorKind::InvalidInput), "{error:?}");
                assert!(error.detail.contains("name the file to write"));
            } else {
                assert_eq!(looked.unwrap().file.local, here.join("log-12:30.txt"));
            }
        }
        assert_eq!(fs::read_dir(here).unwrap().count(), 1, "nothing is made");
    }

    #[test]
    fn a_file_is_read_in_parts_to_where_it_ended() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("in.bin");
        fs::write(&path, b"0123456789").unwrap();
        let mut source = Source::open(&path).unwrap();
        assert_eq!(source.next_part(4).unwrap(), b"0123");
        assert_eq!(source.next_part(100).unwrap(), b"456789");
        assert_eq!((source.read(), source.bytes()), (10, 10));
        assert_eq!(source.finish().unwrap(), sha256(b"0123456789"));

        let mut source = Source::open(&path).unwrap();
        source.next_part(4).unwrap();
        fs::write(&path, b"0123").unwrap();
        assert!(
            source
                .next_part(4)
                .unwrap_err()
                .is(ErrorKind::TransferFailed),
            "it became shorter"
        );

        let missing = Source::open(&dir.path().join("none")).err().unwrap();
        assert!(missing.is(ErrorKind::FileNotFound));
        assert!(missing.param("path").unwrap().ends_with("none"));
        let folder = Source::open(dir.path()).err().unwrap();
        assert!(folder.is(ErrorKind::NotAFile));
    }

    #[test]
    fn a_destination_changes_only_once_the_copy_is_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.bin");
        let left = || fs::read_dir(dir.path()).unwrap().count();
        let downloads = Downloads::default();
        let create = |path: &Path, overwrite, transfer| {
            Destination::create(path, overwrite, transfer, &downloads)
        };

        let mut copy = create(&path, false, "t1").unwrap();
        copy.write(b"ab").unwrap();
        copy.write(b"cd").unwrap();
        assert!(!path.exists());
        assert_eq!(copy.finish().unwrap(), sha256(b"abcd"));
        assert_eq!(fs::read(&path).unwrap(), b"abcd");
        assert_eq!(left(), 1);

        let refused = create(&path, false, "t2").err().unwrap();
        assert!(refused.is(ErrorKind::FileExists));
        let mut dropped = create(&path, true, "t3").unwrap();
        dropped.write(b"half").unwrap();
        drop(dropped);
        assert_eq!(fs::read(&path).unwrap(), b"abcd", "a failure leaves it");
        assert_eq!(left(), 1, "and nothing beside it");
        let mut replaced = create(&path, true, "t4").unwrap();
        replaced.write(b"new").unwrap();
        replaced.finish().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");

        let other = dir.path().join("late.bin");
        let late = create(&other, false, "t5").unwrap();
        fs::write(&other, b"someone else's").unwrap();
        assert!(late.finish().unwrap_err().is(ErrorKind::FileExists));
        assert_eq!(fs::read(&other).unwrap(), b"someone else's");

        // Neither of two downloads that both found the name free replaces the other's file.
        let twice = dir.path().join("twice.bin");
        let (first, second) = (create(&twice, false, "t8"), create(&twice, false, "t9"));
        first.unwrap().finish().unwrap();
        assert!(
            second
                .unwrap()
                .finish()
                .unwrap_err()
                .is(ErrorKind::FileExists)
        );

        // A quit waits for no download, and leaves none of its own files.
        let before = left();
        let mut growing = create(&dir.path().join("quit.bin"), false, "t10").unwrap();
        growing.write(b"half").unwrap();
        assert_eq!(left(), before + 1);
        downloads.remove_unfinished();
        assert_eq!(left(), before);
        assert!(growing.finish().is_err());
        assert_eq!(left(), before);

        let nowhere = create(&dir.path().join("no/x"), false, "t6");
        assert!(nowhere.err().unwrap().is(ErrorKind::FileNotFound));
        let folder = create(dir.path(), true, "t7");
        assert!(folder.err().unwrap().is(ErrorKind::NotAFile));
    }

    #[cfg(unix)]
    #[test]
    fn a_file_grows_for_those_who_may_read_the_one_it_replaces() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private");
        let mode_of = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let downloads = Downloads::default();
        for mode in [0o600, 0o400] {
            let _ = fs::remove_file(&path);
            fs::write(&path, b"old").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            let mut copy = Destination::create(&path, true, "t", &downloads).unwrap();
            copy.write(b"new").unwrap();
            assert_eq!(mode_of(&dir.path().join(growing_name("t"))), mode);
            copy.finish().unwrap();
            assert_eq!(fs::read(&path).unwrap(), b"new");
            assert_eq!(mode_of(&path), mode);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_that_leads_nowhere_is_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(dir.path().join("none"), &link).unwrap();
        for overwrite in [false, true] {
            let refused = replaces(&link, overwrite).unwrap_err();
            assert!(refused.is(ErrorKind::NotAFile), "{refused:?}");
        }
    }
}
