//! `upload` and `download`: one file copied between this computer and a runtime.
//!
//! One backend call copies the whole file, so its end is the operation's end and cancelling it is
//! cancelling that call.

use std::path::Path;

use colab_playground_core::{
    Error, ErrorKind,
    backend::RuntimeRef,
    sessions::validate_session_name,
    transfer::{Direction, FileTransfer, Looked, TransferOutcome, TransferProgress},
};
use gpui::Context;
use serde::Serialize;
use serde_json::{Value, json};

use super::{Kind, KindAnswer, Operation, Refusal, TargetRuntime};
use crate::{
    control::{Code, OperationState, TransferArgs},
    i18n::keys,
    state::{AppState, Op, key_of, runtime_label},
};

/// The most files the app copies at once: each keeps a thread and this computer's connection
/// busy.
pub const TRANSFER_LIMIT: usize = 4;

/// What an operation that copies a file keeps.
pub(super) struct Transfer {
    target: RuntimeRef,
    label: String,
    file: FileTransfer,
    /// The whole file's size: an upload knows it from the start, a download from the runtime.
    bytes: Option<u64>,
    transferred: u64,
    /// SHA-256 of the file, once it is whole at its destination.
    sha256: Option<String>,
}

#[derive(Serialize)]
pub(super) struct TransferAnswer<'a> {
    runtime: TargetRuntime<'a>,
    /// The file itself, also where a folder was named.
    local_path: &'a Path,
    /// The file on the runtime; for an upload to a folder, that folder until the runtime told
    /// the two apart.
    remote_path: &'a str,
    bytes: Option<u64>,
    transferred_bytes: u64,
    sha256: Option<&'a str>,
}

impl Transfer {
    pub(super) fn answer(&self) -> KindAnswer<'_> {
        let answer = TransferAnswer {
            runtime: TargetRuntime {
                id: &self.target,
                label: &self.label,
            },
            local_path: &self.file.local,
            remote_path: &self.file.remote,
            bytes: self.bytes,
            transferred_bytes: self.transferred,
            sha256: self.sha256.as_deref(),
        };
        match self.file.direction {
            Direction::Upload => KindAnswer::Upload(answer),
            Direction::Download => KindAnswer::Download(answer),
        }
    }

    fn progressed(&mut self, progress: TransferProgress) {
        self.file.remote = progress.remote;
        self.bytes = Some(progress.bytes);
        self.transferred = progress.transferred;
    }

    fn finished(&mut self, outcome: &TransferOutcome) {
        self.progressed(TransferProgress {
            remote: outcome.remote.clone(),
            bytes: outcome.bytes,
            transferred: outcome.bytes,
        });
        self.sha256 = Some(outcome.sha256.clone());
    }

    /// The file's name, for a toast.
    fn name(&self) -> String {
        let name = self.file.local.file_name().unwrap_or_default();
        name.to_string_lossy().into_owned()
    }
}

/// Why a file cannot be copied, for what [`crate::control::Command::look`] found on this
/// computer.
fn local_refusal(error: &Error) -> Refusal {
    let path = error.param("path").unwrap_or_default();
    match error.kind {
        ErrorKind::FileNotFound => Refusal::new(
            Code::FileNotFound,
            format!("nothing is at {path} on this computer"),
        ),
        ErrorKind::NotAFile => Refusal::new(
            Code::NotAFile,
            format!(
                "{path} is no file. One file is copied at a time; a folder goes as an archive, \
                 such as a .tar or .zip"
            ),
        ),
        ErrorKind::FileExists => Refusal::new(
            Code::FileExists,
            format!("{path} is on this computer already; it is replaced only with overwrite"),
        ),
        _ => Refusal::new(Code::InvalidRequest, error.detail.clone()),
    }
}

/// The backend call that copies operation `id`'s file.
fn transfer_op(id: &str) -> Op {
    Op::Transfer(key_of(&id))
}

impl AppState {
    /// `upload` and `download`: copies a file to or from a named runtime of the active account.
    /// `looked` is what is on this computer for it, and which way it goes.
    pub(in crate::state::control) fn control_transfer(
        &mut self,
        args: TransferArgs,
        looked: Option<Result<Looked, Error>>,
        cx: &mut Context<Self>,
    ) -> Result<Value, Refusal> {
        let runtime = self.runtime_on_active_account(&args.runtime, args.account.as_deref())?;
        let label = runtime_label(runtime);
        // As for `exec`.
        let reachable = runtime
            .id
            .name
            .as_deref()
            .is_some_and(|name| validate_session_name(name).is_ok());
        if !reachable {
            return Refusal::err(
                Code::UnnamedRuntime,
                format!(
                    "{label} has no session name this app can reach it by, which copying files \
                     needs"
                ),
            );
        }
        let Looked { file, local_bytes } = match looked {
            Some(looked) => looked.map_err(|error| local_refusal(&error))?,
            None => {
                return Refusal::err(Code::InvalidRequest, "the file could not be looked at");
            }
        };
        if self.copying_files() >= TRANSFER_LIMIT {
            return Refusal::err(
                Code::TransferLimitReached,
                format!(
                    "{TRANSFER_LIMIT} files are being copied already, as many as the app copies \
                     at once; wait for one to end, or cancel one"
                ),
            );
        }
        let upload = file.direction == Direction::Upload;
        if !args.yes {
            return Ok(self.reply_preview(json!({
                "runtime": self.runtime_answer(runtime),
                "local_path": &file.local,
                "remote_path": &file.remote,
                // What is on the runtime shows once the copy runs: the app has not looked there.
                "bytes": local_bytes.filter(|_| upload),
                "replaces_file": (!upload).then_some(local_bytes.is_some()),
                "overwrite": file.overwrite,
            })));
        }
        let target = runtime.id.clone();
        let email = runtime.account_email.clone();
        let transfer = Transfer {
            target: target.clone(),
            label: label.clone(),
            file: file.clone(),
            bytes: local_bytes.filter(|_| upload),
            transferred: 0,
            sha256: None,
        };
        let name = transfer.name();
        let id = self.begin_operation(
            Some(target.account.clone()),
            email,
            Kind::Transfer(transfer),
        );
        let (toast, way) = if upload {
            (keys::CTL_UPLOADING_TOAST, "to")
        } else {
            (keys::CTL_DOWNLOADING_TOAST, "from")
        };
        log::info!("control: copying a file {way} {label} as operation {id}");
        let (progressed, ended) = (id.clone(), id.clone());
        self.run_backend_streaming(
            transfer_op(&id),
            cx,
            move |backend, events, cancel| backend.transfer_file(&target, &file, events, cancel),
            move |state, progress, _| {
                if let Some(transfer) = state.transfer_mut(&progressed) {
                    transfer.progressed(progress);
                }
            },
            move |state, result, _| {
                if let (Ok(outcome), Some(transfer)) = (&result, state.transfer_mut(&ended)) {
                    transfer.finished(outcome);
                }
                state.operation_ended(&ended, result.as_ref().map(|_| None));
            },
        );
        self.toast_from_command_line(toast, &[("file", &name), ("name", &label)], cx);
        self.operation_reply(&id)
    }

    /// `cancel` of an operation that copies a file. One whose file is being put in its place
    /// already runs to its end.
    pub(super) fn control_cancel_transfer(
        &mut self,
        id: &str,
        cx: &mut Context<Self>,
    ) -> Result<Value, Refusal> {
        // A second cancel changes nothing.
        if !self.is_cancelling_transfer(id)
            && self.ops.cancel(transfer_op(id))
            && let Some(name) = self.transfer_mut(id).map(|transfer| transfer.name())
        {
            log::info!("control: cancelling operation {id}");
            self.toast_from_command_line(
                keys::CTL_CANCELLING_TRANSFER_TOAST,
                &[("file", &name)],
                cx,
            );
            cx.notify();
        }
        self.operation_reply(id)
    }

    pub(super) fn is_cancelling_transfer(&self, id: &str) -> bool {
        self.ops.is_cancelling(transfer_op(id))
    }

    /// How many files are being copied now.
    pub(in crate::state::control) fn copying_files(&self) -> usize {
        self.operations
            .list
            .iter()
            .filter(|operation| {
                operation.state == OperationState::Running
                    && matches!(operation.kind, Kind::Transfer(_))
            })
            .count()
    }

    fn transfer_mut(&mut self, id: &str) -> Option<&mut Transfer> {
        match self.operations.find_mut(id) {
            Some(Operation {
                state: OperationState::Running,
                kind: Kind::Transfer(transfer),
                ..
            }) => Some(transfer),
            _ => None,
        }
    }
}
