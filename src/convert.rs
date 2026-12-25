//! Converts pictures away from the window, a few at a time.

use crate::color::Named;
use crate::write::{self, Plan};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;

/// Each holds a picture or two in memory, and the larger ones keep every core
/// busy by themselves.
const WORKERS: usize = 3;

/// One picture to convert.
#[derive(Clone, PartialEq, Debug)]
pub struct Job {
    pub from: PathBuf,
    pub page: usize,
    /// Turned by hand, clockwise.
    pub quarters: u8,
}

pub struct Work {
    pub jobs: Vec<Job>,
    pub plan: Plan,
    /// `None` for next to where each comes from.
    pub folder: Option<PathBuf>,
    /// What a picture that doesn't say its colour space is in.
    pub untagged: Named,
}

/// What came of the pictures so far, in the order they got ready.
#[derive(Clone, Default, Debug)]
pub struct Done {
    pub made: Vec<PathBuf>,
    /// Those made that don't have all of the file they come from, and why.
    pub part: Vec<(PathBuf, String)>,
    pub failed: Vec<(PathBuf, String)>,
}

impl Done {
    pub fn count(&self) -> usize {
        self.made.len() + self.failed.len()
    }
}

struct Shared {
    work: Work,
    next: AtomicUsize,
    running: AtomicUsize,
    stop: AtomicBool,
    done: Mutex<Done>,
    wake: Box<dyn Fn() + Send + Sync>,
}

pub struct Batch(Arc<Shared>);

impl Batch {
    /// `wake` is called, from any thread, whenever there is news.
    pub fn start(work: Work, wake: impl Fn() + Send + Sync + 'static) -> Batch {
        let workers = work.jobs.len().min(WORKERS);
        let shared = Arc::new(Shared {
            work,
            next: AtomicUsize::new(0),
            running: AtomicUsize::new(workers),
            stop: AtomicBool::new(false),
            done: Mutex::default(),
            wake: Box::new(wake),
        });
        for i in 0..workers {
            let shared = Arc::clone(&shared);
            let thread = thread::Builder::new()
                .name(format!("converter {i}"))
                .stack_size(16 << 20);
            thread
                .spawn(move || shared.run())
                .expect("the system starts a thread");
        }
        Batch(shared)
    }

    pub fn total(&self) -> usize {
        self.0.work.jobs.len()
    }

    pub fn done(&self) -> Done {
        self.0.lock().clone()
    }

    pub fn over(&self) -> bool {
        self.0.running.load(Ordering::Acquire) == 0
    }

    pub fn stopped(&self) -> bool {
        self.0.stop.load(Ordering::Relaxed)
    }

    /// Those under way are given up, and those ready stay.
    pub fn stop(&self) {
        self.0.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for Batch {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Done> {
        self.done
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn run(&self) {
        while !self.stop.load(Ordering::Relaxed)
            && let Some(job) = self
                .work
                .jobs
                .get(self.next.fetch_add(1, Ordering::Relaxed))
        {
            let work = &self.work;
            // A picture that makes a decoder panic costs that picture only.
            let result = catch_unwind(AssertUnwindSafe(|| {
                write::convert(
                    job,
                    work.folder.as_deref(),
                    &work.plan,
                    work.untagged,
                    &self.stop,
                )
            }));
            let result = result.unwrap_or_else(|_| Err("it can't be made sense of".into()));
            match result {
                Ok((path, left_out)) => {
                    let mut done = self.lock();
                    done.part
                        .extend(left_out.map(|why| (job.from.clone(), why)));
                    done.made.push(path);
                }
                Err(_) if self.stop.load(Ordering::Relaxed) => break,
                Err(why) => self.lock().failed.push((job.from.clone(), why)),
            }
            (self.wake)();
        }
        self.running.fetch_sub(1, Ordering::Release);
        (self.wake)();
    }
}
