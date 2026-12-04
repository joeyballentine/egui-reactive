//! Hook-style helpers: state, derived values, effects and background loads,
//! keyed by the caller's position in the `Ui` tree.
//!
//! Like React hooks they belong to the spot in the UI that calls them, but they
//! are keyed by an id salt rather than by call order, so they can be called
//! conditionally.
//!
//! An effect counts as *mounted* while the UI that calls it is shown. When a
//! pass goes by without it (its panel closed, its row filtered out), its cleanup
//! runs at the start of the next pass. Effects inside a replayed memo region
//! stay mounted.

use std::{
    hash::Hash,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use egui::{AsIdSalt, Ui};

use crate::{
    memo::{self, hash_one},
    signal::{self, Dep, Signal},
};

/// A [`Signal`] owned by this spot in the UI, created by `init` on first use.
///
/// The signal is bound to the context, so setting it from any thread wakes the UI.
pub fn use_signal<T: Send + Sync + 'static>(
    ui: &Ui,
    id_salt: impl AsIdSalt,
    init: impl FnOnce() -> T,
) -> Signal<T> {
    let id = ui
        .make_persistent_id(id_salt)
        .with("egui_reactive::use_signal");
    let signal = ui.data_mut(|d| {
        d.get_temp_mut_or_insert_with(id, || Signal::new(init()))
            .clone()
    });
    signal.bind(ui.ctx());
    signal
}

#[derive(Clone)]
struct MemoSlot<T> {
    key: u64,
    deps: Arc<[Dep]>,
    value: T,
}

/// Cache a derived value until `deps` (hashed) or a signal read by `compute` changes.
///
/// The value is cloned out on every call, so wrap large results in an `Arc`.
/// Use this for the filtered and sorted list, the formatted string, the parsed
/// document: anything that would otherwise be rebuilt every frame.
pub fn use_memo<T: Clone + Send + Sync + 'static>(
    ui: &Ui,
    id_salt: impl AsIdSalt,
    deps: impl Hash,
    compute: impl FnOnce() -> T,
) -> T {
    let id = ui
        .make_persistent_id(id_salt)
        .with("egui_reactive::use_memo");
    let key = hash_one(deps);
    let cached: Option<MemoSlot<T>> = ui.data(|d| d.get_temp(id));
    if let Some(slot) = cached.filter(|s| s.key == key && !signal::any_changed(&s.deps)) {
        signal::forward(&slot.deps, &[], false);
        return slot.value;
    }
    let (value, tracked) = signal::tracked(Some(ui.ctx()), compute);
    signal::forward(&tracked.deps, &tracked.effects, tracked.live);
    ui.data_mut(|d| {
        d.insert_temp(
            id,
            MemoSlot {
                key,
                deps: tracked.deps.into(),
                value: value.clone(),
            },
        );
    });
    value
}

/// Run `effect` when this spot is first shown, and again whenever `deps`
/// (hashed) changes. Reads inside `effect` are not tracked.
pub fn use_effect(ui: &Ui, id_salt: impl AsIdSalt, deps: impl Hash, effect: impl FnOnce()) {
    let id = ui
        .make_persistent_id(id_salt)
        .with("egui_reactive::use_effect");
    memo::effect(ui.ctx(), id, hash_one(deps), || {
        effect();
        None
    });
}

/// Like [`use_effect`], but `effect` returns a cleanup. The cleanup runs before
/// the effect runs again (deps changed), and when this spot stops being shown.
///
/// ```no_run
/// # fn f(ui: &mut egui::Ui, room: u32) {
/// egui_reactive::use_effect_with_cleanup(ui, "subscription", room, || {
///     let handle = subscribe(room);
///     move || handle.close()
/// });
/// # }
/// # struct H; impl H { fn close(self) {} }
/// # fn subscribe(_: u32) -> H { H }
/// ```
pub fn use_effect_with_cleanup<C: FnOnce() + Send + 'static>(
    ui: &Ui,
    id_salt: impl AsIdSalt,
    deps: impl Hash,
    effect: impl FnOnce() -> C,
) {
    let id = ui
        .make_persistent_id(id_salt)
        .with("egui_reactive::use_effect");
    memo::effect(ui.ctx(), id, hash_one(deps), || {
        let cleanup = effect();
        Some(Box::new(cleanup) as Box<dyn FnOnce() + Send>)
    });
}

// ----------------------------------------------------------------------------
// Resources

/// The state of a background load started by [`use_resource`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Loadable<T, E> {
    Loading,
    Ready(T),
    Failed(E),
}

impl<T, E> Loadable<T, E> {
    pub fn is_loading(&self) -> bool {
        matches!(self, Self::Loading)
    }

    pub fn ready(&self) -> Option<&T> {
        match self {
            Self::Ready(t) => Some(t),
            _ => None,
        }
    }
}

/// Passed to a [`use_resource`] loader. Check it in long loops and give up
/// early once the result is no longer wanted.
#[derive(Clone, Debug, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
}

/// Load something on a background thread, restarting when `deps` (hashed) changes.
///
/// Returns a signal that is [`Loadable::Loading`] until `load` returns. When
/// `deps` change or this spot stops being shown, the running load is cancelled:
/// its [`Cancel`] flips, and its result is discarded even if it finishes.
///
/// ```no_run
/// # fn f(ui: &mut egui::Ui, path: &std::path::Path) {
/// use egui_reactive::{Loadable, use_resource};
/// let p = path.to_owned();
/// let file = use_resource(ui, "file", path, move |_cancel| std::fs::read_to_string(&p));
/// match &*file.get() {
///     Loadable::Loading => { ui.spinner(); }
///     Loadable::Ready(text) => { ui.label(text); }
///     Loadable::Failed(err) => { ui.label(err.to_string()); }
/// }
/// # }
/// ```
///
/// The result is wrapped in an `Arc` so reading it is cheap.
pub fn use_resource<T, E, F>(
    ui: &Ui,
    id_salt: impl AsIdSalt,
    deps: impl Hash,
    load: F,
) -> Signal<Arc<Loadable<T, E>>>
where
    T: Send + Sync + 'static,
    E: Send + Sync + 'static,
    F: FnOnce(Cancel) -> Result<T, E> + Send + 'static,
{
    let id = ui
        .make_persistent_id(id_salt)
        .with("egui_reactive::use_resource");
    let state = use_signal(ui, id, || Arc::new(Loadable::Loading));
    let target = state.clone();
    memo::effect(ui.ctx(), id, hash_one(deps), move || {
        let cancel = Cancel::default();
        if !target.with_untracked(|s| s.is_loading()) {
            target.replace(Arc::new(Loadable::Loading));
        }
        let token = cancel.clone();
        let out = target.clone();
        std::thread::spawn(move || {
            let result = load(token.clone());
            // Checked under the signal's lock: a cancelled load never overwrites
            // the `Loading` written for its replacement.
            out.update_if(|s| {
                if token.is_cancelled() {
                    return false;
                }
                *s = Arc::new(match result {
                    Ok(t) => Loadable::Ready(t),
                    Err(e) => Loadable::Failed(e),
                });
                true
            });
        });
        Some(Box::new(move || cancel.cancel()) as Box<dyn FnOnce() + Send>)
    });
    state
}
