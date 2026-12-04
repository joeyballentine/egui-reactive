//! Memo regions: run a subtree once, then replay what it painted until an input changes.
//!
//! On a miss the region runs normally inside a child `Ui`. Everything it adds to
//! its layer (shapes and widget rects) is recorded. On a hit the closure does not
//! run at all: the recorded shapes are copied back into the paint list
//! (translated if the region moved), interactive widget rects are re-registered so
//! egui's hit-testing still sees them, and the cursor advances by the recorded rect.
//! A region replayed twice at the same spot is tessellated once and then replayed
//! as meshes, which skips most of egui's tessellation cost too.
//!
//! A hit requires all of these to be unchanged since the recording:
//! the props, every signal read inside, the available width, the layout,
//! the layer, the style, `pixels_per_point`, opacity, enabled state, and the font
//! atlas. It also requires that everything visible now was visible when recording
//! (egui does not paint what is clipped away), so a region that is partly scrolled
//! out of view re-runs while it scrolls.
//!
//! Interactive regions also re-run while the pointer is over them, on any
//! pointer press or release, when keyboard focus moves, and on Tab or arrow
//! navigation. A recording made while the region was "live" (animating, hovered,
//! focused, dragged, with a popup open, or painting into another layer) is never
//! replayed.

use std::{
    any::Any,
    cell::Cell,
    collections::HashMap,
    hash::{Hash, Hasher},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use egui::{
    AsIdSalt, Color32, Context, FontId, Galley, Id, Key, LayerId, Layout, Mesh, Pos2, Rect,
    Response, Sense, Shape, Style, Ui, UiBuilder, Vec2,
    emath::TSTransform,
    epaint::{ClippedShape, Primitive},
};

use crate::{
    debug::{self, Live, Reason, RegionReport, Violation},
    signal::{self, Dep},
};

// ----------------------------------------------------------------------------
// Public API

/// How a memo region treats interaction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Mode {
    /// The subtree may contain buttons, fields, sliders, selectable text.
    /// It re-runs whenever the user could be interacting with it.
    #[default]
    Interactive,

    /// The subtree only displays things. It is replayed regardless of the pointer.
    /// Widgets inside will not respond to input while replayed, so put nothing
    /// clickable here (and consider `selectable_labels = false` for its labels).
    Static,
}

/// What a memo region did this pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Replayed the recording; the closure did not run.
    Hit,
    /// No valid recording (first show, or an input changed); ran and recorded.
    Miss,
    /// The recording was valid, but the region may be in use (or is being
    /// verified), so it ran.
    Bypass,
    /// Caching is off for this pass (sizing pass, invisible, or AccessKit active).
    Uncached,
}

/// The result of showing a memo region.
pub struct MemoResponse<R> {
    /// The closure's return value, if it ran.
    pub inner: Option<R>,
    /// Covers the region's rect, like [`Ui::scope`]'s response.
    pub response: Response,
    pub status: Status,
    /// Why it ran or replayed.
    pub reason: Reason,
}

impl<R> MemoResponse<R> {
    pub fn ran(&self) -> bool {
        self.status != Status::Hit
    }
}

/// Per-pass counters for one viewport. Read them with [`stats`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub hits: u32,
    pub misses: u32,
    pub bypasses: u32,
    pub uncached: u32,
    /// Bypasses that were verification runs.
    pub verified: u32,
    /// Shapes copied from recordings instead of being produced by widget code.
    pub replayed_shapes: u32,
    /// Replays served from cached meshes (no tessellation needed).
    pub mesh_replays: u32,
}

impl Stats {
    fn count(&mut self, status: Status) {
        match status {
            Status::Hit => self.hits += 1,
            Status::Miss => self.misses += 1,
            Status::Bypass => self.bypasses += 1,
            Status::Uncached => self.uncached += 1,
        }
    }
}

/// Counters for the most recent completed pass of the current viewport.
///
/// Call it between frames, or during a pass to read the previous one.
pub fn stats(ctx: &Context) -> Stats {
    with_store(ctx, |s| match s.pass {
        Some(p) if p == ctx.cumulative_pass_nr() => s.last,
        Some(p) if p + 1 == ctx.cumulative_pass_nr() => s.current,
        _ => Stats::default(),
    })
}

/// Drop every recording, forcing all regions to re-run next pass.
pub fn invalidate_all(ctx: &Context) {
    with_store(ctx, |s| s.entries.clear());
}

/// Props compared with `PartialEq` instead of hashed.
struct EqProps {
    value: Box<dyn Any + Send + Sync>,
    eq: fn(&dyn Any, &dyn Any) -> bool,
}

fn eq_any<P: PartialEq + 'static>(a: &dyn Any, b: &dyn Any) -> bool {
    match (a.downcast_ref::<P>(), b.downcast_ref::<P>()) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// A memoized region. Build it, then call [`Memo::show`].
///
/// ```no_run
/// # fn f(ui: &mut egui::Ui, rows: &[String], version: u64) {
/// use egui_reactive::Memo;
/// Memo::new("report")
///     .props(version)
///     .show(ui, |ui| {
///         for row in rows {
///             ui.label(row);
///         }
///     });
/// # }
/// ```
#[must_use = "call .show(ui, ..)"]
pub struct Memo<S> {
    id_salt: S,
    props: u64,
    eq: Option<EqProps>,
    mode: Mode,
}

impl<S: AsIdSalt> Memo<S> {
    /// `id_salt` must be unique among sibling memo regions.
    pub fn new(id_salt: S) -> Self {
        Self {
            id_salt,
            props: 0,
            eq: None,
            mode: Mode::Interactive,
        }
    }

    /// Everything the closure depends on that is not a [`crate::Signal`].
    /// It is hashed every pass, so for large data pass a version number or an
    /// `Arc` pointer rather than the data itself. Calling this twice combines both.
    pub fn props(mut self, props: impl Hash) -> Self {
        self.props = hash_one((self.props, props));
        self
    }

    /// Props compared with `PartialEq` instead of hashed, for types like `f32`
    /// that don't implement `Hash`. The value is stored with the recording.
    /// Can be combined with [`Self::props`]; a second call replaces the first.
    pub fn props_eq<P: PartialEq + Send + Sync + 'static>(mut self, props: P) -> Self {
        self.eq = Some(EqProps {
            value: Box::new(props),
            eq: eq_any::<P>,
        });
        self
    }

    pub fn mode(mut self, mode: Mode) -> Self {
        self.mode = mode;
        self
    }

    /// Shorthand for `.mode(Mode::Static)`.
    pub fn static_content(self) -> Self {
        self.mode(Mode::Static)
    }

    pub fn show<R>(self, ui: &mut Ui, add_contents: impl FnOnce(&mut Ui) -> R) -> MemoResponse<R> {
        show_dyn(ui, self, Box::new(add_contents))
    }
}

// ----------------------------------------------------------------------------
// Storage

pub(crate) fn hash_one(value: impl Hash) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    value.hash(&mut h);
    h.finish()
}

/// Everything about the surroundings that changes what the subtree paints.
#[derive(Clone)]
struct Env {
    width: f32,
    layout: Layout,
    layer: LayerId,
    pixels_per_point: f32,
    opacity: f32,
    enabled: bool,
    style: Arc<Style>,
}

impl Env {
    fn of(ui: &Ui, width: f32) -> Self {
        Self {
            width,
            layout: *ui.layout(),
            layer: ui.layer_id(),
            pixels_per_point: ui.ctx().pixels_per_point(),
            opacity: ui.opacity(),
            enabled: ui.is_enabled(),
            style: ui.style().clone(),
        }
    }

    fn mismatch(&self, now: &Self) -> Option<Reason> {
        if self.width != now.width {
            Some(Reason::Width)
        } else if self.layout != now.layout {
            Some(Reason::Layout)
        } else if self.layer != now.layer {
            Some(Reason::Layer)
        } else if self.pixels_per_point != now.pixels_per_point {
            Some(Reason::PixelsPerPoint)
        } else if self.opacity != now.opacity {
            Some(Reason::Opacity)
        } else if self.enabled != now.enabled {
            Some(Reason::Enabled)
        } else if !Arc::ptr_eq(&self.style, &now.style) && *self.style != *now.style {
            // Pointer check first; the full compare catches styles that were
            // cloned by a `style_mut()` call this pass but not actually changed.
            Some(Reason::Style)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy)]
struct WidgetStub {
    id: Id,
    rect: Rect,
    sense: Sense,
}

#[derive(Clone, Copy, PartialEq)]
struct MeshKey {
    delta: Vec2,
    clip: Rect,
    atlas: [usize; 2],
}

#[derive(Default)]
struct MeshCache {
    /// The placement seen at the previous replay; meshes are built on the second.
    seen: Option<MeshKey>,
    key: Option<MeshKey>,
    prims: Vec<(Rect, Arc<Mesh>)>,
}

struct Entry {
    props: u64,
    eq: Option<EqProps>,
    env: Env,
    font_gen: u64,
    deps: Vec<Dep>,
    effects: Vec<Id>,
    /// Shapes in capture-time coordinates, and whether each used the region's
    /// own clip rect (replaced on replay) or an inner one (translated).
    shapes: Vec<(ClippedShape, bool)>,
    /// False if the shapes include paint callbacks or post-tessellation transforms.
    meshable: bool,
    mesh: Mutex<MeshCache>,
    /// Interactive widgets, re-registered on replay so hit-testing sees them.
    widgets: Vec<WidgetStub>,
    anchor: Pos2,
    rect: Rect,
    /// The part of `rect` inside the clip rect at recording time. egui skips
    /// painting what is clipped away, so only this part of the recording is complete.
    painted: Rect,
    focus: Option<Id>,
    /// Why this recording must not be replayed, if it must not.
    live: Option<Live>,
    last_used: AtomicU64,
    /// The last pass in which this region's widgets were registered with egui,
    /// by running or by re-registering stubs.
    registered: AtomicU64,
}

pub(crate) struct EffectSlot {
    pub key: u64,
    pub cleanup: Option<Box<dyn FnOnce() + Send>>,
    pub last_seen: u64,
}

#[derive(Default)]
pub(crate) struct Store {
    entries: HashMap<Id, Arc<Entry>>,
    pub(crate) effects: HashMap<Id, EffectSlot>,
    pub(crate) pass: Option<u64>,
    canary: Option<Arc<Galley>>,
    font_gen: u64,
    observer_installed: bool,
    current: Stats,
    last: Stats,
    pub(crate) debug: debug::Options,
    pub(crate) reports: Vec<RegionReport>,
    pub(crate) last_reports: Vec<RegionReport>,
    pub(crate) violations: Vec<Violation>,
}

type SharedStore = Arc<Mutex<Store>>;

fn store(ctx: &Context) -> SharedStore {
    let id = Id::NULL.with(("egui_reactive::store", ctx.viewport_id()));
    let (store, created) = ctx.data_mut(|d| {
        let mut created = false;
        let s = d
            .get_temp_mut_or_insert_with(id, || {
                created = true;
                SharedStore::default()
            })
            .clone();
        (s, created)
    });
    if created {
        install(ctx);
    }
    store
}

fn lock(store: &SharedStore) -> MutexGuard<'_, Store> {
    store.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn with_store<R>(ctx: &Context, f: impl FnOnce(&mut Store) -> R) -> R {
    let store = store(ctx);
    let mut s = lock(&store);
    f(&mut s)
}

thread_local! {
    /// Repaint requests made on this thread. Bumped by the observer installed below.
    static REPAINT_REQUESTS: Cell<u64> = const { Cell::new(0) };
}

fn repaint_requests() -> u64 {
    REPAINT_REQUESTS.get()
}

/// Widget stubs are re-registered only for regions this close to the pointer
/// (or when there is no pointer, as between touches). Registering costs about as
/// much as a real widget, so far-away regions skip it.
const STUB_MARGIN: f32 = 120.0;

const EVICT_EVERY: u64 = 256;
const EVICT_AFTER: u64 = 512;

/// Runs the per-pass bookkeeping and holds the batch lock during each pass.
struct Runtime;

impl egui::Plugin for Runtime {
    fn debug_name(&self) -> &'static str {
        "egui_reactive"
    }

    fn on_begin_pass(&mut self, ui: &mut Ui) {
        signal::pass_started();
        begin_pass(ui.ctx());
    }

    fn on_end_pass(&mut self, _ui: &mut Ui) {
        signal::pass_ended();
    }
}

/// Install the per-pass hooks. Done automatically by the first memo region,
/// hook or bound signal; calling it again does nothing.
pub fn install(ctx: &Context) {
    ctx.add_plugin(Runtime);
}

/// Once per pass: roll stats over, notice font-atlas resets, evict stale
/// recordings, and run cleanups of effects that were not shown last pass.
pub(crate) fn begin_pass(ctx: &Context) {
    let cleanups = with_store(ctx, |s| begin_pass_locked(s, ctx));
    for cleanup in cleanups {
        cleanup();
    }
}

fn begin_pass_locked(store: &mut Store, ctx: &Context) -> Vec<Box<dyn FnOnce() + Send>> {
    let pass = ctx.cumulative_pass_nr();
    if store.pass == Some(pass) {
        return Vec::new();
    }
    store.pass = Some(pass);
    store.last = std::mem::take(&mut store.current);
    store.last_reports = std::mem::take(&mut store.reports);

    if !store.observer_installed {
        store.observer_installed = true;
        // Counts requests made from inside a region's closure, which mark its
        // recording as mid-animation. Note: this takes the Context's single
        // observer slot.
        ctx.set_repaint_observer(|_| REPAINT_REQUESTS.set(REPAINT_REQUESTS.get() + 1));
    }

    // Recorded text points into the font atlas. When egui clears the atlas it
    // also clears its galley cache, so a galley we lay out every pass comes back
    // as a new allocation exactly when old recordings went stale.
    let canary = ctx.fonts_mut(|f| {
        f.layout_no_wrap(
            "egui_reactive canary".to_owned(),
            FontId::monospace(9.0),
            Color32::WHITE,
        )
    });
    if store
        .canary
        .as_ref()
        .is_none_or(|c| !Arc::ptr_eq(c, &canary))
    {
        store.font_gen += 1;
        store.canary = Some(canary);
    }

    if pass.is_multiple_of(EVICT_EVERY) {
        store
            .entries
            .retain(|_, e| e.last_used.load(Ordering::Relaxed) + EVICT_AFTER > pass);
    }

    // An effect not called (or replayed) last pass was not shown: unmounted.
    let mut cleanups = Vec::new();
    store.effects.retain(|_, slot| {
        let alive = slot.last_seen + 1 >= pass;
        if !alive && let Some(c) = slot.cleanup.take() {
            cleanups.push(c);
        }
        alive
    });
    cleanups
}

// ----------------------------------------------------------------------------
// The region

fn interaction_reason(ui: &Ui, rect: Rect, entry: &Entry, focus: Option<Id>) -> Option<Reason> {
    if ui.rect_contains_pointer(rect) {
        return Some(Reason::Pointer);
    }
    if focus != entry.focus {
        return Some(Reason::FocusMoved);
    }
    ui.input(|i| {
        if i.pointer.any_pressed() || i.pointer.any_released() {
            Some(Reason::PointerButton)
        } else if i.key_pressed(Key::Tab)
            || ([
                Key::ArrowUp,
                Key::ArrowDown,
                Key::ArrowLeft,
                Key::ArrowRight,
            ]
            .into_iter()
            .any(|k| i.key_pressed(k))
                && !ui.ctx().text_edit_focused())
        {
            Some(Reason::KeyboardNavigation)
        } else {
            None
        }
    })
}

fn invalid_reason(
    entry: &Entry,
    props: u64,
    eq: Option<&EqProps>,
    env: &Env,
    font_gen: u64,
) -> Option<Reason> {
    let eq_same = match (&entry.eq, eq) {
        (None, None) => true,
        (Some(a), Some(b)) => (b.eq)(&*a.value, &*b.value),
        _ => false,
    };
    if entry.props != props || !eq_same {
        return Some(Reason::Props);
    }
    if entry.font_gen != font_gen {
        return Some(Reason::Fonts);
    }
    if let Some(r) = entry.env.mismatch(env) {
        return Some(r);
    }
    signal::first_changed(&entry.deps).map(|d| Reason::Signal(d.label()))
}

fn widgets_on_layer(ctx: &Context, layer: LayerId) -> (usize, usize) {
    ctx.viewport(|v| {
        let mut own = 0;
        let mut other = 0;
        for (l, w) in v.this_pass.widgets.layers() {
            if *l == layer {
                own = w.len();
            } else {
                other += w.len();
            }
        }
        (own, other)
    })
}

fn meshable(shape: &Shape) -> bool {
    match shape {
        Shape::Vec(v) => v.iter().all(meshable),
        Shape::Callback(_) => false,
        _ => true,
    }
}

fn display_name(id_salt: &impl AsIdSalt) -> String {
    let s = format!("{id_salt:?}");
    s.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .map_or_else(|| s.clone(), str::to_owned)
}

#[allow(clippy::too_many_lines, reason = "one decision, three paths")]
fn show_dyn<'c, S: AsIdSalt, R>(
    ui: &mut Ui,
    memo: Memo<S>,
    add_contents: Box<dyn FnOnce(&mut Ui) -> R + 'c>,
) -> MemoResponse<R> {
    let Memo {
        id_salt,
        props,
        eq,
        mode,
    } = memo;
    let id = ui.make_persistent_id(&id_salt);
    let ctx = ui.ctx().clone();
    let store = store(&ctx);
    let (font_gen, prev, pass, dbg, cleanups) = {
        let mut s = lock(&store);
        let cleanups = begin_pass_locked(&mut s, &ctx);
        (
            s.font_gen,
            s.entries.get(&id).cloned(),
            s.pass.unwrap_or(0),
            s.debug,
            cleanups,
        )
    };
    for cleanup in cleanups {
        cleanup();
    }

    let uncached = if ui.is_sizing_pass() {
        Some(Reason::SizingPass)
    } else if !ui.is_visible() {
        Some(Reason::Invisible)
    } else if ctx.has_accesskit_node(ui.unique_id()) {
        Some(Reason::AccessKit)
    } else {
        None
    };
    let avail = ui.available_rect_before_wrap();
    let env = Env::of(ui, avail.width());
    let focus = ctx.memory(egui::Memory::focused);

    // ---- Decide
    let (status, reason) = match (&prev, uncached) {
        (_, Some(r)) => (Status::Uncached, r),
        (None, None) => (Status::Miss, Reason::FirstShow),
        (Some(entry), None) => {
            let delta = avail.min - entry.anchor;
            let rect_now = entry.rect.translate(delta);
            let visible_now = ui.clip_rect().intersect(rect_now);
            let covered = !visible_now.is_positive()
                || entry
                    .painted
                    .translate(delta)
                    .expand(0.5)
                    .contains_rect(visible_now);
            if let Some(r) = invalid_reason(entry, props, eq.as_ref(), &env, font_gen) {
                (Status::Miss, r)
            } else if !covered {
                (Status::Miss, Reason::ScrolledIntoView)
            } else if let Some(live) = entry.live {
                (Status::Bypass, Reason::Live(live))
            } else if let Some(r) = (mode == Mode::Interactive)
                .then(|| interaction_reason(ui, rect_now, entry, focus))
                .flatten()
            {
                (Status::Bypass, r)
            } else if dbg.verify_every > 0
                && delta == Vec2::ZERO
                && (pass + id.value()).is_multiple_of(u64::from(dbg.verify_every))
            {
                (Status::Bypass, Reason::Verify)
            } else {
                (Status::Hit, Reason::Replayed)
            }
        }
    };

    let builder = UiBuilder::new().id_salt(&id_salt);
    let report = |rect: Rect, violation: bool| {
        if dbg.overlay || dbg.verify_every > 0 || dbg.collect_reports {
            let r = RegionReport {
                id,
                name: display_name(&id_salt),
                rect,
                status,
                reason: reason.clone(),
            };
            if dbg.overlay {
                debug::paint(&ctx, &r, violation);
            }
            if violation {
                log::warn!(
                    "egui_reactive: memo region {:?} painted something different from its \
                     recording. Its closure depends on something that is not in its props \
                     or a Signal.",
                    r.name
                );
                lock(&store).violations.push(Violation {
                    id,
                    name: r.name.clone(),
                    pass,
                });
            }
            lock(&store).reports.push(r);
        }
    };

    // ---- Hit: replay
    if status == Status::Hit {
        let entry = prev.expect("hit implies an entry");
        let delta = avail.min - entry.anchor;
        let rect_now = entry.rect.translate(delta);
        let stubs = mode == Mode::Interactive
            && ui
                .input(|i| i.pointer.latest_pos())
                .is_none_or(|p| rect_now.distance_to_pos(p) < STUB_MARGIN);
        let mut used_meshes = false;
        let response = ui
            .scope_builder(builder, |child| {
                used_meshes = replay(child, &entry, delta, stubs);
                child.advance_cursor_after_rect(rect_now);
            })
            .response;
        if stubs {
            entry.registered.store(pass, Ordering::Relaxed);
        }
        entry.last_used.store(pass, Ordering::Relaxed);
        signal::forward(&entry.deps, &entry.effects, false);
        touch_effects(&store, &entry.effects, pass);
        {
            let mut s = lock(&store);
            s.current.count(Status::Hit);
            s.current.replayed_shapes += u32::try_from(entry.shapes.len()).unwrap_or(u32::MAX);
            s.current.mesh_replays += u32::from(used_meshes);
        }
        report(response.rect, false);
        return MemoResponse {
            inner: None,
            response,
            status,
            reason,
        };
    }

    // ---- Uncached: run plainly, but keep the parent from caching this pass either.
    if status == Status::Uncached {
        let inner = ui.scope_builder(builder, |child| {
            let (r, t) = signal::tracked(Some(&ctx), || add_contents(child));
            signal::forward(&t.deps, &t.effects, true);
            r
        });
        lock(&store).current.count(status);
        report(inner.response.rect, false);
        return MemoResponse {
            inner: Some(inner.inner),
            response: inner.response,
            status,
            reason,
        };
    }

    // ---- Miss or bypass: run and record
    if status == Status::Bypass
        && mode == Mode::Interactive
        && prev
            .as_ref()
            .is_some_and(|e| e.registered.load(Ordering::Relaxed) + 1 < pass)
    {
        // The pointer jumped onto a region whose widgets egui's hit test could not
        // see this pass (no stubs last pass). One more pass shows the hover state.
        ctx.request_repaint();
    }
    let requests_before = repaint_requests();
    let mut recorded = None;
    let inner = ui.scope_builder(builder, |child| {
        let layer = child.layer_id();
        let clip = child.clip_rect();
        let shape_start = ctx.graphics(|g| g.get(layer).map_or(0, |l| l.next_idx().0));
        let (widget_start, other_before) = widgets_on_layer(&ctx, layer);

        let (r, tracked) = signal::tracked(Some(&ctx), || add_contents(child));

        let shapes: Vec<(ClippedShape, bool)> = ctx.graphics(|g| {
            g.get(layer).map_or_else(Vec::new, |l| {
                l.all_entries()
                    .skip(shape_start)
                    .map(|cs| (cs.clone(), cs.clip_rect == clip))
                    .collect()
            })
        });
        let (_, other_after) = widgets_on_layer(&ctx, layer);
        let (widgets, all_ids): (Vec<WidgetStub>, Vec<Id>) = ctx.viewport(|v| {
            let rects = v
                .this_pass
                .widgets
                .layers()
                .find(|(l, _)| **l == layer)
                .map_or(&[][..], |(_, w)| w.get(widget_start..).unwrap_or(&[]));
            let stubs = rects
                .iter()
                .filter(|w| w.enabled && (w.sense.senses_click() || w.sense.senses_drag()))
                .map(|w| WidgetStub {
                    id: w.id,
                    rect: w.interact_rect,
                    sense: w.sense,
                })
                .collect();
            (stubs, rects.iter().map(|w| w.id).collect())
        });
        recorded = Some((
            shapes,
            widgets,
            all_ids,
            tracked,
            other_after > other_before,
        ));
        r
    });
    let (shapes, widgets, all_ids, tracked, foreign) =
        recorded.expect("scope always runs its closure");
    let rect = inner.response.rect;
    let painted = ui.clip_rect().intersect(rect);

    let focus_after = ctx.memory(egui::Memory::focused);
    let live = if repaint_requests() != requests_before {
        Some(Live::Animating)
    } else if ctx.any_popup_open() {
        Some(Live::Popup)
    } else if foreign {
        Some(Live::Window)
    } else if mode == Mode::Interactive && ui.rect_contains_pointer(rect) {
        Some(Live::Hovered)
    } else if mode == Mode::Interactive && focus_after.is_some_and(|f| all_ids.contains(&f)) {
        Some(Live::Focused)
    } else if mode == Mode::Interactive && ctx.dragged_id().is_some_and(|d| all_ids.contains(&d)) {
        Some(Live::Dragged)
    } else if tracked.live {
        Some(Live::Nested)
    } else {
        None
    };

    signal::forward(&tracked.deps, &tracked.effects, live.is_some());

    // Verification: the recording was valid, so a fresh run must paint the same.
    let violation = reason == Reason::Verify
        && prev.as_ref().is_some_and(|old| {
            let expected = build_shapes(old, Vec2::ZERO, ui.clip_rect());
            old.rect.size() != rect.size()
                || expected.len() != shapes.len()
                || expected.iter().zip(&shapes).any(|(a, (b, _))| a != b)
        });

    let meshable_shapes = shapes.iter().all(|(cs, _)| {
        cs.transform_after_tessellation == TSTransform::IDENTITY && meshable(&cs.shape)
    });
    let entry = Entry {
        props,
        eq,
        env,
        font_gen,
        deps: tracked.deps,
        effects: tracked.effects,
        shapes,
        meshable: meshable_shapes,
        mesh: Mutex::default(),
        widgets,
        anchor: avail.min,
        rect,
        painted,
        focus: focus_after,
        live,
        last_used: AtomicU64::new(pass),
        registered: AtomicU64::new(pass),
    };
    {
        let mut s = lock(&store);
        s.entries.insert(id, Arc::new(entry));
        s.current.count(status);
        if reason == Reason::Verify {
            s.current.verified += 1;
        }
    }
    report(rect, violation);
    MemoResponse {
        inner: Some(inner.inner),
        response: inner.response,
        status,
        reason,
    }
}

/// The recorded shapes as they should be painted now.
fn build_shapes(entry: &Entry, delta: Vec2, clip: Rect) -> Vec<ClippedShape> {
    let moved = delta != Vec2::ZERO;
    let translate = TSTransform::from_translation(delta);
    entry
        .shapes
        .iter()
        .map(|(cs, outer)| {
            let mut cs = cs.clone();
            if moved {
                cs.transform(translate);
            }
            cs.clip_rect = if *outer {
                clip
            } else {
                cs.clip_rect.intersect(clip)
            };
            cs
        })
        .collect()
}

/// Paint the recording into `child`. Returns true if cached meshes were used.
fn replay(child: &mut Ui, entry: &Entry, delta: Vec2, stubs: bool) -> bool {
    let ctx = child.ctx().clone();
    let clip = child.clip_rect();
    let layer = child.layer_id();

    let mut used_meshes = false;
    let mut shapes = None;
    if entry.meshable {
        let key = MeshKey {
            delta,
            clip,
            atlas: ctx.fonts(|f| f.font_image_resolution()),
        };
        let mut cache = entry.mesh.lock().unwrap_or_else(PoisonError::into_inner);
        if cache.key == Some(key) {
            used_meshes = true;
            ctx.graphics_mut(|g| {
                let list = g.entry(layer);
                for (clip_rect, mesh) in &cache.prims {
                    list.add(*clip_rect, Shape::Mesh(mesh.clone()));
                }
            });
        } else {
            let built = build_shapes(entry, delta, clip);
            if cache.seen == Some(key) {
                // Second replay at this spot: tessellate once, reuse from now on.
                let prims = ctx.tessellate(built.clone(), ctx.pixels_per_point());
                if prims
                    .iter()
                    .all(|p| matches!(p.primitive, Primitive::Mesh(_)))
                {
                    cache.prims = prims
                        .into_iter()
                        .filter_map(|p| match p.primitive {
                            Primitive::Mesh(m) => Some((p.clip_rect, Arc::new(m))),
                            _ => None,
                        })
                        .collect();
                    cache.key = Some(key);
                }
            }
            cache.seen = Some(key);
            shapes = Some(built);
        }
    } else {
        shapes = Some(build_shapes(entry, delta, clip));
    }

    if let Some(shapes) = shapes {
        ctx.graphics_mut(|g| {
            let list = g.entry(layer);
            for cs in shapes {
                let after = cs.transform_after_tessellation;
                let idx = list.add(cs.clip_rect, cs.shape);
                if after != TSTransform::IDENTITY {
                    list.mutate_shape(idx, |s| s.transform_after_tessellation = after);
                }
            }
        });
    }

    if stubs {
        for w in &entry.widgets {
            child.interact(w.rect.translate(delta), w.id, w.sense);
        }
    }
    used_meshes
}

fn touch_effects(store: &SharedStore, effects: &[Id], pass: u64) {
    if effects.is_empty() {
        return;
    }
    let mut s = lock(store);
    for id in effects {
        if let Some(slot) = s.effects.get_mut(id) {
            slot.last_seen = pass;
        }
    }
}

/// Run (or skip) an effect keyed by `id`. Used by the hooks.
pub(crate) fn effect(
    ctx: &Context,
    id: Id,
    key: u64,
    run: impl FnOnce() -> Option<Box<dyn FnOnce() + Send>>,
) {
    begin_pass(ctx);
    signal::note_effect(id);
    let (pass, old_cleanup, changed) = with_store(ctx, |s| {
        let pass = s.pass.unwrap_or(0);
        match s.effects.get_mut(&id) {
            Some(slot) if slot.key == key => {
                slot.last_seen = pass;
                (pass, None, false)
            }
            Some(slot) => (pass, slot.cleanup.take(), true),
            None => (pass, None, true),
        }
    });
    if !changed {
        return;
    }
    if let Some(cleanup) = old_cleanup {
        cleanup();
    }
    let cleanup = signal::untracked(run);
    with_store(ctx, |s| {
        s.effects.insert(
            id,
            EffectSlot {
                key,
                cleanup,
                last_seen: pass,
            },
        );
    });
}
