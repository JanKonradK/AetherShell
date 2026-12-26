//! Bounded, lazy, idle-exiting worker lanes and per-thread COM guard.

use super::*;

/// Result of a background action. `loud` outcomes are shown even when no hub is open.
pub struct Outcome {
    pub result: Result<String, String>,
    pub loud: bool,
}

pub(super) type Job = Box<dyn FnOnce() -> Result<String, String> + Send>;
pub(super) type Task<T> = Box<dyn FnOnce(&mut T, &Arc<Shared>) -> Option<Outcome> + Send>;
pub(super) type InitFn<T> = Box<dyn FnOnce(&Arc<Shared>) -> T + Send>;
pub(super) type TickFn<T> = Box<dyn FnMut(&mut T, &Arc<Shared>) -> Option<Duration> + Send>;

struct LaneSpec<T> {
    name: &'static str,
    shared: Weak<Shared>,
    init: Option<InitFn<T>>,
    state: Option<T>,
    tick: Option<TickFn<T>>,
}

struct LaneInner<T> {
    tx: Option<SyncSender<Task<T>>>,
    spec: Option<LaneSpec<T>>,
    closed: bool,
    dropped: u64,
}

/// Lazy, auto-exiting bounded mailbox of a worker thread that owns a `T`.
/// Spawns an OS thread only on first task (or explicit `start_lane`) and exits after
/// `LANE_IDLE_EXIT` with `tick() == None`, preserving `T` for the next wakeup.
/// Sends are non-blocking (`try_send`) with capacity [`LANE_QUEUE_CAP`], so a slow worker never
/// stalls the UI thread or grows an unbounded queue.
pub struct Lane<T>(Arc<Mutex<LaneInner<T>>>);

impl<T> Default for Lane<T> {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(LaneInner { tx: None, spec: None, closed: false, dropped: 0 })))
    }
}

impl<T: Send + 'static> Lane<T> {
    #[cfg(test)]
    pub(super) fn dropped_count(&self) -> u64 {
        self.0.lock().dropped
    }

    pub(super) fn configure(
        &self,
        name: &'static str,
        shared: &Arc<Shared>,
        init: impl FnOnce(&Arc<Shared>) -> T + Send + 'static,
        tick: impl FnMut(&mut T, &Arc<Shared>) -> Option<Duration> + Send + 'static,
    ) {
        let mut g = self.0.lock();
        g.closed = false;
        g.dropped = 0;
        g.spec = Some(LaneSpec {
            name,
            shared: Arc::downgrade(shared),
            init: Some(Box::new(init)),
            state: None,
            tick: Some(Box::new(tick)),
        });
    }

    pub(super) fn ensure_running(&self, mut initial: Option<Task<T>>) -> bool {
        let mut g = self.0.lock();
        if g.closed {
            return false;
        }
        if let Some(tx) = g.tx.as_ref() {
            let Some(task) = initial.take() else {
                return true;
            };
            match tx.try_send(task) {
                Ok(()) => return true,
                Err(TrySendError::Full(_)) => {
                    g.dropped = g.dropped.saturating_add(1);
                    return false;
                }
                Err(TrySendError::Disconnected(task)) => {
                    g.tx = None;
                    initial = Some(task);
                }
            }
        }
        let Some(spec) = g.spec.as_mut() else {
            return false;
        };
        let Some(s) = spec.shared.upgrade() else {
            return false;
        };
        if *s.stop.lock() {
            return false;
        }
        let name = spec.name;
        let init = spec.init.take();
        let parked_state = spec.state.take();
        let Some(tick) = spec.tick.take() else {
            return false;
        };
        let (tx, rx) = sync_channel::<Task<T>>(LANE_QUEUE_CAP);
        if let Some(t) = initial {
            let _ = tx.try_send(t);
        }
        g.tx = Some(tx);
        let inner = Arc::clone(&self.0);
        let ok = std::thread::Builder::new()
            .name(name.into())
            .stack_size(512 * 1024)
            .spawn(move || run_lane_thread(inner, s, rx, init, parked_state, tick))
            .is_ok();
        if !ok {
            g.tx = None;
            if let Some(spec) = g.spec.as_mut() {
                spec.init = None;
                spec.state = None;
            }
        }
        ok
    }

    pub(super) fn close(&self) {
        let mut g = self.0.lock();
        g.closed = true;
        g.tx = None;
        g.spec = None;
    }

    pub(super) fn send(&self, f: impl FnOnce(&mut T, &Arc<Shared>) -> Option<Outcome> + Send + 'static) -> bool {
        self.ensure_running(Some(Box::new(f)))
    }

    /// Runs `f` on the lane; its result becomes a toast.
    pub fn run(&self, loud: bool, f: impl FnOnce(&mut T, &Arc<Shared>) -> Result<String, String> + Send + 'static) {
        let _ = self.send(move |t, s| Some(Outcome { result: f(t, s), loud }));
    }

    /// Runs `f` without reporting success; failures still surface. Returns `false` if the lane is closed.
    pub fn quiet(&self, f: impl FnOnce(&mut T, &Arc<Shared>) -> Result<(), String> + Send + 'static) -> bool {
        self.send(move |t, s| f(t, s).err().map(|e| Outcome { result: Err(e), loud: false }))
    }
}

fn run_lane_thread<T: Send + 'static>(
    inner: Arc<Mutex<LaneInner<T>>>,
    s: Arc<Shared>,
    rx: Receiver<Task<T>>,
    init: Option<InitFn<T>>,
    parked: Option<T>,
    mut tick: TickFn<T>,
) {
    let _com = Com::new(COINIT_MULTITHREADED);
    let mut state = match parked {
        Some(st) => st,
        None => match init {
            Some(f) => f(&s),
            None => return,
        },
    };
    // Drain any tasks already queued before the first tick (e.g. the task that woke this lane).
    for task in rx.try_iter() {
        if *s.stop.lock() {
            return;
        }
        if let Some(outcome) = task(&mut state, &s) {
            s.finish(outcome);
        }
    }
    loop {
        if *s.stop.lock() {
            return;
        }
        let next = tick(&mut state, &s);
        let first = match next {
            Some(d) => match rx.recv_timeout(d) {
                Ok(t) => Some(t),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            },
            None => match rx.recv_timeout(LANE_IDLE_EXIT) {
                Ok(t) => Some(t),
                Err(RecvTimeoutError::Timeout) => {
                    let mut g = inner.lock();
                    if let Ok(t) = rx.try_recv() {
                        drop(g);
                        Some(t)
                    } else {
                        g.tx = None;
                        if let Some(spec) = g.spec.as_mut() {
                            spec.state = Some(state);
                            spec.tick = Some(tick);
                        }
                        return;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return,
            },
        };
        for task in first.into_iter().chain(rx.try_iter()) {
            if *s.stop.lock() {
                return;
            }
            if let Some(outcome) = task(&mut state, &s) {
                s.finish(outcome);
            }
        }
    }
}


pub(super) struct Com(bool);

impl Com {
    pub(super) fn new(model: COINIT) -> Self {
        // SAFETY: per-thread COM init, balanced in Drop.
        Self(unsafe { CoInitializeEx(None, model) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful init above.
            unsafe { CoUninitialize() };
        }
    }
}
