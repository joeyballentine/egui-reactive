//! Components: a props struct plus a render method, memoized as a unit.

use std::hash::Hash;

use egui::{AsIdSalt, Ui};

use crate::memo::{Memo, MemoResponse, Mode};

/// A reusable piece of UI whose props are the struct itself.
///
/// Show it with [`crate::ReactiveUiExt::component`], which hashes the struct to
/// decide whether the last recording is still valid (derive `Hash` and keep the
/// fields small), or [`crate::ReactiveUiExt::component_eq`], which compares it
/// with `PartialEq` instead. Keep fields small: ids, versions, `Arc`s, short strings,
/// and [`crate::Signal`]s (which hash by identity; reading one inside `ui`
/// subscribes to its value). Floats can be stored as `f32::to_bits`.
///
/// ```no_run
/// use egui_reactive::{Component, ReactiveUiExt, Signal};
///
/// #[derive(Hash)]
/// struct Counter {
///     label: &'static str,
///     count: Signal<i64>,
/// }
///
/// impl Component for Counter {
///     fn ui(self, ui: &mut egui::Ui) {
///         ui.horizontal(|ui| {
///             ui.label(self.label);
///             ui.label(self.count.get().to_string());
///             if ui.button("+1").clicked() {
///                 self.count.update(|c| *c += 1);
///             }
///         });
///     }
/// }
///
/// # fn f(ui: &mut egui::Ui, count: Signal<i64>) {
/// ui.component("clicks", Counter { label: "Clicks", count });
/// # }
/// ```
pub trait Component {
    fn ui(self, ui: &mut Ui);

    /// [`Mode::Static`] for display-only components.
    fn mode(&self) -> Mode {
        Mode::Interactive
    }
}

/// Show `component` as a memo region whose props are the component itself, hashed.
pub fn show_component<C: Component + Hash>(
    ui: &mut Ui,
    id_salt: impl AsIdSalt,
    component: C,
) -> MemoResponse<()> {
    Memo::new(id_salt)
        .props((std::any::type_name::<C>(), &component))
        .mode(component.mode())
        .show(ui, |ui| component.ui(ui))
}

/// Like [`show_component`], but the component is compared with `PartialEq`
/// (and a clone kept with the recording) instead of hashed. Use it when a field
/// is a float or another type without `Hash`.
pub fn show_component_eq<C>(ui: &mut Ui, id_salt: impl AsIdSalt, component: C) -> MemoResponse<()>
where
    C: Component + PartialEq + Clone + Send + Sync + 'static,
{
    Memo::new(id_salt)
        .props_eq(component.clone())
        .mode(component.mode())
        .show(ui, |ui| component.ui(ui))
}
