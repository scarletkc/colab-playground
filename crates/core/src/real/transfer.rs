//! Copying a file to or from a runtime ([`Backend::transfer_file`]), in parts that
//! `colab upload` and `colab download` carry (see [`crate::transfer`]).
//!
//! A transfer never keeps the user from changing accounts. The credential slot is taken for each
//! call of the CLI, and since one part on a slow connection can hold it for longer than a change
//! waits, a change stops the call. The call is made again afterwards, which fails, and the
//! transfer with it, if another account is active then.

use std::cell::Cell;
use std::time::Duration;

use serde_json::Value;

use crate::backend::{Events, RuntimeRef, make_run_id, target_name};
use crate::cli::{Cli, CliCommand};
use crate::clock::CancelToken;
use crate::error::{Error, ErrorKind, Result};
use crate::paths::HostPath;
use crate::transfer::*;

use super::slot::slot_read_making_way;
use super::{Inner, SLOT_TIMEOUT};

/// A part that did not get through is sent this often in all: a transfer of hundreds should not
/// end with one lost connection.
const ATTEMPTS: u32 = 3;
const RETRY_AFTER: Duration = Duration::from_secs(3);
/// How long code on the runtime may take over the parts of one call. Reading them from a mounted
/// Google Drive is the slow case.
const SNIPPET_TIMEOUT_SECS: u32 = 600;

struct Transfer<'a> {
    inner: &'a Inner,
    target: &'a RuntimeRef,
    session: String,
    /// Tells this transfer from any other, wherever it leaves a file.
    id: String,
    /// Where one part at a time waits for the CLI, or was put by it.
    scratch: HostPath,
    /// Code has run on the runtime, so something may be left there.
    on_runtime: Cell<bool>,
    /// A call ended without the runtime's answer, so what it asked for may have been done.
    unanswered: Cell<bool>,
    events: &'a Events<TransferProgress>,
}

/// Whether what failed on its way can get through when it is sent again.
fn passes(error: &Error) -> bool {
    matches!(
        error.kind,
        ErrorKind::ConnectionLost
            | ErrorKind::ExecTimeout
            | ErrorKind::Timeout
            | ErrorKind::Http
            | ErrorKind::Busy
    )
}

impl Inner {
    pub(super) fn transfer_file(
        &self,
        target: &RuntimeRef,
        file: &FileTransfer,
        events: &Events<TransferProgress>,
        cancel: &CancelToken,
    ) -> Result<TransferOutcome> {
        let id = format!("colab-playground-{}", make_run_id("file"));
        let transfer = Transfer {
            inner: self,
            target,
            session: target_name(target)?,
            scratch: self.layout(cancel)?.host_scratch().join(&id),
            id,
            on_runtime: Cell::default(),
            unanswered: Cell::default(),
            events,
        };
        let result = match file.direction {
            Direction::Upload => transfer.upload(file, cancel),
            Direction::Download => transfer.download(file, cancel),
        };
        // Whatever ended it, a cancel included: with a token of its own.
        let cleanup = CancelToken::new();
        let _ = self.fs().remove(&transfer.scratch, &cleanup);
        let uploaded = result.is_ok() && file.direction == Direction::Upload;
        if !uploaded && transfer.on_runtime.get() {
            // The transfer is over for whoever waits for it, so not for a whole sign-in.
            let _ = transfer.run_within(Some(SLOT_TIMEOUT), DISCARD, vec![], &cleanup);
        }
        result
    }
}

impl Transfer<'_> {
    /// Under `/tmp`, which the runtime empties with itself should nobody come back to clean up.
    fn stage(&self) -> String {
        format!("/tmp/{}", self.id)
    }

    fn part(&self, index: usize) -> String {
        format!("{}/{}", self.stage(), part_name(index))
    }

    fn progress(&self, remote: &str, bytes: u64, transferred: u64) {
        let _ = self.events.send(TransferProgress {
            remote: remote.to_owned(),
            bytes,
            transferred,
        });
    }

    /// Has `ask` call the CLI, and again when an account change stopped it. `wait` bounds how long
    /// that waits for a change to end.
    fn call<T>(
        &self,
        wait: Option<Duration>,
        cancel: &CancelToken,
        ask: impl Fn(&Cli, &HostPath, &CancelToken) -> Result<T>,
    ) -> Result<T> {
        loop {
            let (_guard, stop) = slot_read_making_way(&self.inner.slot, wait, cancel)?;
            let (cli, state) = self.inner.cli_of(&self.target.account, cancel)?;
            match ask(&cli, &state, &stop) {
                Err(error) if error.is(ErrorKind::Cancelled) && !cancel.is_cancelled() => {
                    self.unanswered.set(true);
                }
                result => return result,
            }
        }
    }

    /// Runs one of the snippets of [`crate::transfer`] on the runtime.
    fn run(&self, code: &str, env: Vec<(&str, String)>, cancel: &CancelToken) -> Result<Value> {
        self.run_within(None, code, env, cancel)
    }

    fn run_within(
        &self,
        wait: Option<Duration>,
        code: &str,
        env: Vec<(&str, String)>,
        cancel: &CancelToken,
    ) -> Result<Value> {
        let env: Vec<(String, String)> = env
            .into_iter()
            .chain([(ENV_STAGE, self.stage())])
            .map(|(key, value)| (key.to_owned(), value))
            .collect();
        let reply = self.call(wait, cancel, |cli, state, stop| {
            self.on_runtime.set(true);
            let reply = cli.exec_json(state, &self.session, &env, code, SNIPPET_TIMEOUT_SECS, stop);
            // It asks the runtime through the same address as an upload does.
            reply.map_err(|error| {
                let detail = cleaned(&error.detail);
                error.detail(detail)
            })
        });
        if reply.as_ref().is_err_and(passes) {
            self.unanswered.set(true);
        }
        check_reply(reply?)
    }

    /// Asks again while `again` says a failure can pass.
    fn retrying<T>(
        &self,
        again: impl Fn(&Error) -> bool,
        cancel: &CancelToken,
        mut ask: impl FnMut() -> Result<T>,
    ) -> Result<T> {
        for _ in 1..ATTEMPTS {
            match ask() {
                Err(error) if again(&error) => {
                    self.inner.cfg.clock.sleep(RETRY_AFTER, cancel)?;
                }
                result => return result,
            }
        }
        ask()
    }

    /// Has the CLI carry one part. What it reports does not tell a lost connection from a
    /// refusal, so any failure to copy is tried again.
    fn copy(&self, cmd: &CliCommand, cancel: &CancelToken) -> Result<()> {
        self.call(None, cancel, |cli, state, stop| cli.copy(state, cmd, stop))
    }

    fn copying<T>(&self, cancel: &CancelToken, ask: impl FnMut() -> Result<T>) -> Result<T> {
        self.retrying(
            |error| passes(error) || error.is(ErrorKind::TransferFailed),
            cancel,
            ask,
        )
    }

    fn upload(&self, file: &FileTransfer, cancel: &CancelToken) -> Result<TransferOutcome> {
        let mut source = Source::open(&file.local)?;
        let bytes = source.bytes();
        let overwrite = u8::from(file.overwrite).to_string();
        let name = file.local.file_name().unwrap_or_default();
        let prepared = self.retrying(passes, cancel, || {
            self.run(
                PREPARE_UPLOAD,
                vec![
                    (ENV_PATH, file.remote.clone()),
                    (ENV_NAME, name.to_string_lossy().into_owned()),
                    (ENV_SIZE, bytes.to_string()),
                    (ENV_OVERWRITE, overwrite.clone()),
                ],
                cancel,
            )
        })?;
        let remote = parse_prepared(&prepared)?;
        self.progress(&remote, bytes, 0);
        loop {
            let offset = source.read();
            let mut parts = Vec::new();
            while parts.len() < PARTS_AT_ONCE && source.read() < bytes {
                let part = source.next_part(UPLOAD_PART)?;
                let cmd = CliCommand::Upload {
                    name: self.session.clone(),
                    local: self.scratch.clone(),
                    remote: self.part(parts.len()),
                };
                self.inner.fs().write(&self.scratch, &part, cancel)?;
                self.copying(cancel, || self.copy(&cmd, cancel))?;
                parts.push(sha256(&part));
                self.progress(&remote, bytes, source.read());
            }
            self.retrying(passes, cancel, || {
                self.run(
                    APPEND_UPLOAD,
                    vec![
                        (ENV_OFFSET, offset.to_string()),
                        (ENV_PARTS, parts.join(",")),
                    ],
                    cancel,
                )
            })?;
            if source.read() == bytes {
                break;
            }
        }
        let sha256 = source.finish()?;
        cancel.commit()?;
        // Once an answer got lost, no later failure tells whether the file is in its place.
        self.unanswered.set(false);
        self.retrying(passes, cancel, || {
            self.run(
                PLACE_UPLOAD,
                vec![
                    (ENV_PATH, remote.clone()),
                    (ENV_SIZE, bytes.to_string()),
                    (ENV_SHA256, sha256.clone()),
                    (ENV_OVERWRITE, overwrite.clone()),
                ],
                cancel,
            )
        })
        .map_err(|error| {
            if !self.unanswered.get() {
                return error;
            }
            let mut detail = "the file may be in its place all the same".to_owned();
            if !error.detail.is_empty() {
                detail = format!("{detail}: {}", error.detail);
            }
            error.detail(detail)
        })?;
        Ok(TransferOutcome {
            remote,
            bytes,
            sha256,
        })
    }

    fn download(&self, file: &FileTransfer, cancel: &CancelToken) -> Result<TransferOutcome> {
        // First, so that nothing is read on the runtime for a destination that is refused.
        let mut copy =
            Destination::create(&file.local, file.overwrite, &self.id, &self.inner.downloads)?;
        // The CLI makes no folder, and writes over this file with the owner-only mode it has.
        self.inner.fs().write(&self.scratch, b"", cancel)?;
        let (mut transferred, mut stamp) = (0, String::new());
        let (remote, bytes) = loop {
            let staged = parse_staged(self.retrying(passes, cancel, || {
                self.run(
                    STAGE_DOWNLOAD,
                    vec![
                        (ENV_PATH, file.remote.clone()),
                        (ENV_OFFSET, transferred.to_string()),
                        (ENV_STAMP, stamp.clone()),
                        (ENV_PART_BYTES, DOWNLOAD_PART.to_string()),
                        (ENV_PARTS_AT_ONCE, PARTS_AT_ONCE.to_string()),
                    ],
                    cancel,
                )
            })?)?;
            self.progress(&staged.path, staged.size, transferred);
            for (index, sha256) in staged.parts.iter().enumerate() {
                let part = self.fetch(index, sha256, cancel)?;
                copy.write(&part)?;
                transferred += part.len() as u64;
                self.progress(&staged.path, staged.size, transferred);
            }
            if transferred >= staged.size {
                break (staged.path, staged.size);
            }
            if staged.parts.is_empty() {
                return Err(Error::new(ErrorKind::Parse).detail("the runtime sent no more parts"));
            }
            stamp = staged.stamp;
        };
        cancel.commit()?;
        Ok(TransferOutcome {
            remote,
            bytes,
            sha256: copy.finish()?,
        })
    }

    fn fetch(&self, index: usize, expected: &str, cancel: &CancelToken) -> Result<Vec<u8>> {
        let cmd = CliCommand::Download {
            name: self.session.clone(),
            remote: self.part(index),
            local: self.scratch.clone(),
        };
        self.copying(cancel, || {
            self.copy(&cmd, cancel)?;
            let part = self.inner.fs().read_bytes(&self.scratch, cancel)?;
            part.filter(|part| sha256(part) == expected).ok_or_else(|| {
                Error::new(ErrorKind::TransferFailed).detail("a part arrived damaged")
            })
        })
    }
}
