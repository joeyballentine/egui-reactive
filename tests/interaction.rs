//! The hard cases: focus, typing, popups, keyboard navigation, scrolling, fonts, AccessKit.

use egui::{
    Context, Event, FullOutput, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, Ui, pos2, vec2,
};
use egui_reactive::{ReactiveUiExt, Signal, Status, stats};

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

    fn key(&mut self, key: Key) {
        for pressed in [true, false] {
            self.events.push(Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
            });
        }
    }
}

const AWAY: Pos2 = pos2(595.0, 395.0);

/// Click into a field, move the pointer away, type: every keystroke lands.
#[test]
fn typing_in_a_field_inside_a_region() {
    let mut sim = Sim::new();
    let text = Signal::new(String::new());
    let mut field = Rect::NOTHING;
    let show = |sim: &mut Sim, field: &mut Rect| {
        sim.frame(|ui| {
            ui.memo("form", (), |ui| {
                let mut s = text.get();
                let r = ui.text_edit_singleline(&mut s);
                *field = r.rect;
                text.set(s);
            });
        });
    };
    for _ in 0..3 {
        show(&mut sim, &mut field);
    }
    sim.click_at(field.center());
    show(&mut sim, &mut field);
    sim.events.push(Event::PointerMoved(AWAY));
    show(&mut sim, &mut field);
    for ch in ["a", "b", "c"] {
        sim.events.push(Event::Text(ch.into()));
        show(&mut sim, &mut field);
        show(&mut sim, &mut field); // an idle frame in between
    }
    assert_eq!(text.get_untracked(), "abc");
}

/// An open combo box keeps its popup while the pointer is over the popup.
#[test]
fn combo_box_popup_stays_open() {
    let mut sim = Sim::new();
    let choice = Signal::new(0usize);
    let mut combo = Rect::NOTHING;
    let mut statuses = vec![];
    let show = |sim: &mut Sim, combo: &mut Rect, statuses: &mut Vec<Status>| {
        sim.frame(|ui| {
            let r = ui.memo("picker", (), |ui| {
                let mut c = choice.get();
                *combo = egui::ComboBox::from_id_salt("combo")
                    .selected_text(format!("option {c}"))
                    .show_ui(ui, |ui| {
                        for i in 0..4 {
                            ui.selectable_value(&mut c, i, format!("option {i}"));
                        }
                    })
                    .response
                    .rect;
                choice.set(c);
            });
            statuses.push(r.status);
        });
    };
    for _ in 0..3 {
        show(&mut sim, &mut combo, &mut statuses);
    }
    sim.click_at(combo.center());
    show(&mut sim, &mut combo, &mut statuses);
    // Pointer off the region (and off the popup, which opens below it).
    sim.events
        .push(Event::PointerMoved(pos2(combo.max.x + 200.0, combo.min.y)));
    for _ in 0..3 {
        show(&mut sim, &mut combo, &mut statuses);
    }
    assert!(sim.ctx.any_popup_open(), "{statuses:?}");
    assert!(
        statuses[4..].iter().all(|s| *s != Status::Hit),
        "{statuses:?}"
    );
}

/// Tab moves focus into a button that lives in a replayed region.
#[test]
fn tab_reaches_widgets_in_replayed_region() {
    let mut sim = Sim::new();
    let mut ids = vec![];
    let show = |sim: &mut Sim, ids: &mut Vec<egui::Id>| {
        sim.frame(|ui| {
            ids.clear();
            ids.push(ui.button("outside").id);
            if let Some(id) = ui.memo("r", (), |ui| ui.button("inside").id).inner {
                ids.push(id);
            }
        });
    };
    for _ in 0..4 {
        show(&mut sim, &mut ids);
    }
    assert_eq!(stats(&sim.ctx).hits, 1);
    sim.key(Key::Tab);
    show(&mut sim, &mut ids);
    show(&mut sim, &mut ids);
    sim.key(Key::Tab);
    show(&mut sim, &mut ids);
    show(&mut sim, &mut ids);
    let focused = sim.ctx.memory(|m| m.focused());
    assert_eq!(focused, Some(ids[1]), "focus should be on the inner button");
}

/// Static regions inside a scrolled ScrollArea paint exactly what plain code does,
/// both the ones replayed at a new offset and the ones that re-ran because
/// scrolling exposed part of them.
#[test]
fn scrolled_replay_matches_plain_render() {
    fn section(ui: &mut Ui, n: usize) {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            for i in 0..8 {
                ui.label(format!("section {n}, line {i}: the quick brown fox"));
            }
        });
    }
    let mut memo_sim = Sim::new();
    let mut plain_sim = Sim::new();
    let mut hits = vec![];
    for step in 0..14 {
        for sim in [&mut memo_sim, &mut plain_sim] {
            if (3..6).contains(&step) {
                sim.events.push(Event::PointerMoved(pos2(100.0, 100.0)));
                sim.events.push(Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: vec2(0.0, -57.3),
                    modifiers: Modifiers::NONE,
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                });
            }
        }
        let a = memo_sim.frame(|ui| {
            egui::ScrollArea::vertical().animated(false).show(ui, |ui| {
                for n in 0..8 {
                    ui.memo_static(n, (), |ui| section(ui, n));
                }
            });
        });
        let b = plain_sim.frame(|ui| {
            egui::ScrollArea::vertical().animated(false).show(ui, |ui| {
                // The memo store lays out this canary each pass (to detect font
                // atlas resets); do the same so both atlases hold the same glyphs.
                ui.ctx().fonts_mut(|f| {
                    f.layout_no_wrap(
                        "egui_reactive canary".into(),
                        egui::FontId::monospace(9.0),
                        egui::Color32::WHITE,
                    )
                });
                for n in 0..8 {
                    ui.scope_builder(egui::UiBuilder::new().id_salt(n), |ui| section(ui, n));
                }
            });
        });
        hits.push(stats(&memo_sim.ctx).hits);
        let memo = format!(
            "{:?}",
            memo_sim.ctx.tessellate(a.shapes, a.pixels_per_point)
        );
        let plain = format!(
            "{:?}",
            plain_sim.ctx.tessellate(b.shapes, b.pixels_per_point)
        );
        assert!(
            memo == plain,
            "step {step}: replayed output differs from a plain render"
        );
    }
    assert!(hits[13] >= 4, "{hits:?}");
}

/// Reloading fonts invalidates recordings (their text points into the old atlas).
#[test]
fn font_reload_invalidates() {
    let mut sim = Sim::new();
    let mut statuses = vec![];
    for i in 0..5 {
        if i == 2 {
            let mut fonts = egui::FontDefinitions::default();
            for data in fonts.font_data.values_mut() {
                std::sync::Arc::make_mut(data).tweak.scale = 1.1;
            }
            sim.ctx.set_fonts(fonts);
        }
        sim.frame(|ui| {
            statuses.push(ui.memo_static("t", (), |ui| ui.label("text")).status);
        });
    }
    assert_eq!(statuses[1], Status::Hit);
    assert!(statuses[2..4].contains(&Status::Miss), "{statuses:?}");
    assert_eq!(statuses[4], Status::Hit);
}

/// With AccessKit on (as in kittest and with screen readers) nothing is cached,
/// so every widget is in the tree and clickable.
#[test]
fn accesskit_disables_caching() {
    use egui_kittest::{Harness, kittest::Queryable as _};
    let clicks = Signal::new(0);
    let mut harness = Harness::new_ui(|ui| {
        let r = ui.memo("r", (), |ui| {
            if ui.button("Add").clicked() {
                clicks.update(|c| *c += 1);
            }
            ui.label(format!("count {}", clicks.get()));
        });
        assert_eq!(r.status, Status::Uncached);
    });
    harness.run();
    harness.get_by_label("Add").click();
    harness.run();
    harness.get_by_label("count 1");
}

/// A mouse parked far away skips stub registration. If it then jumps straight
/// onto a button, the region re-runs and asks for one more frame, which shows
/// the hover state.
#[test]
fn fast_jump_onto_unstubbed_region_gets_hover_next_frame() {
    let mut sim = Sim::new();
    let mut button = Rect::NOTHING;
    let mut hovered = vec![];
    let mut repaint = vec![];
    let mut show = |sim: &mut Sim, button: &mut Rect| {
        let out = sim.frame(|ui| {
            ui.add_space(300.0);
            if let Some(r) = ui.memo("r", (), |ui| ui.button("target")).inner {
                *button = r.rect;
                hovered.push(r.hovered());
            } else {
                hovered.push(false);
            }
        });
        repaint.push(
            out.viewport_output[&egui::ViewportId::ROOT]
                .repaint_delay
                .is_zero(),
        );
    };
    sim.events.push(Event::PointerMoved(pos2(590.0, 5.0)));
    for _ in 0..4 {
        show(&mut sim, &mut button);
    }
    assert!(stats(&sim.ctx).hits == 1);
    sim.events.push(Event::PointerMoved(button.center()));
    show(&mut sim, &mut button); // jump: re-runs, hit test could not see the button yet
    show(&mut sim, &mut button); // the requested frame
    assert!(repaint[4], "the jump frame must request another frame");
    assert!(!hovered[4] && hovered[5], "{hovered:?}");
}
