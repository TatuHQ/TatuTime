//! One poisoning policy for in-process locks (#572): recover the guard and
//! keep serving. A panic mid-update must not wedge the API; the values these
//! locks protect are either whole documents or counters whose invariants are
//! re-established on the next write.
//!
//! The store writer lock is the deliberate exception: a panic there may have
//! left a partial document, so `Store::write_lock` stays fail-closed.

use std::sync::{Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

pub fn read_lock<T>(l: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    match l.read() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

pub fn write_lock<T>(l: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    match l.write() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::RwLock;

    #[test]
    fn poisoned_mutex_and_rwlock_guards_are_recovered() {
        let mutex = Mutex::new(1_u8);
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let _guard = mutex.lock().unwrap();
            panic!("poison the mutex");
        }));
        assert_eq!(*lock(&mutex), 1);

        let rw = RwLock::new(2_u8);
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let _guard = rw.write().unwrap();
            panic!("poison the rwlock");
        }));
        assert_eq!(*read_lock(&rw), 2);
        *write_lock(&rw) = 3;
        assert_eq!(*read_lock(&rw), 3);
    }
}
