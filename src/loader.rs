//! Reads pictures away from the window, the one asked for first and then
//! the ones next to it, so that they are there before they are asked for.

use crate::color::Named;
use crate::memory;
use crate::picture::Picture;
use crate::read::{self, Ask, Error, Input};
use crate::report;
use crate::unpack;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, SystemTime};

/// Reading threads. Large pictures keep every core busy by themselves; more
/// than one of these is for JPEGs, of which each keeps one.
const THREADS: usize = 3;
/// How long after the last picture the memory kept for the next is given back.
const QUIET: Duration = Duration::from_secs(10);
/// Memory for pictures not in sight.
const SPARE: usize = 3 << 30;

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Key {
    pub path: PathBuf,
    pub page: usize,
}

#[derive(Clone)]
pub enum Loaded {
    /// The picture, and a number no other one has had. A moving one has as
    /// many as it has frames.
    Picture(Arc<Picture>, u64),
    /// One to look at until the real one is there.
    Early(Arc<Picture>, u64),
    /// The same where the real one can't be read, and why it can't.
    Only(Arc<Picture>, u64, String),
    Failed(String),
}

/// When a file was last written to, and how long it is. One saved anew by
/// another program, or copied further, has others.
pub type Stamp = Option<(SystemTime, u64)>;

/// Whether a file was written to so lately that more of it may be on its way.
fn fresh(stamp: &Stamp) -> bool {
    let ago = stamp.and_then(|(at, _)| at.elapsed().ok());
    ago.is_some_and(|ago| ago < Duration::from_secs(3))
}

fn stamp(path: &Path) -> Stamp {
    let about = std::fs::metadata(path).ok()?;
    Some((about.modified().ok()?, about.len()))
}

struct State {
    /// In the order they are wanted.
    wanted: Vec<Key>,
    /// The ones after the first are about to be asked for in turn.
    rushes: bool,
    /// How many files are being read from the disk right now.
    reading: usize,
    /// Those that would have to be fetched from somewhere first, which only
    /// being asked for is worth.
    away: Vec<Key>,
    untagged: Named,
    running: HashMap<Key, Arc<AtomicBool>>,
    done: HashMap<Key, Loaded>,
    /// The files as they were when they were read.
    stamps: HashMap<Key, Stamp>,
    /// Those whose files may have changed since.
    doubted: Vec<Key>,
    /// Something was read or let go of since memory was last given back.
    stirred: bool,
    over: bool,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    count: AtomicU64,
    wake: Box<dyn Fn() + Send + Sync>,
    is_away: fn(&Path) -> bool,
}

pub struct Loader {
    shared: Arc<Shared>,
}

/// Drops pictures away from the window, as gigabytes take a while to give back.
pub fn let_go(pictures: impl Send + 'static) {
    thread::spawn(move || drop(pictures));
}

impl Loader {
    /// `wake` is called, from any thread, each time a picture is there.
    pub fn new(untagged: Named, wake: impl Fn() + Send + Sync + 'static) -> Loader {
        Loader::with(untagged, wake, read::is_away)
    }

    fn with(
        untagged: Named,
        wake: impl Fn() + Send + Sync + 'static,
        is_away: fn(&Path) -> bool,
    ) -> Loader {
        let state = State {
            wanted: Vec::new(),
            rushes: false,
            reading: 0,
            away: Vec::new(),
            untagged,
            running: HashMap::new(),
            done: HashMap::new(),
            stamps: HashMap::new(),
            doubted: Vec::new(),
            stirred: false,
            over: false,
        };
        let shared = Arc::new(Shared {
            state: Mutex::new(state),
            changed: Condvar::new(),
            count: AtomicU64::new(1),
            wake: Box::new(wake),
            is_away,
        });
        for i in 0..THREADS {
            let shared = Arc::clone(&shared);
            // A decoder that nests deep on a broken file gets room to fail.
            let thread = thread::Builder::new()
                .name(format!("reader {i}"))
                .stack_size(16 << 20);
            thread
                .spawn(move || shared.work())
                .expect("the system starts a thread");
        }
        Loader { shared }
    }

    /// The picture to show, then those likely to be asked for next. Anything
    /// else stops being read, or is let go of. `rushes` is for going through
    /// them as fast as they come: all are read at once then, and one that has a
    /// smaller picture for a quick look does with that until it is shown.
    pub fn want(&self, keys: Vec<Key>, rushes: bool) {
        let mut state = self.shared.lock();
        // One just passed is a neighbour now, and half read it would take its
        // share of a slow disk from the one waited for.
        let waits = !rushes && keys.first().is_some_and(|first| !state.has(first));
        for (key, stop) in &state.running {
            if !keys.contains(key) || waits && *key != keys[0] {
                stop.store(true, Ordering::Relaxed);
            }
        }
        let gone: Vec<Loaded> = state
            .done
            .extract_if(|key, _| !keys.contains(key))
            .map(|(_, loaded)| loaded)
            .collect();
        state.stamps.retain(|key, _| keys.contains(key));
        (state.wanted, state.rushes, state.stirred) = (keys, rushes, true);
        state.away.clear();
        drop(state);
        self.look_again();
        let_go(gone);
    }

    /// Reads those anew whose files have changed since.
    pub fn look_again(&self) {
        let mut state = self.shared.lock();
        state.doubted = state.stamps.keys().cloned().collect();
        drop(state);
        self.shared.changed.notify_all();
    }

    pub fn get(&self, key: &Key) -> Option<Loaded> {
        self.shared.lock().done.get(key).cloned()
    }

    /// Waits for one for as long as it is wanted, on any thread.
    #[cfg(any(windows, test))]
    pub fn coming(&self, key: Key) -> impl FnOnce() -> Option<Loaded> + Send + use<> {
        let shared = Arc::clone(&self.shared);
        move || {
            let mut state = shared.lock();
            loop {
                if let Some(loaded) = state.done.get(&key) {
                    return Some(loaded.clone());
                }
                if state.over || !state.wanted.contains(&key) {
                    return None;
                }
                let waited = shared.changed.wait(state);
                state = waited.unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        }
    }

    /// Those likely to be asked for next that are there in full.
    pub fn near(&self) -> Vec<(Key, Arc<Picture>, u64)> {
        let state = self.shared.lock();
        let near = state.wanted.iter().skip(1);
        near.filter_map(|key| match state.done.get(key)? {
            Loaded::Picture(picture, id) | Loaded::Only(picture, id, _) => {
                Some((key.clone(), Arc::clone(picture), *id))
            }
            Loaded::Early(..) | Loaded::Failed(_) => None,
        })
        .collect()
    }

    /// What there was to know of the file when its picture was read.
    pub fn stamp(&self, key: &Key) -> Stamp {
        self.shared.lock().stamps.get(key).copied().flatten()
    }

    /// Reads everything anew, as the file or how to read it changed.
    pub fn again(&self, untagged: Named) {
        let mut state = self.shared.lock();
        (state.untagged, state.stirred) = (untagged, true);
        state
            .running
            .values()
            .for_each(|stop| stop.store(true, Ordering::Relaxed));
        state.running.clear();
        state.done.clear();
        state.stamps.clear();
        drop(state);
        self.shared.changed.notify_all();
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        state.over = true;
        state
            .running
            .values()
            .for_each(|stop| stop.store(true, Ordering::Relaxed));
        drop(state);
        self.shared.changed.notify_all();
    }
}

impl State {
    /// Whether nothing more comes of a picture.
    fn has(&self, key: &Key) -> bool {
        self.done
            .get(key)
            .is_some_and(|done| !matches!(done, Loaded::Early(..)))
    }

    fn next(&self) -> Option<Key> {
        let first = self.wanted.first()?;
        let free = |key: &Key| !self.has(key) && !self.running.contains_key(key);
        if !self.has(first) && (free(first) || !self.rushes) {
            // Nothing gets in the way of the one waited for.
            return free(first).then(|| first.clone());
        }
        // Two at once take a slow disk far longer than one after the other.
        if self.rushes && self.reading > 0 {
            return None;
        }
        let spare: usize = self.wanted[1..]
            .iter()
            .filter_map(|key| self.done.get(key))
            .map(weight)
            .sum();
        let does = |early: &Loaded| self.rushes || moves(early);
        let free = |key: &Key| {
            free(key) && !self.away.contains(key) && !self.done.get(key).is_some_and(does)
        };
        let near = || self.wanted[1..].iter().find(|key| free(key)).cloned();
        (spare < SPARE && self.doubted.is_empty()).then(near)?
    }
}

/// Whether it is the first frame of a moving picture. All of them take much
/// time and memory, and wait until it is looked at.
fn moves(loaded: &Loaded) -> bool {
    matches!(loaded, Loaded::Early(first, _) if first.stays > Duration::ZERO)
}

fn weight(loaded: &Loaded) -> usize {
    match loaded {
        Loaded::Picture(picture, _) | Loaded::Early(picture, _) | Loaded::Only(picture, ..) => {
            picture.weight()
        }
        Loaded::Failed(_) => 0,
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Puts what became of a picture where the window finds it, unless it was
    /// stopped: it may have been asked for again since, and then it is
    /// someone else's.
    fn put(&self, state: &mut State, key: &Key, stop: &Arc<AtomicBool>, loaded: Loaded) {
        let own = state
            .running
            .get(key)
            .is_some_and(|running| Arc::ptr_eq(running, stop));
        if own && state.wanted.contains(key) {
            state.done.insert(key.clone(), loaded);
            (self.wake)();
            self.changed.notify_all();
        }
    }

    /// Nobody reads this one any more, unless it was asked for again since.
    fn over_with(&self, state: &mut State, key: &Key, stop: &Arc<AtomicBool>) {
        let own = state.running.get(key);
        if own.is_some_and(|running| Arc::ptr_eq(running, stop)) {
            state.running.remove(key);
        }
    }

    fn numbered(&self, picture: Picture) -> (Arc<Picture>, u64) {
        let picture = if unpack::does_without_copies(&picture) {
            picture
        } else {
            picture.ready()
        };
        let number = self
            .count
            .fetch_add(picture.frames() as u64, Ordering::Relaxed);
        (Arc::new(picture), number)
    }

    fn work(&self) {
        let mut state = self.lock();
        loop {
            if state.over {
                return;
            }
            let next = state.next();
            if next.is_none()
                && let Some(key) = state.doubted.pop()
            {
                let before = state.stamps.get(&key).copied();
                drop(state);
                let now = stamp(&key.path);
                state = self.lock();
                // The picture of a file that is gone stays to be seen.
                let changed = now.is_some() && before.is_some_and(|before| before != now);
                if changed && state.stamps.get(&key).copied() == before {
                    state.done.remove(&key);
                    state.stamps.remove(&key);
                }
                self.changed.notify_all();
                continue;
            }
            let Some(key) = next else {
                // Saved just now, a picture may not be all there yet, and
                // nobody says when it is.
                let wait = if state.stamps.values().any(fresh) {
                    Duration::from_millis(500)
                } else if state.stirred {
                    QUIET
                } else {
                    Duration::MAX
                };
                let (now, waited) = self
                    .changed
                    .wait_timeout(state, wait)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state = now;
                if waited.timed_out() {
                    let again = state.stamps.iter().filter(|(_, stamp)| fresh(stamp));
                    let again: Vec<Key> = again.map(|(key, _)| key.clone()).collect();
                    state.doubted.extend(again);
                    if wait == QUIET {
                        state.stirred = false;
                        drop(state);
                        memory::give_back();
                        state = self.lock();
                    }
                }
                continue;
            };
            let stop = Arc::new(AtomicBool::new(false));
            let asked_for = state.wanted.first() == Some(&key);
            state.running.insert(key.clone(), Arc::clone(&stop));
            state.reading += 1;
            if !asked_for {
                drop(state);
                let away = (self.is_away)(&key.path);
                state = self.lock();
                if away {
                    self.over_with(&mut state, &key, &stop);
                    state.away.push(key);
                    state.reading -= 1;
                    self.changed.notify_all();
                    continue;
                }
            }
            let untagged = state.untagged;
            drop(state);

            let ask = Ask {
                page: key.page,
                untagged,
                stop: &stop,
            };
            let _reading = report::reading(&key.path);
            let stamp = stamp(&key.path);
            let mut early = None;
            let input = Input::open(&key.path, &stop);
            crate::times::step("the file in memory");
            self.lock().reading -= 1;
            self.changed.notify_all();
            let result = input.and_then(|input| {
                if let Some(picture) = input.early(&ask) {
                    let (picture, number) = self.numbered(picture);
                    early = Some((Arc::clone(&picture), number));
                    let first = Loaded::Early(picture, number);
                    let waits = moves(&first);
                    let mut state = self.lock();
                    self.put(&mut state, &key, &stop, first);
                    if (waits || state.rushes) && state.wanted.first() != Some(&key) {
                        return Err(Error::Stopped);
                    }
                }
                input.read(&ask)
            });
            let loaded = match (result, early) {
                (Ok(picture), _) => {
                    crate::times::step("the file decoded");
                    let (picture, number) = self.numbered(picture);
                    Some(Loaded::Picture(picture, number))
                }
                (Err(Error::Stopped), _) => None,
                (Err(e), Some((picture, number))) => {
                    Some(Loaded::Only(picture, number, e.to_string()))
                }
                (Err(e), None) => Some(Loaded::Failed(e.to_string())),
            };

            state = self.lock();
            state.stirred = true;
            if let Some(loaded) = loaded {
                self.put(&mut state, &key, &stop, loaded);
                state.stamps.insert(key.clone(), stamp);
            }
            self.over_with(&mut state, &key, &stop);
            self.changed.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::write::sheet::{Samples, Sheet};
    use crate::write::{Plan, find};
    use std::fs;
    use std::sync::mpsc;
    use std::time::Instant;

    /// A loader, and a folder for it to read from.
    struct Trial {
        loader: Loader,
        news: mpsc::Receiver<()>,
        folder: PathBuf,
    }

    impl Trial {
        fn new(name: &str) -> Trial {
            Trial::with(name, read::is_away)
        }

        fn with(name: &str, is_away: fn(&Path) -> bool) -> Trial {
            let folder = format!("lightcheck-{name}-{}", std::process::id());
            let folder = std::env::temp_dir().join(folder);
            fs::create_dir_all(&folder).unwrap();
            let (send, news) = mpsc::channel();
            let tell = move || {
                let _ = send.send(());
            };
            let loader = Loader::with(Named::Srgb, tell, is_away);
            Trial {
                loader,
                news,
                folder,
            }
        }

        fn write(&self, name: &str, bytes: &[u8]) -> Key {
            let path = self.folder.join(name);
            fs::write(&path, bytes).unwrap();
            Key { path, page: 0 }
        }

        /// Waits for a picture to be what it should.
        fn wait(&self, key: &Key, right: impl Fn(&Loaded) -> bool) -> Loaded {
            loop {
                if let Some(loaded) = self.loader.get(key)
                    && right(&loaded)
                {
                    return loaded;
                }
                self.news.recv_timeout(Duration::from_secs(60)).unwrap();
            }
        }
    }

    impl Drop for Trial {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.folder);
        }
    }

    #[test]
    fn a_file_that_would_have_to_be_fetched_is_read_only_once_it_is_asked_for() {
        let is_away = |path: &Path| path.file_stem().is_some_and(|name| name == "away");
        let trial = Trial::with("away", is_away);
        let dot = b"P6 1 1 255\n\xff\0\0";
        let [shown, away, near] =
            ["shown.ppm", "away.ppm", "near.ppm"].map(|name| trial.write(name, dot));
        let there = |loaded: &Loaded| matches!(loaded, Loaded::Picture(..));
        trial
            .loader
            .want(vec![shown.clone(), away.clone(), near.clone()], false);
        trial.wait(&near, there);
        assert!(trial.loader.get(&away).is_none());
        trial.loader.want(vec![away.clone(), near, shown], false);
        trial.wait(&away, there);
    }

    #[test]
    fn one_that_is_coming_is_waited_for_as_long_as_it_is_wanted() {
        let trial = Trial::new("coming");
        let [one, other] =
            ["one.ppm", "other.ppm"].map(|n| trial.write(n, b"P6 1 1 255\n\xff\0\0"));
        trial.loader.want(vec![one.clone()], false);
        let coming = |key: &Key| thread::spawn(trial.loader.coming(key.clone()));
        assert!(matches!(
            coming(&one).join().unwrap(),
            Some(Loaded::Picture(..))
        ));
        assert!(coming(&other).join().unwrap().is_none(), "nobody wants it");
    }

    fn sheet(size: [usize; 2]) -> Sheet {
        let samples = (0..size[0] * size[1] * 3).map(|i| (i / 7) as u8).collect();
        Sheet::of(size, 3, Samples::Eight(samples))
    }

    fn file(sheet: &Sheet, format: &str) -> Vec<u8> {
        let encode = find(format).unwrap().encode;
        encode(sheet, &Plan::new(format), &AtomicBool::new(false)).unwrap()
    }

    #[test]
    fn a_preview_stays_where_the_picture_itself_cannot_be_read() {
        // As from a camera too new to be known: a JPEG among the unknown.
        let jpeg = file(&sheet([600, 400]), "jpeg");
        let trial = Trial::new("only");
        let bytes = [&b"a camera yet to come"[..], &jpeg, &[7; 5000]].concat();
        let key = trial.write("photo.raw", &bytes);
        trial.loader.want(vec![key.clone()], false);
        let early = trial.wait(&key, |_| true);
        let last = trial.wait(&key, |loaded| !matches!(loaded, Loaded::Early(..)));
        let Loaded::Only(picture, number, why) = last else {
            panic!("neither read nor given up on");
        };
        assert_eq!(picture.size, [600, 400]);
        assert!(why.starts_with("damaged or not supported"), "{why}");
        if let Loaded::Early(_, early) = early {
            assert_eq!(early, number, "the same one");
        }
    }

    #[test]
    fn one_that_moves_waits_with_its_first_frame_until_it_is_looked_at() {
        let frame = |i: usize| {
            let samples = (0..40 * 30 * 3).map(|n| (n / 7 + i * 20) as u8).collect();
            Sheet {
                stays: Duration::from_millis(50),
                ..Sheet::of([40, 30], 3, Samples::Eight(samples))
            }
        };
        let mut moving = frame(0);
        moving.next = (1..12).map(frame).collect();
        let trial = Trial::new("moves");
        let still = trial.write("a.png", &file(&sheet([40, 30]), "png"));
        let film = trial.write("b.gif", &file(&moving, "gif"));
        let other = trial.write("c.png", &file(&sheet([40, 30]), "png"));

        let whole = |loaded: &Loaded| matches!(loaded, Loaded::Picture(..));
        let order = [&still, &film, &other].map(Key::clone);
        trial.loader.want(order.to_vec(), false);
        trial.wait(&other, whole);
        let Loaded::Early(first, _) = trial.wait(&film, |_| true) else {
            panic!("all of its frames are there");
        };
        assert_eq!((first.frames(), first.size), (1, [40, 30]));

        trial.loader.want(vec![film.clone(), still], false);
        let Loaded::Picture(all, _) = trial.wait(&film, whole) else {
            unreachable!();
        };
        assert_eq!(all.frames(), 12);
    }

    #[test]
    fn one_about_to_go_past_does_with_its_preview_until_it_is_the_last() {
        let preview = |name: &str| {
            let jpeg = file(&sheet([600, 400]), "jpeg");
            let bytes = [&b"a camera yet to come"[..], &jpeg, &[7; 5000]].concat();
            (name.to_string(), bytes)
        };
        let trial = Trial::new("past");
        let [one, two, three] = ["1.raw", "2.raw", "3.raw"].map(|name| {
            let (name, bytes) = preview(name);
            trial.write(&name, &bytes)
        });
        let whole = |loaded: &Loaded| !matches!(loaded, Loaded::Early(..));
        let order = [&one, &two, &three].map(Key::clone);
        trial.loader.want(order.to_vec(), true);
        trial.wait(&one, whole);
        // Until there is nothing more to do.
        let began = Instant::now();
        while [&two, &three].map(|key| trial.loader.get(key).is_none()) != [false; 2]
            || !trial.loader.shared.lock().running.is_empty()
        {
            assert!(began.elapsed() < Duration::from_secs(60));
            thread::sleep(Duration::from_millis(1));
        }
        assert!(trial.loader.shared.lock().next().is_none());
        for ahead in [&two, &three] {
            assert!(matches!(trial.loader.get(ahead), Some(Loaded::Early(..))));
        }
        // It comes to rest on the second.
        trial.loader.want(vec![two.clone(), three, one], false);
        trial.wait(&two, whole);
    }

    #[test]
    fn a_picture_saved_anew_is_read_anew() {
        let trial = Trial::new("anew");
        let key = trial.write("photo.png", &file(&sheet([40, 30]), "png"));
        trial.loader.want(vec![key.clone()], false);
        let size = |wanted: [usize; 2]| move |loaded: &Loaded| matches!(loaded, Loaded::Picture(p, _) if p.size == wanted);
        let Loaded::Picture(_, before) = trial.wait(&key, size([40, 30])) else {
            unreachable!();
        };
        trial.loader.look_again();
        // It may see to the new file by itself, right after that is written.
        trial.loader.shared.lock().stirred = false;
        trial.write("photo.png", &file(&sheet([50, 30]), "png"));
        trial.loader.look_again();
        let Loaded::Picture(_, after) = trial.wait(&key, size([50, 30])) else {
            unreachable!();
        };
        assert_ne!(before, after);
        assert!(trial.loader.shared.lock().stirred, "it took memory");

        // Of one that is gone, the picture stays.
        fs::remove_file(&key.path).unwrap();
        trial.loader.look_again();
        std::thread::sleep(Duration::from_millis(100));
        let still = trial.loader.get(&key);
        assert!(matches!(still, Some(Loaded::Picture(_, number)) if number == after));
    }
}
