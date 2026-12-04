//! Frame cost with and without memo regions.
//!
//! `cargo run --release --example bench`
//!
//! Each frame moves the mouse over a side panel (the usual reason an idle egui
//! app repaints) and times the UI pass plus tessellation.

use std::time::{Duration, Instant};

use egui::{Context, Event, Pos2, RawInput, Rect, Ui, pos2, vec2};
use egui_reactive::{ReactiveUiExt, stats};

const FRAMES: usize = 600;
const CARDS: usize = 48;

#[derive(Clone, Copy, PartialEq)]
enum Variant {
    PlainStatic,
    Plain,
    Static,
    Interactive,
    AlwaysMiss,
}

fn card(ui: &mut Ui, n: usize, interactive: bool) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.heading(format!("Station {n:02}"));
        egui::Grid::new(("grid", n)).striped(true).show(ui, |ui| {
            for (k, v) in [
                ("Temperature", "18.4 °C"),
                ("Humidity", "61 %"),
                ("Pressure", "1013.2 hPa"),
                ("Wind", "4.2 m/s NE"),
                ("Rain (24 h)", "0.8 mm"),
                ("Battery", "3.91 V"),
            ] {
                ui.label(k);
                ui.monospace(v);
                ui.end_row();
            }
        });
        ui.label(
            "Last calibration passed. Sensor drift within tolerance; next service in 41 days.",
        );
        if interactive {
            ui.horizontal(|ui| {
                let _ = ui.button("Details");
                let _ = ui.button("Silence");
                let mut on = n.is_multiple_of(2);
                ui.checkbox(&mut on, "Alerts");
            });
        }
    });
}

fn frame(ui: &mut Ui, variant: Variant, frame_nr: usize) {
    egui::Panel::left("side").exact_size(180.0).show(ui, |ui| {
        for i in 0..6 {
            let _ = ui.button(format!("Filter {i}"));
        }
    });
    egui::CentralPanel::default().show(ui, |ui| {
        ui.columns(4, |cols| {
            for (c, col) in cols.iter_mut().enumerate() {
                for n in (c..CARDS).step_by(4) {
                    match variant {
                        Variant::PlainStatic => card(col, n, false),
                        Variant::Plain => card(col, n, true),
                        Variant::Static => {
                            col.memo_static(n, (), |ui| card(ui, n, false));
                        }
                        Variant::Interactive => {
                            col.memo(n, (), |ui| card(ui, n, true));
                        }
                        Variant::AlwaysMiss => {
                            col.memo(n, frame_nr, |ui| card(ui, n, true));
                        }
                    }
                }
            }
        });
    });
}

fn run(variant: Variant) -> (Duration, Duration, egui_reactive::Stats) {
    let ctx = Context::default();
    let mut times = Vec::with_capacity(FRAMES);
    for f in 0..FRAMES + 20 {
        let pointer = pos2(20.0 + (f % 140) as f32, 40.0 + (f % 300) as f32);
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1600.0, 2400.0))),
            events: vec![Event::PointerMoved(pointer)],
            ..Default::default()
        };
        let t = Instant::now();
        let mut out = ctx.run_ui(input, |ui| frame(ui, variant, f));
        let prims = ctx.tessellate(std::mem::take(&mut out.shapes), out.pixels_per_point);
        let dt = t.elapsed();
        std::hint::black_box(prims);
        out.textures_delta.clear();
        if f >= 20 {
            times.push(dt); // skip warm-up
        }
    }
    times.sort();
    let mean = times.iter().sum::<Duration>() / times.len() as u32;
    let p95 = times[times.len() * 95 / 100];
    (mean, p95, stats(&ctx))
}

/// Median of five runs; the machine you run this on is probably doing other things too.
fn median_run(variant: Variant) -> (Duration, Duration, egui_reactive::Stats) {
    let mut runs: Vec<_> = (0..5).map(|_| run(variant)).collect();
    runs.sort_by_key(|r| r.0);
    runs[2]
}

fn main() {
    println!("{CARDS} cards, {FRAMES} mouse-move frames, 1600x2400 pt, release build\n");
    println!(
        "{:<40} {:>10} {:>10} {:>8}",
        "variant", "mean", "p95", "speedup"
    );
    let row = |name: &str, v: Variant, base: Option<Duration>| {
        let (mean, p95, s) = median_run(v);
        println!(
            "{:<40} {:>10.3?} {:>10.3?} {:>7.2}x   hits {} misses {}",
            name,
            mean,
            p95,
            base.map_or(1.0, |b| b.as_secs_f64() / mean.as_secs_f64()),
            s.hits,
            s.misses,
        );
        mean
    };
    println!("display-only cards");
    let base = row("  plain egui", Variant::PlainStatic, None);
    row("  memo_static", Variant::Static, Some(base));
    println!("interactive cards (2 buttons + checkbox each)");
    let base = row("  plain egui", Variant::Plain, None);
    row("  memo", Variant::Interactive, Some(base));
    row(
        "  memo, props change every frame",
        Variant::AlwaysMiss,
        Some(base),
    );
}
