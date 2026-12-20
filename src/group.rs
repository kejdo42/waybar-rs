// group.cpp / group.hpp — module groups, drawer reveal.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use crate::a_module::{AModuleBase, EventType, IModule, ModuleEvent, ScrollDir};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RevealerTransitionTypeAlias {
    SlideUp,
    SlideLeft,
}

fn get_preferred_transition_type(is_vertical: bool) -> crate::ui::RevealerTransitionType {
    if is_vertical {
        crate::ui::RevealerTransitionType::SlideUp
    } else {
        crate::ui::RevealerTransitionType::SlideLeft
    }
}

pub struct Group {
    pub base: AModuleBase,
    pub box_: crate::ui::Box,
    pub revealer_box: crate::ui::Box,
    pub leader_revealer_box: crate::ui::Box,
    pub revealer: crate::ui::Revealer,
    pub leader_revealer: crate::ui::Revealer,
    pub is_first_widget: bool,
    pub is_drawer: bool,
    pub click_to_reveal: bool,
    pub hide_leader_when_expanded: bool,
    pub drawer_left_to_right: bool,
    pub always_visible_class: String,
    pub empty_if_drawer_empty: bool,
    pub reveal_delay: i32,
    pub add_class_to_drawer_children: String,

    reveal_timeout_: Option<glib::SourceId>,
    weak_self: Option<Weak<RefCell<Box<dyn IModule>>>>,
    child_widgets: Vec<crate::ui::Widget>,
    /// GTK3 GtkBox children packed at the start/end of `box_`. Visual order
    /// is start children in insertion order followed by end children in
    /// reverse insertion order.
    box_start_children: Vec<crate::ui::Widget>,
    box_end_children: Vec<crate::ui::Widget>,
}

fn children(widget: &crate::ui::Widget) -> Vec<crate::ui::Widget> {
    let mut result = Vec::new();
    let mut current = widget.first_child();
    while let Some(child) = current {
        let next = child.next_sibling();
        result.push(child);
        current = next;
    }
    result
}

fn remove_from_parent(widget: &crate::ui::Widget) {
    if let Some(parent) = widget.parent() {
        if parent.is_type("box") || parent.is_type("widget") {
            crate::ui::Box(parent).remove(widget);
        } else if parent.is_type("revealer") {
            let parent_revealer = crate::ui::Revealer(parent);
            if parent_revealer.child().as_ref() == Some(widget) {
                parent_revealer.set_child(None::<&crate::ui::Widget>);
            }
        }
    }
}

impl Group {
    pub fn new(
        name: &str,
        id: &str,
        config: &serde_json::Value,
        vertical: bool,
    ) -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(Self::new_owned(name, id, config, vertical)))
    }

    /// Owned variant for `Bar`, which stores modules as `Box<dyn IModule>`.
    pub fn new_owned(name: &str, id: &str, config: &serde_json::Value, vertical: bool) -> Self {
        let base = AModuleBase::new(config, name, id, true, false);

        let orientation = if vertical {
            crate::ui::Orientation::Vertical
        } else {
            crate::ui::Orientation::Horizontal
        };

        let box_ = crate::ui::Box::new(orientation, 0);
        let revealer_box = crate::ui::Box::new(orientation, 0);
        let leader_revealer_box = crate::ui::Box::new(orientation, 0);

        box_.set_widget_name(name);
        box_.add_css_class("empty");
        if !id.is_empty() {
            box_.add_css_class(id);
        }

        // default orientation: orthogonal to parent
        let orientation_config = match config.get("orientation") {
            None | Some(serde_json::Value::Null) => "orthogonal",
            Some(serde_json::Value::String(s)) if s.is_empty() => "orthogonal",
            Some(serde_json::Value::String(s)) => s.as_str(),
            Some(_) => "orthogonal",
        };

        match orientation_config {
            "inherit" => {} // keep orientation passed
            "orthogonal" => {
                box_.set_orientation(if vertical {
                    crate::ui::Orientation::Horizontal
                } else {
                    crate::ui::Orientation::Vertical
                });
            }
            "vertical" => box_.set_orientation(crate::ui::Orientation::Vertical),
            "horizontal" => box_.set_orientation(crate::ui::Orientation::Horizontal),
            other => panic!("Invalid orientation value: {other}"),
        }

        let revealer = crate::ui::Revealer::new();
        let leader_revealer = crate::ui::Revealer::new();

        let mut is_drawer = false;
        let mut click_to_reveal = false;
        let mut hide_leader_when_expanded = false;
        let mut drawer_left_to_right = true;
        let mut always_visible_class = String::new();
        let mut empty_if_drawer_empty = false;
        let mut reveal_delay = 0i32;
        let mut add_class_to_drawer_children = String::new();

        if let Some(drawer_config) = config.get("drawer").and_then(|v| v.as_object()) {
            is_drawer = true;

            let transition_duration = drawer_config
                .get("transition-duration")
                .and_then(|v| v.as_i64())
                .map(|n| n as i32)
                .unwrap_or(500);
            add_class_to_drawer_children = drawer_config
                .get("children-class")
                .and_then(|v| v.as_str())
                .unwrap_or("drawer-child")
                .to_string();
            let left_to_right = drawer_config
                .get("transition-left-to-right")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            drawer_left_to_right = left_to_right;
            let reveal_by_default = drawer_config
                .get("reveal-by-default")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            click_to_reveal = drawer_config
                .get("click-to-reveal")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            hide_leader_when_expanded = drawer_config
                .get("hide-leader-when-expanded")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            always_visible_class = drawer_config
                .get("always-visible-class")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            reveal_delay = drawer_config
                .get("reveal-delay")
                .and_then(|v| v.as_i64())
                .map(|n| n as i32)
                .unwrap_or(0);

            let start_expanded = drawer_config
                .get("start-expanded")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            empty_if_drawer_empty = drawer_config
                .get("empty-if-drawer-empty")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            let transition_type = get_preferred_transition_type(vertical);

            revealer.set_transition_type(transition_type);
            revealer.set_transition_duration(transition_duration as u32);
            leader_revealer.set_transition_type(if vertical {
                crate::ui::RevealerTransitionType::SlideDown
            } else {
                crate::ui::RevealerTransitionType::SlideRight
            });
            leader_revealer.set_transition_duration(transition_duration as u32);
            leader_revealer.set_reveal_child(true);
            if (click_to_reveal && reveal_by_default) || start_expanded {
                box_.set_state_flags(crate::ui::StateFlags::PRELIGHT, false);
                box_.add_css_class("expanded");
                revealer.set_reveal_child(true);
            } else {
                revealer.set_reveal_child(false);
            }

            revealer.add_css_class("drawer");
            leader_revealer.add_css_class("drawer-leader");

            revealer.set_child(Some(&revealer_box));
            leader_revealer.set_child(Some(&leader_revealer_box));

            if left_to_right {
                // `box.pack_end(revealer);`
                box_.append(&revealer);
            } else {
                // `box.pack_start(revealer);`
                box_.prepend(&revealer);
            }

            // GTK's child-revealed signal only triggered a tooltip query,
            // which the engine recomputes on every layout pass.
        }

        base.event_box.append(&box_);

        let (box_start_children, box_end_children) = if drawer_left_to_right {
            (Vec::new(), vec![revealer.0.clone()])
        } else {
            (vec![revealer.0.clone()], Vec::new())
        };

        Self {
            base,
            box_,
            revealer_box,
            leader_revealer_box,
            revealer,
            leader_revealer,
            is_first_widget: true,
            is_drawer,
            click_to_reveal,
            hide_leader_when_expanded,
            drawer_left_to_right,
            always_visible_class,
            empty_if_drawer_empty,
            reveal_delay,
            add_class_to_drawer_children,
            reveal_timeout_: None,
            weak_self: None,
            child_widgets: Vec::new(),
            box_start_children,
            box_end_children,
        }
    }

    fn sync_box_order(&self) {
        let mut order: Vec<crate::ui::Widget> = self.box_start_children.clone();
        order.extend(self.box_end_children.iter().rev().cloned());
        let mut previous: Option<crate::ui::Widget> = None;
        for child in order {
            self.box_.reorder_child_after(&child, previous.as_ref());
            previous = Some(child);
        }
    }

    fn box_pack_start(&mut self, widget: &crate::ui::Widget) {
        self.box_start_children.retain(|w| w != widget);
        self.box_end_children.retain(|w| w != widget);
        self.box_start_children.push(widget.clone());
        self.box_.append(widget);
        self.sync_box_order();
    }

    fn box_pack_end(&mut self, widget: &crate::ui::Widget) {
        self.box_start_children.retain(|w| w != widget);
        self.box_end_children.retain(|w| w != widget);
        self.box_end_children.push(widget.clone());
        self.box_.append(widget);
        self.sync_box_order();
    }

    fn box_forget(&mut self, widget: &crate::ui::Widget) {
        self.box_start_children.retain(|w| w != widget);
        self.box_end_children.retain(|w| w != widget);
    }

    pub fn show_group(&mut self) {
        self.box_
            .set_state_flags(crate::ui::StateFlags::PRELIGHT, false);
        self.revealer.set_reveal_child(true);
        if self.hide_leader_when_expanded {
            self.leader_revealer.set_reveal_child(false);
        }
        self.box_.add_css_class("expanded");
    }

    pub fn hide_widget(&mut self, widget: &crate::ui::Widget) {
        if !self.add_class_to_drawer_children.is_empty() {
            widget.add_css_class(&self.add_class_to_drawer_children);
        } else {
            widget.add_css_class("drawer-child");
        }
        self.box_forget(widget);
        remove_from_parent(widget);
        // `revealer_box.pack_start(widget)` — keep insertion order.
        self.revealer_box.append(widget);
    }

    pub fn show_widget(&mut self, widget: &crate::ui::Widget) {
        let cls = if self.add_class_to_drawer_children.is_empty() {
            "drawer-child"
        } else {
            &self.add_class_to_drawer_children
        };
        widget.remove_css_class(cls);
        self.box_forget(widget);
        remove_from_parent(widget);
        self.box_pack_end(widget);
    }

    pub fn hide_current_widget_if_inactive(&mut self) {
        let revealer_widget = self.revealer.0.clone();
        for event_box in children(self.box_.as_ref()) {
            if event_box == revealer_widget {
                continue;
            }
            if !event_box.is_type("box") && !event_box.is_type("widget") {
                continue;
            }
            let container = crate::ui::Box(event_box.clone());
            for the_only_visible in children(container.as_ref()) {
                let has_always = !self.always_visible_class.is_empty()
                    && the_only_visible.has_css_class(&self.always_visible_class);
                if !has_always {
                    self.hide_widget(&event_box);
                }
            }
        }
    }

    pub fn manage_visibility(&mut self, module_widget: &crate::ui::Widget) {
        if self.always_visible_class.is_empty() {
            return;
        }
        let widget = module_widget;
        let container_children = if widget.is_type("box") || widget.is_type("widget") {
            children(widget)
        } else if let Some(child) = widget.first_child() {
            vec![child]
        } else {
            Vec::new()
        };

        for base_element in container_children {
            let has_always = !self.always_visible_class.is_empty()
                && base_element.has_css_class(&self.always_visible_class);
            if has_always {
                if children(self.box_.as_ref()).len() == 2 {
                    self.hide_current_widget_if_inactive();
                }
                self.show_widget(widget);
            } else {
                // Do not hide if it's the only widget + revealer.
                if children(self.box_.as_ref()).len() <= 2 {
                    return;
                }
                self.hide_widget(widget);
            }
        }
    }

    pub fn hide_group(&mut self) {
        if self.hide_leader_when_expanded {
            self.leader_revealer.set_reveal_child(true);
        }
        self.box_.unset_state_flags(crate::ui::StateFlags::PRELIGHT);
        self.revealer.set_reveal_child(false);
        self.box_.remove_css_class("expanded");
    }

    pub fn handle_mouse_enter(&mut self) -> bool {
        if !self.click_to_reveal {
            if self.reveal_delay > 0 {
                if let Some(conn) = self.reveal_timeout_.take() {
                    crate::util::remove_source(conn);
                }
                if let Some(weak) = self.weak_self.clone() {
                    let source = glib::timeout_add_local_once(
                        std::time::Duration::from_millis(
                            u64::from(self.reveal_delay.max(1) as u32),
                        ),
                        move || {
                            if let Some(module) = weak.upgrade() {
                                module.borrow_mut().group_reveal();
                            }
                        },
                    );
                    self.reveal_timeout_ = Some(source);
                } else {
                    self.show_group();
                }
            } else {
                self.show_group();
            }
        }
        false
    }

    pub fn handle_mouse_leave(&mut self, inferior: bool) -> bool {
        if !self.click_to_reveal && !inferior {
            if self.reveal_delay > 0 {
                if let Some(conn) = self.reveal_timeout_.take() {
                    crate::util::remove_source(conn);
                }
            }
            self.hide_group();
        }
        false
    }

    pub fn handle_toggle(&mut self, e: ModuleEvent) -> bool {
        if !self.click_to_reveal || e.button != 1 || e.event_type != Some(EventType::ButtonPress) {
            return false;
        }
        if self.box_.has_css_class("expanded") {
            self.hide_group();
        } else {
            self.show_group();
        }
        true
    }

    pub fn handle_scroll(&mut self, _e: ScrollDir) -> bool {
        // no scroll.
        true
    }

    pub fn update_inner(&mut self) {
        let mut has_visible_child = false;
        let mut has_visible_drawer_child = false;

        if self.is_drawer {
            for rev_child in children(self.revealer_box.as_ref()) {
                if rev_child.is_visible() {
                    has_visible_drawer_child = true;
                    break;
                }
            }
        }

        if self.is_drawer && self.empty_if_drawer_empty {
            has_visible_child = has_visible_drawer_child;
        } else {
            let revealer_widget = self.revealer.0.clone();
            for child in children(self.box_.as_ref()) {
                if child == revealer_widget {
                    if has_visible_drawer_child {
                        has_visible_child = true;
                        break;
                    }
                } else if child.is_visible() {
                    has_visible_child = true;
                    break;
                }
            }
        }

        if has_visible_child {
            self.box_.remove_css_class("empty");
        } else {
            self.box_.add_css_class("empty");
        }
    }

    pub fn get_box(&mut self) -> &crate::ui::Box {
        if self.is_drawer {
            if self.is_first_widget {
                &self.box_
            } else {
                &self.revealer_box
            }
        } else {
            &self.box_
        }
    }

    pub fn add_widget(&mut self, module_widget: &crate::ui::Widget) {
        let widget = module_widget;

        if self.is_drawer && self.is_first_widget && self.hide_leader_when_expanded {
            self.leader_revealer_box.append(widget);
            let leader = self.leader_revealer.0.clone();
            if self.drawer_left_to_right {
                self.box_pack_start(&leader);
            } else {
                self.box_pack_end(&leader);
            }
        } else if !self.is_drawer || self.is_first_widget {
            // `getBox().pack_start(widget)` on the outer group box.
            self.box_pack_start(widget);
        } else {
            // Drawer children: `revealer_box.pack_start(widget)`.
            self.revealer_box.append(widget);
        }

        if self.is_drawer && !self.is_first_widget {
            // `widget.get_style_context()->add_class(add_class_to_drawer_children);`
            let cls = if self.add_class_to_drawer_children.is_empty() {
                "drawer-child".to_string()
            } else {
                self.add_class_to_drawer_children.clone()
            };
            widget.add_css_class(&cls);
        }

        self.is_first_widget = false;
        self.child_widgets.push(widget.clone());
        if let Some(weak) = self.weak_self.clone() {
            wire_child_visible(widget, weak);
        }
        self.update_inner();
    }
}

/// Wires a child widget's visibility changes back to the owning Group,
/// matching GTK's `widget.property_visible().signal_changed()` connection.
fn wire_child_visible(widget: &crate::ui::Widget, weak: Weak<RefCell<Box<dyn IModule>>>) {
    widget.set_visible_changed(move |_| {
        if let Some(rc) = weak.upgrade() {
            if let Ok(mut group) = rc.try_borrow_mut() {
                group.update();
            }
        }
    });
}

/// `addWidget` wiring `property_visible` + `signal_updated`, shared-ownership
/// variant matching upstream (`sigc::mem_fun(*this, &Group::update)`).
pub fn add_widget_shared(rc: &Rc<RefCell<Group>>, module_widget: &crate::ui::Widget) {
    rc.borrow_mut().add_widget(module_widget);

    let weak = Rc::downgrade(rc);
    module_widget.set_visible_changed(move |_| {
        if let Some(rc) = weak.upgrade() {
            rc.borrow_mut().update_inner();
        }
    });
}

impl IModule for Group {
    fn base(&self) -> &AModuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut AModuleBase {
        &mut self.base
    }
    fn update(&mut self) {
        self.update_inner();
        self.base.update();
    }

    fn widget(&self) -> &crate::ui::Widget {
        self.base.event_box.as_ref()
    }

    fn do_action(&mut self, name: &str) {
        let _ = name;
    }
    fn handle_mouse_enter(&mut self) {
        Group::handle_mouse_enter(self);
    }
    fn handle_mouse_leave(&mut self) {
        Group::handle_mouse_leave(self, false);
    }
    fn handle_toggle(&mut self, e: ModuleEvent) -> bool {
        Group::handle_toggle(self, e)
    }
    fn handle_scroll(&mut self, dx: f64, dy: f64, smooth: bool) -> bool {
        let dir = self.base_mut().get_scroll_dir(dx, dy, smooth);
        Group::handle_scroll(self, dir)
    }
    fn post_attach(&mut self, weak: Weak<RefCell<Box<dyn IModule>>>) {
        self.weak_self = Some(weak.clone());
        for widget in &self.child_widgets {
            wire_child_visible(widget, weak.clone());
        }
    }

    fn manage_visibility(&mut self, widget: &crate::ui::Widget) {
        Group::manage_visibility(self, widget);
    }

    fn group_reveal(&mut self) {
        self.show_group();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn children_keep_config_order() {
        let _window = crate::ui::Window::new();
        let mut group = Group::new_owned("test-group", "", &serde_json::json!({}), false);
        let a = crate::ui::Label::new(Some("a"));
        let b = crate::ui::Label::new(Some("b"));
        let c = crate::ui::Label::new(Some("c"));
        group.add_widget(a.inner());
        group.add_widget(b.inner());
        group.add_widget(c.inner());
        let labels: Vec<String> = group
            .box_
            .children()
            .into_iter()
            .map(|child| crate::ui::Label(child).label())
            .collect();
        assert_eq!(labels, ["a", "b", "c"]);
    }
}
