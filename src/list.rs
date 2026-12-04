//! Keyed lists: one memo region per item, identified by the item's key.

use std::hash::Hash;

use egui::{AsIdSalt, Ui};

use crate::memo::{Memo, Mode};

/// A list whose rows are memo regions keyed by each item's id rather than its
/// position, so reordering, inserting or filtering re-runs only the rows whose
/// item changed, and per-row state (`use_signal`, effects) follows the item.
///
/// Each item is hashed as the row's props, so items should be small: ids,
/// versions, `Arc`s and signals rather than whole records.
///
/// With [`Self::virtualized`], only the rows in view are shown, inside a
/// vertical `ScrollArea`. Rows must then all be `row_height` tall.
///
/// ```no_run
/// # fn f(ui: &mut egui::Ui, rows: &[(u64, String)]) {
/// egui_reactive::MemoList::new("files")
///     .virtualized(22.0)
///     .show(ui, rows, |(id, _)| *id, |ui, (_, name)| {
///         ui.label(name);
///     });
/// # }
/// ```
#[must_use = "call .show(..)"]
pub struct MemoList<S> {
    id_salt: S,
    row_height: Option<f32>,
    mode: Mode,
}

impl<S: AsIdSalt> MemoList<S> {
    pub fn new(id_salt: S) -> Self {
        Self {
            id_salt,
            row_height: None,
            mode: Mode::Interactive,
        }
    }

    /// Show only the rows in view, in a vertical `ScrollArea`. Every row must be
    /// `row_height` points tall (including no extra spacing; egui adds item spacing).
    pub fn virtualized(mut self, row_height: f32) -> Self {
        self.row_height = Some(row_height);
        self
    }

    pub fn mode(mut self, mode: Mode) -> Self {
        self.mode = mode;
        self
    }

    /// Shorthand for `.mode(Mode::Static)`.
    pub fn static_content(self) -> Self {
        self.mode(Mode::Static)
    }

    pub fn show<T: Hash, K: AsIdSalt>(
        self,
        ui: &mut Ui,
        items: &[T],
        key: impl Fn(&T) -> K,
        mut row: impl FnMut(&mut Ui, &T),
    ) {
        let mode = self.mode;
        let mut show_row = |ui: &mut Ui, item: &T| {
            Memo::new(key(item))
                .props(item)
                .mode(mode)
                .show(ui, |ui| row(ui, item));
        };
        match self.row_height {
            None => {
                ui.push_id(self.id_salt, |ui| {
                    for item in items {
                        show_row(ui, item);
                    }
                });
            }
            Some(h) => {
                egui::ScrollArea::vertical()
                    .id_salt(self.id_salt)
                    .auto_shrink([false, false])
                    .show_rows(ui, h, items.len(), |ui, range| {
                        for item in &items[range] {
                            show_row(ui, item);
                        }
                    });
            }
        }
    }
}
