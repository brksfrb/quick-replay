//! Saves the replay buffer when the process is about to die from a crash, if the user turned
//! "Recover replays" on.
//!
//! The buffer lives in RAM and nothing is written while things work. (It used to be copied to
//! disk every 20 seconds, which at high bitrates meant hundreds of megabytes rewritten over and
//! over.) An unhandled native exception or a Rust panic wakes a thread that was parked for this
//! at startup. That thread writes the buffer once; the crashing thread waits for it, up to
//! [`WAIT_MS`], and then lets the crash take its normal course (error report, supervisor restart).
//!
//! Not covered: power loss, a blue screen, and the process being killed from outside.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, TryLockError};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject, INFINITE};

/// What to run when the process crashes. It must not assume any lock is free.
pub type Save = Arc<dyn Fn() + Send + Sync>;

/// How long the crashing thread waits for the buffer to reach the disk.
const WAIT_MS: u32 = 15_000;
/// How long the save thread waits for the registration lock.
const SOURCE_LOCK_LIMIT: Duration = Duration::from_secs(1);
/// Unhandled exception filter result: carry on with the default handling.
const EXCEPTION_CONTINUE_SEARCH: i32 = 0;

struct Events {
    wake: isize,
    done: isize,
}

static EVENTS: OnceLock<Events> = OnceLock::new();
static SOURCE: Mutex<Option<Save>> = Mutex::new(None);
static TRIGGERED: AtomicBool = AtomicBool::new(false);
/// The "Recover replays" setting. Off (the default): a crash writes nothing.
static ENABLED: AtomicBool = AtomicBool::new(false);

pub fn set_enabled(enabled: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

type Filter = unsafe extern "system" fn(*const c_void) -> i32;

#[link(name = "kernel32")]
extern "system" {
    fn SetUnhandledExceptionFilter(filter: Option<Filter>) -> *const c_void;
}

/// Takes `mutex` without ever blocking for longer than `limit`: the thread that crashed may be
/// the one holding it.
pub fn lock_within<T>(mutex: &Mutex<T>, limit: Duration) -> Option<std::sync::MutexGuard<'_, T>> {
    let deadline = Instant::now() + limit;
    loop {
        match mutex.try_lock() {
            Ok(guard) => return Some(guard),
            Err(TryLockError::Poisoned(poisoned)) => return Some(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(TryLockError::WouldBlock) => return None,
        }
    }
}

/// Replaces what is saved on a crash. The newest registration wins.
pub fn set_source(save: Save) {
    if let Some(mut source) = lock_within(&SOURCE, SOURCE_LOCK_LIMIT) {
        *source = Some(save);
    }
}

/// Starts the parked save thread and hooks crashes. Call once, after the logger is set up.
pub fn install() {
    let events = unsafe { (CreateEventW(None, false, false, None), CreateEventW(None, false, false, None)) };
    let (Ok(wake), Ok(done)) = events else {
        log::warn!("crash save unavailable: could not create its events");
        return;
    };
    let (wake, done) = (wake.0 as isize, done.0 as isize);
    let spawned = std::thread::Builder::new().name("crash-save".into()).spawn(move || {
        unsafe { WaitForSingleObject(HANDLE(wake as *mut _), INFINITE) };
        let save = lock_within(&SOURCE, SOURCE_LOCK_LIMIT).and_then(|source| source.clone());
        if let Some(save) = save {
            save();
        }
        log::logger().flush();
        let _ = unsafe { SetEvent(HANDLE(done as *mut _)) };
    });
    if let Err(err) = spawned {
        log::warn!("crash save unavailable: {err}");
        return;
    }
    if EVENTS.set(Events { wake, done }).is_err() {
        return;
    }
    unsafe { SetUnhandledExceptionFilter(Some(on_unhandled_exception)) };
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        previous(info);
        trigger();
    }));
}

unsafe extern "system" fn on_unhandled_exception(_info: *const c_void) -> i32 {
    trigger();
    EXCEPTION_CONTINUE_SEARCH
}

/// Runs the registered save on the parked thread and waits for it. Only the first crash does
/// anything: a second fault (for example inside the save itself) returns at once.
fn trigger() {
    if !enabled() || TRIGGERED.swap(true, Ordering::SeqCst) {
        return;
    }
    let Some(events) = EVENTS.get() else { return };
    unsafe {
        if SetEvent(HANDLE(events.wake as *mut _)).is_ok() {
            WaitForSingleObject(HANDLE(events.done as *mut _), WAIT_MS);
        }
    }
}

/// Debug builds only: `QUICKREPLAY_TEST_CRASH=av:20` (or `panic:20`) crashes the calling thread
/// once it has run for that many seconds, to check that the buffer reaches the disk.
#[cfg(debug_assertions)]
pub fn test_crash_due(running_for: Duration) {
    static PLAN: OnceLock<Option<(String, u64)>> = OnceLock::new();
    let plan = PLAN.get_or_init(|| {
        let value = std::env::var("QUICKREPLAY_TEST_CRASH").ok()?;
        let (kind, seconds) = value.split_once(':')?;
        Some((kind.to_string(), seconds.parse().ok()?))
    });
    let Some((kind, seconds)) = plan else { return };
    if running_for < Duration::from_secs(*seconds) {
        return;
    }
    log::warn!("QUICKREPLAY_TEST_CRASH: crashing on purpose ({kind})");
    match kind.as_str() {
        "panic" => panic!("QUICKREPLAY_TEST_CRASH"),
        _ => unsafe { std::ptr::null_mut::<u32>().write_volatile(1) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_within_gives_up_on_a_held_lock_and_takes_a_free_one() {
        let mutex = Mutex::new(1);
        let held = mutex.lock().unwrap();
        assert!(lock_within(&mutex, Duration::from_millis(20)).is_none());
        drop(held);
        assert_eq!(lock_within(&mutex, Duration::from_millis(20)).map(|guard| *guard), Some(1));
    }

    #[test]
    fn lock_within_takes_a_poisoned_lock() {
        let mutex = Arc::new(Mutex::new(7));
        let other = mutex.clone();
        let _ = std::thread::spawn(move || {
            let _guard = other.lock().unwrap();
            panic!("poison the lock");
        })
        .join();
        assert_eq!(lock_within(&mutex, Duration::from_millis(20)).map(|guard| *guard), Some(7));
    }
}
