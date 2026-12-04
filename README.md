# egui_reactive

Signals, memoized regions and components for [egui](https://github.com/emilk/egui) apps whose UI mostly stays the same between frames: dashboards, monitors, inspectors, document viewers.

egui runs all of your UI code on every frame it paints, and any mouse move paints a frame. This crate reduces both:

- **Fewer frames.** A `Signal` wakes the UI only when its value changes and can coalesce bursts of updates, so background threads stop forcing repaints.
- **Cheaper frames.** A memo region runs its closure once, records what it painted, and replays the recording on later frames, as ready-made meshes once it has settled. It runs again when its props change, a signal it read changes, its width or style changes, or the user is interacting with it. Signal reads are tracked automatically.

![A grid of weather-station cards, each showing temperature, humidity and wind, three with a gust alarm and a Silence button](docs/images/stations.png)

## Install

Requires Rust 1.95 and egui 0.38.

```toml
[dependencies]
egui = "0.38"
egui_reactive = "0.1"
```

## Usage

### A memo region

`ui.memo(id_salt, props, |ui| ...)` works like `ui.scope`. Put everything the closure depends on that is not a signal into `props`.

```rust
use egui_reactive::{ReactiveUiExt, Signal};

struct App {
    query: String,
    rows: Signal<Vec<String>>, // set by a worker thread
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        ui.text_edit_singleline(&mut self.query);

        // Runs when `query` changes or `rows` gets a new value. Otherwise replays.
        ui.memo("results", &self.query, |ui| {
            for row in self.rows.get().iter().filter(|r| r.contains(&self.query)) {
                ui.label(row);
            }
        });
    }
}
```

Use `ui.memo_static` for display-only content. It replays even while the pointer is over it, and widgets inside do not respond to input. For props without `Hash`, such as floats, use `Memo::new(id).props_eq(value)`.

### Components

A component is a struct whose fields are its props. Show it with `ui.component` (props hashed; derive `Hash`) or `ui.component_eq` (props compared with `PartialEq`). A `Signal` field hashes by identity, and reading it subscribes the component to its value. `use_signal` gives a component local state.

```rust
use egui_reactive::{Component, ReactiveUiExt, Signal, use_signal};

#[derive(Hash)]
struct Counter {
    label: &'static str,
    total: Signal<i64>,
}

impl Component for Counter {
    fn ui(self, ui: &mut egui::Ui) {
        let step = use_signal(ui, "step", || 1_i64);
        ui.horizontal(|ui| {
            ui.label(format!("{}: {}", self.label, self.total.get()));
            if ui.button(format!("+{}", step.get())).clicked() {
                self.total.update(|t| *t += step.get_untracked());
            }
            if ui.button("step ×2").clicked() {
                step.update(|s| *s *= 2);
            }
        });
    }
}

fn show(ui: &mut egui::Ui, total: &Signal<i64>) {
    ui.component("clicks", Counter { label: "Clicks", total: total.clone() });
}
```

### Lists

`MemoList` makes one region per item, keyed by the item's id, so reordering or filtering re-runs only rows whose item changed, and per-row state follows the item. `.virtualized(row_height)` shows only the rows in view.

```rust
use egui_reactive::MemoList;

fn files(ui: &mut egui::Ui, rows: &[(u64, String)]) {
    MemoList::new("files")
        .virtualized(22.0)
        .show(ui, rows, |(id, _)| *id, |ui, (_, name)| {
            ui.label(name);
        });
}
```

### Signals from other threads

```rust
use std::time::Duration;
use egui_reactive::{Signal, batch};

fn start(ctx: &egui::Context) -> (Signal<f32>, Signal<String>) {
    // Wakes `ctx` at most every 100 ms, however often the worker sets it.
    let progress = Signal::new_in(ctx, 0.0_f32).with_repaint_delay(Duration::from_millis(100));
    let status = Signal::new_in(ctx, String::new());
    let (p, s) = (progress.clone(), status.clone());
    std::thread::spawn(move || {
        for i in 0..=1000 {
            // No frame sees the new progress with the old status.
            batch(|| {
                p.set(i as f32 / 1000.0); // equal values wake nothing
                s.set(format!("step {i} of 1000"));
            });
            std::thread::sleep(Duration::from_millis(2));
        }
    });
    (progress, status)
}
```

### Derived values

`Computed` recomputes lazily when a signal it read changes, and notifies readers only if the result differs. `signal.select(|s| s.field)` is a `Computed` for one field, so readers ignore changes to the rest. `use_memo` caches a value per spot in the UI until its hashed deps or the signals it read change.

```rust
use std::sync::Arc;
use egui_reactive::{Computed, Signal, use_memo};

#[derive(Clone, PartialEq)]
struct Doc {
    selected: Option<u32>,
    items: Vec<String>,
}

fn derived(doc: &Signal<Doc>) -> (Computed<Option<u32>>, Computed<usize>) {
    let selected = doc.select(|d| d.selected); // ignores edits to `items`
    let count = doc.select(|d| d.items.len());
    (selected, count)
}

fn sorted(ui: &egui::Ui, items: &Signal<Vec<String>>, descending: bool) -> Arc<Vec<String>> {
    use_memo(ui, "sorted", descending, || {
        let mut v = items.get();
        v.sort();
        if descending {
            v.reverse();
        }
        Arc::new(v)
    })
}
```

### Effects and background loads

`use_effect_with_cleanup` runs when its spot is first shown and when its deps change; the cleanup runs before the next run and when the spot stops being shown. `use_resource` runs a loader on a thread and returns a signal that goes from `Loading` to `Ready` or `Failed`. Changing deps or hiding the spot cancels the load and discards its result.

```rust
use egui_reactive::{Loadable, use_resource};

fn file_view(ui: &mut egui::Ui, path: &std::path::Path) {
    let p = path.to_owned();
    let file = use_resource(ui, "file", path, move |_cancel| std::fs::read_to_string(&p));
    match &*file.get() {
        Loadable::Loading => { ui.spinner(); }
        Loadable::Ready(text) => { ui.label(text); }
        Loadable::Failed(err) => { ui.label(err.to_string()); }
    }
}
```

## Debugging

Turn on the overlay to outline every region: green replayed, red ran because an input changed, amber ran because the user may be interacting, grey not cached. Regions that ran are labelled with the reason. Name signals with `.named("…")` so the labels say which one changed.

`verify_every` re-runs each replayed region once every N frames and compares the fresh output with the recording. A difference means the closure reads something that is not in its props or a signal. It is logged with `log::warn!`, outlined in magenta, and returned by `debug::take_violations`.

```rust
fn setup(ctx: &egui::Context) {
    #[cfg(debug_assertions)]
    egui_reactive::debug::configure(ctx, |o| {
        o.overlay = true;
        o.verify_every = 30;
    });
}
```

![The overlay on eight station cards: six outlined green, Bergen outlined red with the label "Bergen changed", Faro outlined amber with the label "pointer over"](docs/images/overlay.png)

`egui_reactive::stats(ctx)` returns the counts for the last frame, and `debug::regions(ctx)` returns one report per region. The example shows both:

```sh
cargo run --release --example stations
```

## Performance

`cargo run --release --example bench` renders 48 cards in a 1600×2400 pt window and times 600 frames, each triggered by a mouse move over a side panel. Times cover the UI pass and tessellation. Output from one run (median of five per variant):

```text
display-only cards
  plain egui                                1.008ms    1.172ms    1.00x   hits 0 misses 0
  memo_static                             198.931µs  231.362µs    5.07x   hits 48 misses 0
interactive cards (2 buttons + checkbox each)
  plain egui                                1.404ms    1.885ms    1.00x   hits 0 misses 0
  memo                                    262.532µs  298.549µs    5.35x   hits 48 misses 0
  memo, props change every frame            1.508ms    1.697ms    0.93x   hits 0 misses 48
```

The last row is the cost of recording when a region misses every frame. A region that has replayed twice at the same position is tessellated once and replayed as meshes after that; a region at a new position replays its shapes until it settles.

## When a region runs again

A region replays only if all of these are unchanged since it recorded: the props, every signal it read, the available width, layout, layer, style, `pixels_per_point`, opacity, enabled state and the font atlas.

An interactive region (`memo`, the default for components) also runs while the pointer is over it, on any pointer press or release, when keyboard focus moves, and on Tab or arrow-key navigation. A recording made while the region was animating, hovered, focused, being dragged, had a popup open or painted into another layer (such as a window opened from inside it) is never replayed.

A region does not cache during sizing passes, while invisible, or while AccessKit is active. AccessKit is on when a screen reader is connected and in `egui_kittest`, so kittest tests see every region run.

## Limitations

- The closure must depend only on its props, the signals it reads, and the `Ui` it receives. A plain field or the current time read inside, and left out of `props`, shows stale output. `verify_every` catches this in testing.
- A region is a scope, so like `ui.scope` it does not wrap inside `horizontal_wrapped`.
- Inside a `ScrollArea`, a region that is partly scrolled out of view runs on every frame that scrolls it, because egui does not paint what is clipped. Use `MemoList`, or make each item its own region.
- Hit-test stubs for buttons inside a replayed region are registered only within 120 pt of the pointer, or when there is no pointer (as between touches). If the mouse jumps more than 120 pt onto a button and clicks within the same frame, that click is lost.
- A recording keeps its shapes, and once settled its meshes too, so memory grows with the amount of content in regions. Recordings not shown for 512 frames are dropped.
- `batch` makes its updates atomic by holding the UI's next pass back while it runs, so keep it to quick `set` and `update` calls.
- An effect counts as unmounted after one frame in which it was not shown. In a pass where no memo region, hook or bound signal is used, cleanups run at the start of the next pass that uses one.
- The crate installs an egui plugin and takes `Context::set_repaint_observer`, replacing any observer you set. eframe does not use that slot.
- Props are hashed every frame. For large data, pass a version number or an `Arc` pointer.
- Recordings refer to textures by id. If you free a texture a recorded image uses, call `egui_reactive::invalidate_all(ctx)`.

## Development

```sh
cargo test                                        # unit, integration and README doctests
cargo test --test readme_image -- --ignored       # regenerates docs/images/*.png
```

The image tests need a wgpu adapter. In a container, install `mesa-vulkan-drivers` (lavapipe).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option.
