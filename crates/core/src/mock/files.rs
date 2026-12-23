//! Copying files to and from the simulated runtimes, whose files are kept in memory. The files
//! on this computer are real.

use crate::backend::{Events, RuntimeRef, target_name};
use crate::clock::CancelToken;
use crate::error::{Error, ErrorKind, Result};
use crate::transfer::*;
use crate::vm::CODE_WORKDIR;

use super::{MockBackend, World};

/// The folders of every mock runtime.
const FOLDERS: [&str; 4] = ["/", CODE_WORKDIR, "/content/sample_data", "/tmp"];
/// A file that is on every mock runtime from its start, as Colab puts some there, and what it
/// holds.
pub const MOCK_SAMPLE_FILE: (&str, &str) = (
    "/content/sample_data/README.md",
    "This directory includes a few sample datasets to get you started.\n",
);

fn folder_of(path: &str) -> &str {
    match path.rsplit_once('/') {
        Some(("", _)) | None => "/",
        Some((folder, _)) => folder,
    }
}

/// `path` without `.` and `..`. There are no links here, so what it says is where it leads.
fn resolved(path: &str) -> String {
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    format!("/{}", parts.join("/"))
}

impl World {
    fn file(&self, endpoint: &str, path: &str) -> Option<Vec<u8>> {
        let kept = self.files.get(&(endpoint.to_owned(), path.to_owned()));
        kept.cloned().or_else(|| {
            let (sample, text) = MOCK_SAMPLE_FILE;
            (path == sample).then(|| text.as_bytes().to_vec())
        })
    }
}

impl MockBackend {
    pub(super) fn copy_file(
        &self,
        target: &RuntimeRef,
        file: &FileTransfer,
        events: &Events<TransferProgress>,
        cancel: &CancelToken,
    ) -> Result<TransferOutcome> {
        let session = target_name(target)?;
        // Each step is a call to the runtime, which can have stopped since the one before.
        let step = || {
            self.require_active(&target.account)?;
            self.step(cancel)?;
            match self.w().runtime(&target.account, &session) {
                Some(_) => Ok(()),
                None => Err(Error::new(ErrorKind::SessionGone).with("session", &session)),
            }
        };
        let progress = |remote: &str, bytes: u64, transferred: u64| {
            let _ = events.send(TransferProgress {
                remote: remote.to_owned(),
                bytes,
                transferred,
            });
        };
        let part_fails = || {
            if self.w().failures.transfer_fails {
                Err(Error::new(ErrorKind::TransferFailed).detail("simulated failure"))
            } else {
                Ok(())
            }
        };
        let problem = |kind, path: &str| Err(Error::new(kind).with("path", path));
        let is_folder = |path: &str| FOLDERS.contains(&path);
        let folder_meant = file.remote.ends_with('/');
        let mut remote = resolved(&file.remote);
        match file.direction {
            Direction::Upload => {
                let mut source = Source::open(&file.local)?;
                let bytes = source.bytes();
                step()?;
                if is_folder(&remote) {
                    let name = file.local.file_name().unwrap_or_default();
                    let folder = remote.trim_end_matches('/');
                    remote = format!("{folder}/{}", name.to_string_lossy());
                    if is_folder(&remote) {
                        return problem(ErrorKind::NotAFile, &remote);
                    }
                } else if folder_meant {
                    return problem(ErrorKind::FileNotFound, &remote);
                }
                let folder = folder_of(&remote);
                if !is_folder(folder) {
                    return problem(ErrorKind::FileNotFound, folder);
                }
                if !file.overwrite && self.w().file(&target.endpoint, &remote).is_some() {
                    return problem(ErrorKind::FileExists, &remote);
                }
                progress(&remote, bytes, 0);
                let mut whole = Vec::new();
                while source.read() < bytes {
                    step()?;
                    part_fails()?;
                    whole.extend(source.next_part(UPLOAD_PART)?);
                    progress(&remote, bytes, source.read());
                }
                let sha256 = source.finish()?;
                cancel.commit()?;
                let mut world = self.w();
                if !file.overwrite && world.file(&target.endpoint, &remote).is_some() {
                    return problem(ErrorKind::FileExists, &remote);
                }
                world
                    .files
                    .insert((target.endpoint.clone(), remote.clone()), whole);
                Ok(TransferOutcome {
                    remote,
                    bytes,
                    sha256,
                })
            }
            Direction::Download => {
                let id = crate::backend::make_run_id("mock-file");
                let mut copy =
                    Destination::create(&file.local, file.overwrite, &id, &self.downloads)?;
                step()?;
                if is_folder(&remote) {
                    return problem(ErrorKind::NotAFile, &remote);
                }
                let Some(whole) = self.w().file(&target.endpoint, &remote) else {
                    return problem(ErrorKind::FileNotFound, &remote);
                };
                let bytes = whole.len() as u64;
                progress(&remote, bytes, 0);
                let mut transferred = 0;
                for part in whole.chunks(DOWNLOAD_PART) {
                    step()?;
                    part_fails()?;
                    copy.write(part)?;
                    transferred += part.len() as u64;
                    progress(&remote, bytes, transferred);
                }
                cancel.commit()?;
                Ok(TransferOutcome {
                    remote,
                    bytes,
                    sha256: copy.finish()?,
                })
            }
        }
    }
}
