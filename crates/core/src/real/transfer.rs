//! Copying a file to or from a runtime ([`Backend::transfer_file`]), in parts that
//! `colab upload` and `colab download` carry (see [`crate::transfer`]).
//!
//! The credential slot is taken for each call of the CLI and not for the transfer, so a long one
//! never keeps the user from switching accounts: the next call then fails, and the transfer
//! with it.

use std::cell::RefCell;
use std::time::Duration;

use serde_json::Value;

use crate::backend::{Events, RuntimeRef, make_run_id, target_name};
use crate::cli::CliCommand;
use crate::clock::CancelToken;
use crate::error::{Error, ErrorKind, Result};
use crate::paths::HostPath;
use crate::transfer::*;

use super::Inner;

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
    /// Code has run on the runtime, so something may be left there: beside this file, once an
    /// upload knows where it goes.
    on_runtime: RefCell<Option<String>>,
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
            on_runtime: RefCell::default(),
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
        if !uploaded && let Some(beside) = transfer.on_runtime.take() {
            let _ = transfer.run(DISCARD, vec![(ENV_PATH, beside)], &cleanup);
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

    /// Runs one of the snippets of [`crate::transfer`] on the runtime.
    fn run(&self, code: &str, env: Vec<(&str, String)>, cancel: &CancelToken) -> Result<Value> {
        let (_guard, cli, state) = self.inner.cli_for(&self.target.account, cancel)?;
        let env: Vec<(String, String)> = env
            .into_iter()
            .chain([(ENV_STAGE, self.stage())])
            .map(|(key, value)| (key.to_owned(), value))
            .collect();
        self.on_runtime.borrow_mut().get_or_insert_default();
        let reply = cli.exec_json(
            &state,
            &self.session,
            &env,
            code,
            SNIPPET_TIMEOUT_SECS,
            cancel,
        );
        // It asks the runtime through the same address as an upload does.
        check_reply(reply.map_err(|error| {
            let detail = cleaned(&error.detail);
            error.detail(detail)
        })?)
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
        let (_guard, cli, state) = self.inner.cli_for(&self.target.account, cancel)?;
        cli.copy(&state, cmd, cancel)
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
        *self.on_runtime.borrow_mut() = Some(remote.clone());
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
            let last = source.read() == bytes;
            let whole = if last {
                let sha256 = source.finish()?;
                cancel.commit()?;
                Some(sha256)
            } else {
                None
            };
            let append = || {
                self.run(
                    APPEND_UPLOAD,
                    vec![
                        (ENV_PATH, remote.clone()),
                        (ENV_OFFSET, offset.to_string()),
                        (ENV_SIZE, bytes.to_string()),
                        (ENV_PARTS, parts.join(",")),
                        (ENV_LAST, u8::from(last).to_string()),
                        (ENV_OVERWRITE, overwrite.clone()),
                    ],
                    cancel,
                )
            };
            match whole {
                // Sent once: when only its answer got lost, the file is in its place, and
                // sending it again would find that file in the way.
                Some(sha256) => {
                    append()?;
                    return Ok(TransferOutcome {
                        remote,
                        bytes,
                        sha256,
                    });
                }
                None => self.retrying(passes, cancel, append)?,
            };
        }
    }

    fn download(&self, file: &FileTransfer, cancel: &CancelToken) -> Result<TransferOutcome> {
        // First, so that nothing is read on the runtime for a destination that is refused.
        let mut copy = Destination::create(&file.local, file.overwrite, &self.id)?;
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
