//! A weather-station board fed by a background thread.
//!
//! `cargo run --release --example stations`
//!
//! * 60 updates a second arrive from the worker, but each station's signal
//!   coalesces wake-ups to at most 4 a second.
//! * Each card is a `Component`: it re-renders only when its own station
//!   changes, when you interact with it, or when the filter moves it.
//! * The top bar shows frames painted and how many cards re-ran last frame.
//!   "Show regions" outlines each card: green replayed, red or amber ran.

use std::{thread, time::Duration};

use egui_reactive::{Component, Computed, ReactiveUiExt, Signal, use_signal};

pub const NAMES: [&str; 24] = [
    "Aberdeen",
    "Bergen",
    "Brest",
    "Cork",
    "Dover",
    "Esbjerg",
    "Faro",
    "Gdansk",
    "Göteborg",
    "Hamburg",
    "Helsinki",
    "Kiel",
    "Lerwick",
    "Lisbon",
    "Malmö",
    "Nantes",
    "Oslo",
    "Plymouth",
    "Reykjavík",
    "Riga",
    "Rotterdam",
    "Stavanger",
    "Tallinn",
    "Tórshavn",
];

#[derive(Clone, Copy, PartialEq, Hash, Default)]
pub struct Reading {
    pub temp_dc: i32, // tenths of a degree, so the struct can derive Hash
    pub humidity: u8,
    pub wind_dms: u16, // decimetres per second
    pub alarm: bool,
}

#[derive(Hash)]
pub struct StationCard {
    pub name: &'static str,
    pub reading: Signal<Reading>,
}

impl Component for StationCard {
    fn ui(self, ui: &mut egui::Ui) {
        // Local state owned by this card, like React's useState.
        let silenced = use_signal(ui, "silenced", || false);
        let r = self.reading.get();

        // The parent row wraps horizontally; a card stacks vertically.
        ui.vertical(|ui| {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_width(200.0);
                ui.strong(self.name);
                egui::Grid::new("readings").num_columns(2).show(ui, |ui| {
                    ui.label("Temperature");
                    ui.monospace(format!("{:>5.1} °C", f64::from(r.temp_dc) / 10.0));
                    ui.end_row();
                    ui.label("Humidity");
                    ui.monospace(format!("{:>5} %", r.humidity));
                    ui.end_row();
                    ui.label("Wind");
                    ui.monospace(format!("{:>5.1} m/s", f64::from(r.wind_dms) / 10.0));
                    ui.end_row();
                });
                ui.horizontal(|ui| {
                    if r.alarm && !silenced.get() {
                        ui.colored_label(ui.visuals().warn_fg_color, "Gust alarm");
                        if ui.button("Silence").clicked() {
                            silenced.set(true);
                        }
                    } else {
                        ui.weak("No alarms");
                    }
                });
            })
        });
    }
}

pub struct App {
    stations: Vec<Signal<Reading>>,
    query: Signal<String>,
    visible: Computed<Vec<usize>>,
    frames: u64,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        Self::build(cc, true)
    }

    /// `live = false` fills fixed readings and starts no worker (for the README image).
    pub fn build(cc: &eframe::CreationContext<'_>, live: bool) -> Self {
        let ctx = &cc.egui_ctx;
        let stations: Vec<Signal<Reading>> = NAMES
            .iter()
            .map(|name| {
                Signal::new_in(ctx, Reading::default())
                    .named(*name)
                    .with_repaint_delay(Duration::from_millis(250))
            })
            .collect();

        let query = Signal::new_in(ctx, String::new()).named("query");
        let visible = {
            let query = query.clone();
            Computed::new(move || {
                let q = query.get().to_lowercase();
                (0..NAMES.len())
                    .filter(|&i| NAMES[i].to_lowercase().contains(&q))
                    .collect()
            })
        };

        let worker = stations.clone();
        let feed = move || {
            let mut seed = 0x2545_f491_4f6c_dd1d_u64;
            loop {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let i = (seed % worker.len() as u64) as usize;
                let changed = worker[i].update_if(|r| {
                    let old = *r;
                    r.temp_dc = (seed >> 8) as i32 % 200 - 40;
                    r.humidity = 50 + (seed >> 16) as u8 % 45;
                    r.wind_dms = (seed >> 24) as u16 % 260;
                    r.alarm = r.wind_dms > 200;
                    *r != old
                });
                if live {
                    thread::sleep(Duration::from_millis(16));
                } else if changed && worker.iter().all(|s| s.get_untracked().humidity > 0) {
                    return; // every station has a reading
                }
            }
        };
        if live {
            thread::spawn(feed);
        } else {
            feed();
        }

        Self {
            stations,
            query,
            visible,
            frames: 0,
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.frames += 1;
        let last = egui_reactive::stats(ui.ctx());

        egui::Panel::top("bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                let mut q = self.query.get_untracked();
                ui.add(egui::TextEdit::singleline(&mut q).hint_text("Filter stations"));
                self.query.set(q);
                ui.separator();
                let mut overlay = egui_reactive::debug::options(ui.ctx()).overlay;
                if ui.checkbox(&mut overlay, "Show regions").changed() {
                    egui_reactive::debug::configure(ui.ctx(), |o| o.overlay = overlay);
                }
                ui.separator();
                ui.weak(format!(
                    "frames painted: {}   last frame: {} cards replayed, {} ran",
                    self.frames,
                    last.hits,
                    last.misses + last.bypasses + last.uncached
                ));
            });
        });

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                // Memo regions, like `ui.scope`, can't wrap inside a
                // `horizontal_wrapped` row (their size isn't known up front),
                // so lay out explicit rows sized to the width.
                let per_row = ((ui.available_width() + 8.0) / 230.0).floor().max(1.0) as usize;
                let visible = self.visible.get();
                for row in visible.chunks(per_row) {
                    ui.horizontal_top(|ui| {
                        for &i in row {
                            ui.component(
                                NAMES[i],
                                StationCard {
                                    name: NAMES[i],
                                    reading: self.stations[i].clone(),
                                },
                            );
                        }
                    });
                }
            });
        });
    }
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Stations")
            .with_inner_size([1100.0, 760.0])
            .with_min_inner_size([480.0, 320.0]),
        ..Default::default()
    };
    eframe::run_native(
        "stations",
        options,
        Box::new(|cc| Ok(Box::new(App::new(cc)))),
    )
}
