//! Debug overlay, verification, windows, PartialEq props, select, batch,
//! effects, resources, keyed lists, and the mesh cache.

use std::{
    cell::Cell,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

use egui::{Context, Event, FullOutput, Pos2, RawInput, Rect, Ui, pos2, vec2};
use egui_reactive::{
    Component, Loadable, MemoList, ReactiveUiExt, Reason, Signal, Status, batch, debug, stats,
    use_effect_with_cleanup, use_resource,
};

struct Sim {
    ctx: Context,
    events: Vec<Event>,
}

impl Sim {
    fn new() -> Self {
        Self {
            ctx: Context::default(),
            events: Vec::new(),
        }
    }

    fn frame(&mut self, mut f: impl FnMut(&mut Ui)) -> FullOutput {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(600.0, 400.0))),
            events: std::mem::take(&mut self.events),
            ..Default::default()
        };
        let mut out = self.ctx.run_ui(input, |ui| f(ui));
        out.textures_delta.clear();
        out
    }

    fn tessellated(&mut self, f: impl FnMut(&mut Ui)) -> String {
        let out = self.frame(f);
        format!(
            "{:?}",
            self.ctx.tessellate(out.shapes, out.pixels_per_point)
        )
    }
}

fn counter() -> (Rc<Cell<u32>>, impl Fn() + Clone) {
    let c = Rc::new(Cell::new(0));
    let c2 = c.clone();
    (c, move || c2.set(c2.get() + 1))
}

fn cards(ui: &mut Ui) {
    for n in 0..3 {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.heading(format!("Card {n}"));
            ui.label("Some text that will be tessellated into glyph quads.");
        });
    }
}

// ---------------------------------------------------------------- mesh cache

#[test]
fn mesh_cache_is_used_and_pixel_identical() {
    let mut sim = Sim::new();
    let frames: Vec<String> = (0..5)
        .map(|_| sim.tessellated(|ui| drop(ui.memo_static("cards", (), cards))))
        .collect();
    assert_eq!(
        stats(&sim.ctx).mesh_replays,
        1,
        "frame 5 should replay meshes"
    );
    // Frame 2 replays shapes, frames 3+ replay meshes built on frame 3.
    assert!(frames[1..].iter().all(|f| f == &frames[1]));
}

#[test]
fn mesh_cache_rebuilds_when_region_moves() {
    let mut sim = Sim::new();
    let mut plain = Sim::new();
    for step in 0..8 {
        let pad = if step < 4 { 0.0 } else { 17.0 };
        let a = sim.tessellated(|ui| {
            ui.add_space(pad);
            ui.memo_static("cards", (), cards);
        });
        let b = plain.tessellated(|ui| {
            // Same canary glyphs as the memo store, so the atlases match.
            ui.ctx().fonts_mut(|f| {
                f.layout_no_wrap(
                    "egui_reactive canary".into(),
                    egui::FontId::monospace(9.0),
                    egui::Color32::WHITE,
                )
            });
            ui.add_space(pad);
            ui.scope_builder(egui::UiBuilder::new().id_salt("cards"), cards);
        });
        assert!(a == b, "step {step}: output differs from plain egui");
    }
    assert_eq!(stats(&sim.ctx).mesh_replays, 1);
}

// ---------------------------------------------------------------- debug

#[test]
fn reports_name_the_signal_that_changed() {
    let mut sim = Sim::new();
    debug::configure(&sim.ctx, |o| o.overlay = true);
    let rows = Signal::new(1).named("rows");
    let mut reasons = vec![];
    for step in 0..4 {
        if step == 2 {
            rows.set(2);
        }
        sim.frame(|ui| {
            ui.memo_static("table", (), |ui| ui.label(rows.get().to_string()));
        });
        let r = debug::regions(&sim.ctx);
        reasons.push(r[0].reason.clone());
    }
    assert_eq!(
        reasons,
        [
            Reason::FirstShow,
            Reason::Replayed,
            Reason::Signal("rows".into()),
            Reason::Replayed
        ]
    );
}

#[test]
fn verification_catches_missing_props() {
    let mut sim = Sim::new();
    debug::configure(&sim.ctx, |o| o.verify_every = 2);
    let hidden = Cell::new(0); // read inside, but not in props: a contract violation
    let honest = Cell::new(0); // same value, passed as props: fine
    for step in 0..12 {
        hidden.set(step / 3);
        honest.set(step / 3);
        sim.frame(|ui| {
            ui.memo_static("bad", (), |ui| ui.label(hidden.get().to_string()));
            ui.memo_static("good", honest.get(), |ui| {
                ui.label(honest.get().to_string())
            });
        });
    }
    let violations = debug::take_violations(&sim.ctx);
    assert!(!violations.is_empty());
    assert!(violations.iter().all(|v| v.name == "bad"), "{violations:?}");
}

// ---------------------------------------------------------------- windows, props_eq, select

#[test]
fn window_opened_inside_region_keeps_working() {
    let mut sim = Sim::new();
    let mut statuses = vec![];
    let mut window_rects = vec![];
    for _ in 0..5 {
        sim.frame(|ui| {
            let r = ui.memo("host", (), |ui| {
                ui.label("host");
                egui::Window::new("Inspector").show(ui.ctx(), |ui| ui.label("inside"))
            });
            if let Some(Some(w)) = r.inner {
                window_rects.push(w.response.rect);
            }
            statuses.push(r.status);
        });
    }
    assert!(
        statuses[1..].iter().all(|s| *s == Status::Bypass),
        "{statuses:?}"
    );
    assert_eq!(window_rects.len(), 5, "the window is shown every frame");
}

#[derive(Clone, PartialEq)]
struct Gauge {
    value: f32,
}

impl Component for Gauge {
    fn ui(self, ui: &mut Ui) {
        ui.add(egui::ProgressBar::new(self.value));
    }

    fn mode(&self) -> egui_reactive::Mode {
        egui_reactive::Mode::Static
    }
}

#[test]
fn props_eq_works_with_floats() {
    let mut sim = Sim::new();
    let mut statuses = vec![];
    for v in [0.25, 0.25, 0.5, 0.5] {
        sim.frame(|ui| statuses.push(ui.component_eq("gauge", Gauge { value: v }).status));
    }
    assert_eq!(
        statuses,
        [Status::Miss, Status::Hit, Status::Miss, Status::Hit]
    );
}

#[derive(Clone, PartialEq)]
struct State {
    selected: u32,
    draft: String,
}

#[test]
fn select_subscribes_to_one_field() {
    let mut sim = Sim::new();
    let state = Signal::new(State {
        selected: 1,
        draft: String::new(),
    });
    let selected = state.select(|s| s.selected);
    let (runs, bump) = counter();
    for step in 0..6 {
        match step {
            2 | 3 => state.update(|s| s.draft.push('x')), // unrelated field
            4 => state.update(|s| s.selected = 2),
            _ => {}
        }
        sim.frame(|ui| {
            ui.memo_static("detail", (), |ui| {
                bump();
                ui.label(format!("selected {}", selected.get()));
            });
        });
    }
    assert_eq!(runs.get(), 2);
}

// ---------------------------------------------------------------- batch

#[test]
fn batch_is_never_seen_half_applied() {
    let mut sim = Sim::new();
    let a = Signal::new_in(&sim.ctx, 0u64);
    let b = Signal::new_in(&sim.ctx, 0u64);
    sim.frame(|_| {}); // installs the runtime plugin's per-pass hooks
    let (wa, wb) = (a.clone(), b.clone());
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop2 = stop.clone();
    let writer = std::thread::spawn(move || {
        let mut i = 0;
        while !stop2.load(Ordering::Relaxed) {
            i += 1;
            batch(|| {
                wa.set(i);
                std::thread::yield_now(); // widen the window a tear would need
                wb.set(i);
            });
        }
        i
    });
    let mut torn = 0;
    let mut distinct = std::collections::HashSet::new();
    for _ in 0..400 {
        sim.frame(|_| {
            let (x, y) = (a.get_untracked(), b.get_untracked());
            std::thread::yield_now();
            let y2 = b.get_untracked();
            if x != y || y != y2 {
                torn += 1;
            }
            distinct.insert(x);
        });
    }
    stop.store(true, Ordering::Relaxed);
    let writes = writer.join().unwrap();
    assert!(
        writes > 10 && distinct.len() > 10,
        "writer must interleave with frames"
    );
    assert_eq!(torn, 0);
}

// ---------------------------------------------------------------- effects

#[test]
fn effect_cleanup_on_change_and_unmount_but_not_on_replay() {
    let mut sim = Sim::new();
    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let show = |sim: &mut Sim, visible: bool, room: u32| {
        let log = log.clone();
        sim.frame(move |ui| {
            if visible {
                let log = log.clone();
                ui.memo("chat", room, |ui| {
                    use_effect_with_cleanup(ui, "sub", room, || {
                        log.lock().unwrap().push(format!("open {room}"));
                        let log = log.clone();
                        move || log.lock().unwrap().push(format!("close {room}"))
                    });
                    ui.label(format!("room {room}"));
                });
            }
        });
    };
    show(&mut sim, true, 1);
    for _ in 0..3 {
        show(&mut sim, true, 1); // replayed: stays mounted
    }
    assert_eq!(stats(&sim.ctx).hits, 1);
    show(&mut sim, true, 2);
    show(&mut sim, false, 2);
    show(&mut sim, false, 2);
    assert_eq!(
        *log.lock().unwrap(),
        ["open 1", "close 1", "open 2", "close 2"]
    );
}

#[test]
fn resource_loads_and_discards_stale_results() {
    let mut sim = Sim::new();
    let (tx, rx) = std::sync::mpsc::channel::<(u32, std::sync::mpsc::Sender<()>)>();
    let tx = Arc::new(Mutex::new(tx));
    let mut seen = vec![];
    let mut frame = |sim: &mut Sim, id: u32| {
        let tx = tx.clone();
        sim.frame(|ui| {
            let tx = tx.clone();
            let r = use_resource(ui, "user", id, move |_cancel| {
                // Each load waits until the test releases it.
                let (go_tx, go_rx) = std::sync::mpsc::channel();
                tx.lock().unwrap().send((id, go_tx)).unwrap();
                go_rx.recv().unwrap();
                Ok::<_, String>(format!("user {id}"))
            });
            seen.push((*r.get()).clone());
        });
    };
    frame(&mut sim, 1);
    let (first, release_first) = rx.recv().unwrap();
    frame(&mut sim, 2); // deps change: load 1 is cancelled
    let (second, release_second) = rx.recv().unwrap();
    release_second.send(()).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    release_first.send(()).unwrap(); // finishes last, must be discarded
    std::thread::sleep(Duration::from_millis(50));
    frame(&mut sim, 2);
    assert_eq!((first, second), (1, 2));
    assert_eq!(seen[0], Loadable::Loading);
    assert_eq!(seen.last().unwrap(), &Loadable::Ready("user 2".to_owned()));
}

// ---------------------------------------------------------------- keyed lists

#[test]
fn keyed_list_reorder_replays_rows() {
    let mut sim = Sim::new();
    let runs = Rc::new(AtomicU32::new(0));
    let mut items: Vec<(u32, &str)> = vec![(1, "alpha"), (2, "beta"), (3, "gamma"), (4, "delta")];
    for step in 0..6 {
        if step == 3 {
            items.reverse();
        }
        let runs = runs.clone();
        sim.frame(|ui| {
            MemoList::new("list").static_content().show(
                ui,
                &items,
                |(id, _)| *id,
                |ui, (_, name)| {
                    runs.fetch_add(1, Ordering::Relaxed);
                    ui.label(*name);
                },
            );
        });
    }
    // 4 first runs; the reverse moves rows but changes none of them.
    assert_eq!(runs.load(Ordering::Relaxed), 4);
}

#[test]
fn virtualized_list_runs_only_visible_rows() {
    let mut sim = Sim::new();
    let items: Vec<u32> = (0..10_000).collect();
    let runs = Rc::new(AtomicU32::new(0));
    for _ in 0..3 {
        let runs = runs.clone();
        sim.frame(|ui| {
            MemoList::new("big")
                .virtualized(18.0)
                .static_content()
                .show(
                    ui,
                    &items,
                    |i| *i,
                    |ui, i| {
                        runs.fetch_add(1, Ordering::Relaxed);
                        ui.label(format!("row {i}"));
                    },
                );
        });
    }
    let n = runs.load(Ordering::Relaxed);
    assert!(n > 10 && n < 40, "ran {n} rows");
    let _ = pos2(0.0, 0.0);
}
