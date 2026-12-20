// backlight_slider.cpp / backlight_slider.hpp — `backlight/slider`.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use crate::a_module::{AModuleBase, IModule, MODULE_CLASS};
use crate::util::backlight_backend::BacklightBackend;

pub struct BacklightSlider {
    pub base: AModuleBase,
    pub vertical: bool,
    pub min: i32,
    pub max: i32,
    pub curr: i32,
    pub scale: crate::ui::Scale,
    preferred_device_: String,
    backend: Rc<RefCell<BacklightBackend>>,
}

impl BacklightSlider {
    pub fn new(id: &str, config: &serde_json::Value) -> anyhow::Result<Self> {
        let base = AModuleBase::new(config, "backlight-slider", id, false, false);

        let vertical = config.get("orientation").and_then(|v| v.as_str()) == Some("vertical");
        let scale = crate::ui::Scale::new(
            if vertical {
                crate::ui::Orientation::Vertical
            } else {
                crate::ui::Orientation::Horizontal
            },
            None::<&crate::ui::Adjustment>,
        );
        scale.set_widget_name("backlight-slider");
        if !id.is_empty() {
            scale.add_css_class(id);
        }
        scale.add_css_class(MODULE_CLASS);
        base.event_box.append(&scale);

        let min = 0;
        let max = 100;
        let curr = 50;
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

        let interval_ = if config
            .get("interval")
            .map(serde_json::Value::is_u64)
            .unwrap_or(false)
        {
            Duration::from_millis(
                config
                    .get("interval")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1000),
            )
        } else {
            Duration::from_millis(1000)
        };
        let preferred_device_ = config
            .get("device")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let dp = base.dp.clone();
        let backend = BacklightBackend::new(interval_, move || dp.emit())?;
        let backend = Rc::new(RefCell::new(backend));

        let backend_for_value = Rc::clone(&backend);
        let preferred_for_value = preferred_device_.clone();
        scale.connect_value_changed(move |scale| {
            let brightness = scale.value().round() as i32;
            if let Ok(backend) = backend_for_value.try_borrow() {
                backend.set_scaled_brightness(&preferred_for_value, brightness);
            }
        });

        Ok(Self {
            base,
            vertical,
            min,
            max,
            curr,
            scale,
            preferred_device_,
            backend,
        })
    }

    pub fn on_value_changed(&mut self) {
        let brightness = self.scale.value().round() as i32;
        self.backend
            .borrow()
            .set_scaled_brightness(&self.preferred_device_, brightness);
    }
}

impl IModule for BacklightSlider {
    fn base(&self) -> &AModuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut AModuleBase {
        &mut self.base
    }
    fn update(&mut self) {
        let brightness = self
            .backend
            .borrow()
            .get_scaled_brightness(&self.preferred_device_);
        self.scale.set_value(f64::from(brightness));
        self.base.update();
    }

    fn widget(&self) -> &crate::ui::Widget {
        self.base.event_box.as_ref()
    }

    fn do_action(&mut self, _name: &str) {}
}
