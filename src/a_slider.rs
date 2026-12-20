// ASlider.cpp / ASlider.hpp — base slider module.

use std::cell::RefCell;
use std::rc::Rc;

use crate::a_module::{AModuleBase, IModule, MODULE_CLASS};

pub struct ASlider {
    pub base: AModuleBase,
    pub vertical: bool,
    pub min: i32,
    pub max: i32,
    pub curr: i32,
    pub scale: crate::ui::Scale,
}

impl ASlider {
    /// Returns a shared instance with `on_value_changed` wired, mirroring
    /// upstream's `sigc::mem_fun(*this, &ASlider::onValueChanged);`.
    pub fn new(config: &serde_json::Value, name: &str, id: &str) -> Rc<RefCell<Self>> {
        let slider = Self::new_owned(config, name, id);
        let rc = Rc::new(RefCell::new(slider));
        let weak = Rc::downgrade(&rc);
        let scale = rc.borrow().scale.clone();
        scale.connect_value_changed(move |_scale| {
            if let Some(rc) = weak.upgrade() {
                if let Ok(mut slider) = rc.try_borrow_mut() {
                    slider.on_value_changed();
                }
            }
        });
        rc
    }

    /// Owned variant for modules that derive from `ASlider` and wire their
    /// own `value-changed` handler via `IModule::post_attach`.
    pub fn new_owned(config: &serde_json::Value, name: &str, id: &str) -> Self {
        let base = AModuleBase::new(config, name, id, false, false);

        let vertical = config.get("orientation").and_then(|v| v.as_str()) == Some("vertical");

        let scale = crate::ui::Scale::new(
            if vertical {
                crate::ui::Orientation::Vertical
            } else {
                crate::ui::Orientation::Horizontal
            },
            None::<&crate::ui::Adjustment>,
        );
        scale.set_widget_name(name);
        if !id.is_empty() {
            scale.add_css_class(id);
        }
        scale.add_css_class(MODULE_CLASS);

        // `event_box_.add(scale_);`
        base.event_box.append(&scale);

        let mut min = 0;
        let mut max = 100;
        let curr = 50;

        if let Some(v) = config.get("min").and_then(|v| v.as_u64()) {
            min = v as i32;
        }
        if let Some(v) = config.get("max").and_then(|v| v.as_u64()) {
            max = v as i32;
        }

        scale.set_inverted(vertical);
        scale.set_draw_value(false);

        let adjustment = crate::ui::Adjustment::new(
            f64::from(curr),
            f64::from(min),
            f64::from(max + 1),
            1.0,
            1.0,
            1.0,
        );
        scale.set_adjustment(&adjustment);

        Self {
            base,
            vertical,
            min,
            max,
            curr,
            scale: scale.clone(),
        }
    }

    /// Override in derived classes; base does nothing.
    pub fn on_value_changed(&mut self) {}
}

impl IModule for ASlider {
    fn base(&self) -> &AModuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut AModuleBase {
        &mut self.base
    }
    fn update(&mut self) {
        self.base.update();
    }

    fn widget(&self) -> &crate::ui::Widget {
        self.base.event_box.as_ref()
    }

    fn do_action(&mut self, name: &str) {
        let _ = name;
    }
}
