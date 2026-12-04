//! Generates `docs/images/stations.png` for the README.
//!
//! `cargo test --test readme_image -- --ignored`
//!
//! Needs a wgpu adapter; in CI or a container, install `mesa-vulkan-drivers` (lavapipe).

#![allow(dead_code)]

#[path = "../examples/stations.rs"]
mod stations;

#[test]
#[ignore = "writes docs/images; needs a GPU or lavapipe"]
fn readme_image() {
    let mut harness = egui_kittest::Harness::builder()
        .with_size(egui::vec2(960.0, 420.0))
        .with_pixels_per_point(1.0)
        .with_theme(egui::Theme::Dark)
        .build_eframe(|cc| stations::App::build(cc, false));
    harness.run_ok();
    let image = harness.render().expect("render");
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/docs/images/stations.png");
    image.save(path).expect("write image");
}

/// `docs/images/overlay.png`: the debug overlay after one station changed,
/// with the pointer over another card. Drives a plain `Context` because the
/// kittest harness keeps AccessKit on, which turns caching off.
#[test]
#[ignore = "writes docs/images; needs a GPU or lavapipe"]
fn readme_overlay_image() {
    use egui_kittest::TestRenderer as _;
    use egui_reactive::{ReactiveUiExt, Signal};
    use stations::{NAMES, Reading, StationCard};

    let ctx = egui::Context::default();
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|s| s.animation_time = 0.0);
    egui_reactive::debug::configure(&ctx, |o| o.overlay = true);
    let stations: Vec<Signal<Reading>> = (0..8u16)
        .map(|i| {
            let wind = (i * 37) % 260;
            Signal::new(Reading {
                temp_dc: i32::from(i) * 23 - 60,
                humidity: 50 + (i as u8 * 7) % 45,
                wind_dms: wind,
                alarm: wind > 200,
            })
            .named(NAMES[usize::from(i)])
        })
        .collect();
    let mut renderer = egui_kittest::wgpu::WgpuTestRenderer::new();
    let mut run = |events: Vec<egui::Event>| {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(940.0, 330.0),
            )),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                for row in stations.chunks(4).enumerate() {
                    ui.horizontal_top(|ui| {
                        for (j, reading) in row.1.iter().enumerate() {
                            let name = NAMES[row.0 * 4 + j];
                            ui.component(
                                name,
                                StationCard {
                                    name,
                                    reading: reading.clone(),
                                },
                            );
                        }
                    });
                }
            });
        });
        renderer.handle_delta(&mut out.textures_delta);
        out
    };
    for _ in 0..4 {
        run(vec![egui::Event::PointerMoved(egui::pos2(930.0, 320.0))]);
    }
    stations[1].update(|r| r.temp_dc += 7);
    let out = run(vec![egui::Event::PointerMoved(egui::pos2(560.0, 230.0))]);
    let image = renderer.render(&ctx, &out).expect("render");
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/docs/images/overlay.png");
    image.save(path).expect("write image");
}
