//! Cache behavior, driven by a raw `Context` (no AccessKit, so caching is on).

use std::{cell::Cell, rc::Rc};

use egui::{
    Context, Event, FullOutput, Modifiers, PointerButton, Pos2, RawInput, Rect, Ui, Vec2, pos2,
    vec2,
};
use egui_reactive::{Component, Computed, Memo, ReactiveUiExt, Signal, Status, stats};

struct Sim {
    ctx: Context,
    size: Vec2,
    events: Vec<Event>,
}

impl Sim {
    fn new() -> Self {
        Self {
            ctx: Context::default(),
            size: vec2(600.0, 400.0),
            events: Vec::new(),
        }
    }

    fn frame(&mut self, mut f: impl FnMut(&mut Ui)) -> FullOutput {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            events: std::mem::take(&mut self.events),
            ..Default::default()
        };
        let mut out = self.ctx.run_ui(input, |ui| f(ui));
        out.textures_delta.clear(); // no GPU here
        out
    }

    fn move_to(&mut self, pos: Pos2) {
        self.events.push(Event::PointerMoved(pos));
    }

    fn click_at(&mut self, pos: Pos2) {
        self.events.push(Event::PointerMoved(pos));
        for pressed in [true, false] {
            self.events.push(Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            });
        }
    }
}

fn counter() -> (Rc<Cell<u32>>, impl Fn() + Clone) {
    let c = Rc::new(Cell::new(0));
    let c2 = c.clone();
    (c, move || c2.set(c2.get() + 1))
}

#[test]
fn replays_without_running() {
    let mut sim = Sim::new();
    let (runs, bump) = counter();
    let mut statuses = vec![];
    for _ in 0..5 {
        sim.frame(|ui| {
            let r = ui.memo("a", 1, |ui| {
                bump();
                ui.label("hello");
            });
            statuses.push(r.status);
        });
    }
    assert_eq!(runs.get(), 1, "{statuses:?}");
    assert_eq!(statuses[0], Status::Miss);
    assert!(statuses[1..].iter().all(|s| *s == Status::Hit));
}

#[test]
fn props_change_reruns() {
    let mut sim = Sim::new();
    let (runs, bump) = counter();
    for props in [1, 1, 2, 2, 3] {
        sim.frame(|ui| {
            ui.memo("a", props, |ui| {
                bump();
                ui.label(format!("{props}"));
            });
        });
    }
    assert_eq!(runs.get(), 3);
}

#[test]
fn signal_change_reruns_only_readers() {
    let mut sim = Sim::new();
    let a = Signal::new(0);
    let b = Signal::new(0);
    let (runs_a, bump_a) = counter();
    let (runs_b, bump_b) = counter();
    let show = |sim: &mut Sim| {
        sim.frame(|ui| {
            ui.memo("a", (), |ui| {
                bump_a();
                ui.label(a.get().to_string());
            });
            ui.memo("b", (), |ui| {
                bump_b();
                ui.label(b.get().to_string());
            });
        });
    };
    show(&mut sim);
    show(&mut sim);
    a.set(1);
    show(&mut sim);
    show(&mut sim);
    a.set(1); // equal: no change
    show(&mut sim);
    assert_eq!((runs_a.get(), runs_b.get()), (2, 1));
}

#[test]
fn computed_with_same_result_does_not_rerun() {
    let mut sim = Sim::new();
    let n = Signal::new(4);
    let parity = {
        let n = n.clone();
        Computed::new(move || n.get() % 2)
    };
    let (runs, bump) = counter();
    for value in [4, 6, 8, 9, 11] {
        n.set(value);
        sim.frame(|ui| {
            ui.memo("p", (), |ui| {
                bump();
                ui.label(parity.get().to_string());
            });
        });
    }
    // 4 (first), then 9 flips parity; 6, 8, 11 keep it.
    assert_eq!(runs.get(), 2);
}

#[test]
fn width_change_reruns() {
    let mut sim = Sim::new();
    let (runs, bump) = counter();
    for w in [600.0, 600.0, 500.0, 500.0] {
        sim.size.x = w;
        sim.frame(|ui| {
            ui.memo("a", (), |ui| {
                bump();
                ui.label("wrapping text ".repeat(20));
            });
        });
    }
    assert_eq!(runs.get(), 2);
}

#[test]
fn style_change_reruns() {
    let mut sim = Sim::new();
    let (runs, bump) = counter();
    for dark in [true, true, false, false] {
        sim.ctx.set_visuals(if dark {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        });
        sim.frame(|ui| {
            ui.memo("a", (), |ui| {
                bump();
                ui.label("x");
            });
        });
    }
    assert_eq!(runs.get(), 2);
}

/// Layout after a replayed region must be identical to after a run.
#[test]
fn replay_is_layout_identical() {
    let mut sim = Sim::new();
    let mut rects = vec![];
    for _ in 0..3 {
        sim.frame(|ui| {
            ui.label("before");
            let r = ui.memo("a", (), |ui| {
                ui.heading("Title");
                ui.horizontal(|ui| {
                    ui.label("left");
                    ui.label("right");
                });
            });
            let after = ui.label("after").rect;
            rects.push((r.status, r.response.rect, after));
        });
    }
    assert_eq!(rects[0].0, Status::Miss);
    assert_eq!(rects[2].0, Status::Hit);
    assert_eq!(rects[0].1, rects[2].1);
    assert_eq!(rects[0].2, rects[2].2);
}

/// What reaches the GPU must be identical too.
#[test]
fn replay_is_pixel_identical() {
    let mut sim = Sim::new();
    let mut meshes = vec![];
    for _ in 0..3 {
        let out = sim.frame(|ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.memo_static("a", (), |ui| {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        for i in 0..20 {
                            ui.label(format!("row {i}"));
                        }
                    });
                });
            });
        });
        let prims = sim.ctx.tessellate(out.shapes, out.pixels_per_point);
        meshes.push(format!("{prims:?}"));
    }
    assert_eq!(stats(&sim.ctx).hits, 1);
    assert_eq!(meshes[1], meshes[2]);
}

/// A region that moves (content above it grew) replays at the new position.
#[test]
fn replay_follows_position() {
    let mut sim = Sim::new();
    let mut out = vec![];
    for extra in [false, false, true, true] {
        sim.frame(|ui| {
            if extra {
                ui.label("inserted");
            }
            let r = ui.memo("a", (), |ui| ui.label("content").rect);
            out.push((r.status, r.response.rect, r.inner));
        });
    }
    let (_, rect_moved, _) = out[3];
    assert_eq!(out[3].0, Status::Hit);
    assert!(rect_moved.min.y > out[0].1.min.y);
    assert_eq!(rect_moved.size(), out[0].1.size());
}

#[test]
fn pointer_over_reruns_and_leaving_cleans_up() {
    let mut sim = Sim::new();
    let mut statuses = vec![];
    let region = Cell::new(Rect::NOTHING);
    let show = |sim: &mut Sim, statuses: &mut Vec<Status>| {
        sim.frame(|ui| {
            let r = ui.memo("a", (), |ui| {
                let _ = ui.button("a button");
            });
            region.set(r.response.rect);
            statuses.push(r.status);
        });
    };
    show(&mut sim, &mut statuses);
    show(&mut sim, &mut statuses);
    show(&mut sim, &mut statuses);
    sim.move_to(region.get().center());
    show(&mut sim, &mut statuses);
    sim.move_to(pos2(590.0, 390.0));
    show(&mut sim, &mut statuses); // recording was made while hovered: re-run
    show(&mut sim, &mut statuses);
    assert_eq!(
        statuses,
        [
            Status::Miss,
            Status::Bypass, // a new button requests one repaint to settle
            Status::Hit,
            Status::Bypass,
            Status::Bypass,
            Status::Hit
        ]
    );
}

/// A press that lands on a button inside a region that was replayed last frame
/// (pointer teleported, as with touch) must still click it.
#[test]
fn click_into_replayed_region() {
    let mut sim = Sim::new();
    let clicks = Signal::new(0);
    let button = Cell::new(Rect::NOTHING);
    let show = |sim: &mut Sim| {
        sim.frame(|ui| {
            ui.memo("a", (), |ui| {
                let r = ui.button("press");
                button.set(r.rect);
                if r.clicked() {
                    clicks.update(|c| *c += 1);
                }
            });
        });
    };
    show(&mut sim);
    show(&mut sim);
    show(&mut sim);
    assert_eq!(stats(&sim.ctx).hits, 1);
    sim.click_at(button.get().center());
    show(&mut sim);
    show(&mut sim);
    assert_eq!(clicks.get_untracked(), 1);
}

#[test]
fn nested_inner_signal_invalidates_outer() {
    let mut sim = Sim::new();
    let s = Signal::new(0);
    let (outer_runs, bump_outer) = counter();
    let (inner_runs, bump_inner) = counter();
    let show = |sim: &mut Sim| {
        sim.frame(|ui| {
            ui.memo_static("outer", (), |ui| {
                bump_outer();
                ui.label("static part");
                ui.memo_static("inner", (), |ui| {
                    bump_inner();
                    ui.label(s.get().to_string());
                });
            });
        });
    };
    show(&mut sim);
    show(&mut sim);
    s.set(5);
    show(&mut sim);
    show(&mut sim);
    assert_eq!((outer_runs.get(), inner_runs.get()), (2, 2));
}

#[test]
fn animation_is_never_frozen() {
    let mut sim = Sim::new();
    let mut statuses = vec![];
    for i in 0..4 {
        sim.frame(|ui| {
            let r = ui.memo_static("a", i > 0, |ui| {
                // Starts animating on the second frame.
                let t = ui.ctx().animate_bool(egui::Id::unique("anim-test"), i > 0);
                ui.label(format!("{t:.2}"));
            });
            statuses.push(r.status);
        });
    }
    assert_eq!(statuses[..2], [Status::Miss, Status::Miss]);
    assert!(
        statuses[2..].iter().all(|s| *s == Status::Bypass),
        "{statuses:?}"
    );
}

#[derive(Hash)]
struct Badge {
    text: &'static str,
    count: Signal<u32>,
}

impl Component for Badge {
    fn ui(self, ui: &mut Ui) {
        ui.label(format!("{}: {}", self.text, self.count.get()));
    }

    fn mode(&self) -> egui_reactive::Mode {
        egui_reactive::Mode::Static
    }
}

#[test]
fn component_props_and_signals() {
    let mut sim = Sim::new();
    let count = Signal::new(0);
    let mut statuses = vec![];
    for (text, bump) in [("a", false), ("a", false), ("a", true), ("b", false)] {
        if bump {
            count.update(|c| *c += 1);
        }
        sim.frame(|ui| {
            statuses.push(
                ui.component(
                    "badge",
                    Badge {
                        text,
                        count: count.clone(),
                    },
                )
                .status,
            );
        });
    }
    assert_eq!(
        statuses,
        [Status::Miss, Status::Hit, Status::Miss, Status::Miss]
    );
}

#[test]
fn signal_set_wakes_only_on_change() {
    let ctx = Context::default();
    let wakes = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let w = wakes.clone();
    let main = std::thread::current().id();
    ctx.set_repaint_observer(move |_| {
        if std::thread::current().id() != main {
            w.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    });
    ctx.run_ui(RawInput::default(), |_| {})
        .textures_delta
        .clear();
    let s = Signal::new_in(&ctx, 1);
    let t = {
        let s = s.clone();
        std::thread::spawn(move || {
            for _ in 0..100 {
                s.set(1);
            }
            s.set(2);
        })
    };
    t.join().unwrap();
    assert_eq!(wakes.load(std::sync::atomic::Ordering::Relaxed), 1);
    assert_eq!(s.get_untracked(), 2);
}

#[test]
fn keyed_props_with_memo_builder() {
    let mut sim = Sim::new();
    let (runs, bump) = counter();
    for v in [1u64, 1, 1] {
        sim.frame(|ui| {
            Memo::new("x").props(v).props("extra").show(ui, |ui| {
                bump();
                ui.label("x");
            });
        });
    }
    assert_eq!(runs.get(), 1);
}
