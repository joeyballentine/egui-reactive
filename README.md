# egui_reactive

Memoized UI regions and signals for [egui](https://github.com/emilk/egui).

egui re-runs all your UI code every frame, including frames caused only by mouse movement. Wrap part of the UI in `ui.memo` and it draws from a cache instead, until its props or a signal it reads changes. A `Signal` can be set from any thread, and requests a repaint only when the value changes.

It suits apps where little changes between frames, such as dashboards and monitors.

![A grid of weather-station cards, each showing temperature, humidity and wind, three with a gust alarm and a Silence button](docs/images/stations.png)

## Install

Requires Rust 1.95 and egui 0.38.

```toml
[dependencies]
egui = "0.38"
egui_reactive = "0.1"
```

## Usage

### Memo regions

`ui.memo(id_salt, props, |ui| ...)` works like `ui.scope`, but skips the closure on frames where nothing it depends on has changed. Anything the closure reads, other than signals, must go in `props`.

```rust
use egui_reactive::{ReactiveUiExt, Signal};

struct App {
    query: String,
    rows: Signal<Vec<String>>, // set by a worker thread
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        ui.text_edit_singleline(&mut self.query);

        // Re-runs only when `query` or `rows` changes.
        ui.memo("results", &self.query, |ui| {
            for row in self.rows.get().iter().filter(|r| r.contains(&self.query)) {
                ui.label(row);
            }
        });
    }
}
```

Use `ui.memo_static` for content without interactive widgets. It stays cached while the mouse is over it, but widgets inside it don't respond. For props that don't implement `Hash`, such as floats, use `Memo::new(id).props_eq(value)`.

### Components

A component is a struct that implements `Component`. Its fields are its props. Show it with `ui.component` if the struct implements `Hash`, or `ui.component_eq` if it implements `PartialEq`. `Signal` fields are hashed by identity, not by value. `use_signal` gives a component its own state.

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

### Signals from other threads

```rust
use std::time::Duration;
use egui_reactive::{Signal, batch};

fn start(ctx: &egui::Context) -> (Signal<f32>, Signal<String>) {
    // Repaints at most every 100 ms, however often the worker sets it.
    let progress = Signal::new_in(ctx, 0.0_f32).with_repaint_delay(Duration::from_millis(100));
    let status = Signal::new_in(ctx, String::new());
    let (p, s) = (progress.clone(), status.clone());
    std::thread::spawn(move || {
        for i in 0..=1000 {
            // The UI sees both changes in the same frame.
            batch(|| {
                p.set(i as f32 / 1000.0);
                s.set(format!("step {i} of 1000"));
            });
            std::thread::sleep(Duration::from_millis(2));
        }
    });
    (progress, status)
}
```

### Other APIs

| API | Use |
|---|---|
| `MemoList` | One region per item, keyed by the item's id. `.virtualized(row_height)` draws only the rows in view. |
| `Computed`, `Signal::select` | A value computed from other signals. Readers re-run only when the result changes. |
| `use_memo` | Cache a value until its deps or the signals it read change. |
| `use_effect_with_cleanup` | Run a side effect when first shown and when its deps change. The cleanup runs before the next run and when it is no longer shown. |
| `use_resource` | Load a value on a thread. Returns a signal holding `Loading`, `Ready` or `Failed`. |

See the [API docs](https://docs.rs/egui_reactive) for the rest.

## When a region re-runs

A region re-runs when any of these changes:

- its props
- a signal it read
- the available width, layout or layer
- the style, `pixels_per_point`, opacity or enabled state
- the font atlas

An interactive region (`ui.memo` and components) also re-runs:

- while the pointer is over it
- on any pointer press or release
- when keyboard focus moves, and on Tab or arrow-key navigation

A region's output isn't cached if, when it ran, the region was:

- animating
- hovered, focused or being dragged
- showing a popup
- drawing into another layer, such as a window opened from inside it

Nothing is cached during sizing passes, in invisible UI, or while AccessKit is on. AccessKit is on when a screen reader is connected, and always in `egui_kittest` tests.

## Debugging

```rust
fn setup(ctx: &egui::Context) {
    #[cfg(debug_assertions)]
    egui_reactive::debug::configure(ctx, |o| {
        o.overlay = true;
        o.verify_every = 30;
    });
}
```

`overlay` draws a coloured outline around each region. Regions that ran this frame get a label saying why. Name signals with `.named("…")` so the label says which signal changed.

| Outline | Meaning |
|---|---|
| Green | Drawn from cache |
| Red | Ran because an input changed |
| Amber | Ran because the user may be interacting |
| Grey | Not cached |
| Magenta | Failed verification |

![The overlay on eight station cards: six outlined green, Bergen outlined red with the label "Bergen changed", Faro outlined amber with the label "pointer over"](docs/images/overlay.png)

`verify_every = N` runs each cached region every N frames anyway and compares the result with the cache. A mismatch means the closure reads something that isn't a prop or a signal. Mismatches are logged with `log::warn!`, outlined in magenta and returned by `debug::take_violations`.

`egui_reactive::stats(ctx)` gives cache hit and miss counts for the last frame. `debug::regions(ctx)` gives a report per region. The `stations` example uses both:

```sh
cargo run --release --example stations
```

## Performance

The `bench` example draws 48 cards in a 1600×2400 pt window and times 600 frames, each triggered by moving the mouse over a side panel. Times include the UI pass and tessellation. Each row is the median of five runs:

| Cards | Variant | Mean | p95 | Speedup |
|---|---|---|---|---|
| Display-only | plain egui | 1.008 ms | 1.172 ms | 1.00× |
| Display-only | `memo_static` | 0.199 ms | 0.231 ms | 5.07× |
| Interactive | plain egui | 1.404 ms | 1.885 ms | 1.00× |
| Interactive | `memo` | 0.263 ms | 0.299 ms | 5.35× |
| Interactive | `memo`, props change every frame | 1.508 ms | 1.697 ms | 0.93× |

The last row is the worst case, where the cache never hits. It is about 7% slower than plain egui.

```sh
cargo run --release --example bench
```

## Limitations

- A region shows stale output if its closure reads anything besides its props, signals and `Ui`, such as a plain struct field or the current time. `verify_every` detects this.
- Like `ui.scope`, a region doesn't wrap inside `horizontal_wrapped`.
- In a `ScrollArea`, a region that is partly scrolled out of view re-runs on every frame that scrolls it. Use `MemoList`, or one region per item.
- In a cached region, widgets more than 120 pt from the pointer aren't hit-tested. If the pointer jumps more than 120 pt onto a widget and clicks in the same frame, the click is lost.
- A cached region is freed after 512 frames without being shown.
- `batch` holds back the next frame until it returns, so keep the work inside it short.
- An effect's cleanup runs after a single frame in which the effect isn't shown.
- egui_reactive sets `Context::set_repaint_observer`, replacing any observer you set. eframe doesn't use it.
- Props are hashed every frame. For large data, pass a version number or an `Arc` pointer instead.
- Cached regions refer to textures by id. If you free a texture that a cached region uses, call `egui_reactive::invalidate_all(ctx)`.

## Development

```sh
cargo test                                    # unit, integration and README doctests
cargo test --test readme_image -- --ignored   # regenerates docs/images/*.png
```

The image tests need a wgpu adapter. On Linux without a GPU, install `mesa-vulkan-drivers`.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option.
