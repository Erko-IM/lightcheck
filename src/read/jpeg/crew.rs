//! Tasks that become ready one after the other, shared out to every core.
//!
//! Nobody waits: who finds nothing to do leaves, and who finds something
//! sends for one more, in case there is more.

use rayon::Scope;
use std::sync::{Mutex, MutexGuard, PoisonError};

pub trait Work: Send {
    /// Something to do that needs nothing else done first.
    type Task: Send;
    type Done: Send;

    /// What can be done now, if there is anything.
    fn next(&mut self) -> Option<Self::Task>;

    fn put(&mut self, done: Self::Done);
}

struct Crew<W, D, F> {
    state: Mutex<State<W, D>>,
    most: usize,
    run: F,
}

struct State<W, D> {
    work: W,
    hands: usize,
    /// Memory to work in, for whoever comes next.
    desks: Vec<D>,
}

/// Does all the work there is. `run` does one task of it.
pub fn share<W, D, F>(work: W, run: F) -> W
where
    W: Work,
    D: Default + Send,
    F: Fn(W::Task, &mut D) -> W::Done + Sync,
{
    let crew = Crew {
        state: Mutex::new(State {
            work,
            hands: 1,
            desks: Vec::new(),
        }),
        most: rayon::current_num_threads(),
        run,
    };
    rayon::scope(|scope| crew.work(scope));
    let state = crew.state.into_inner();
    state.unwrap_or_else(PoisonError::into_inner).work
}

impl<W, D, F> Crew<W, D, F>
where
    W: Work,
    D: Default + Send,
    F: Fn(W::Task, &mut D) -> W::Done + Sync,
{
    fn lock(&self) -> MutexGuard<'_, State<W, D>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn work<'s>(&'s self, scope: &Scope<'s>) {
        let mut state = self.lock();
        let mut desk = state.desks.pop().unwrap_or_default();
        while let Some(task) = state.work.next() {
            if state.hands < self.most {
                state.hands += 1;
                scope.spawn(|scope| self.work(scope));
            }
            drop(state);
            let done = (self.run)(task, &mut desk);
            state = self.lock();
            state.work.put(done);
        }
        state.hands -= 1;
        state.desks.push(desk);
    }
}
