//! `--start`: opens a picture as always, says how long each step to it took,
//! and closes again.

use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// What there was, in turn, and how long after the start. `None` as long as
/// nobody asked for it.
static STEPS: Mutex<Option<Vec<(&str, Instant)>>> = Mutex::new(None);

fn with<T>(does: impl FnOnce(&mut Option<Vec<(&'static str, Instant)>>) -> T) -> T {
    does(&mut STEPS.lock().unwrap_or_else(PoisonError::into_inner))
}

pub fn begin() {
    with(|steps| *steps = Some(vec![("the program itself", began())]));
    step("its first line");
}

pub fn on() -> bool {
    with(|steps| steps.is_some())
}

/// Notes that this is done now. It counts the first time only.
pub fn step(what: &'static str) {
    with(|steps| {
        if let Some(steps) = steps
            && steps.iter().all(|(before, _)| *before != what)
        {
            steps.push((what, Instant::now()));
        }
    });
}

/// A line for each, with the time since the start and since the one before.
pub fn said() -> String {
    with(|steps| {
        let steps = steps.take().unwrap_or_default();
        let ms = |time: Duration| time.as_secs_f64() * 1e3;
        let since = |i: usize| ms(steps[i].1.saturating_duration_since(steps[0].1));
        let line = |i: usize| {
            let (all, one) = (since(i), since(i) - since(i - 1));
            format!("{all:7.1} ms  {one:+7.1}  {}\n", steps[i].0)
        };
        (1..steps.len()).map(line).collect()
    })
}

/// When the system started this process.
#[cfg(windows)]
fn began() -> Instant {
    use windows::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
    // SAFETY: a call that only gives the time.
    let now = unsafe { GetSystemTimePreciseAsFileTime() };
    let now = u64::from(now.dwHighDateTime) << 32 | u64::from(now.dwLowDateTime);
    let ago = crate::together::started().map_or(0, |start| now.saturating_sub(start));
    let ago = Duration::from_nanos(ago * 100);
    Instant::now().checked_sub(ago).unwrap_or_else(Instant::now)
}

#[cfg(not(windows))]
fn began() -> Instant {
    Instant::now()
}
