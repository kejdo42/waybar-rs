//! Engine demo: gradients, Pango markup, hover transitions and a keyframe
//! animation on a real X11 dock window.
//!
//! Run with `cargo run --bin demo` on `DISPLAY=:0`. Hover the clock to see
//! the 400 ms color transition; the battery pulses indefinitely.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use waybar_engine::css::animation::NodeAnimationState;
use waybar_engine::css::preprocess::preprocess;
use waybar_engine::css::selector::{Matcher, StyleRule, cascade, parse_stylesheet_with_keyframes};
use waybar_engine::css::style::ComputedStyle;
use waybar_engine::dom::{Axis, Dom, NodeId, PseudoState};
use waybar_engine::render::render;
use waybar_engine::surface::x11::X11Surface;
use waybar_engine::surface::{Surface, UiEvent};
use waybar_engine::text::TextEngine;

const STYLE: &str = r#"
window#waybar {
  background: linear-gradient(90deg, #1e1e2e 0%, #313244 45%, #1e1e2e 100%);
  color: #cdd6f4;
  font-size: 14px;
  padding: 4px 8px;
  border-radius: 12px;
}
box.modules-left, box.modules-center, box.modules-right {
  background-color: #313244;
  border-radius: 6px;
  padding: 2px 8px;
  margin: 0 4px;
}
#clock {
  background-color: #45475a;
  border-radius: 6px;
  padding: 0 8px;
  transition: background-color 0.4s ease, color 0.4s ease;
}
#clock:hover {
  background-color: #89b4fa;
  color: #1e1e2e;
}
#battery {
  color: #a6e3a1;
  padding: 0 6px;
  border-radius: 4px;
  animation: pulse 1.2s ease-in-out infinite alternate;
}
@keyframes pulse {
  from { background-color: #1e1e2e; }
  to { background-color: #f38ba8; }
}
#custom-markup {
  padding: 0 6px;
}
#center {
  flex-grow: 1;
}
"#;

fn cascade_all(
    dom: &Dom,
    rules: &[StyleRule],
    matcher: &mut Matcher,
    base: &mut HashMap<NodeId, ComputedStyle>,
) {
    for id in dom.traverse() {
        let parent = dom
            .node(id)
            .and_then(|node| node.parent)
            .and_then(|parent| base.get(&parent).cloned());
        let style = cascade(dom, rules, matcher, id, parent.as_ref());
        base.insert(id, style);
    }
}

fn update_hover(dom: &mut Dom, x: f64, y: f64) -> bool {
    let mut changed = false;
    for id in dom.traverse() {
        let inside = dom
            .node(id)
            .and_then(|node| node.layout)
            .is_some_and(|rect| {
                x >= f64::from(rect.x)
                    && x < f64::from(rect.x + rect.width)
                    && y >= f64::from(rect.y)
                    && y < f64::from(rect.y + rect.height)
            });
        let hovered = dom
            .node(id)
            .is_some_and(|node| node.pseudo.contains(PseudoState::HOVER));
        if hovered != inside {
            dom.set_pseudo(id, PseudoState::HOVER, inside);
            changed = true;
        }
    }
    changed
}

fn main() -> anyhow::Result<()> {
    let mut dom = Dom::new();
    let root = dom.create_node("window");
    dom.set_id(root, "waybar");
    dom.add_class(root, "top");
    dom.set_root(root);

    let left = dom.create_node("box");
    dom.set_id(left, "left");
    dom.add_class(left, "modules-left");
    dom.set_axis(left, Axis::Horizontal);
    dom.append_child(root, left);

    let center = dom.create_node("box");
    dom.set_id(center, "center");
    dom.add_class(center, "modules-center");
    dom.set_axis(center, Axis::Horizontal);
    dom.node_mut(center).unwrap().style.flex_grow = 1.0;
    dom.append_child(root, center);

    let right = dom.create_node("box");
    dom.set_id(right, "right");
    dom.add_class(right, "modules-right");
    dom.set_axis(right, Axis::Horizontal);
    dom.append_child(root, right);

    let clock = dom.create_node("label");
    dom.set_id(clock, "clock");
    dom.add_class(clock, "module");
    dom.set_markup(
        clock,
        "<span foreground='#f9e2af' weight='bold'>12:34</span> <span foreground='#89b4fa'>MSK</span>",
    );
    dom.append_child(center, clock);

    let markup = dom.create_node("label");
    dom.set_id(markup, "custom-markup");
    dom.add_class(markup, "module");
    dom.set_markup(
        markup,
        "up <span foreground='#a6e3a1' weight='bold'>42d</span> · <span foreground='#f38ba8' size='90%'>~</span>",
    );
    dom.append_child(left, markup);

    let battery = dom.create_node("label");
    dom.set_id(battery, "battery");
    dom.add_class(battery, "module");
    dom.set_markup(battery, "<span weight='bold'>98%</span>");
    dom.append_child(right, battery);

    let css = preprocess(STYLE, std::path::Path::new("."))?;
    let (rules, keyframes) = parse_stylesheet_with_keyframes(&css);
    eprintln!("rules: {}", rules.len());
    for rule in &rules {
        eprintln!("rule decls: {:?}", rule.declarations);
    }
    let mut matcher = Matcher::new();
    let mut base: HashMap<NodeId, ComputedStyle> = HashMap::new();
    cascade_all(&dom, &rules, &mut matcher, &mut base);
    for (id, style) in &base {
        if let Some(node) = dom.node_mut(*id) {
            node.style = style.clone();
        }
    }

    let mut text = TextEngine::new();
    let mut surface = X11Surface::new(800, 32)?;
    let (mut width, mut height) = surface.size();
    waybar_engine::layout::compute(&mut dom, (width as f32, height as f32), &mut text)?;

    eprintln!(
        "root style: bg={:?} images={} opacity={} layout={:?}",
        base[&root].background_color,
        base[&root].background_images.len(),
        base[&root].opacity,
        dom.node(root).and_then(|n| n.layout)
    );
    let mut states: HashMap<NodeId, NodeAnimationState> = HashMap::new();
    let mut dirty = true;
    let mut animating = true;
    let start = Instant::now();

    loop {
        let now = start.elapsed().as_secs_f64();
        if dirty || animating {
            for id in dom.traverse() {
                let Some(base_style) = base.get(&id).cloned() else {
                    continue;
                };
                let state = states.entry(id).or_default();
                state.update(&base_style, &keyframes, now);
                if let Some(node) = dom.node_mut(id) {
                    node.style = state.animated().clone();
                }
            }
            if dirty {
                waybar_engine::layout::compute(&mut dom, (width as f32, height as f32), &mut text)?;
            }
            if let Some(pixmap) = render(&dom, width, height, &mut text) {
                surface.present(&pixmap);
            }
            dirty = false;
            animating = states
                .values()
                .any(|state| state.needs_frame(&keyframes, now));
        }

        let timeout = if animating {
            Duration::from_millis(16)
        } else {
            Duration::from_millis(500)
        };
        match surface.next_event_timeout(timeout) {
            Some(UiEvent::Resize(new_width, new_height)) => {
                width = new_width;
                height = new_height;
                dirty = true;
            }
            Some(UiEvent::Expose) => dirty = true,
            Some(UiEvent::PointerMove { x, y }) => {
                if update_hover(&mut dom, x, y) {
                    cascade_all(&dom, &rules, &mut matcher, &mut base);
                    dirty = true;
                }
            }
            Some(UiEvent::Close) => break,
            _ => {}
        }
    }
    Ok(())
}
