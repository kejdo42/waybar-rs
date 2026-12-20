// fit_label.hpp — a label that asks for one line of height and shrinks its
// font until every line fits the height it is given.
//
// The engine node carries `fit_height` for the renderer; the label itself is
// the UI layer's `Label` handle, so call sites keep the GTK `Label` API.

use std::cell::Cell;
use std::ops::Deref;
use std::rc::Rc;

/// Font scale that makes text `text_height` pixels high when drawn at `scale`
/// fit into `available` pixels. The text never grows above its normal size.
pub fn fit_scale(scale: f64, text_height: i32, available: i32) -> f64 {
    if text_height <= 0 {
        return 1.0;
    }
    if available <= 0 {
        return scale;
    }
    f64::min(1.0, scale * available as f64 / text_height as f64)
}

/// `crate::ui::Label` with fit-height support.
pub struct FitLabel {
    label: crate::ui::Label,
    fit_height: Rc<Cell<bool>>,
}

impl FitLabel {
    pub fn new() -> Self {
        let label = crate::ui::Label::new(None);
        Self {
            label,
            fit_height: Rc::new(Cell::new(false)),
        }
    }

    pub fn set_fit_height(&self, fit_height: bool) {
        self.fit_height.set(fit_height);
        self.label.set_fit_height(fit_height);
        self.label.queue_resize();
    }

    pub fn fit_height(&self) -> bool {
        self.fit_height.get()
    }

    /// The wrapped widget.
    pub fn widget(&self) -> &crate::ui::Label {
        &self.label
    }
}

impl Deref for FitLabel {
    type Target = crate::ui::Label;

    fn deref(&self) -> &Self::Target {
        &self.label
    }
}

impl Default for FitLabel {
    fn default() -> Self {
        Self::new()
    }
}
