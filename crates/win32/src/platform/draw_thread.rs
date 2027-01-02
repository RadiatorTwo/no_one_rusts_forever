//! A thread that does another one's drawing (`d3d.rs`): the game's thread fills works (lists of
//! what to draw) and goes on, the worker does them in their order. OpenGL's calls and the driver
//! behind them take a fifth of a picture's time that way beside the game instead of in it.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long either side looks again and again before it sleeps: waking a thread takes the other
/// one several microseconds, and the next work mostly comes sooner.
const LOOK: Duration = Duration::from_micros(20);

/// The worker thread as its owner sees it. Dropped, it ends the thread after what was handed.
pub struct Worker<W: Send + 'static> {
    shared: Arc<Shared<W>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

struct Shared<W> {
    queue: Mutex<Queue<W>>,
    /// there is a work (or the end) for the worker
    more: Condvar,
    /// a work is done that someone waits for
    finished: Condvar,
    /// how many works were handed over and how many are done
    handed: AtomicU64,
    done: AtomicU64,
}

struct Queue<W> {
    works: VecDeque<W>,
    /// done ones, for their buffers
    spare: Vec<W>,
    /// the worker sleeps (`more`), someone waits (`finished`)
    asleep: bool,
    waited: bool,
    /// the owner has gone
    closed: bool,
    /// the worker has gone (a panic)
    dead: bool,
}

impl<W> Shared<W> {
    fn queue(&self) -> MutexGuard<'_, Queue<W>> {
        // (nothing panics while it is locked)
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// `f` is true within `LOOK`.
fn soon(f: impl Fn() -> bool) -> bool {
    let start = Instant::now();
    loop {
        for _ in 0..32 {
            if f() {
                return true;
            }
            std::hint::spin_loop();
        }
        if start.elapsed() > LOOK {
            return false;
        }
    }
}

impl<W: Send + 'static> Worker<W> {
    /// A thread that does each work with `run`, which leaves it empty to be filled again.
    pub fn new(name: &str, mut run: impl FnMut(&mut W) + Send + 'static) -> Worker<W> {
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue {
                works: VecDeque::new(),
                spare: Vec::new(),
                asleep: false,
                waited: false,
                closed: false,
                dead: false,
            }),
            more: Condvar::new(),
            finished: Condvar::new(),
            handed: AtomicU64::new(0),
            done: AtomicU64::new(0),
        });
        /// Says that the worker has gone, also when it panics.
        struct Gone<W>(Arc<Shared<W>>);
        impl<W> Drop for Gone<W> {
            fn drop(&mut self) {
                self.0.queue().dead = true;
                self.0.finished.notify_all();
            }
        }
        let gone = Gone(shared.clone());
        let thread = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                while let Some(mut w) = gone.0.next() {
                    run(&mut w);
                    gone.0.did(w);
                }
            })
            .expect("a thread to draw");
        Worker { shared, thread: Some(thread) }
    }

    /// Hand a work over, for one to fill.
    pub fn hand(&self, w: W) -> Option<W> {
        let mut q = self.shared.queue();
        assert!(!q.dead, "the drawing thread has ended");
        q.works.push_back(w);
        self.shared.handed.fetch_add(1, Ordering::Release);
        if q.asleep {
            q.asleep = false;
            self.shared.more.notify_one();
        }
        q.spare.pop()
    }

    /// Wait until all that was handed over is done.
    pub fn wait(&self) {
        let s = &*self.shared;
        let all = s.handed.load(Ordering::Relaxed);
        let done = || s.done.load(Ordering::Acquire) >= all;
        if soon(done) {
            return;
        }
        let mut q = s.queue();
        while !done() {
            assert!(!q.dead, "the drawing thread has ended");
            q.waited = true;
            q = s.finished.wait(q).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// End the thread, after all that was handed over.
    pub fn close(mut self) {
        let thread = self.thread.take();
        drop(self);
        if let Some(t) = thread {
            let _ = t.join();
        }
    }
}

impl<W: Send + 'static> Drop for Worker<W> {
    fn drop(&mut self) {
        self.shared.queue().closed = true;
        self.shared.more.notify_one();
    }
}

impl<W> Shared<W> {
    /// The worker's next work. None: it ends.
    fn next(&self) -> Option<W> {
        soon(|| self.handed.load(Ordering::Acquire) > self.done.load(Ordering::Relaxed));
        let mut q = self.queue();
        loop {
            if let Some(w) = q.works.pop_front() {
                return Some(w);
            }
            if q.closed {
                return None;
            }
            q.asleep = true;
            q = self.more.wait(q).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn did(&self, w: W) {
        let mut q = self.queue();
        q.spare.push(w);
        self.done.fetch_add(1, Ordering::Release);
        if q.waited {
            q.waited = false;
            self.finished.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Works are done in their order, `wait` waits for all of them, and a done one comes back.
    #[test]
    fn works_in_order() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let to = seen.clone();
        let w = Worker::new("test", move |w: &mut Vec<u32>| {
            if w[0] % 7 == 0 {
                std::thread::sleep(Duration::from_micros(100));
            }
            to.lock().unwrap().append(w);
        });
        let mut work = Vec::new();
        for k in 0..2000 {
            work.push(k);
            if k % 3 == 0 {
                work = w.hand(std::mem::take(&mut work)).unwrap_or_default();
                assert!(work.is_empty());
            }
            if k % 600 == 0 {
                w.wait();
                assert_eq!(seen.lock().unwrap().len(), k as usize + 1);
            }
        }
        w.hand(work);
        w.close();
        assert_eq!(*seen.lock().unwrap(), (0..2000).collect::<Vec<_>>());
    }

    /// Who waits for a worker that panicked is told.
    #[test]
    fn a_worker_that_panics() {
        let w = Worker::new("test", |_: &mut ()| panic!("(a test's)"));
        w.hand(());
        let waited = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.wait()));
        assert!(waited.is_err());
    }
}
