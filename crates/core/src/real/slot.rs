//! The credential slot lock of the [module doc](super): shared by CLI operations, held alone
//! while accounts change. Work that can hold it for long makes way for a change
//! ([`slot_read_making_way`]).

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::clock::CancelToken;
use crate::error::{Error, ErrorKind, Result};

/// How often a wait that a cancel ends looks for one.
const CANCEL_SEEN_WITHIN: Duration = Duration::from_millis(50);

#[derive(Default)]
struct SlotState {
    readers: u32,
    writer: bool,
    /// Account changes that wait for the readers to be done.
    waiting: u32,
    /// Cancelled as long as one waits, for the readers that make way.
    make_way: CancelToken,
}

#[derive(Default)]
pub(super) struct SlotLock {
    state: Mutex<SlotState>,
    cv: Condvar,
}

pub(super) struct ReadGuard(Arc<SlotLock>);
pub(super) struct WriteGuard(Arc<SlotLock>);

impl Drop for ReadGuard {
    fn drop(&mut self) {
        let mut s = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        s.readers -= 1;
        self.0.cv.notify_all();
    }
}

impl Drop for WriteGuard {
    fn drop(&mut self) {
        let mut s = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        s.writer = false;
        self.0.cv.notify_all();
    }
}

pub(super) fn slot_read(lock: &Arc<SlotLock>, timeout: Duration) -> Result<ReadGuard> {
    let deadline = Instant::now() + timeout;
    let mut s = lock.state.lock().unwrap_or_else(|e| e.into_inner());
    while s.writer {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(changing());
        }
        s = lock
            .cv
            .wait_timeout(s, left)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
    s.readers += 1;
    Ok(ReadGuard(lock.clone()))
}

/// [`slot_read`] for work that an account change must not wait for: it has to end once the token
/// that comes with the guard is cancelled, by such a change or by `cancel`. It goes behind the
/// changes that wait already, or several of its kind would leave no moment without a reader.
/// Without a `timeout` it waits for as long as a change takes, which is minutes for a sign-in.
pub(super) fn slot_read_making_way(
    lock: &Arc<SlotLock>,
    timeout: Option<Duration>,
    cancel: &CancelToken,
) -> Result<(ReadGuard, CancelToken)> {
    let deadline = timeout.map(|timeout| Instant::now() + timeout);
    let mut s = lock.state.lock().unwrap_or_else(|e| e.into_inner());
    while s.writer || s.waiting > 0 {
        cancel.check()?;
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Err(changing());
        }
        s = lock
            .cv
            .wait_timeout(s, CANCEL_SEEN_WITHIN)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
    s.readers += 1;
    let stop = CancelToken::following(&[cancel, &s.make_way]);
    Ok((ReadGuard(lock.clone()), stop))
}

fn changing() -> Error {
    Error::new(ErrorKind::Busy).detail("an account change is in progress")
}

pub(super) fn slot_write(lock: &Arc<SlotLock>, timeout: Duration) -> Result<WriteGuard> {
    let deadline = Instant::now() + timeout;
    let mut s = lock.state.lock().unwrap_or_else(|e| e.into_inner());
    s.waiting += 1;
    s.make_way.cancel();
    let free = loop {
        if !s.writer && s.readers == 0 {
            break true;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break false;
        }
        s = lock
            .cv
            .wait_timeout(s, left)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    };
    s.waiting -= 1;
    if s.waiting == 0 {
        s.make_way = CancelToken::new();
    }
    if !free {
        lock.cv.notify_all();
        return Err(Error::new(ErrorKind::Busy)
            .detail("Colab operations are running on the active account"));
    }
    s.writer = true;
    Ok(WriteGuard(lock.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_that_makes_way_ends_for_a_change_and_waits_behind_it() {
        let lock = Arc::new(SlotLock::default());
        let cancel = CancelToken::new();
        let enter = |timeout| slot_read_making_way(&lock, timeout, &cancel);
        let refused = |entered: Result<_>| entered.is_err_and(|e| e.is(ErrorKind::Busy));

        let (guard, stop) = enter(None).unwrap();
        assert!(!stop.is_cancelled());
        let change = std::thread::scope(|scope| {
            let change = scope.spawn(|| slot_write(&lock, Duration::from_secs(60)));
            let deadline = Instant::now() + Duration::from_secs(30);
            while !stop.is_cancelled() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            let (told, behind) = (stop.is_cancelled(), refused(enter(Some(Duration::ZERO))));
            drop(guard);
            assert!(told, "the work learns that a change waits");
            assert!(behind, "and does not start again before it");
            change.join().unwrap().unwrap()
        });
        assert!(refused(enter(Some(Duration::ZERO))), "nor during it");
        drop(change);

        let (_guard, stop) = enter(None).unwrap();
        assert!(!stop.is_cancelled());
        assert!(slot_write(&lock, Duration::ZERO).is_err());
        assert!(stop.is_cancelled(), "a change that gives up had asked too");
        let (_guard, stop) = enter(None).unwrap();
        assert!(!stop.is_cancelled(), "and holds up nothing afterwards");
        cancel.cancel();
        assert!(stop.is_cancelled());
    }
}
