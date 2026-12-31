//! What this PC's apps take from the connected device, its microphone or its camera, whichever session has it: the
//! newest to start takes it over. The device is asked for it (`captureWanted`) only while some app uses it.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// How long the device's microphone and camera stay on the PC after the last session let go: taking them away ends what
/// the app that uses them does, which a device that comes right back should find going on.
const SPARE_TIME: Duration = Duration::from_secs(5);

/// `S` is what the device sends, from when an app starts using it until the last one stops, begun afresh each time.
pub struct Source<S> {
    state: Mutex<State<S>>,
    changed: Condvar,
}

pub struct State<S> {
    /// How many sessions have claimed this, which numbers the last one's hold.
    claims: u64,
    /// The last one's `want`, until it lets go.
    want: Option<Box<dyn Fn(bool) + Send>>,
    /// Whether an app uses it.
    pub used: bool,
    /// What the holder's device sends, while an app uses it.
    pub stream: Option<S>,
}

impl<S: Default> State<S> {
    /// Asks the holder's device to send or to stop, unless it was already.
    fn ask(&mut self, wanted: bool) {
        if let Some(want) = &self.want
            && self.stream.is_some() != wanted
        {
            self.stream = wanted.then(S::default);
            want(wanted);
        }
    }
}

impl<S: Default> Source<S> {
    pub fn new() -> Arc<Self> {
        let state = State { claims: 0, want: None, used: false, stream: None };
        Arc::new(Source { state: Mutex::new(state), changed: Condvar::new() })
    }

    /// A source with a thread of its own, which `run` gives it to apps on.
    pub fn start(name: &str, run: impl FnOnce(&Arc<Self>) + Send + 'static) -> Arc<Self>
    where
        S: Send + 'static,
    {
        let source = Self::new();
        let given = Arc::clone(&source);
        if let Err(error) = std::thread::Builder::new().name(name.into()).spawn(move || run(&given)) {
            log::error!("No thread for {name}: {error}");
        }
        source
    }

    pub fn lock(&self) -> MutexGuard<'_, State<S>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The state as soon as it is `ready`, or as it is once `time` has passed.
    pub fn wait(&self, time: Duration, ready: impl Fn(&State<S>) -> bool) -> MutexGuard<'_, State<S>> {
        let waited = self.changed.wait_timeout_while(self.lock(), time, |state| !ready(state));
        waited.unwrap_or_else(PoisonError::into_inner).0
    }

    /// Takes this over from the session that had it. `want` hears each time this session's device is to send or to
    /// stop, the last time once this hold ends.
    pub fn claim(self: &Arc<Self>, want: impl Fn(bool) + Send + 'static) -> Hold<S> {
        let mut state = self.lock();
        state.ask(false);
        state.claims += 1;
        state.want = Some(Box::new(want));
        let used = state.used;
        state.ask(used);
        self.changed.notify_all();
        Hold { source: Arc::clone(self), claim: state.claims }
    }

    /// An app started using it, or the last one stopped.
    pub fn set_used(&self, used: bool) {
        let mut state = self.lock();
        state.used = used;
        state.ask(used);
    }

    /// Has what `plug` makes while a session holds this, and for `SPARE_TIME` after the last one let go.
    pub fn keep_plugged<P>(&self, plug: impl Fn() -> P) {
        const EVER: Duration = Duration::MAX;
        loop {
            drop(self.wait(EVER, |state| state.want.is_some()));
            let _plugged = plug();
            loop {
                drop(self.wait(EVER, |state| state.want.is_none()));
                if self.wait(SPARE_TIME, |state| state.want.is_some()).want.is_none() {
                    break;
                }
            }
        }
    }
}

/// One session's hold on a source, until it is dropped or a newer session takes the source over.
pub struct Hold<S: Default> {
    source: Arc<Source<S>>,
    claim: u64,
}

impl<S: Default> Hold<S> {
    /// Adds what the device sent to its stream. What comes while no app uses it, or from a session that lost the
    /// source, is dropped.
    pub fn push<R>(&self, add: impl FnOnce(&mut S) -> R) -> Option<R> {
        let mut state = self.source.lock();
        if state.claims != self.claim {
            return None;
        }
        let added = state.stream.as_mut().map(add);
        self.source.changed.notify_all();
        added
    }
}

impl<S: Default> Drop for Hold<S> {
    fn drop(&mut self) {
        let mut state = self.source.lock();
        if state.claims == self.claim {
            state.ask(false);
            state.want = None;
            self.source.changed.notify_all();
        }
    }
}
