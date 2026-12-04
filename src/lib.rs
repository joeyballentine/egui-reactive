//! Reactive, composable, memoized components for egui.
//!
//! egui re-runs all of your UI code on every frame it paints. eframe already
//! skips frames when nothing happens, but any mouse move, any background
//! `request_repaint`, and any animation repaints *everything*. This crate cuts
//! both costs:
//!
//! * **Fewer frames.** [`Signal`]s wake the UI only when their value actually
//!   changes, and can coalesce bursts ([`Signal::with_repaint_delay`]), so you
//!   stop calling `request_repaint()` to poll channels.
//! * **Cheaper frames.** A memo region ([`Memo`], [`ReactiveUiExt::memo`],
//!   [`Component`]) runs once and then replays what it painted. It re-runs only
//!   when its props, a signal it read, its width or style change, or the user is
//!   interacting with it. Dependencies on signals are tracked automatically.
//!
//! ```no_run
//! use egui_reactive::{ReactiveUiExt, Signal, use_memo};
//!
//! struct App {
//!     query: String,
//!     rows: Signal<Vec<String>>, // filled by a worker thread
//! }
//!
//! impl eframe::App for App {
//!     fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
//!         ui.text_edit_singleline(&mut self.query);
//!
//!         // Re-runs only when `query` changes or `rows` is set to a new value.
//!         ui.memo("results", &self.query, |ui| {
//!             let rows = self.rows.get();
//!             for row in rows.iter().filter(|r| r.contains(&self.query)) {
//!                 ui.label(row);
//!             }
//!         });
//!     }
//! }
//! ```
//!
//! # The contract
//!
//! A memo region's closure must be a function of: its props, the signals it
//! reads, and the `Ui` it is given (width, style, enabled state). Anything else
//! it depends on, such as a plain field on your app struct or the current time,
//! has to go into `props`, or the region will show a stale recording.
//!
//! Regions do not cache during sizing passes, while invisible, or while AccessKit
//! is active (a screen reader needs every node, every frame).
//!
//! The first memo region shown installs a repaint observer on the `Context`
//! ([`egui::Context::set_repaint_observer`]), replacing any observer you set
//! earlier. eframe does not use that slot.

mod component;
pub mod debug;
mod hooks;
mod list;
mod memo;
mod signal;

pub use component::{Component, show_component, show_component_eq};
pub use debug::Reason;
pub use hooks::{
    Cancel, Loadable, use_effect, use_effect_with_cleanup, use_memo, use_resource, use_signal,
};
pub use list::MemoList;
pub use memo::{Memo, MemoResponse, Mode, Stats, Status, install, invalidate_all, stats};
pub use signal::{Computed, Signal, batch, untracked};

use std::hash::Hash;

use egui::{AsIdSalt, Ui};

/// Memo regions as methods on [`Ui`].
pub trait ReactiveUiExt {
    /// An interactive memo region. See [`Memo`].
    fn memo<R>(
        &mut self,
        id_salt: impl AsIdSalt,
        props: impl Hash,
        add_contents: impl FnOnce(&mut Ui) -> R,
    ) -> MemoResponse<R>;

    /// A display-only memo region, replayed even while the pointer is over it.
    fn memo_static<R>(
        &mut self,
        id_salt: impl AsIdSalt,
        props: impl Hash,
        add_contents: impl FnOnce(&mut Ui) -> R,
    ) -> MemoResponse<R>;

    /// Show a [`Component`], hashed as its props.
    fn component<C: Component + Hash>(
        &mut self,
        id_salt: impl AsIdSalt,
        component: C,
    ) -> MemoResponse<()>;

    /// Show a [`Component`], compared with `PartialEq` as its props.
    fn component_eq<C>(&mut self, id_salt: impl AsIdSalt, component: C) -> MemoResponse<()>
    where
        C: Component + PartialEq + Clone + Send + Sync + 'static;

    /// One interactive memo region per item, keyed by `key`. See [`MemoList`].
    fn memo_list<T: Hash, K: AsIdSalt>(
        &mut self,
        id_salt: impl AsIdSalt,
        items: &[T],
        key: impl Fn(&T) -> K,
        row: impl FnMut(&mut Ui, &T),
    );
}

impl ReactiveUiExt for Ui {
    fn memo<R>(
        &mut self,
        id_salt: impl AsIdSalt,
        props: impl Hash,
        add_contents: impl FnOnce(&mut Ui) -> R,
    ) -> MemoResponse<R> {
        Memo::new(id_salt).props(props).show(self, add_contents)
    }

    fn memo_static<R>(
        &mut self,
        id_salt: impl AsIdSalt,
        props: impl Hash,
        add_contents: impl FnOnce(&mut Ui) -> R,
    ) -> MemoResponse<R> {
        Memo::new(id_salt)
            .props(props)
            .static_content()
            .show(self, add_contents)
    }

    fn component<C: Component + Hash>(
        &mut self,
        id_salt: impl AsIdSalt,
        component: C,
    ) -> MemoResponse<()> {
        show_component(self, id_salt, component)
    }

    fn component_eq<C>(&mut self, id_salt: impl AsIdSalt, component: C) -> MemoResponse<()>
    where
        C: Component + PartialEq + Clone + Send + Sync + 'static,
    {
        show_component_eq(self, id_salt, component)
    }

    fn memo_list<T: Hash, K: AsIdSalt>(
        &mut self,
        id_salt: impl AsIdSalt,
        items: &[T],
        key: impl Fn(&T) -> K,
        row: impl FnMut(&mut Ui, &T),
    ) {
        MemoList::new(id_salt).show(self, items, key, row);
    }
}

#[cfg(doctest)]
#[doc = include_str!("../README.md")]
pub struct ReadmeDoctests;
