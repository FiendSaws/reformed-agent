//! Poison-safe synchronization helpers for [`std::sync::Mutex`] and [`std::sync::RwLock`].
//!
//! Recovering a poisoned lock guard avoids cascading panics across threads when
//! a single worker panics while holding a lock.

use std::sync::{Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

/// Extension methods for acquiring a [`Mutex`] without panicking on poison.
pub trait MutexExt<T: ?Sized> {
    /// Locks the mutex, recovering the inner guard if a prior holder panicked.
    fn lock_or_recover(&self) -> MutexGuard<'_, T>;
}

impl<T: ?Sized> MutexExt<T> for Mutex<T> {
    fn lock_or_recover(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Extension methods for acquiring an [`RwLock`] without panicking on poison.
pub trait RwLockExt<T: ?Sized> {
    /// Acquires a shared read guard, recovering the inner guard if a prior writer panicked.
    fn read_or_recover(&self) -> RwLockReadGuard<'_, T>;

    /// Acquires an exclusive write guard, recovering the inner guard if a prior writer panicked.
    fn write_or_recover(&self) -> RwLockWriteGuard<'_, T>;
}

impl<T: ?Sized> RwLockExt<T> for RwLock<T> {
    fn read_or_recover(&self) -> RwLockReadGuard<'_, T> {
        self.read().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write_or_recover(&self) -> RwLockWriteGuard<'_, T> {
        self.write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn mutex_lock_or_recover_handles_clean_and_poisoned_states() {
        let mutex = Arc::new(Mutex::new(10u32));
        assert_eq!(*mutex.lock_or_recover(), 10);

        let poisoner = Arc::clone(&mutex);
        let handle = std::thread::spawn(move || {
            let mut guard = poisoner.lock().expect("lock before panic");
            *guard = 42;
            panic!("intentional poison");
        });
        assert!(handle.join().is_err());
        assert!(mutex.is_poisoned());

        let mut recovered = mutex.lock_or_recover();
        assert_eq!(*recovered, 42);
        *recovered = 99;
        drop(recovered);
        assert_eq!(*mutex.lock_or_recover(), 99);
    }

    #[test]
    fn rwlock_read_and_write_or_recover_handle_clean_and_poisoned_states() {
        let lock = Arc::new(RwLock::new(String::from("init")));
        assert_eq!(&*lock.read_or_recover(), "init");
        *lock.write_or_recover() = String::from("updated");
        assert_eq!(&*lock.read_or_recover(), "updated");

        let poisoner = Arc::clone(&lock);
        let handle = std::thread::spawn(move || {
            let mut guard = poisoner.write().expect("write lock before panic");
            *guard = String::from("poisoned-val");
            panic!("intentional rwlock poison");
        });
        assert!(handle.join().is_err());
        assert!(lock.is_poisoned());

        assert_eq!(&*lock.read_or_recover(), "poisoned-val");
        *lock.write_or_recover() = String::from("healed");
        assert_eq!(&*lock.read_or_recover(), "healed");
    }
}
