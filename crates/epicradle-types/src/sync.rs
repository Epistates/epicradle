//! Poison-tolerant lock helpers.
//!
//! A panic while a guard is held poisons a `std` lock. The data behind epiCradle's locks is plain
//! bookkeeping (caches, maps, counters and slots) that stays valid after a panic, so these
//! helpers recover the guard instead of turning one panic into a permanent failure of every
//! later caller. Use them instead of `lock().expect(..)` or `lock().unwrap()`.
//!
//! The one rule for adding a new lock: do not guard data whose update has to be all-or-nothing
//! across several statements with these helpers. Build the new value first and assign it in one
//! step, or use a lock that is allowed to fail loudly.

use std::sync::{Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

/// Locks `mutex`, recovering the guard if it was poisoned.
pub fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Read-locks `rw`, recovering the guard if it was poisoned.
pub fn read<T: ?Sized>(rw: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    rw.read().unwrap_or_else(PoisonError::into_inner)
}

/// Write-locks `rw`, recovering the guard if it was poisoned.
pub fn write<T: ?Sized>(rw: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    rw.write().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn recovers_poisoned_locks() {
        let m = Arc::new(Mutex::new(1));
        let m2 = Arc::clone(&m);
        let _ = std::thread::spawn(move || {
            let _g = m2.lock().unwrap();
            panic!("poison");
        })
        .join();
        assert!(m.is_poisoned());
        *lock(&m) += 1;
        assert_eq!(*lock(&m), 2);

        let r = Arc::new(RwLock::new(1));
        let r2 = Arc::clone(&r);
        let _ = std::thread::spawn(move || {
            let _g = r2.write().unwrap();
            panic!("poison");
        })
        .join();
        *write(&r) += 1;
        assert_eq!(*read(&r), 2);
    }
}
