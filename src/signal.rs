//! Reactive state: [`Signal`], [`Computed`], [`batch`], and automatic dependency tracking.
//!
//! Every read of a signal inside a tracking scope (a memo region, a [`Computed`],
//! or [`crate::use_memo`]) records the signal and the version it had. A cached
//! result is valid for as long as none of those versions change.

use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError, RwLock, RwLockReadGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use egui::{Context, Id};

static NEXT_SOURCE_ID: AtomicU64 = AtomicU64::new(1);

fn next_source_id() -> u64 {
    NEXT_SOURCE_ID.fetch_add(1, Ordering::Relaxed)
}

/// Something with a version that changes when its value changes.
pub(crate) trait Source: Send + Sync {
    fn source_id(&self) -> u64;

    /// The current version. For a [`Computed`], this recomputes first if needed.
    fn version(&self) -> u64;

    fn name(&self) -> Option<Arc<str>>;
}

/// One recorded read: which source, and the version it had at the time.
#[derive(Clone)]
pub(crate) struct Dep {
    src: Arc<dyn Source>,
    version: u64,
}

impl Dep {
    pub(crate) fn changed(&self) -> bool {
        self.src.version() != self.version
    }

    /// For reports: the signal's name, or its numeric id.
    pub(crate) fn label(&self) -> Arc<str> {
        self.src
            .name()
            .unwrap_or_else(|| format!("signal #{}", self.src.source_id()).into())
    }
}

pub(crate) fn any_changed(deps: &[Dep]) -> bool {
    deps.iter().any(Dep::changed)
}

pub(crate) fn first_changed(deps: &[Dep]) -> Option<&Dep> {
    deps.iter().find(|d| d.changed())
}

// ----------------------------------------------------------------------------
// Tracking stack (per thread; egui runs its passes on one thread)

#[derive(Default)]
struct Frame {
    deps: Vec<Dep>,
    seen: HashSet<u64>,
    /// Effects (by id) that ran or were replayed inside this scope.
    effects: Vec<Id>,
    /// Set when something nested inside produced output that must not be reused.
    live: bool,
    ctx: Option<Context>,
}

impl Frame {
    fn push(&mut self, dep: Dep) {
        if self.seen.insert(dep.src.source_id()) {
            self.deps.push(dep);
        }
    }
}

thread_local! {
    /// `None` entries are untracked scopes.
    static STACK: RefCell<Vec<Option<Frame>>> = const { RefCell::new(Vec::new()) };
}

struct PopGuard;

impl Drop for PopGuard {
    fn drop(&mut self) {
        STACK.with_borrow_mut(|s| {
            s.pop();
        });
    }
}

/// What a tracked closure read.
#[derive(Default)]
pub(crate) struct Tracked {
    pub deps: Vec<Dep>,
    pub effects: Vec<Id>,
    pub live: bool,
}

/// Run `f`, recording every signal it reads.
pub(crate) fn tracked<R>(ctx: Option<&Context>, f: impl FnOnce() -> R) -> (R, Tracked) {
    STACK.with_borrow_mut(|s| {
        s.push(Some(Frame {
            ctx: ctx.cloned(),
            ..Default::default()
        }));
    });
    let guard = PopGuard;
    let r = f();
    let frame = STACK.with_borrow_mut(|s| s.last_mut().and_then(Option::take));
    drop(guard);
    let frame = frame.unwrap_or_default();
    (
        r,
        Tracked {
            deps: frame.deps,
            effects: frame.effects,
            live: frame.live,
        },
    )
}

/// Run `f` without recording any reads into the enclosing scope.
pub fn untracked<R>(f: impl FnOnce() -> R) -> R {
    STACK.with_borrow_mut(|s| s.push(None));
    let _guard = PopGuard;
    f()
}

fn with_top(f: impl FnOnce(&mut Frame)) {
    STACK.with_borrow_mut(|s| {
        if let Some(Some(frame)) = s.last_mut() {
            f(frame);
        }
    });
}

fn current_ctx() -> Option<Context> {
    STACK.with_borrow(|s| {
        s.last()
            .and_then(|f| f.as_ref())
            .and_then(|f| f.ctx.clone())
    })
}

fn record(src: Arc<dyn Source>, version: u64) -> Option<Context> {
    let mut ctx = None;
    with_top(|frame| {
        ctx.clone_from(&frame.ctx);
        frame.push(Dep { src, version });
    });
    ctx
}

/// Forward a nested scope's reads to the enclosing scope.
pub(crate) fn forward(deps: &[Dep], effects: &[Id], live: bool) {
    with_top(|frame| {
        for dep in deps {
            frame.push(dep.clone());
        }
        frame.effects.extend_from_slice(effects);
        frame.live |= live;
    });
}

pub(crate) fn note_effect(id: Id) {
    with_top(|frame| frame.effects.push(id));
}

// ----------------------------------------------------------------------------
// Batches

/// Held for writing by [`batch`]; held for reading by the UI thread for the
/// whole of every pass (by the runtime plugin), so a batch lands between passes.
static COMMIT: RwLock<()> = RwLock::new(());

thread_local! {
    /// Pass nesting depth on this thread (immediate viewports nest).
    static PASS_DEPTH: Cell<usize> = const { Cell::new(0) };
    static PASS_GUARD: RefCell<Option<RwLockReadGuard<'static, ()>>> = const { RefCell::new(None) };
    static BATCH_DEPTH: Cell<usize> = const { Cell::new(0) };
    static PENDING: RefCell<Vec<(Context, u64)>> = const { RefCell::new(Vec::new()) };
}

/// Called by the runtime plugin at the start of each pass: hold [`COMMIT`] for reading.
pub(crate) fn pass_started() {
    let depth = PASS_DEPTH.get();
    PASS_DEPTH.set(depth + 1);
    if depth == 0 {
        let guard = COMMIT.read().unwrap_or_else(PoisonError::into_inner);
        PASS_GUARD.set(Some(guard));
    }
}

/// Called by the runtime plugin at the end of each pass.
pub(crate) fn pass_ended() {
    let depth = PASS_DEPTH.get().saturating_sub(1);
    PASS_DEPTH.set(depth);
    if depth == 0 {
        PASS_GUARD.set(None);
    }
}

/// Apply several signal updates so that no frame sees some of them without the others.
///
/// While `f` runs, the UI does not start a pass, and wake-ups are deferred until
/// it returns. If a pass is running, `batch` first waits for it to finish, so
/// keep the closure to quick `set`/`update` calls. Called from inside a pass (on
/// the UI thread), it simply runs `f`.
///
/// Atomicity only covers contexts the signals are bound to (see [`Signal::bind`]).
pub fn batch<R>(f: impl FnOnce() -> R) -> R {
    if PASS_DEPTH.get() > 0 || BATCH_DEPTH.get() > 0 {
        BATCH_DEPTH.set(BATCH_DEPTH.get() + 1);
        let r = f();
        BATCH_DEPTH.set(BATCH_DEPTH.get() - 1);
        if BATCH_DEPTH.get() == 0 {
            flush_pending();
        }
        return r;
    }
    let guard = COMMIT.write().unwrap_or_else(PoisonError::into_inner);
    BATCH_DEPTH.set(1);
    let r = f();
    BATCH_DEPTH.set(0);
    drop(guard);
    flush_pending();
    r
}

fn flush_pending() {
    let pending = PENDING.take();
    let mut done: Vec<(Context, u64)> = Vec::new();
    for (ctx, delay) in pending {
        match done.iter_mut().find(|(c, _)| c == &ctx) {
            Some((_, d)) => *d = (*d).min(delay),
            None => done.push((ctx, delay)),
        }
    }
    for (ctx, delay) in done {
        wake(&ctx, delay);
    }
}

fn wake(ctx: &Context, delay_nanos: u64) {
    if delay_nanos == 0 {
        ctx.request_repaint();
    } else {
        ctx.request_repaint_after(Duration::from_nanos(delay_nanos));
    }
}

// ----------------------------------------------------------------------------
// Signal

struct SignalInner<T> {
    id: u64,
    version: AtomicU64,
    value: RwLock<T>,
    ctx: OnceLock<Context>,
    name: OnceLock<Arc<str>>,
    /// Nanoseconds. 0 = repaint immediately.
    repaint_delay: AtomicU64,
}

impl<T: Send + Sync> Source for SignalInner<T> {
    fn source_id(&self) -> u64 {
        self.id
    }

    fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    fn name(&self) -> Option<Arc<str>> {
        self.name.get().cloned()
    }
}

/// A piece of shared, observable state.
///
/// Cloning a `Signal` gives another handle to the same value. Signals are
/// `Send + Sync`, so a background thread can [`set`](Self::set) one and the UI
/// wakes up, but only if the value actually changed.
///
/// Reads inside a memo region are tracked: the region re-renders when, and
/// only when, a signal it read changes.
pub struct Signal<T>(Arc<SignalInner<T>>);

impl<T> Clone for Signal<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: Default + Send + Sync + 'static> Default for Signal<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T: std::fmt::Debug> std::fmt::Debug for Signal<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let value = self.0.value.read().unwrap_or_else(PoisonError::into_inner);
        f.debug_struct("Signal")
            .field("name", &self.0.name.get())
            .field("value", &*value)
            .field("version", &self.0.version.load(Ordering::Relaxed))
            .finish()
    }
}

impl<T: Send + Sync + 'static> Signal<T> {
    /// A new signal. It wakes the UI on change once it knows the [`Context`]:
    /// after its first read inside a memo region, after [`Self::bind`], or
    /// immediately when created with [`crate::use_signal`] or [`Self::new_in`].
    pub fn new(value: T) -> Self {
        Self(Arc::new(SignalInner {
            id: next_source_id(),
            version: AtomicU64::new(0),
            value: RwLock::new(value),
            ctx: OnceLock::new(),
            name: OnceLock::new(),
            repaint_delay: AtomicU64::new(0),
        }))
    }

    /// A new signal bound to `ctx`, so setting it from any thread wakes the UI.
    pub fn new_in(ctx: &Context, value: T) -> Self {
        let s = Self::new(value);
        s.bind(ctx);
        s
    }

    /// Wake this [`Context`] when the value changes. The first bind wins.
    pub fn bind(&self, ctx: &Context) -> &Self {
        if self.0.ctx.get().is_none() && self.0.ctx.set(ctx.clone()).is_ok() {
            crate::memo::install(ctx);
        }
        self
    }

    /// A name for debug reports ("re-ran because `rows` changed"). The first name wins.
    #[must_use]
    pub fn named(self, name: impl Into<Arc<str>>) -> Self {
        let _ = self.0.name.set(name.into());
        self
    }

    /// Coalesce wake-ups: a change schedules a repaint at most `delay` later
    /// instead of immediately. Use it for high-frequency producers (progress,
    /// telemetry, log tails) so a thousand updates a second cost a few frames.
    #[must_use]
    pub fn with_repaint_delay(self, delay: Duration) -> Self {
        self.set_repaint_delay(delay);
        self
    }

    /// See [`Self::with_repaint_delay`].
    pub fn set_repaint_delay(&self, delay: Duration) {
        let nanos = u64::try_from(delay.as_nanos()).unwrap_or(u64::MAX);
        self.0.repaint_delay.store(nanos, Ordering::Relaxed);
    }

    fn track(&self) {
        let src: Arc<dyn Source> = self.0.clone();
        if let Some(ctx) = record(src, self.0.version.load(Ordering::Acquire)) {
            self.bind(&ctx);
        }
    }

    fn read_guard(&self) -> RwLockReadGuard<'_, T> {
        self.0.value.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Borrow the value (tracked).
    pub fn with<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        self.track();
        f(&self.read_guard())
    }

    /// Borrow the value without registering a dependency.
    pub fn with_untracked<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        f(&self.read_guard())
    }

    /// Clone the value out (tracked).
    pub fn get(&self) -> T
    where
        T: Clone,
    {
        self.with(T::clone)
    }

    /// Clone the value out without registering a dependency.
    pub fn get_untracked(&self) -> T
    where
        T: Clone,
    {
        self.with_untracked(T::clone)
    }

    /// The version counter. It increases by one on every change.
    pub fn version(&self) -> u64 {
        self.0.version.load(Ordering::Acquire)
    }

    /// Replace the value. Does nothing, and wakes nobody, if it is equal to the old one.
    pub fn set(&self, value: T)
    where
        T: PartialEq,
    {
        let changed = {
            let mut guard = self.0.value.write().unwrap_or_else(PoisonError::into_inner);
            if *guard == value {
                false
            } else {
                *guard = value;
                true
            }
        };
        if changed {
            self.notify();
        }
    }

    /// Replace the value and notify, even if it is equal.
    pub fn replace(&self, value: T) -> T {
        let old = {
            let mut guard = self.0.value.write().unwrap_or_else(PoisonError::into_inner);
            std::mem::replace(&mut *guard, value)
        };
        self.notify();
        old
    }

    /// Mutate in place and notify.
    pub fn update<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        let r = {
            let mut guard = self.0.value.write().unwrap_or_else(PoisonError::into_inner);
            f(&mut guard)
        };
        self.notify();
        r
    }

    /// Mutate in place; notify only if `f` returns `true`.
    pub fn update_if(&self, f: impl FnOnce(&mut T) -> bool) -> bool {
        let changed = {
            let mut guard = self.0.value.write().unwrap_or_else(PoisonError::into_inner);
            f(&mut guard)
        };
        if changed {
            self.notify();
        }
        changed
    }

    /// Bump the version and wake the UI without changing the value.
    pub fn notify(&self) {
        self.0.version.fetch_add(1, Ordering::AcqRel);
        if let Some(ctx) = self.0.ctx.get() {
            let delay = self.0.repaint_delay.load(Ordering::Relaxed);
            if BATCH_DEPTH.get() > 0 {
                PENDING.with_borrow_mut(|p| p.push((ctx.clone(), delay)));
            } else {
                wake(ctx, delay);
            }
        }
    }

    /// A derived value that changes only when `f`'s result changes.
    ///
    /// Use it to subscribe a component to one field of a larger state:
    /// `state.select(|s| s.selected_id)` re-renders readers only when the
    /// selection changes, not on every edit to `state`.
    pub fn select<U: PartialEq + Send + Sync + 'static>(
        &self,
        f: impl Fn(&T) -> U + Send + Sync + 'static,
    ) -> Computed<U> {
        let this = self.clone();
        Computed::new(move || this.with(&f))
    }

    /// True if both handles point at the same signal.
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

// ----------------------------------------------------------------------------
// Computed

struct ComputedState<T> {
    value: Option<T>,
    deps: Vec<Dep>,
    version: u64,
}

struct ComputedInner<T> {
    id: u64,
    compute: Box<dyn Fn() -> T + Send + Sync>,
    state: Mutex<ComputedState<T>>,
    name: OnceLock<Arc<str>>,
}

impl<T: PartialEq + Send + Sync + 'static> ComputedInner<T> {
    fn lock(&self) -> MutexGuard<'_, ComputedState<T>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Recompute if any input changed. `ctx` is passed on to the signals read,
    /// so a background `set` on one of them wakes the UI.
    fn refresh(&self, ctx: Option<&Context>) -> MutexGuard<'_, ComputedState<T>> {
        let mut state = self.lock();
        if state.value.is_none() || any_changed(&state.deps) {
            let (value, tracked) = tracked(ctx, || (self.compute)());
            state.deps = tracked.deps;
            if state.value.as_ref() != Some(&value) {
                state.value = Some(value);
                state.version += 1;
            }
        }
        state
    }
}

impl<T: PartialEq + Send + Sync + 'static> Source for ComputedInner<T> {
    fn source_id(&self) -> u64 {
        self.id
    }

    fn version(&self) -> u64 {
        self.refresh(None).version
    }

    fn name(&self) -> Option<Arc<str>> {
        self.name.get().cloned()
    }
}

/// A value derived from signals, recomputed lazily and only when an input changed.
///
/// Downstream regions re-render only if the *result* changed (it is compared
/// with `PartialEq`), so a filter that returns the same rows wakes nothing.
///
/// Computeds must not read themselves, directly or through a cycle.
pub struct Computed<T>(Arc<ComputedInner<T>>);

impl<T> Clone for Computed<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: PartialEq + Send + Sync + 'static> Computed<T> {
    pub fn new(compute: impl Fn() -> T + Send + Sync + 'static) -> Self {
        Self(Arc::new(ComputedInner {
            id: next_source_id(),
            compute: Box::new(compute),
            state: Mutex::new(ComputedState {
                value: None,
                deps: Vec::new(),
                version: 0,
            }),
            name: OnceLock::new(),
        }))
    }

    /// A name for debug reports. The first name wins.
    #[must_use]
    pub fn named(self, name: impl Into<Arc<str>>) -> Self {
        let _ = self.0.name.set(name.into());
        self
    }

    /// Borrow the (possibly recomputed) value. Tracked.
    pub fn with<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        let state = self.0.refresh(current_ctx().as_ref());
        let src: Arc<dyn Source> = self.0.clone();
        record(src, state.version);
        f(state
            .value
            .as_ref()
            .expect("refresh always fills the value"))
    }

    /// Clone the (possibly recomputed) value out. Tracked.
    pub fn get(&self) -> T
    where
        T: Clone,
    {
        self.with(T::clone)
    }

    /// A value derived from this one. See [`Signal::select`].
    pub fn map<U: PartialEq + Send + Sync + 'static>(
        &self,
        f: impl Fn(&T) -> U + Send + Sync + 'static,
    ) -> Computed<U> {
        let this = self.clone();
        Computed::new(move || this.with(&f))
    }

    /// How many times the result has changed.
    pub fn version(&self) -> u64 {
        self.0.refresh(None).version
    }
}

// Signals and computeds are identities: as props they hash and compare by
// pointer, and their *values* are subscribed to by reading them.

impl<T> std::hash::Hash for Signal<T> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.id.hash(state);
    }
}

impl<T> PartialEq for Signal<T> {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl<T> Eq for Signal<T> {}

impl<T> std::hash::Hash for Computed<T> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.id.hash(state);
    }
}

impl<T> PartialEq for Computed<T> {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl<T> Eq for Computed<T> {}
