//! Adding an account: the simulated sign-in.

use crate::accounts::Account;
use crate::backend::*;
use crate::clock::CancelToken;
use crate::error::{Error, ErrorKind, Result};

use super::{MAccount, MockBackend, MockLoginFailure};

pub(super) struct MockLoginFlow {
    pub(super) m: MockBackend,
    pub(super) url: String,
    pub(super) finished: bool,
}

impl Drop for MockLoginFlow {
    /// Like the real flow: anything but success restores the previous account.
    fn drop(&mut self) {
        if !self.finished {
            let mut w = self.m.w();
            w.rollback_add();
            w.login_live = false;
        }
    }
}

impl LoginFlow for MockLoginFlow {
    fn auth_url(&self) -> &str {
        &self.url
    }

    fn submit_code(mut self: Box<Self>, code: &str, cancel: &CancelToken) -> Result<Account> {
        if code.trim().is_empty() {
            return Err(Error::invalid("code", "paste the code exactly as shown"));
        }
        self.m.step(cancel)?;
        match self.m.w().failures.login {
            Some(MockLoginFailure::InvalidCode) => {
                return Err(Error::new(ErrorKind::LoginInvalidCode));
            }
            Some(MockLoginFailure::VerificationFailed) => {
                return Err(Error::new(ErrorKind::LoginVerificationFailed));
            }
            _ => {}
        }
        let now = self.m.now_();
        let mut w = self.m.w();
        let id = w.fresh_account_id();
        let email = format!("user{}@example.com", w.accounts.len() + 1);
        w.accounts.push(MAccount {
            id: id.clone(),
            email: email.clone(),
            created_at: now,
            balance: 100.0,
        });
        w.active = Some(id.clone());
        w.pending_add = None;
        w.login_live = false;
        w.tunnels.clear();
        drop(w);
        self.finished = true;
        Ok(Account {
            id,
            email: Some(email),
            created_at: now,
            updated_at: now,
            usage: None,
        })
    }

    fn cancel(self: Box<Self>) -> Result<()> {
        Ok(())
    }
}
