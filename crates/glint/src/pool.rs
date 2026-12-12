//! Persistent worker pool. Spawning threads per pass cost ~0.6 ms each on Windows (several ms per frame);
//! these workers live for the whole process and are woken per job.
//!
//! Safety model: `run` publishes a borrowed closure to the workers as a raw pointer and does not return until
//! every worker has finished the job, so the borrow outlives every use (the same contract as scoped threads).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

type Task = dyn Fn(usize) + Sync;

#[derive(Clone, Copy)]
struct JobPtr(*const Task);
// SAFETY: the pointee is `Sync` and outlives the job (see module docs).
unsafe impl Send for JobPtr {}

struct State {
    job: Option<JobPtr>,
    tasks: usize,
    generation: u64,
    /// workers still running the current job
    running: usize,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    done: Condvar,
    next: AtomicUsize,
}

pub struct Pool {
    shared: Arc<Shared>,
    workers: usize,
    busy: AtomicBool,
}

impl Pool {
    fn new(workers: usize) -> Pool {
        let shared = Arc::new(Shared {
            state: Mutex::new(State { job: None, tasks: 0, generation: 0, running: 0 }),
            wake: Condvar::new(),
            done: Condvar::new(),
            next: AtomicUsize::new(0),
        });
        for _ in 0..workers {
            let sh = shared.clone();
            std::thread::Builder::new().name("glint-worker".into()).spawn(move || worker(sh)).expect("spawn worker");
        }
        Pool { shared, workers, busy: AtomicBool::new(false) }
    }

    /// Run `f(0..tasks)` across the pool and the calling thread; returns when all tasks are done.
    pub fn run(&self, tasks: usize, f: &(dyn Fn(usize) + Sync)) {
        if tasks == 0 {
            return;
        }
        // re-entrant or concurrent use: just run inline
        if self.workers == 0 || self.busy.swap(true, Ordering::Acquire) {
            (0..tasks).for_each(f);
            return;
        }
        // SAFETY: erase the lifetime; we wait below until no worker can touch `f` any more.
        let ptr: *const Task = unsafe { std::mem::transmute::<&(dyn Fn(usize) + Sync), &'static Task>(f) };
        {
            let mut st = self.shared.state.lock().unwrap();
            self.shared.next.store(0, Ordering::Relaxed);
            st.job = Some(JobPtr(ptr));
            st.tasks = tasks;
            st.generation = st.generation.wrapping_add(1);
            st.running = self.workers;
            self.shared.wake.notify_all();
        }
        // the caller works too
        loop {
            let i = self.shared.next.fetch_add(1, Ordering::Relaxed);
            if i >= tasks {
                break;
            }
            f(i);
        }
        let mut st = self.shared.state.lock().unwrap();
        while st.running > 0 {
            st = self.shared.done.wait(st).unwrap();
        }
        st.job = None;
        drop(st);
        self.busy.store(false, Ordering::Release);
    }
}

fn worker(sh: Arc<Shared>) {
    let mut seen = 0u64;
    loop {
        let (job, tasks) = {
            let mut st = sh.state.lock().unwrap();
            while st.generation == seen {
                st = sh.wake.wait(st).unwrap();
            }
            seen = st.generation;
            (st.job, st.tasks)
        };
        if let Some(JobPtr(p)) = job {
            // SAFETY: `run` keeps the closure alive until `running` reaches 0.
            let f = unsafe { &*p };
            loop {
                let i = sh.next.fetch_add(1, Ordering::Relaxed);
                if i >= tasks {
                    break;
                }
                f(i);
            }
        }
        let mut st = sh.state.lock().unwrap();
        st.running -= 1;
        if st.running == 0 {
            sh.done.notify_all();
        }
    }
}

pub fn global() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    POOL.get_or_init(|| Pool::new(crate::render::threads().saturating_sub(1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_every_task_once() {
        let hits: Vec<AtomicUsize> = (0..1000).map(|_| AtomicUsize::new(0)).collect();
        for _ in 0..50 {
            global().run(1000, &|i| {
                hits[i].fetch_add(1, Ordering::Relaxed);
            });
        }
        assert!(hits.iter().all(|h| h.load(Ordering::Relaxed) == 50));
    }
}
