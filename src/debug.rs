//! Seeing what memo regions do: an overlay, per-region reports, and a check for missing props.
//!
//! ```no_run
//! # fn setup(ctx: &egui::Context) {
//! // In debug builds: outline every region, and re-check one replay in 30
//! // against a fresh run to catch dependencies that are missing from `props`.
//! #[cfg(debug_assertions)]
//! egui_reactive::debug::configure(ctx, |o| {
//!     o.overlay = true;
//!     o.verify_every = 30;
//! });
//! # }
//! ```

use std::sync::Arc;

use egui::{Align2, Color32, Context, FontId, Id, Rect, Stroke, StrokeKind, vec2};

use crate::memo::{Status, with_store};

/// Debug settings for one viewport's memo regions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// Outline every region: green replayed, red ran because an input changed,
    /// amber ran because the user may be interacting, grey not cached, magenta
    /// failed verification. Regions that ran are labelled with the reason.
    pub overlay: bool,

    /// When non-zero, each region that would replay instead re-runs once every
    /// `verify_every` frames, and its fresh output is compared with the
    /// recording. A difference means the closure depends on something that is
    /// not in its props or a signal; it is logged with `log::warn!` and kept for
    /// [`take_violations`]. Costs one region run per region per `verify_every` frames.
    pub verify_every: u32,

    /// Keep a [`RegionReport`] per region for [`regions`], without the overlay.
    pub collect_reports: bool,
}

/// Why a region did what it did this frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    /// Replayed its recording.
    Replayed,

    // ---- Ran: no valid recording
    FirstShow,
    Props,
    /// This signal (or computed) changed. Name it with `Signal::named`.
    Signal(Arc<str>),
    Width,
    Layout,
    Layer,
    Style,
    PixelsPerPoint,
    Opacity,
    Enabled,
    /// egui rebuilt its font atlas, so recorded text is stale.
    Fonts,
    /// Part of the region that was clipped away when it recorded is visible now.
    ScrolledIntoView,

    // ---- Ran: recording valid, but the region may be in use
    Pointer,
    PointerButton,
    FocusMoved,
    KeyboardNavigation,
    /// The last recording was made while the region was live.
    Live(Live),
    /// Re-run to check the recording ([`Options::verify_every`]).
    Verify,

    // ---- Not cached
    SizingPass,
    Invisible,
    AccessKit,
}

impl Reason {
    pub fn short(&self) -> String {
        match self {
            Self::Replayed => "replayed".into(),
            Self::FirstShow => "first show".into(),
            Self::Props => "props changed".into(),
            Self::Signal(name) => format!("{name} changed"),
            Self::Width => "width changed".into(),
            Self::Layout => "layout changed".into(),
            Self::Layer => "layer changed".into(),
            Self::Style => "style changed".into(),
            Self::PixelsPerPoint => "pixels_per_point changed".into(),
            Self::Opacity => "opacity changed".into(),
            Self::Enabled => "enabled changed".into(),
            Self::Fonts => "font atlas rebuilt".into(),
            Self::ScrolledIntoView => "scrolled into view".into(),
            Self::Pointer => "pointer over".into(),
            Self::PointerButton => "pointer button".into(),
            Self::FocusMoved => "focus moved".into(),
            Self::KeyboardNavigation => "keyboard navigation".into(),
            Self::Live(live) => format!("{live:?} last frame").to_lowercase(),
            Self::Verify => "verifying".into(),
            Self::SizingPass => "sizing pass".into(),
            Self::Invisible => "invisible".into(),
            Self::AccessKit => "AccessKit on".into(),
        }
    }
}

/// What made a recording unsafe to replay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Live {
    Animating,
    Hovered,
    Focused,
    Dragged,
    Popup,
    /// Painted into another layer, such as a window opened from inside the region.
    Window,
    /// A region nested inside was live.
    Nested,
}

/// One region's outcome in one frame.
#[derive(Clone, Debug)]
pub struct RegionReport {
    pub id: Id,
    /// The region's id salt, `Debug`-formatted.
    pub name: String,
    pub rect: Rect,
    pub status: Status,
    pub reason: Reason,
}

/// A region whose fresh output differed from its recording.
#[derive(Clone, Debug)]
pub struct Violation {
    pub id: Id,
    pub name: String,
    pub pass: u64,
}

/// Change the debug options for the current viewport.
pub fn configure(ctx: &Context, f: impl FnOnce(&mut Options)) {
    with_store(ctx, |s| f(&mut s.debug));
}

pub fn options(ctx: &Context) -> Options {
    with_store(ctx, |s| s.debug)
}

/// Reports for the most recent completed frame. Empty unless the overlay,
/// verification or [`Options::collect_reports`] is on.
pub fn regions(ctx: &Context) -> Vec<RegionReport> {
    with_store(ctx, |s| {
        if s.pass == Some(ctx.cumulative_pass_nr()) {
            s.last_reports.clone()
        } else {
            s.reports.clone()
        }
    })
}

/// Verification failures since the last call. See [`Options::verify_every`].
pub fn take_violations(ctx: &Context) -> Vec<Violation> {
    with_store(ctx, |s| std::mem::take(&mut s.violations))
}

pub(crate) fn paint(ctx: &Context, report: &RegionReport, violation: bool) {
    let (color, width) = if violation {
        (Color32::from_rgb(230, 40, 200), 2.0)
    } else {
        match report.status {
            Status::Hit => (Color32::from_rgb(70, 170, 90), 1.0),
            Status::Miss => (Color32::from_rgb(220, 60, 50), 1.0),
            Status::Bypass => (Color32::from_rgb(230, 160, 30), 1.0),
            Status::Uncached => (Color32::from_gray(140), 1.0),
        }
    };
    let painter = ctx.debug_painter();
    painter.rect_stroke(
        report.rect,
        0.0,
        Stroke::new(width, color),
        StrokeKind::Inside,
    );
    if report.status != Status::Hit || violation {
        let text = if violation {
            format!("{}: output differs from recording", report.name)
        } else {
            format!("{}: {}", report.name, report.reason.short())
        };
        let galley = painter.layout_no_wrap(text, FontId::monospace(10.0), Color32::WHITE);
        let pos = report.rect.left_top() + vec2(1.0, 1.0);
        let bg = Align2::LEFT_TOP.anchor_size(pos, galley.size()).expand(1.0);
        painter.rect_filled(bg, 0.0, color.gamma_multiply(0.85));
        painter.galley(pos, galley, Color32::WHITE);
    }
}
