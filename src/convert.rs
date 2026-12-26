//! Converts pictures away from the window, a few at a time.

use crate::color::Named;
use crate::memory;
use crate::report;
use crate::write::{self, Plan};
use std::collections::{BTreeMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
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
    /// Leaves alone those that are what they would become already.
    pub spares: bool,
}

/// What came of the pictures so far, in the order they got ready.
#[derive(Clone, Default, Debug)]
pub struct Done {
    /// The old file and the new one.
    pub made: Vec<(PathBuf, PathBuf)>,
    /// How many are left as they are.
    pub left: usize,
    /// Those made that don't have all of the file they come from, and why.
    pub part: Vec<(PathBuf, String)>,
    pub failed: Vec<(PathBuf, String)>,
}

impl Done {
    pub fn count(&self) -> usize {
        self.made.len() + self.left + self.failed.len()
    }
}

/// What the new files are called, before the dot. Those that would be called
/// the same, as those of IMG_1.CR2 and IMG_1.JPG, get what tells the old ones
/// apart added: what their names end in, or their folders, or both.
fn names(work: &Work) -> Vec<String> {
    let mut names: Vec<String> = work.jobs.iter().map(|j| write::stem(&j.from)).collect();
    // Most disks take a large letter for the same as a small one.
    let place = |i: usize, name: &str| {
        let beside = work.folder.is_none().then(|| work.jobs[i].from.parent());
        (beside, name.to_lowercase())
    };
    let mut alike: BTreeMap<_, Vec<usize>> = BTreeMap::new();
    for (i, name) in names.iter().enumerate() {
        alike.entry(place(i, name)).or_default().push(i);
    }
    // What is added can make a name that another file has in full, as one made
    // here before does: "IMG_1 CR2.jpg". The longer one then gets more, too.
    let mut alike: Vec<Vec<usize>> = alike.into_values().collect();
    alike.sort_by_key(|same| names[same[0]].len());
    let mut taken = HashSet::new();
    for same in alike {
        let told = |by_folder: bool, by_end: bool| -> Vec<String> {
            let name = |&i: &usize| {
                let from = &work.jobs[i].from;
                let folder = from.parent().and_then(Path::file_name);
                let parts = [
                    folder.filter(|_| by_folder),
                    from.extension().filter(|_| by_end),
                ];
                let mut name = names[i].clone();
                for part in parts.into_iter().flatten() {
                    name = format!("{name} {}", part.to_string_lossy());
                }
                name
            };
            same.iter().map(name).collect()
        };
        let places = |new: &[String]| -> HashSet<_> {
            let all = same.iter().zip(new).map(|(&i, name)| place(i, name));
            all.filter(|place| !taken.contains(place)).collect()
        };
        // The shortest of those that tell the most apart. Two that are still
        // the same, as a file given twice, are numbered as they get ready.
        let ways = [(true, true), (true, false), (false, true), (false, false)];
        let ways = ways.map(|(by_folder, by_end)| told(by_folder, by_end));
        let best = ways.into_iter().max_by_key(|new| places(new).len());
        let new = best.expect("there are four");
        let now = places(&new);
        taken.extend(now);
        for (i, new) in same.into_iter().zip(new) {
            names[i] = new;
        }
    }
    names
}

struct Shared {
    work: Work,
    names: Vec<String>,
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
            names: names(&work),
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

    pub fn plan(&self) -> &Plan {
        &self.0.work.plan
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
        let next = || self.next.fetch_add(1, Ordering::Relaxed);
        while !self.stop.load(Ordering::Relaxed)
            && let Some((job, name)) = self.work.jobs.iter().zip(&self.names).nth(next())
        {
            // A picture that makes a decoder panic costs that picture only.
            let _reading = report::reading(&job.from);
            let result = catch_unwind(AssertUnwindSafe(|| {
                write::convert(job, name, &self.work, &self.stop)
            }));
            let result = result.unwrap_or_else(|_| Err("it can't be made sense of".into()));
            match result {
                Ok(Some((path, left_out))) => {
                    let mut done = self.lock();
                    done.part
                        .extend(left_out.map(|why| (job.from.clone(), why)));
                    done.made.push((job.from.clone(), path));
                }
                Ok(None) => self.lock().left += 1,
                Err(_) if self.stop.load(Ordering::Relaxed) => break,
                Err(why) => self.lock().failed.push((job.from.clone(), why)),
            }
            (self.wake)();
        }
        if self.running.fetch_sub(1, Ordering::Release) == 1 {
            memory::give_back();
        }
        (self.wake)();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_converted_but_for_what_would_stay_the_same() {
        let folder = std::env::temp_dir().join(format!("lightcheck-all-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let sheet = write::trial::sheet([40, 30], 3, 8, |i| i * 7);
        let job = |name: &str| {
            let (_, end) = name.rsplit_once('.').unwrap();
            let kind = write::KINDS.iter().find(|kind| kind.end == end).unwrap();
            let file = (kind.encode)(&sheet, &Plan::new(kind.id), &AtomicBool::new(false));
            let from = folder.join(name);
            std::fs::write(&from, file.unwrap()).unwrap();
            Job {
                from,
                page: 0,
                quarters: 0,
            }
        };
        let jobs = ["1.jpg", "1.png", "2.webp"].map(job).to_vec();
        let run = |spares| {
            let work = Work {
                jobs: jobs.clone(),
                plan: Plan::new("jpeg"),
                folder: None,
                untagged: Named::Srgb,
                spares,
            };
            let batch = Batch::start(work, || {});
            while !batch.over() {
                thread::yield_now();
            }
            let done = batch.done();
            assert_eq!(done.count(), 3, "{:?}", done.failed);
            let name = |path: &PathBuf| path.file_name().unwrap().to_str().unwrap().to_string();
            let made = done.made.iter().map(|(from, to)| (name(from), name(to)));
            let mut made: Vec<_> = made.collect();
            made.sort();
            (made, done.left)
        };
        let all = run(true);
        let given = run(false);
        std::fs::remove_dir_all(&folder).unwrap();
        let named = |all: &[(&str, &str)]| -> Vec<(String, String)> {
            let pairs = all.iter().map(|(a, b)| (a.to_string(), b.to_string()));
            pairs.collect()
        };
        let want = named(&[("1.png", "1 png.jpg"), ("2.webp", "2.jpg")]);
        assert_eq!(all, (want, 1));
        let want = [
            ("1.jpg", "1 jpg.jpg"),
            ("1.png", "1 png 2.jpg"),
            ("2.webp", "2 2.jpg"),
        ];
        assert_eq!(given, (named(&want), 0));
    }

    #[test]
    fn new_files_of_like_named_ones_are_told_apart() {
        let called = |folder: Option<&str>, files: &[&str]| {
            let job = |from: &&str| Job {
                from: from.into(),
                page: 0,
                quarters: 0,
            };
            names(&Work {
                jobs: files.iter().map(job).collect(),
                plan: Plan::default(),
                folder: folder.map(PathBuf::from),
                untagged: Named::Srgb,
                spares: false,
            })
        };
        let pair = ["a/IMG_1.CR2", "a/IMG_1.JPG", "a/IMG_2.CR2"];
        assert_eq!(called(None, &pair), ["IMG_1 CR2", "IMG_1 JPG", "IMG_2"]);
        let two = ["a/IMG_1.jpg", "b/img_1.jpg"];
        assert_eq!(called(None, &two), ["IMG_1", "img_1"]);
        assert_eq!(called(Some("c"), &two), ["IMG_1 a", "img_1 b"]);
        let four = ["a/1.CR2", "a/1.JPG", "b/1.CR2", "b/1"];
        assert_eq!(
            called(Some("c"), &four),
            ["1 a CR2", "1 a JPG", "1 b CR2", "1 b"]
        );
        assert_eq!(called(None, &["a/1.jpg", "a/1.jpg"]), ["1", "1"]);
        // What can't all be told apart still says as much as there is to say.
        let twice = ["a/1.jpg", "a/1.jpg", "a/1.png"];
        assert_eq!(called(None, &twice), ["1 jpg", "1 jpg", "1 png"]);
        let cards = ["1/DCIM/1.CR2", "1/DCIM/1.JPG", "2/DCIM/1.CR2"];
        assert_eq!(called(Some("c"), &cards), ["1 CR2", "1 JPG", "1 CR2"]);
        // One made of the first before, and one made of that.
        let before = ["a/1 CR2 jpg.png", "a/1 cr2.jpg", "a/1.CR2", "a/1.JPG"];
        let want = ["1 CR2 jpg png", "1 cr2 jpg", "1 CR2", "1 JPG"];
        assert_eq!(called(None, &before), want);
    }
}
