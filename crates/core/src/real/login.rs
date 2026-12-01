//! Adding an account: the Colab CLI's sign-in, with the credential slot held alone.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use crate::accounts::{Account, AccountId, classify_login_failure};
use crate::backend::*;
use crate::clock::CancelToken;
use crate::error::{Error, ErrorKind, Result};
use crate::host::Stream;

use super::Inner;
use super::slot::WriteGuard;

pub(super) struct RealLoginFlow {
    pub(super) inner: Arc<Inner>,
    pub(super) child: Option<crate::host::HostChild>,
    pub(super) url: String,
    pub(super) new_id: AccountId,
    pub(super) finished: bool,
    pub(super) _guard: WriteGuard,
}

impl RealLoginFlow {
    pub(super) fn rollback(&mut self) -> Result<()> {
        if let Some(mut c) = self.child.take() {
            c.kill();
        }
        self.finished = true;
        let r = self
            .inner
            .helper()
            .and_then(|h| h.rollback_add(&CancelToken::new()))
            .map(|_| ());
        self.inner.login_active.store(false, Ordering::SeqCst);
        self.inner.st().active_known = false;
        r
    }
}

impl Drop for RealLoginFlow {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.rollback();
        }
    }
}

impl LoginFlow for RealLoginFlow {
    fn auth_url(&self) -> &str {
        &self.url
    }

    fn submit_code(mut self: Box<Self>, code: &str, cancel: &CancelToken) -> Result<Account> {
        let code = code.trim();
        if code.is_empty() || code.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(Error::invalid("code", "paste the code exactly as shown"));
        }
        let mut child = self
            .child
            .take()
            .ok_or_else(|| Error::new(ErrorKind::LoginCancelled))?;
        child.write_stdin(format!("{code}\n").as_bytes())?;
        child.close_stdin();
        let deadline = Instant::now() + Duration::from_secs(180);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        loop {
            if cancel.is_cancelled() {
                self.child = Some(child);
                let _ = self.rollback();
                return Err(Error::cancelled());
            }
            match child.recv_line(Duration::from_millis(100)) {
                Ok(l) if l.stream == Stream::Stdout => out.push(l.text),
                Ok(l) => err.push(l.text),
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
            if Instant::now() > deadline {
                self.child = Some(child);
                let _ = self.rollback();
                return Err(Error::new(ErrorKind::Timeout));
            }
        }
        let code = child.wait();
        if code != Some(0) {
            let e = classify_login_failure(&out.join("\n"), &err.join("\n"));
            let _ = self.rollback();
            return Err(e);
        }
        let helper = self.inner.helper()?;
        let nc = CancelToken::new();
        let email = match helper.finish_add(&self.new_id, &nc) {
            Ok(e) => e,
            Err(e) => {
                let _ = self.rollback();
                return Err(e);
            }
        };
        self.finished = true;
        self.inner.login_active.store(false, Ordering::SeqCst);
        let now = self.inner.now();
        let existing = self.inner.st().accounts.by_email(&email).cloned();
        let account = match existing {
            // Signed in again to a saved account: keep its id (and state file).
            Some(mut a) => {
                helper.adopt(&a.id, &nc)?;
                let mut known = self.inner.known();
                known.push(self.new_id.clone());
                let _ = helper.remove(&self.new_id, &known, &nc);
                a.updated_at = now;
                a
            }
            None => Account {
                id: self.new_id.clone(),
                email: Some(email),
                created_at: now,
                updated_at: now,
                usage: None,
            },
        };
        let mut st = self.inner.st();
        st.accounts.upsert(account.clone())?;
        st.active = Some(account.id.clone());
        st.active_known = true;
        Ok(account)
    }

    fn cancel(mut self: Box<Self>) -> Result<()> {
        self.rollback()
    }
}
