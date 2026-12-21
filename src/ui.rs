//! UI runtime backed by `waybar-engine` — replaces GTK4 for the bar.
//!
//! Widgets are handles to nodes in a per-window DOM arena. Stylesheets are
//! parsed by the engine (GTK-CSS preprocessor + selectors), layout runs on
//! taffy, and painting goes through tiny-skia into an X11 surface. The small
//! widget API mirrors the GTK4 surface Waybar modules already use, so module
//! code stays close to the upstream port while rendering has no GTK/GDK
//! dependency.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use waybar_engine::css::animation::{KeyframesSet, NodeAnimationState};
use waybar_engine::css::preprocess;
use waybar_engine::css::selector::{
    cascade, has_matching_rule, parse_stylesheet_with_keyframes, Matcher, StyleRule,
};
pub use waybar_engine::css::style::Align;
use waybar_engine::css::style::{ComputedStyle, Display};
use waybar_engine::dom::{
    Axis, Dom, Justify as DomJustify, LayoutRect, NodeId, PseudoState, SliderData, SliderPartStyle,
};
pub use waybar_engine::icon::IconTheme;
use waybar_engine::image::{ImageCache, ImageSource};
use waybar_engine::layout;
use waybar_engine::render::{render_with_images_reuse, FramePixmap};
use waybar_engine::surface::wayland::{
    WaylandLayer, WaylandLayerConfig, WaylandPosition, WaylandSurface, WaylandSurfaceOptions,
};
use waybar_engine::surface::x11::X11Surface;
use waybar_engine::surface::{Surface, UiEvent};
use waybar_engine::text::{FontSpec, TextEngine};

pub use glib;

thread_local! {
    static CURRENT_DOC: RefCell<Option<Weak<UiDoc>>> = const { RefCell::new(None) };
}

/// Runs `f` with `doc` as the document new widgets are created in.
pub fn with_current<R>(doc: Rc<UiDoc>, f: impl FnOnce() -> R) -> R {
    let previous = CURRENT_DOC.with(|slot| slot.replace(Some(Rc::downgrade(&doc))));
    let result = f();
    CURRENT_DOC.with(|slot| {
        *slot.borrow_mut() = previous;
    });
    result
}

fn current_doc() -> Rc<UiDoc> {
    if let Some(doc) = CURRENT_DOC.with(|slot| slot.borrow().as_ref().and_then(Weak::upgrade)) {
        return doc;
    }
    let (doc, _root) = UiDoc::new_window();
    CURRENT_DOC.with(|slot| {
        *slot.borrow_mut() = Some(Rc::downgrade(&doc));
    });
    doc
}

type PressCb = Rc<dyn Fn(&Widget, u32, i32, f64, f64) -> bool>;
type ReleaseCb = Rc<dyn Fn(&Widget, u32, f64, f64)>;
type ScrollCb = Rc<dyn Fn(&Widget, f64, f64, f64, f64) -> bool>;
type PointerCb = Rc<dyn Fn(&Widget, f64, f64)>;
type SimpleCb = Rc<dyn Fn(&Widget)>;
type ValueCb = Rc<dyn Fn(&Widget, f64)>;
type MenuActivateCb = Rc<dyn Fn(i32)>;

/// Fallback appearance for popup menus when the user stylesheet has no
/// `menu` rules (GTK normally supplies these through the system theme).
const MENU_POPUP_CSS: &str = r#"
menu {
  background-color: #1e1e2e;
  color: #cdd6f4;
  border: 1px solid #45475a;
  border-radius: 6px;
  padding: 4px 0;
  min-width: 180px;
}
menu menuitem {
  padding: 6px 12px;
  color: #cdd6f4;
}
menu menuitem:hover {
  background-color: #313244;
}
menu menuitem.submenu {
  padding-left: 28px;
}
menu menuitem.disabled,
menu menuitem.disabled label {
  color: #6c7086;
}
menu separator {
  background-color: #45475a;
  height: 1px;
  min-height: 1px;
  margin: 4px 8px;
}
"#;

/// Parking position for persistent override-redirect popup windows. It is
/// fully outside the screen so the mapped-but-idle window is invisible.
fn popup_offscreen_origin(screen_size: (u32, u32)) -> (i32, i32) {
    let width = if screen_size.0 == 0 {
        1920
    } else {
        screen_size.0
    };
    (width.min(32_000) as i32 + 64, 64)
}

/// For a full-height vertical bar on a monitor edge, returns `Some(true)` for
/// the left edge and `Some(false)` for the right edge. Horizontal and
/// non-edge bars return `None`.
fn vertical_bar_side(
    origin: (i32, i32),
    window_size: (u32, u32),
    monitor: (i64, i64, i64, i64),
) -> Option<bool> {
    let (mx, _my, mw, mh) = monitor;
    let bar_w = i64::from(window_size.0);
    let bar_h = i64::from(window_size.1);
    // Vertical bars are narrow and span most of the output height, possibly
    // inset by configured margins.
    if bar_w >= mw / 2 || bar_h * 4 < mh * 3 {
        return None;
    }
    Some(i64::from(origin.0) + bar_w / 2 < mx + mw / 2)
}

#[derive(Default)]
struct Handlers {
    press: Vec<PressCb>,
    release: Vec<ReleaseCb>,
    click: Vec<SimpleCb>,
    scroll_capture: Vec<ScrollCb>,
    scroll: Vec<ScrollCb>,
    enter: Vec<SimpleCb>,
    leave: Vec<SimpleCb>,
    motion: Vec<PointerCb>,
    visible_changed: Vec<SimpleCb>,
    value_changed: Vec<ValueCb>,
}

struct DocState {
    dom: Dom,
    root: NodeId,
    css_source: String,
    rules: Vec<StyleRule>,
    keyframes: KeyframesSet,
    matcher: Matcher,
    text: Rc<RefCell<TextEngine>>,
    images: ImageCache,
    icons: IconTheme,
    base_styles: HashMap<NodeId, ComputedStyle>,
    style_epoch: u64,
    styled_epoch: u64,
    last_trim: Instant,
    animations: HashMap<NodeId, NodeAnimationState>,
    manual_opacity: HashMap<NodeId, f32>,
    dirty: bool,
    animating: bool,
    started: Instant,
    surface: Option<std::boxed::Box<dyn Surface>>,
    size: (u32, u32),
    pixmap: Option<FramePixmap>,
    window_origin: (i32, i32),
    handlers: HashMap<NodeId, Handlers>,
    tooltips: HashMap<NodeId, String>,
    plain_tooltips: HashMap<NodeId, String>,
    custom_tooltips: HashMap<NodeId, NodeId>,
    hover_path: Vec<NodeId>,
    press_path: Vec<NodeId>,
    state_flags: HashMap<NodeId, StateFlags>,
    monitor_rect: Option<(i32, i32, u32, u32)>,
    output_name: String,
    layer_config: Option<WaylandLayerConfig>,
    last_clicks: HashMap<NodeId, (u32, Instant, u32)>,
    active_slider: Option<NodeId>,
    pointer: (f64, f64),
    pointer_inside: bool,
    idle_scheduled: bool,
    frame_scheduled: bool,
    fd_source: Option<glib::SourceId>,
    close_requested: bool,
    close_callbacks: Vec<SimpleCb>,
    screen_size: (u32, u32),
    tooltip_source: Option<glib::SourceId>,
    tooltip_target: Option<NodeId>,
    tooltip_popup: Option<Rc<UiDoc>>,
    menu_popup: Option<Rc<UiDoc>>,
    menu_leave_dismiss: Option<glib::SourceId>,
    cursors: HashMap<NodeId, String>,
    current_cursor: String,
    closed: bool,
    hidden: bool,
    dismiss_on_press_outside: bool,
    popup_owner: Option<Weak<UiDoc>>,
}

/// Per-window UI document + X11 surface + event loop integration.
pub struct UiDoc {
    state: RefCell<DocState>,
}

impl Drop for UiDoc {
    fn drop(&mut self) {
        let state = self.state.get_mut();
        if let Some(source) = state.fd_source.take() {
            crate::util::remove_source(source);
        }
        if let Some(source) = state.tooltip_source.take() {
            crate::util::remove_source(source);
        }
        if let Some(popup) = state.tooltip_popup.take() {
            popup.close_overlay();
        }
        if let Some(source) = state.menu_leave_dismiss.take() {
            crate::util::remove_source(source);
        }
        if let Some(popup) = state.menu_popup.take() {
            popup.close_overlay();
        }
    }
}

fn dump_dom_tree(dom: &Dom, node_id: Option<NodeId>, depth: usize) {
    let Some(node_id) = node_id else {
        return;
    };
    let Some(node) = dom.node(node_id) else {
        return;
    };
    let indent = "  ".repeat(depth);
    let rect = node
        .layout
        .map(|r| format!("({:.1},{:.1} {:.1}x{:.1})", r.x, r.y, r.width, r.height))
        .unwrap_or_else(|| "(none)".to_string());
    let text = if node.text.is_empty() {
        String::new()
    } else {
        format!(
            " text={:?}{}",
            node.text,
            if node.markup { " markup" } else { "" }
        )
    };
    let image = if let Some(source) = &node.image {
        let desc = match source {
            ImageSource::File(path) => format!("file:{}", path.display()),
            ImageSource::Data { key, .. } => format!("data:{key}"),
            ImageSource::Pixels {
                key, width, height, ..
            } => {
                format!("pixels:{key}:{width}x{height}")
            }
        };
        format!(
            " image={desc} size={:?} recolor={}",
            node.image_size, node.image_recolor
        )
    } else {
        String::new()
    };
    eprintln!(
        "{indent}{} id={:?} cls={:?} pseudo={:?} vis={} rect={rect} bg={:?} fg={:?} font={}px/{} spacing={} text_align={:?}{text}{image}",
        node.tag,
        node.id,
        node.classes,
        node.pseudo,
        node.visible,
        node.style.background_color,
        node.style.color,
        node.style.font_size,
        node.style.font_weight,
        node.spacing,
        node.style.text_align,
    );
    for child in &node.children {
        dump_dom_tree(dom, Some(*child), depth + 1);
    }
}

/// Copies the resolved styles of the synthetic GTK slider subnodes
/// (`scale > trough > highlight|slider`) onto the scale node's SliderData.
/// The nodes are real DOM children (so descendant selectors match); highlight
/// and slider stay hidden so only the renderer paints them.
fn sync_slider_parts(dom: &mut Dom, rules: &[StyleRule], matcher: &mut Matcher, order: &[NodeId]) {
    for id in order {
        let Some(node) = dom.node(*id) else { continue };
        if node.slider.is_none() {
            continue;
        }
        let Some(trough_id) = node
            .children
            .iter()
            .copied()
            .find(|child| dom.node(*child).is_some_and(|n| n.tag == "trough"))
        else {
            continue;
        };
        let children = dom
            .node(trough_id)
            .map(|node| node.children.clone())
            .unwrap_or_default();
        let highlight_id = children
            .iter()
            .copied()
            .find(|child| dom.node(*child).is_some_and(|n| n.tag == "highlight"));
        let knob_id = children
            .iter()
            .copied()
            .find(|child| dom.node(*child).is_some_and(|n| n.tag == "slider"));
        let part = |dom: &Dom, matcher: &mut Matcher, child: Option<NodeId>| {
            let child = child?;
            let style = dom.node(child)?.style.clone();
            let matched = has_matching_rule(dom, rules, matcher, child);
            Some(SliderPartStyle { style, matched })
        };
        let trough_style = part(dom, matcher, Some(trough_id));
        let highlight_style = part(dom, matcher, highlight_id);
        let knob_style = part(dom, matcher, knob_id);
        if let Some(node) = dom.node_mut(*id) {
            if let Some(slider) = node.slider.as_mut() {
                slider.trough_style = trough_style;
                slider.highlight_style = highlight_style;
                slider.knob_style = knob_style;
            }
        }
    }
}

impl UiDoc {
    pub fn new_window() -> (Rc<Self>, NodeId) {
        Self::new_window_with_text(Rc::new(RefCell::new(TextEngine::new())))
    }

    fn new_window_with_text(text: Rc<RefCell<TextEngine>>) -> (Rc<Self>, NodeId) {
        let mut dom = Dom::new();
        let root = dom.create_node("window");
        dom.set_root(root);
        dom.set_id(root, "waybar");
        let state = DocState {
            dom,
            root,
            css_source: String::new(),
            rules: Vec::new(),
            keyframes: KeyframesSet::default(),
            matcher: Matcher::new(),
            text,
            images: ImageCache::new(),
            icons: IconTheme::new(),
            base_styles: HashMap::new(),
            style_epoch: 1,
            styled_epoch: 0,
            last_trim: Instant::now(),
            animations: HashMap::new(),
            manual_opacity: HashMap::new(),
            dirty: true,
            animating: false,
            started: Instant::now(),
            surface: None,
            size: (0, 0),
            pixmap: None,
            window_origin: (0, 0),
            handlers: HashMap::new(),
            tooltips: HashMap::new(),
            plain_tooltips: HashMap::new(),
            custom_tooltips: HashMap::new(),
            hover_path: Vec::new(),
            press_path: Vec::new(),
            state_flags: HashMap::new(),
            monitor_rect: None,
            output_name: String::new(),
            layer_config: None,
            last_clicks: HashMap::new(),
            active_slider: None,
            pointer: (0.0, 0.0),
            pointer_inside: false,
            idle_scheduled: false,
            frame_scheduled: false,
            fd_source: None,
            close_requested: false,
            close_callbacks: Vec::new(),
            screen_size: (0, 0),
            tooltip_source: None,
            tooltip_target: None,
            tooltip_popup: None,
            menu_popup: None,
            menu_leave_dismiss: None,
            cursors: HashMap::new(),
            current_cursor: "default".to_string(),
            closed: false,
            hidden: false,
            dismiss_on_press_outside: false,
            popup_owner: None,
        };
        let doc = Rc::new(Self {
            state: RefCell::new(state),
        });
        (doc, root)
    }

    pub fn root_id(&self) -> NodeId {
        self.state.borrow().root
    }

    /// Parses and installs a stylesheet (GTK CSS preprocessor, imports
    /// relative to `base_dir`).
    pub fn set_stylesheet(&self, css: &str, base_dir: &Path) {
        match preprocess::preprocess(css, base_dir) {
            Ok(processed) => {
                let (rules, keyframes) = parse_stylesheet_with_keyframes(&processed);
                let (menu_popup, tooltip_popup) = {
                    let mut state = self.state.borrow_mut();
                    state.css_source = processed.clone();
                    state.rules = rules;
                    state.keyframes = keyframes;
                    state.style_epoch = state.style_epoch.wrapping_add(1);
                    state.dirty = true;
                    (state.menu_popup.clone(), state.tooltip_popup.clone())
                };
                if let Some(popup) = menu_popup {
                    popup.update_popup_stylesheet(&processed);
                }
                if let Some(popup) = tooltip_popup {
                    popup.update_popup_stylesheet(&processed);
                }
            }
            Err(error) => {
                log::error!("Failed to preprocess stylesheet: {error}");
            }
        }
    }

    fn invalidate_style(&self) {
        let mut state = self.state.borrow_mut();
        state.style_epoch = state.style_epoch.wrapping_add(1);
    }

    pub fn css_source(&self) -> String {
        self.state.borrow().css_source.clone()
    }

    pub fn has_class_in_css(&self, name: &str) -> bool {
        let state = self.state.borrow();
        state.css_source.contains(&format!(".{name}"))
    }

    pub fn attach_surface(self: &Rc<Self>, surface: impl Surface + 'static) {
        self.attach_surface_boxed(std::boxed::Box::new(surface));
    }

    fn attach_surface_boxed(self: &Rc<Self>, surface: std::boxed::Box<dyn Surface>) {
        let size = surface.size();
        let screen_size = surface.screen_size();
        let fd = surface.raw_fd();
        {
            let mut state = self.state.borrow_mut();
            if let Some(source) = state.fd_source.take() {
                crate::util::remove_source(source);
            }
            state.surface = Some(surface);
            state.size = size;
            state.screen_size = screen_size;
            state.dirty = true;
        }
        let weak = Rc::downgrade(self);
        let source = glib::source::unix_fd_add_local(
            fd,
            glib::IOCondition::IN | glib::IOCondition::HUP | glib::IOCondition::ERR,
            move |_, cond| {
                let Some(doc) = weak.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                doc.handle_surface_events();
                if cond.intersects(glib::IOCondition::ERR | glib::IOCondition::HUP) {
                    let mut state = doc.state.borrow_mut();
                    state.fd_source = None;
                    state.surface = None;
                    state.closed = true;
                    return glib::ControlFlow::Break;
                }
                glib::ControlFlow::Continue
            },
        );
        self.state.borrow_mut().fd_source = Some(source);
        self.mark_dirty();
    }

    pub fn surface_size(&self) -> (u32, u32) {
        self.state.borrow().size
    }

    /// Measures the natural height of an already-cascaded bar DOM at a fixed
    /// surface width (including root CSS margins).
    pub fn natural_height_for_width(&self, width: u32) -> u32 {
        let mut state = self.state.borrow_mut();
        let text = Rc::clone(&state.text);
        let mut text = text.borrow_mut();
        match waybar_engine::layout::compute_fixed_width(&mut state.dom, width as f32, &mut text) {
            Ok((_width, height)) => height.ceil().max(1.0) as u32,
            Err(error) => {
                log::debug!("natural height layout failed: {error}");
                0
            }
        }
    }

    /// Returns thickness growth needed when laid-out content overflows the
    /// current surface (vertical width, horizontal height). Scans existing
    /// layout rectangles and also checks text leaves whose content box was
    /// squeezed by padding/borders: Taffy can shrink a label to the surface
    /// size even when its line box plus padding needs more room, which would
    /// otherwise leave the text clipped or completely undrawn.
    pub fn content_overflow(&self) -> (Option<u32>, Option<u32>) {
        let state = self.state.borrow();
        let (surface_w, surface_h) = state.size;
        let text = Rc::clone(&state.text);
        let mut text = text.borrow_mut();
        let mut max_right = 0.0f32;
        let mut max_bottom = 0.0f32;
        for id in state.dom.traverse() {
            let Some(node) = state.dom.node(id) else {
                continue;
            };
            if !node.visible || node.style.display == Display::None {
                continue;
            }
            if let Some(rect) = node.layout {
                max_right = max_right.max(rect.x + rect.width);
                max_bottom = max_bottom.max(rect.y + rect.height);
                if !node.text.is_empty()
                    && node.style.font_size.is_finite()
                    && node.style.font_size > 0.0
                {
                    let font = FontSpec::from_style(&node.style);
                    let (mut natural_w, mut natural_h) = if node.markup {
                        text.measure_markup_styled(
                            &node.text,
                            node.style.font_size,
                            100_000.0,
                            &font,
                        )
                    } else {
                        text.measure_styled(&node.text, node.style.font_size, 100_000.0, &font)
                    };
                    if node.fit_height {
                        natural_h = natural_h.min(node.style.font_size * 1.2);
                    }
                    if matches!(node.rotate, 90 | 270) {
                        std::mem::swap(&mut natural_w, &mut natural_h);
                    }
                    let borders = node.style.border_widths();
                    let padding = node.style.padding;
                    let required_w =
                        natural_w + borders.left + borders.right + padding.left + padding.right;
                    let required_h =
                        natural_h + borders.top + borders.bottom + padding.top + padding.bottom;
                    // Ellipsized/shrink-to-height labels are allowed to trade
                    // text for space instead of growing the dock forever.
                    if !node.ellipsize && !node.fit_height && node.max_width_chars.is_none() {
                        max_right = max_right.max(rect.x + required_w);
                    }
                    if !node.fit_height {
                        max_bottom = max_bottom.max(rect.y + required_h);
                    }
                }
            }
        }
        let need_w = (max_right > surface_w as f32 + 0.5).then(|| max_right.ceil() as u32);
        let need_h = (max_bottom > surface_h as f32 + 0.5).then(|| max_bottom.ceil() as u32);
        (need_w, need_h)
    }

    /// Measures the natural width of an already-cascaded bar DOM at a fixed
    /// surface height (including root CSS margins); used by vertical bars.
    pub fn natural_width_for_height(&self, height: u32) -> u32 {
        let mut state = self.state.borrow_mut();
        let text = Rc::clone(&state.text);
        let mut text = text.borrow_mut();
        match waybar_engine::layout::compute_fixed_height(&mut state.dom, height as f32, &mut text)
        {
            Ok((width, _height)) => width.ceil().max(1.0) as u32,
            Err(error) => {
                log::debug!("natural width layout failed: {error}");
                0
            }
        }
    }

    pub fn window_origin(&self) -> (i32, i32) {
        self.state.borrow().window_origin
    }

    pub fn set_monitor_rect(&self, x: i32, y: i32, width: u32, height: u32) {
        self.state.borrow_mut().monitor_rect = Some((x, y, width.max(1), height.max(1)));
    }

    pub fn set_window_origin(&self, x: i32, y: i32) {
        self.state.borrow_mut().window_origin = (x, y);
    }

    pub fn set_geometry(self: &Rc<Self>, x: i32, y: i32, width: u32, height: u32) {
        let mut state = self.state.borrow_mut();
        state.window_origin = (x, y);
        if let Some(surface) = state.surface.as_mut() {
            surface.set_geometry(x, y, width, height);
            state.size = surface.size();
        }
        state.dirty = true;
        drop(state);
        self.mark_dirty();
    }

    pub fn set_surface_visible(&self, visible: bool) {
        if let Some(surface) = self.state.borrow_mut().surface.as_mut() {
            surface.set_visible(visible)
        }
    }

    pub fn grab_pointer(&self) -> bool {
        self.state
            .borrow()
            .surface
            .as_ref()
            .is_some_and(|surface| surface.grab_pointer())
    }

    pub fn grab_keyboard(&self) -> bool {
        self.state
            .borrow()
            .surface
            .as_ref()
            .is_some_and(|surface| surface.grab_keyboard())
    }

    /// Presents the already-rendered frame without re-laying out or painting;
    /// used right after mapping a popup so it never flashes empty.
    pub fn present_cached(&self) {
        let mut state = self.state.borrow_mut();
        let DocState {
            surface, pixmap, ..
        } = &mut *state;
        if let (Some(surface), Some(pixmap)) = (surface.as_mut(), pixmap.as_ref()) {
            surface.present(pixmap);
        }
    }

    pub fn set_strut(&self, strut: [u32; 4], partial: [u32; 12]) {
        if let Some(surface) = self.state.borrow_mut().surface.as_mut() {
            surface.set_strut(strut, partial);
        }
    }

    pub fn set_input_passthrough(&self, passthrough: bool) {
        if let Some(surface) = self.state.borrow_mut().surface.as_mut() {
            surface.set_input_passthrough(passthrough);
        }
    }

    pub fn set_stack_above(&self, above: bool) {
        if let Some(surface) = self.state.borrow_mut().surface.as_mut() {
            surface.set_stack_above(above);
        }
    }

    pub fn set_title(&self, title: &str) {
        if let Some(surface) = self.state.borrow_mut().surface.as_mut() {
            surface.set_title(title);
        }
    }

    pub fn window_id(&self) -> Option<u32> {
        self.state
            .borrow()
            .surface
            .as_ref()
            .map(|surface| surface.window_id())
    }

    pub fn is_surface_mapped(&self) -> bool {
        self.state
            .borrow()
            .surface
            .as_ref()
            .is_some_and(|surface| surface.is_mapped())
    }

    pub fn configure_layer(&self, config: &WaylandLayerConfig) {
        let mut state = self.state.borrow_mut();
        state.layer_config = Some(config.clone());
        if let Some(surface) = state.surface.as_mut() {
            surface.configure_layer(config);
        }
    }

    pub fn set_output_name(&self, name: &str) {
        self.state.borrow_mut().output_name = name.to_string();
    }

    fn destroy_node(self: &Rc<Self>, id: NodeId) {
        let tooltip_target_removed = {
            let mut state = self.state.borrow_mut();
            let removed = state.dom.remove(id);
            if removed.is_empty() {
                return;
            }
            for node in &removed {
                state.handlers.remove(node);
                state.tooltips.remove(node);
                state.plain_tooltips.remove(node);
                state.custom_tooltips.remove(node);
                state.last_clicks.remove(node);
                state.manual_opacity.remove(node);
                state.animations.remove(node);
                state.cursors.remove(node);
                state.state_flags.remove(node);
                if state.active_slider == Some(*node) {
                    state.active_slider = None;
                }
            }
            state
                .custom_tooltips
                .retain(|_, content| !removed.contains(content));
            state.hover_path.retain(|node| !removed.contains(node));
            state.press_path.retain(|node| !removed.contains(node));
            let target_removed = state
                .tooltip_target
                .is_some_and(|target| removed.contains(&target));
            state.style_epoch = state.style_epoch.wrapping_add(1);
            state.dirty = true;
            target_removed
        };
        self.refresh_custom_tooltip_for_content(id);
        if tooltip_target_removed {
            self.dismiss_tooltip();
        }
        self.mark_dirty();
    }

    pub fn mark_dirty(self: &Rc<Self>) {
        let should_schedule = {
            let mut state = self.state.borrow_mut();
            if state.closed || state.hidden {
                return;
            }
            state.dirty = true;
            if state.idle_scheduled || state.surface.is_none() {
                false
            } else {
                state.idle_scheduled = true;
                true
            }
        };
        if should_schedule {
            let doc = Rc::clone(self);
            glib::idle_add_local_once(move || {
                doc.render_from_idle();
            });
        }
    }

    fn render_from_idle(self: &Rc<Self>) {
        let should_render = {
            let mut state = self.state.borrow_mut();
            state.idle_scheduled = false;
            !state.closed && !state.hidden && state.dirty
        };
        if should_render {
            self.render_now();
        }
    }

    fn frame_tick(self: &Rc<Self>) {
        let hidden = {
            let mut state = self.state.borrow_mut();
            state.frame_scheduled = false;
            state.closed || state.hidden
        };
        if !hidden {
            self.render_now();
        }
    }

    /// Applies cascade + animations + layout + paint + present.
    pub fn render_now(self: &Rc<Self>) {
        let schedule_frame = {
            let mut state = self.state.borrow_mut();
            if state.closed || state.hidden || state.surface.is_none() {
                return;
            }
            let (width, height) = {
                let surface = state.surface.as_ref().expect("checked above");
                surface.size()
            };
            state.size = (width, height);
            let now = state.started.elapsed().as_secs_f64();
            let render_started = Instant::now();
            let debug_anim = std::env::var_os("WAYBAR_DEBUG_ANIM").is_some();
            let debug_render = std::env::var_os("WAYBAR_DEBUG_RENDER").is_some();
            let doc = &mut *state;
            let cascade_started = Instant::now();

            // Only re-cascade when classes/structure/state or the stylesheet
            // changed (or an animation is running). Plain text/value updates
            // leave every computed style valid, so the 1 Hz clock/CPU refresh
            // skips the cascade and its per-node style allocations entirely.
            let mut animating = doc.animating;
            if doc.style_epoch != doc.styled_epoch || doc.animating {
                doc.base_styles.clear();
                let order = doc.dom.traverse();
                for id in &order {
                    let id = *id;
                    let parent = doc.dom.node(id).and_then(|node| node.parent);
                    let style = {
                        let parent_style = parent.and_then(|parent| doc.base_styles.get(&parent));
                        cascade(&doc.dom, &doc.rules, &mut doc.matcher, id, parent_style)
                    };
                    doc.base_styles.insert(id, style);
                }
                animating = false;
                for id in &order {
                    let id = *id;
                    let Some(base) = doc.base_styles.remove(&id) else {
                        continue;
                    };
                    let has_animation_rules =
                        !base.transitions.is_empty() || !base.animations.is_empty();
                    let mut style = base;
                    if has_animation_rules || doc.animations.contains_key(&id) {
                        let needs_anim_frame;
                        {
                            let anim_state = doc.animations.entry(id).or_default();
                            anim_state.update(&style, &doc.keyframes, now);
                            needs_anim_frame = anim_state.needs_frame(&doc.keyframes, now);
                        }
                        if needs_anim_frame {
                            animating = true;
                            if debug_anim {
                                let tag = doc.dom.node(id).map(|node| node.tag).unwrap_or("?");
                                let node_id = doc.dom.node(id).and_then(|node| node.id.clone());
                                let anim_state = doc.animations.get(&id);
                                log::info!(
                                    "needs_frame: {tag} id={node_id:?} transitions={} bg={:?}->{:?}",
                                    style.transitions.len(),
                                    style.background_color,
                                    anim_state.map(|s| s.animated().background_color),
                                );
                            }
                        }
                        style = doc
                            .animations
                            .get(&id)
                            .map(|state| state.animated().clone())
                            .unwrap_or(style);
                        if needs_anim_frame {
                            // keep
                        } else if !style.transitions.is_empty() || !style.animations.is_empty() {
                            // A node with transition/animation declarations may
                            // need the previous base value on a later change.
                        } else {
                            doc.animations.remove(&id);
                        }
                    }
                    if let Some(opacity) = doc.manual_opacity.get(&id).copied() {
                        style.opacity = (style.opacity * opacity).clamp(0.0, 1.0);
                    }
                    if let Some(node) = doc.dom.node_mut(id) {
                        node.style = style;
                    }
                }
                doc.styled_epoch = doc.style_epoch;
                sync_slider_parts(&mut doc.dom, &doc.rules, &mut doc.matcher, &order);
            } else {
                // Still apply manual opacity overrides if any were changed
                // through paths that don't invalidate styles.
                for (id, opacity) in &doc.manual_opacity {
                    if let Some(node) = doc.dom.node_mut(*id) {
                        let base = doc.base_styles.get(id).map_or(1.0, |base| base.opacity);
                        node.style.opacity = (base * *opacity).clamp(0.0, 1.0);
                    }
                }
            }
            doc.animating = animating;
            let cascade_elapsed = cascade_started.elapsed();
            let layout_started = Instant::now();

            if let Err(error) = {
                let mut text = doc.text.borrow_mut();
                layout::compute(&mut doc.dom, (width as f32, height as f32), &mut text)
            } {
                log::debug!("layout failed: {error}");
            }
            if std::env::var_os("WAYBAR_DEBUG_TREE").is_some() {
                dump_dom_tree(&doc.dom, doc.dom.root(), 0);
            }
            let layout_elapsed = layout_started.elapsed();
            let paint_started = Instant::now();
            let rendered = {
                let mut text = doc.text.borrow_mut();
                render_with_images_reuse(
                    &doc.dom,
                    width,
                    height,
                    &mut text,
                    &mut doc.images,
                    &mut doc.pixmap,
                )
            };
            let paint_elapsed = paint_started.elapsed();
            let present_started = Instant::now();
            if rendered {
                if let (Some(pixmap), Some(surface)) = (doc.pixmap.as_ref(), doc.surface.as_mut()) {
                    surface.present(pixmap);
                }
            }
            let present_elapsed = present_started.elapsed();
            // Redraws allocate/free layout/text scratch in the single glibc
            // arena; trimming right after paint keeps resident memory at the
            // post-startup floor instead of waiting for the 20 s timer.
            // Throttle so 60 fps animations do not pay for a trim per frame.
            if doc.last_trim.elapsed() >= Duration::from_millis(750) {
                doc.last_trim = Instant::now();
                crate::client::trim_allocator();
            }
            doc.dirty = false;
            if debug_render {
                log::info!(
                    "render_now took {:?} (cascade {:?}, layout {:?}, paint {:?}, present {:?})",
                    render_started.elapsed(),
                    cascade_elapsed,
                    layout_elapsed,
                    paint_elapsed,
                    present_elapsed
                );
            }
            if animating && !doc.frame_scheduled {
                doc.frame_scheduled = true;
                true
            } else {
                false
            }
        };
        if schedule_frame {
            let doc = Rc::clone(self);
            glib::timeout_add_local_once(Duration::from_millis(16), move || {
                doc.frame_tick();
            });
        }
    }

    fn handle_surface_events(self: &Rc<Self>) {
        let events = {
            let mut state = self.state.borrow_mut();
            match state.surface.as_mut() {
                Some(surface) => surface.poll_events(),
                None => Vec::new(),
            }
        };
        for event in events {
            self.handle_event(event);
        }
    }

    fn handle_event(self: &Rc<Self>, event: UiEvent) {
        if matches!(&event, UiEvent::Close) {
            let callbacks = {
                let mut state = self.state.borrow_mut();
                if state.closed {
                    return;
                }
                state.closed = true;
                state.hidden = true;
                if let Some(source) = state.tooltip_source.take() {
                    crate::util::remove_source(source);
                }
                if let Some(source) = state.menu_leave_dismiss.take() {
                    crate::util::remove_source(source);
                }
                state.close_requested = true;
                std::mem::take(&mut state.close_callbacks)
            };
            for callback in callbacks {
                let widget = Widget {
                    doc: Rc::clone(self),
                    id: self.root_id(),
                };
                callback(&widget);
            }
            return;
        }
        if self.state.borrow().hidden {
            return;
        }
        if std::env::var_os("WAYBAR_DEBUG_EVENTS").is_some() {
            log::info!("ui event: {event:?}");
        }
        match event {
            UiEvent::Expose => {
                // The cached frame is already painted at the current size.
                // Re-presenting it avoids a full cascade/layout/paint cycle
                // when the window is uncovered or moved on screen.
                let dirty = self.state.borrow().dirty;
                if dirty {
                    self.mark_dirty();
                } else {
                    self.present_cached();
                }
            }
            UiEvent::Resize(width, height) => {
                let changed = {
                    let mut state = self.state.borrow_mut();
                    let changed = state.size != (width, height);
                    if changed {
                        state.size = (width, height);
                        state.dirty = true;
                    }
                    changed
                };
                if changed {
                    self.mark_dirty();
                }
            }
            UiEvent::PointerMove { x, y } => self.handle_pointer_move(x as f32, y as f32),
            UiEvent::PointerLeave => self.handle_pointer_leave(),
            UiEvent::ButtonPress { button, x, y } => {
                self.handle_button_press(button, x as f32, y as f32)
            }
            UiEvent::ButtonRelease { button, x, y } => {
                self.handle_button_release(button, x as f32, y as f32)
            }
            UiEvent::Scroll { dx, dy, x, y } => {
                self.handle_scroll(dx as f32, dy as f32, x as f32, y as f32)
            }
            UiEvent::KeyPress { keysym } => self.handle_key_press(keysym),
            UiEvent::Close => {}
        }
    }

    fn widget_for(self: &Rc<Self>, id: NodeId) -> Widget {
        Widget {
            doc: Rc::clone(self),
            id,
        }
    }

    fn handle_pointer_move(self: &Rc<Self>, x: f32, y: f32) {
        self.cancel_menu_leave_dismiss();
        self.state.borrow_mut().pointer_inside = true;
        // Motion over the menu popup cancels a pending dismiss scheduled when
        // the pointer left the bar towards the popup.
        let owner = self
            .state
            .borrow()
            .popup_owner
            .as_ref()
            .and_then(Weak::upgrade);
        if let Some(owner) = owner {
            owner.cancel_menu_leave_dismiss();
        }
        let mut leave_cbs: Vec<(NodeId, SimpleCb)> = Vec::new();
        let mut enter_cbs: Vec<(NodeId, SimpleCb)> = Vec::new();
        let mut motion_cbs: Vec<(NodeId, PointerCb)> = Vec::new();
        let mut value_cbs: Vec<(NodeId, ValueCb)> = Vec::new();
        let mut value_update: Option<(NodeId, f64)> = None;
        let mut changed_hover = false;
        let mut tooltip_change: Option<Option<NodeId>> = None;
        let mut cursor_change: Option<String> = None;

        {
            let mut state = self.state.borrow_mut();
            state.pointer = (f64::from(x), f64::from(y));
            let active_slider = state.active_slider;
            if let Some(slider_id) = active_slider {
                if let Some(value) = update_slider_value(&mut state.dom, slider_id, x, y) {
                    value_update = Some((slider_id, value));
                    if let Some(handlers) = state.handlers.get(&slider_id) {
                        for cb in &handlers.value_changed {
                            value_cbs.push((slider_id, Rc::clone(cb)));
                        }
                    }
                }
            }

            let new_path: Vec<NodeId> = hit_test(&state.dom, x, y)
                .map(|target| ancestors(&state.dom, target))
                .unwrap_or_default();
            let old_path = state.hover_path.clone();
            for id in &old_path {
                if !new_path.contains(id) {
                    if let Some(node) = state.dom.node_mut(*id) {
                        if node.pseudo.contains(PseudoState::HOVER) {
                            node.pseudo.remove(PseudoState::HOVER);
                            state.style_epoch = state.style_epoch.wrapping_add(1);
                        }
                    }
                    if let Some(handlers) = state.handlers.get(id) {
                        for cb in &handlers.leave {
                            leave_cbs.push((*id, Rc::clone(cb)));
                        }
                    }
                    changed_hover = true;
                }
            }
            for id in &new_path {
                if !old_path.contains(id) {
                    if let Some(node) = state.dom.node_mut(*id) {
                        if !node.pseudo.contains(PseudoState::HOVER) {
                            node.pseudo.insert(PseudoState::HOVER);
                            state.style_epoch = state.style_epoch.wrapping_add(1);
                        }
                    }
                    if let Some(handlers) = state.handlers.get(id) {
                        for cb in &handlers.enter {
                            enter_cbs.push((*id, Rc::clone(cb)));
                        }
                    }
                    changed_hover = true;
                }
                if let Some(handlers) = state.handlers.get(id) {
                    for cb in &handlers.motion {
                        motion_cbs.push((*id, Rc::clone(cb)));
                    }
                }
            }
            let tooltip_candidate = new_path
                .iter()
                .copied()
                .find(|id| node_has_tooltip(&state, *id));
            if tooltip_candidate != state.tooltip_target {
                if let Some(source) = state.tooltip_source.take() {
                    crate::util::remove_source(source);
                }
                if let Some(previous) = state.tooltip_popup.as_ref() {
                    previous.hide_popup_doc();
                }
                state.tooltip_target = tooltip_candidate;
                tooltip_change = Some(tooltip_candidate);
            }
            let wanted_cursor = new_path
                .iter()
                .find_map(|id| state.cursors.get(id).cloned())
                .unwrap_or_else(|| "default".to_string());
            if wanted_cursor != state.current_cursor {
                state.current_cursor = wanted_cursor.clone();
                cursor_change = Some(wanted_cursor);
            }
            state.hover_path = new_path;
            if changed_hover || value_update.is_some() {
                state.dirty = true;
            }
        }

        if let Some(cursor) = cursor_change {
            self.apply_cursor(&cursor);
        }
        if let Some(candidate) = tooltip_change {
            if let Some(target) = candidate {
                let weak = Rc::downgrade(self);
                let source = glib::timeout_add_local_once(Duration::from_millis(500), move || {
                    if let Some(doc) = weak.upgrade() {
                        doc.state.borrow_mut().tooltip_source = None;
                        doc.show_tooltip(target);
                    }
                });
                self.state.borrow_mut().tooltip_source = Some(source);
            }
        }
        if changed_hover || value_update.is_some() {
            self.mark_dirty();
        }
        for (id, cb) in leave_cbs {
            let widget = self.widget_for(id);
            cb(&widget);
        }
        for (id, cb) in enter_cbs.into_iter().rev() {
            let widget = self.widget_for(id);
            cb(&widget);
        }
        for (id, cb) in motion_cbs {
            let widget = self.widget_for(id);
            cb(&widget, f64::from(x), f64::from(y));
        }
        if let Some((id, value)) = value_update {
            for (_, cb) in value_cbs {
                let widget = self.widget_for(id);
                cb(&widget, value);
            }
        }
    }

    fn handle_pointer_leave(self: &Rc<Self>) {
        let dismiss_owner = {
            let mut state = self.state.borrow_mut();
            let was_inside = state.pointer_inside;
            state.pointer_inside = false;
            if was_inside && state.dismiss_on_press_outside {
                state.popup_owner.as_ref().and_then(Weak::upgrade)
            } else {
                None
            }
        };
        if let Some(owner) = dismiss_owner {
            owner.dismiss_menu();
        } else {
            let menu_visible = self
                .state
                .borrow()
                .menu_popup
                .as_ref()
                .is_some_and(|popup| {
                    let state = popup.state.borrow();
                    !state.hidden && !state.closed
                });
            if menu_visible {
                // On Wayland there is no pointer grab. Moving from the bar
                // straight to the desktop never enters the menu popup, so
                // dismiss it after a short grace period unless the pointer
                // lands on the popup and cancels the timer.
                self.cancel_menu_leave_dismiss();
                let weak = Rc::downgrade(self);
                let source = glib::timeout_add_local_once(Duration::from_millis(150), move || {
                    if let Some(doc) = weak.upgrade() {
                        let hovered = {
                            let state = doc.state.borrow();
                            state.menu_popup.as_ref().is_some_and(|popup| {
                                let popup_state = popup.state.borrow();
                                !popup_state.hidden
                                    && !popup_state.closed
                                    && popup_state.pointer_inside
                            })
                        };
                        doc.state.borrow_mut().menu_leave_dismiss = None;
                        if !hovered {
                            doc.dismiss_menu();
                        }
                    }
                });
                self.state.borrow_mut().menu_leave_dismiss = Some(source);
            }
        }
        let mut leave_cbs = Vec::new();
        {
            let mut state = self.state.borrow_mut();
            if let Some(source) = state.tooltip_source.take() {
                crate::util::remove_source(source);
            }
            state.tooltip_target = None;
            if let Some(popup) = state.tooltip_popup.as_ref() {
                popup.hide_popup_doc();
            }
            state.current_cursor = "default".to_string();
            let old_path = std::mem::take(&mut state.hover_path);
            for id in old_path {
                if let Some(node) = state.dom.node_mut(id) {
                    if node.pseudo.contains(PseudoState::HOVER) {
                        node.pseudo.remove(PseudoState::HOVER);
                        state.style_epoch = state.style_epoch.wrapping_add(1);
                    }
                }
                if let Some(handlers) = state.handlers.get(&id) {
                    for cb in &handlers.leave {
                        leave_cbs.push((id, Rc::clone(cb)));
                    }
                }
            }
            state.dirty = true;
        }
        self.mark_dirty();
        self.apply_cursor("default");
        for (id, cb) in leave_cbs {
            let widget = self.widget_for(id);
            cb(&widget);
        }
    }

    fn handle_button_press(self: &Rc<Self>, button: u32, x: f32, y: f32) {
        // On X11 the popup menu holds a pointer grab, so a press outside the
        // menu is delivered to the popup and only dismisses it. Wayland layer
        // surfaces cannot grab the pointer, so emulate that here: when a menu
        // is open, a press on the bar consumes the click instead of letting
        // the anchor module reopen the menu immediately.
        let menu_visible = self
            .state
            .borrow()
            .menu_popup
            .as_ref()
            .is_some_and(|popup| {
                let state = popup.state.borrow();
                !state.hidden && !state.closed
            });
        if menu_visible {
            self.dismiss_tooltip();
            self.dismiss_menu();
            return;
        }
        self.dismiss_tooltip();
        self.dismiss_menu();
        let mut press_cbs: Vec<(NodeId, PressCb, u32)> = Vec::new();
        let mut value_cbs: Vec<(NodeId, ValueCb)> = Vec::new();
        let mut value_update: Option<(NodeId, f64)> = None;
        {
            let mut state = self.state.borrow_mut();
            let path = hit_test(&state.dom, x, y)
                .map(|target| ancestors(&state.dom, target))
                .unwrap_or_default();
            if path.is_empty() {
                let dismiss = state.dismiss_on_press_outside;
                let owner = state.popup_owner.as_ref().and_then(Weak::upgrade);
                drop(state);
                if dismiss {
                    if let Some(owner) = owner {
                        owner.dismiss_menu();
                    } else {
                        self.close_overlay();
                    }
                }
                return;
            }
            let now = Instant::now();
            state.press_path = path.clone();
            let mut active_changed = false;
            for id in &path {
                if let Some(node) = state.dom.node_mut(*id) {
                    if !node.pseudo.contains(PseudoState::ACTIVE) {
                        node.pseudo.insert(PseudoState::ACTIVE);
                        active_changed = true;
                    }
                }
            }
            if active_changed {
                state.style_epoch = state.style_epoch.wrapping_add(1);
            }
            state.dirty = true;

            // Start slider drag on left button.
            if button == 1 {
                if let Some(slider_id) = path.iter().copied().find(|id| {
                    state
                        .dom
                        .node(*id)
                        .is_some_and(|node| node.slider.is_some())
                }) {
                    state.active_slider = Some(slider_id);
                    if let Some(value) = update_slider_value(&mut state.dom, slider_id, x, y) {
                        value_update = Some((slider_id, value));
                        if let Some(handlers) = state.handlers.get(&slider_id) {
                            for cb in &handlers.value_changed {
                                value_cbs.push((slider_id, Rc::clone(cb)));
                            }
                        }
                    }
                }
            }

            for id in &path {
                let has_press = state
                    .handlers
                    .get(id)
                    .is_some_and(|handlers| !handlers.press.is_empty());
                if !has_press {
                    continue;
                }
                let n_press = match state.last_clicks.get(id) {
                    Some((last_button, when, count))
                        if *last_button == button
                            && when.elapsed() < Duration::from_millis(400) =>
                    {
                        count + 1
                    }
                    _ => 1,
                };
                state.last_clicks.insert(*id, (button, now, n_press));
                if let Some(handlers) = state.handlers.get(id) {
                    for cb in &handlers.press {
                        press_cbs.push((*id, Rc::clone(cb), n_press));
                    }
                }
            }
            if value_update.is_some() {
                state.dirty = true;
            }
        }
        if value_update.is_some() || !press_cbs.is_empty() {
            self.mark_dirty();
        }
        if let Some((id, value)) = value_update {
            for (_, cb) in value_cbs {
                let widget = self.widget_for(id);
                cb(&widget, value);
            }
        }
        // Target-to-root order: the first callback that reports the press as
        // handled stops propagation, matching GTK child-button vs. parent
        // module/group event boxes.
        for (id, cb, n_press) in press_cbs {
            let widget = self.widget_for(id);
            if cb(&widget, button, n_press as i32, f64::from(x), f64::from(y)) {
                break;
            }
        }
    }

    fn handle_button_release(self: &Rc<Self>, button: u32, x: f32, y: f32) {
        let mut release_cbs = Vec::new();
        let mut click_cbs = Vec::new();
        {
            let mut state = self.state.borrow_mut();
            if button == 1 && state.active_slider.is_some() {
                state.active_slider = None;
            }
            let release_path = hit_test(&state.dom, x, y)
                .map(|target| ancestors(&state.dom, target))
                .unwrap_or_default();
            let press_path = std::mem::take(&mut state.press_path);
            let mut active_changed = false;
            for id in &press_path {
                if let Some(node) = state.dom.node_mut(*id) {
                    if node.pseudo.contains(PseudoState::ACTIVE) {
                        node.pseudo.remove(PseudoState::ACTIVE);
                        active_changed = true;
                    }
                }
            }
            if active_changed {
                state.style_epoch = state.style_epoch.wrapping_add(1);
            }
            if !press_path.is_empty() {
                state.dirty = true;
            }
            for id in &release_path {
                if let Some(handlers) = state.handlers.get(id) {
                    for cb in &handlers.release {
                        release_cbs.push((*id, Rc::clone(cb)));
                    }
                }
            }
            if button == 1 {
                for id in &press_path {
                    if release_path.contains(id) {
                        if let Some(handlers) = state.handlers.get(id) {
                            for cb in &handlers.click {
                                click_cbs.push((*id, Rc::clone(cb)));
                            }
                        }
                    }
                }
            }
        }
        if !release_cbs.is_empty() || !click_cbs.is_empty() {
            // The press-path :active pseudo was cleared above.
            // (release/click callbacks are dispatched below.)
        }
        self.mark_dirty();
        for (id, cb) in release_cbs {
            let widget = self.widget_for(id);
            cb(&widget, button, f64::from(x), f64::from(y));
        }
        for (id, cb) in click_cbs {
            let widget = self.widget_for(id);
            cb(&widget);
        }
        self.retry_menu_grab();
    }

    fn handle_scroll(self: &Rc<Self>, dx: f32, dy: f32, x: f32, y: f32) {
        self.dismiss_tooltip();
        self.dismiss_menu();
        let ordered: Vec<(NodeId, ScrollCb)> = {
            let state = self.state.borrow();
            let Some(target) = hit_test(&state.dom, x, y) else {
                return;
            };
            let path = ancestors(&state.dom, target);
            let mut ordered = Vec::new();
            for id in path.iter().rev() {
                if let Some(handlers) = state.handlers.get(id) {
                    for cb in &handlers.scroll_capture {
                        ordered.push((*id, Rc::clone(cb)));
                    }
                }
            }
            for id in &path {
                if let Some(handlers) = state.handlers.get(id) {
                    for cb in &handlers.scroll {
                        ordered.push((*id, Rc::clone(cb)));
                    }
                }
            }
            ordered
        };
        for (id, cb) in ordered {
            let widget = self.widget_for(id);
            if cb(
                &widget,
                f64::from(dx),
                f64::from(dy),
                f64::from(x),
                f64::from(y),
            ) {
                break;
            }
        }
        // GTK hides tooltips on scroll; upstream ALabel requeries on idle so
        // values being scrolled (volume, brightness, calendar) stay readable
        // without moving the pointer.
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(doc) = weak.upgrade() {
                doc.requery_tooltip_under_pointer();
            }
        });
    }

    fn apply_cursor(&self, name: &str) {
        if let Some(surface) = self.state.borrow_mut().surface.as_mut() {
            surface.set_cursor(name);
        }
    }

    /// Tears down an override-redirect overlay: unmap its surface, stop its
    /// event source and prevent animation timers from keeping it alive.
    fn close_overlay(&self) {
        let mut state = self.state.borrow_mut();
        if state.closed {
            return;
        }
        state.closed = true;
        state.hidden = true;
        if let Some(source) = state.fd_source.take() {
            crate::util::remove_source(source);
        }
        if let Some(surface) = state.surface.as_mut() {
            surface.ungrab_pointer();
            surface.set_visible(false);
        }
    }

    /// Moves a persistent popup window to the off-screen parking position
    /// without unmapping it. Keeping the override-redirect window mapped
    /// avoids the window manager's open animation (a ~250 ms fade on
    /// SonicDE), so subsequent menus appear in the first refreshed frame.
    fn hide_popup_doc(&self) {
        let mut state = self.state.borrow_mut();
        if state.hidden || state.closed {
            return;
        }
        state.hidden = true;
        state.hover_path.clear();
        state.press_path.clear();
        state.pointer = (0.0, 0.0);
        state.pointer_inside = false;
        state.active_slider = None;
        state.tooltip_target = None;
        if let Some(source) = state.tooltip_source.take() {
            crate::util::remove_source(source);
        }
        let wayland = state
            .surface
            .as_ref()
            .is_some_and(|surface| surface.is_wayland());
        if wayland {
            if let Some(surface) = state.surface.as_mut() {
                surface.ungrab_pointer();
                surface.ungrab_keyboard();
                surface.set_visible(false);
            }
        } else {
            let (offscreen_x, offscreen_y) = popup_offscreen_origin(state.screen_size);
            state.window_origin = (offscreen_x, offscreen_y);
            if let Some(surface) = state.surface.as_mut() {
                surface.ungrab_pointer();
                surface.ungrab_keyboard();
                surface.set_position(offscreen_x, offscreen_y);
            }
        }
    }

    fn handle_key_press(self: &Rc<Self>, keysym: u32) {
        const XKB_KEY_ESCAPE: u32 = 0xff1b;
        if keysym != XKB_KEY_ESCAPE {
            return;
        }
        let owner = self
            .state
            .borrow()
            .popup_owner
            .as_ref()
            .and_then(Weak::upgrade);
        match owner {
            Some(owner) => {
                owner.dismiss_menu();
                owner.dismiss_tooltip();
            }
            None => {
                self.dismiss_menu();
                self.dismiss_tooltip();
            }
        }
    }

    fn dismiss_tooltip(&self) {
        let popup = {
            let mut state = self.state.borrow_mut();
            if let Some(source) = state.tooltip_source.take() {
                crate::util::remove_source(source);
            }
            state.tooltip_target = None;
            state.tooltip_popup.clone()
        };
        if let Some(popup) = popup {
            popup.hide_popup_doc();
        }
    }

    fn dismiss_menu(&self) {
        self.cancel_menu_leave_dismiss();
        let popup = self.state.borrow().menu_popup.clone();
        if let Some(popup) = popup {
            popup.hide_popup_doc();
        }
    }

    fn cancel_menu_leave_dismiss(&self) {
        let source = self.state.borrow_mut().menu_leave_dismiss.take();
        if let Some(source) = source {
            crate::util::remove_source(source);
        }
    }

    /// Retries the modal pointer grab after button release. The click that
    /// opened a menu still owns the server's implicit grab while the button
    /// is held, so the popup connection's `XGrabPointer` fails during the
    /// press handler; grabbing on release makes the next click close the
    /// menu instead of falling through to the bar and reopening it.
    fn retry_menu_grab(self: &Rc<Self>) {
        let menu_popup = self.state.borrow().menu_popup.clone();
        if let Some(popup) = menu_popup {
            let visible = {
                let state = popup.state.borrow();
                !state.hidden && !state.closed
            };
            if visible {
                let _ = popup.grab_pointer();
                let _ = popup.grab_keyboard();
            }
        }
        // Popup documents delegate persistent-menu state to their owner.
        let owner = self
            .state
            .borrow()
            .popup_owner
            .as_ref()
            .and_then(Weak::upgrade);
        if let Some(owner) = owner {
            owner.retry_menu_grab();
        }
    }

    /// Updates a persistent popup's parsed stylesheet after the parent
    /// document receives a new stylesheet.
    fn update_popup_stylesheet(&self, parent_css: &str) {
        let mut state = self.state.borrow_mut();
        let is_menu = state
            .dom
            .node(state.root)
            .is_some_and(|node| node.tag == "menu");
        let css_source = if is_menu {
            format!("{MENU_POPUP_CSS}\n{parent_css}")
        } else {
            parent_css.to_string()
        };
        let (rules, keyframes) = parse_stylesheet_with_keyframes(&css_source);
        state.css_source = css_source;
        state.rules = rules;
        state.keyframes = keyframes;
        state.style_epoch = state.style_epoch.wrapping_add(1);
        state.dirty = true;
    }

    /// Creates a persistent, off-screen-mapped override-redirect popup window.
    /// Keeping the window mapped means showing/hiding a menu is a move, not a
    /// map/unmap, which bypasses the compositor's open fade (~250 ms).
    fn create_popup_doc(
        self: &Rc<Self>,
        tag: &'static str,
        title: &str,
        input_passthrough: bool,
    ) -> Option<Rc<UiDoc>> {
        let (css_source, text, screen, parent_wayland, output_name) = {
            let state = self.state.borrow();
            let parent = state.surface.as_ref()?;
            (
                state.css_source.clone(),
                Rc::clone(&state.text),
                state.screen_size,
                parent.is_wayland(),
                state.output_name.clone(),
            )
        };
        let css_source = if tag == "menu" {
            format!("{MENU_POPUP_CSS}\n{css_source}")
        } else {
            css_source
        };
        let (doc, root) = UiDoc::new_window_with_text(text);
        {
            let mut state = doc.state.borrow_mut();
            if let Some(node) = state.dom.node_mut(root) {
                node.tag = tag;
                node.id = None;
            }
            state.dismiss_on_press_outside = tag == "menu";
            state.popup_owner = Some(Rc::downgrade(self));
            state.hidden = true;
            let (rules, keyframes) = parse_stylesheet_with_keyframes(&css_source);
            state.css_source = css_source;
            state.rules = rules;
            state.keyframes = keyframes;
            state.dirty = true;
        }
        let (offscreen_x, offscreen_y) = popup_offscreen_origin(screen);
        if parent_wayland {
            let options = WaylandSurfaceOptions {
                width: 1,
                height: 1,
                layer_config: WaylandLayerConfig {
                    position: WaylandPosition::Top,
                    margins: [offscreen_y, 0, 0, offscreen_x],
                    width: 1,
                    height: 1,
                    exclusive: false,
                    layer: WaylandLayer::Overlay,
                    popup: true,
                },
                output_name: (!output_name.is_empty()).then_some(output_name),
                namespace: title.to_string(),
                input_passthrough,
                keyboard_interactivity: tag == "menu",
            };
            return match WaylandSurface::new_with_options(options) {
                Ok(surface) => {
                    doc.attach_surface_boxed(std::boxed::Box::new(surface));
                    doc.set_surface_visible(false);
                    Some(doc)
                }
                Err(error) => {
                    log::debug!("{tag} Wayland popup surface failed: {error}");
                    None
                }
            };
        }
        let options = waybar_engine::surface::x11::X11SurfaceOptions {
            x: offscreen_x,
            y: offscreen_y,
            width: 1,
            height: 1,
            dock: false,
            override_redirect: true,
            visible: true,
            title: title.to_string(),
            class_instance: "waybar".to_string(),
            class_class: "waybar".to_string(),
            strut: [0; 4],
            strut_partial: [0; 12],
            input_passthrough,
            stack_above: true,
            auto_strut_partial: false,
        };
        match X11Surface::new_with_options(options) {
            Ok(surface) => {
                doc.attach_surface(surface);
                Some(doc)
            }
            Err(error) => {
                log::debug!("{tag} surface failed: {error}");
                None
            }
        }
    }

    fn ensure_menu_popup(self: &Rc<Self>) -> Option<Rc<UiDoc>> {
        let existing = self.state.borrow().menu_popup.clone();
        if let Some(popup) = existing {
            if !popup.state.borrow().closed {
                return Some(popup);
            }
        }
        let popup = self.create_popup_doc("menu", "waybar-menu", false)?;
        self.state.borrow_mut().menu_popup = Some(Rc::clone(&popup));
        Some(popup)
    }

    fn ensure_tooltip_popup(self: &Rc<Self>) -> Option<Rc<UiDoc>> {
        let existing = self.state.borrow().tooltip_popup.clone();
        if let Some(popup) = existing {
            if !popup.state.borrow().closed {
                return Some(popup);
            }
        }
        let popup = self.create_popup_doc("tooltip", "waybar-tooltip", true)?;
        self.state.borrow_mut().tooltip_popup = Some(Rc::clone(&popup));
        Some(popup)
    }

    /// Pre-creates the persistent menu and tooltip surfaces off-screen so the
    /// first open is already past the window manager's map animation.
    pub fn prepare_popup_surfaces(self: &Rc<Self>) {
        let _ = self.ensure_menu_popup();
        let _ = self.ensure_tooltip_popup();
    }

    /// Replaces a reused popup document's DOM with a fresh root node while
    /// keeping its surface, shared text engine, image cache and stylesheet.
    fn reset_popup_dom(&self, tag: &'static str) -> NodeId {
        let mut state = self.state.borrow_mut();
        let mut dom = Dom::new();
        let root = dom.create_node(tag);
        dom.set_root(root);
        state.dom = dom;
        state.root = root;
        state.handlers.clear();
        state.tooltips.clear();
        state.plain_tooltips.clear();
        state.custom_tooltips.clear();
        state.base_styles.clear();
        state.animations.clear();
        state.manual_opacity.clear();
        state.hover_path.clear();
        state.press_path.clear();
        state.last_clicks.clear();
        state.active_slider = None;
        state.pointer = (0.0, 0.0);
        state.pointer_inside = false;
        state.cursors.clear();
        state.current_cursor = "default".to_string();
        state.tooltip_target = None;
        if let Some(source) = state.tooltip_source.take() {
            crate::util::remove_source(source);
        }
        state.style_epoch = state.style_epoch.wrapping_add(1);
        state.styled_epoch = 0;
        state.animating = false;
        state.dirty = true;
        root
    }

    /// Renders a popup at its off-screen parking geometry, then moves the
    /// already-painted window to `target` (no map/unmap and no fade).
    fn show_popup_at(
        self: &Rc<Self>,
        offscreen: (i32, i32),
        target: (i32, i32),
        width: u32,
        height: u32,
    ) {
        let width = width.max(1);
        let height = height.max(1);
        let wayland = self
            .state
            .borrow()
            .surface
            .as_ref()
            .is_some_and(|surface| surface.is_wayland());
        if wayland {
            // Wayland popups are truly unmapped while hidden and remapped at
            // their final position, avoiding any parked-position flash or
            // ghost input capture on adjacent outputs.
            {
                let mut state = self.state.borrow_mut();
                state.closed = false;
                state.hidden = false;
                state.pointer_inside = false;
                state.window_origin = target;
                state.size = (width, height);
                state.dirty = true;
                if let Some(surface) = state.surface.as_mut() {
                    surface.set_geometry(target.0, target.1, width, height);
                    surface.set_visible(true);
                }
            }
            // Renders and caches the frame; present() maps it once the
            // remap configure event has been processed.
            self.render_now();
            return;
        }
        {
            let mut state = self.state.borrow_mut();
            if let Some(surface) = state.surface.as_mut() {
                let _ = surface.poll_events();
            }
            state.closed = false;
            state.hidden = false;
            state.window_origin = offscreen;
            state.size = (width, height);
            state.dirty = true;
            if let Some(surface) = state.surface.as_mut() {
                surface.set_geometry(offscreen.0, offscreen.1, width, height);
            }
        }
        self.render_now();
        {
            let mut state = self.state.borrow_mut();
            state.window_origin = target;
            if let Some(surface) = state.surface.as_mut() {
                surface.set_position(target.0, target.1);
                surface.set_stack_above(true);
            }
        }
        self.present_cached();
    }

    /// Cascades the stylesheet and measures the popup DOM at its natural size.
    fn prepare_intrinsic(&self, max_width: f32, max_height: f32) -> (u32, u32) {
        let mut state = self.state.borrow_mut();
        {
            let doc = &mut *state;
            doc.base_styles.clear();
            let order = doc.dom.traverse();
            for id in &order {
                let id = *id;
                let parent = doc
                    .dom
                    .node(id)
                    .and_then(|node| node.parent)
                    .and_then(|parent| doc.base_styles.get(&parent).cloned());
                let style = cascade(&doc.dom, &doc.rules, &mut doc.matcher, id, parent.as_ref());
                doc.base_styles.insert(id, style);
            }
            for id in &order {
                let id = *id;
                let Some(base) = doc.base_styles.get(&id).cloned() else {
                    continue;
                };
                if let Some(node) = doc.dom.node_mut(id) {
                    node.style = base;
                }
            }
            sync_slider_parts(&mut doc.dom, &doc.rules, &mut doc.matcher, &order);
        }
        let doc = &mut *state;
        let size = {
            let mut text = doc.text.borrow_mut();
            layout::compute_intrinsic(&mut doc.dom, max_width, max_height, &mut text)
        };
        match size {
            Ok((width, height)) => (width.ceil().max(1.0) as u32, height.ceil().max(1.0) as u32),
            Err(error) => {
                log::debug!("popup layout failed: {error}");
                (1, 1)
            }
        }
    }

    /// Reopens the tooltip under the stationary pointer after a scroll event
    /// dismissed it, mirroring `ALabel`'s idle `trigger_tooltip_query()`.
    fn requery_tooltip_under_pointer(self: &Rc<Self>) {
        let candidate = {
            let state = self.state.borrow();
            if state.surface.is_none() {
                return;
            }
            let (px, py) = state.pointer;
            hit_test(&state.dom, px as f32, py as f32)
                .map(|target| ancestors(&state.dom, target))
                .unwrap_or_default()
                .into_iter()
                .find(|id| node_has_tooltip(&state, *id))
        };
        let Some(target) = candidate else {
            return;
        };
        {
            let mut state = self.state.borrow_mut();
            if let Some(source) = state.tooltip_source.take() {
                crate::util::remove_source(source);
            }
            state.tooltip_target = Some(target);
        }
        self.show_tooltip(target);
    }

    /// A widget inside a custom tooltip changed: re-snapshot it into the
    /// visible popup, matching GTK's live tooltip content.
    fn refresh_custom_tooltip_for_content(self: &Rc<Self>, id: NodeId) {
        let target = {
            let state = self.state.borrow();
            let Some(target) = state.tooltip_target else {
                return;
            };
            if !state.hover_path.contains(&target) {
                return;
            }
            let Some(content) = state.custom_tooltips.get(&target).copied() else {
                return;
            };
            let mut cursor = Some(id);
            let mut found = false;
            while let Some(node_id) = cursor {
                if node_id == content {
                    found = true;
                    break;
                }
                cursor = state.dom.node(node_id).and_then(|node| node.parent);
            }
            if !found {
                return;
            }
            target
        };
        self.refresh_tooltip_target(target);
    }

    /// Refreshes a tooltip popup that is already visible for `target` when
    /// its markup changes (e.g. after a scroll-triggered module update).
    fn refresh_tooltip_target(self: &Rc<Self>, target: NodeId) {
        let visible = {
            let state = self.state.borrow();
            if state.tooltip_target != Some(target) || !state.hover_path.contains(&target) {
                return;
            }
            state.tooltip_popup.as_ref().is_some_and(|popup| {
                let popup_state = popup.state.borrow();
                !popup_state.hidden && !popup_state.closed
            })
        };
        if visible {
            self.show_tooltip(target);
        }
    }

    fn show_tooltip(self: &Rc<Self>, target: NodeId) {
        let (has_tooltip, markup, plain, custom, screen, pointer, origin, window_size) = {
            let state = self.state.borrow();
            if state.tooltip_target != Some(target) || !state.hover_path.contains(&target) {
                return;
            }
            if state.surface.is_none() {
                return;
            }
            (
                node_has_tooltip(&state, target),
                state.tooltips.get(&target).cloned(),
                state.plain_tooltips.get(&target).cloned(),
                state.custom_tooltips.get(&target).copied(),
                state.screen_size,
                state.pointer,
                state.window_origin,
                state.size,
            )
        };
        if !has_tooltip {
            return;
        }
        let Some(popup) = self.ensure_tooltip_popup() else {
            return;
        };
        let root = popup.reset_popup_dom("tooltip");
        {
            let mut dst = popup.state.borrow_mut();
            // GTK tooltip hierarchy: tooltip > decoration > box > label.
            // Themes target `tooltip box` and `tooltip decoration:backdrop`.
            let decoration = dst.dom.create_node("decoration");
            let box_node = dst.dom.create_node("box");
            dst.dom.append_child(root, decoration);
            dst.dom.append_child(decoration, box_node);
            if let Some(custom_id) = custom {
                let src = self.state.borrow();
                if let Some(node) = clone_node_tree(&src.dom, custom_id, &mut dst.dom) {
                    dst.dom.append_child(box_node, node);
                }
            } else if let Some(markup) = markup {
                let label = dst.dom.create_node("label");
                dst.dom.set_markup(label, &markup);
                dst.dom.append_child(box_node, label);
            } else if let Some(plain) = plain {
                let label = dst.dom.create_node("label");
                dst.dom.set_text(label, &plain);
                dst.dom.append_child(box_node, label);
            }
        }
        let (screen_w, screen_h) = if screen.0 > 0 && screen.1 > 0 {
            screen
        } else {
            (1920, 1080)
        };
        let (mx, my, mw, mh) = self
            .state
            .borrow()
            .monitor_rect
            .map(|(x, y, w, h)| {
                (
                    i64::from(x),
                    i64::from(y),
                    i64::from(w.max(1)),
                    i64::from(h.max(1)),
                )
            })
            .unwrap_or((0, 0, i64::from(screen_w), i64::from(screen_h)));
        let (width, height) = popup.prepare_intrinsic(screen_w as f32, screen_h as f32);
        let vertical_side = vertical_bar_side(origin, window_size, (mx, my, mw, mh));
        let mut x = i64::from(origin.0) + pointer.0.round() as i64 + 12;
        let mut y = i64::from(origin.1) + pointer.1.round() as i64 + 20;
        if let Some(on_left) = vertical_side {
            x = if on_left {
                i64::from(origin.0) + i64::from(window_size.0) + 4
            } else {
                i64::from(origin.0) - i64::from(width) - 4
            };
        }
        if x + i64::from(width) > mx + mw {
            x = (mx + mw - i64::from(width) - 4).max(mx);
        }
        x = x.max(mx);
        // A bar docked at the bottom of its output: place the tooltip above
        // the bar entirely instead of clamping it over the bar's own pixels.
        let bar_bottom = i64::from(origin.1) + i64::from(window_size.1);
        let bottom_bar = i64::from(origin.1) > my && bar_bottom >= my + mh - 2;
        if bottom_bar && i64::from(origin.1) >= my + i64::from(height) + 4 {
            y = i64::from(origin.1) - i64::from(height) - 4;
        } else if y + i64::from(height) > my + mh {
            y = (i64::from(origin.1) + pointer.1.round() as i64 - i64::from(height) - 8).max(my);
        }
        if y + i64::from(height) > my + mh {
            y = (my + mh - i64::from(height) - 4).max(my);
        }
        let offscreen = popup_offscreen_origin(screen);
        popup.show_popup_at(offscreen, (x as i32, y as i32), width, height);
    }

    fn show_menu(
        self: &Rc<Self>,
        anchor: LayoutRect,
        entries: &[PopupMenuItem],
        commands: &HashMap<i32, String>,
    ) {
        let commands = commands.clone();
        let on_activate: MenuActivateCb = Rc::new(move |entry_id| {
            if let Some(command) = commands.get(&entry_id) {
                if !command.is_empty() {
                    let _ = crate::util::command::fork_exec(command, "GtkMenu");
                }
            }
        });
        self.show_popup_entries(anchor, entries, on_activate);
    }

    fn show_popup_entries(
        self: &Rc<Self>,
        anchor: LayoutRect,
        entries: &[PopupMenuItem],
        on_activate: MenuActivateCb,
    ) {
        self.show_popup_entries_expanded(
            anchor,
            Rc::new(entries.to_vec()),
            on_activate,
            Rc::new(std::collections::HashSet::new()),
        );
    }

    fn show_popup_entries_expanded(
        self: &Rc<Self>,
        anchor: LayoutRect,
        entries: Rc<Vec<PopupMenuItem>>,
        on_activate: MenuActivateCb,
        expanded: Rc<std::collections::HashSet<i32>>,
    ) {
        self.dismiss_menu();
        let (screen, origin, window_size, has_surface, monitor) = {
            let state = self.state.borrow();
            (
                state.screen_size,
                state.window_origin,
                state.size,
                state.surface.is_some(),
                state.monitor_rect,
            )
        };
        if !has_surface || entries.is_empty() {
            return;
        }
        let Some(popup) = self.ensure_menu_popup() else {
            return;
        };
        let root = popup.reset_popup_dom("menu");
        let mut item_nodes = Vec::new();
        {
            let mut dst = popup.state.borrow_mut();
            dst.dom.set_axis(root, Axis::Vertical);
            append_menu_entries(&mut dst, root, &entries, &expanded, 0, &mut item_nodes);
        }
        let (screen_w, screen_h) = if screen.0 > 0 && screen.1 > 0 {
            screen
        } else {
            (1920, 1080)
        };
        let (mx, my, mw, mh) = monitor
            .map(|(x, y, w, h)| {
                (
                    i64::from(x),
                    i64::from(y),
                    i64::from(w.max(1)),
                    i64::from(h.max(1)),
                )
            })
            .unwrap_or((0, 0, i64::from(screen_w), i64::from(screen_h)));
        let (width, height) = popup.prepare_intrinsic(screen_w as f32, screen_h as f32);
        let vertical_side = vertical_bar_side(origin, window_size, (mx, my, mw, mh));
        let mut x = i64::from(origin.0) + anchor.x.round() as i64;
        let mut y = i64::from(origin.1) + anchor.y.round() as i64 + anchor.height.round() as i64;
        if let Some(on_left) = vertical_side {
            x = if on_left {
                i64::from(origin.0) + i64::from(window_size.0) + 4
            } else {
                i64::from(origin.0) - i64::from(width) - 4
            };
            y = i64::from(origin.1) + anchor.y.round() as i64 + anchor.height.round() as i64 / 2
                - i64::from(height) / 2;
        }
        if x + i64::from(width) > mx + mw {
            x = (mx + mw - i64::from(width) - 4).max(mx);
        }
        x = x.max(mx);
        if y + i64::from(height) > my + mh {
            y = (i64::from(origin.1) + anchor.y.round() as i64 - i64::from(height)).max(my);
        }
        if vertical_side.is_some() {
            y = y.clamp(my, (my + mh - i64::from(height) - 4).max(my));
        }

        for (entry_id, item_id, enabled, has_children, was_expanded) in item_nodes {
            let parent = Rc::downgrade(self);
            let on_activate = Rc::clone(&on_activate);
            let entries_shared = Rc::clone(&entries);
            let expanded_shared = Rc::clone(&expanded);
            let widget = Widget {
                doc: Rc::clone(&popup),
                id: item_id,
            };
            widget.on_press(move |_widget, button, _n_press, _x, _y| {
                if button != 1 {
                    return false;
                }
                let Some(parent) = parent.upgrade() else {
                    return true;
                };
                if !enabled {
                    return true;
                }
                if has_children {
                    let mut next = (*expanded_shared).clone();
                    if was_expanded {
                        next.remove(&entry_id);
                    } else {
                        next.insert(entry_id);
                    }
                    parent.show_popup_entries_expanded(
                        anchor,
                        Rc::clone(&entries_shared),
                        Rc::clone(&on_activate),
                        Rc::new(next),
                    );
                    return true;
                }
                parent.dismiss_menu();
                on_activate(entry_id);
                true
            });
        }
        let offscreen = popup_offscreen_origin(screen);
        popup.show_popup_at(offscreen, (x as i32, y as i32), width, height);
        let _ = popup.grab_pointer();
        let _ = popup.grab_keyboard();
    }

    pub fn resolve_icon(&self, name: &str) -> Option<(ImageSource, bool)> {
        bundled_icon(name).or_else(|| {
            if name.is_empty() {
                return None;
            }
            let path = Path::new(name);
            if path.is_absolute() && path.is_file() {
                let symbolic = is_symbolic_path(path);
                return Some((ImageSource::file(path), symbolic));
            }
            let mut state = self.state.borrow_mut();
            let resolved = state.icons.resolve(name)?;
            let symbolic = is_symbolic_path(&resolved) || name.ends_with("-symbolic");
            Some((ImageSource::file(resolved), symbolic))
        })
    }

    pub fn icon_available(&self, name: &str) -> bool {
        if bundled_icon(name).is_some() {
            return true;
        }
        if name.is_empty() {
            return false;
        }
        let path = Path::new(name);
        if path.is_absolute() && path.is_file() {
            return true;
        }
        let mut state = self.state.borrow_mut();
        state.icons.resolve(name).is_some()
    }
}

fn append_menu_entries(
    dst: &mut DocState,
    parent: NodeId,
    entries: &[PopupMenuItem],
    expanded: &std::collections::HashSet<i32>,
    depth: usize,
    item_nodes: &mut Vec<(i32, NodeId, bool, bool, bool)>,
) {
    for entry in entries {
        if entry.separator {
            let separator = dst.dom.create_node("separator");
            dst.dom.append_child(parent, separator);
            continue;
        }
        let item_node = dst.dom.create_node("menuitem");
        if depth > 0 {
            dst.dom.add_class(item_node, "submenu");
        }
        if !entry.enabled {
            dst.dom.add_class(item_node, "disabled");
        }
        let has_children = !entry.children.is_empty();
        let is_expanded = has_children && expanded.contains(&entry.id);
        let mut text = String::new();
        if let Some(checked) = entry.checked {
            text.push_str(if checked { "✓ " } else { "  " });
        }
        text.push_str(&entry.label);
        if has_children {
            text.push_str(if is_expanded { "  ▾" } else { "  ▸" });
        }
        let label = dst.dom.create_node("label");
        dst.dom.set_text(label, &text);
        dst.dom.append_child(item_node, label);
        dst.dom.append_child(parent, item_node);
        item_nodes.push((
            entry.id,
            item_node,
            entry.enabled,
            has_children,
            is_expanded,
        ));
        if is_expanded {
            append_menu_entries(
                dst,
                parent,
                &entry.children,
                expanded,
                depth + 1,
                item_nodes,
            );
        }
    }
}

fn bundled_icon(name: &str) -> Option<(ImageSource, bool)> {
    let bytes: &'static [u8] = match name {
        "waybar-privacy-audio-input-symbolic" => {
            include_bytes!("../resources/icons/waybar-privacy-audio-input-symbolic.svg")
        }
        "waybar-privacy-audio-output-symbolic" => {
            include_bytes!("../resources/icons/waybar-privacy-audio-output-symbolic.svg")
        }
        "waybar-privacy-screen-share-symbolic" => {
            include_bytes!("../resources/icons/waybar-privacy-screen-share-symbolic.svg")
        }
        "waybar-privacy-location-symbolic" => {
            include_bytes!("../resources/icons/waybar-privacy-location-symbolic.svg")
        }
        _ => return None,
    };
    Some((
        ImageSource::data(format!("bundled:{name}"), bytes.to_vec()),
        true,
    ))
}

fn node_has_tooltip(state: &DocState, id: NodeId) -> bool {
    state.tooltips.contains_key(&id)
        || state.plain_tooltips.contains_key(&id)
        || state.custom_tooltips.contains_key(&id)
}

/// Deep-copies a detached widget subtree (custom tooltip contents) into
/// another document so its classes/tag selectors re-cascade there.
fn clone_node_tree(src: &Dom, src_id: NodeId, dst: &mut Dom) -> Option<NodeId> {
    let (tag, children) = {
        let node = src.node(src_id)?;
        (node.tag, node.children.clone())
    };
    let new_id = dst.create_node(tag);
    {
        let source = src.node(src_id)?;
        let target = dst.node_mut(new_id)?;
        target.id = source.id.clone();
        target.classes = source.classes.clone();
        target.axis = source.axis;
        target.spacing = source.spacing;
        target.homogeneous = source.homogeneous;
        target.text = source.text.clone();
        target.markup = source.markup;
        target.image = source.image.clone();
        target.image_recolor = source.image_recolor;
        target.image_size = source.image_size;
        target.visible = source.visible;
        target.request_width = source.request_width;
        target.request_height = source.request_height;
        target.ellipsize = source.ellipsize;
        target.single_line = source.single_line;
        target.max_width_chars = source.max_width_chars;
        target.width_chars = source.width_chars;
        target.justify = source.justify;
        target.xalign = source.xalign;
        target.yalign = source.yalign;
        target.rotate = source.rotate;
        target.fit_height = source.fit_height;
        target.hexpand = source.hexpand;
        target.vexpand = source.vexpand;
        target.halign = source.halign;
        target.valign = source.valign;
        target.margin_top = source.margin_top;
        target.margin_bottom = source.margin_bottom;
        target.margin_start = source.margin_start;
        target.margin_end = source.margin_end;
        target.graph = source.graph.clone();
        target.slider = source.slider.clone();
    }
    for child in children {
        if let Some(child_id) = clone_node_tree(src, child, dst) {
            dst.append_child(new_id, child_id);
        }
    }
    Some(new_id)
}

fn is_symbolic_path(path: &Path) -> bool {
    let file = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    file.contains(".symbolic.") || file.contains("-symbolic.")
}

fn ancestors(dom: &Dom, id: NodeId) -> Vec<NodeId> {
    let mut path = Vec::new();
    let mut current = Some(id);
    while let Some(id) = current {
        let Some(node) = dom.node(id) else {
            break;
        };
        path.push(id);
        current = node.parent;
    }
    path
}

fn hit_test(dom: &Dom, x: f32, y: f32) -> Option<NodeId> {
    let root = dom.root()?;
    hit_node(dom, root, x, y)
}

fn hit_node(dom: &Dom, id: NodeId, x: f32, y: f32) -> Option<NodeId> {
    let node = dom.node(id)?;
    if !node.visible || node.style.display == Display::None {
        return None;
    }
    let rect = node.layout?;
    if x < rect.x || y < rect.y || x >= rect.x + rect.width || y >= rect.y + rect.height {
        return None;
    }
    for child in node.children.iter().rev() {
        if let Some(hit) = hit_node(dom, *child, x, y) {
            return Some(hit);
        }
    }
    Some(id)
}

fn update_slider_value(dom: &mut Dom, id: NodeId, x: f32, y: f32) -> Option<f64> {
    let node = dom.node(id)?;
    let rect = node.layout?;
    let slider = node.slider.clone()?;
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return None;
    }
    // Raw position 0..1 measured from bottom (vertical) or left (horizontal).
    let raw = if slider.vertical {
        ((rect.y + rect.height - y) / rect.height).clamp(0.0, 1.0)
    } else {
        ((x - rect.x) / rect.width).clamp(0.0, 1.0)
    };
    // Inverted vertical sliders have the minimum at the bottom (Waybar's
    // default vertical volume/brightness sliders); non-inverted vertical
    // sliders count from the top. Horizontal sliders count from the left
    // unless inverted.
    let fraction = if slider.vertical {
        if slider.inverted {
            raw
        } else {
            1.0 - raw
        }
    } else if slider.inverted {
        1.0 - raw
    } else {
        raw
    };
    let value = slider.min + fraction * (slider.max - slider.min);
    if let Some(data) = dom.slider_mut(id) {
        data.value = value;
    }
    Some(f64::from(value))
}

// ---------------------------------------------------------------------------
// Public enums / aliases matching the GTK4 API surface used by modules.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Orientation {
    Horizontal,
    Vertical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Justification {
    Left,
    Right,
    Center,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RevealerTransitionType {
    None,
    Crossfade,
    SlideRight,
    SlideLeft,
    SlideUp,
    SlideDown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StateFlags(u32);

impl StateFlags {
    pub const PRELIGHT: Self = Self(1 << 0);
    pub const ACTIVE: Self = Self(1 << 1);

    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }
}

impl std::ops::BitOr for StateFlags {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl std::ops::BitOrAssign for StateFlags {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

pub mod pango {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum EllipsizeMode {
        None,
        Start,
        Middle,
        End,
    }
}

pub mod gdk {
    use std::path::Path;
    use waybar_engine::image::ImageSource;

    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub struct RGBA {
        pub r: f32,
        pub g: f32,
        pub b: f32,
        pub a: f32,
    }

    impl RGBA {
        pub fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
            Self { r, g, b, a }
        }
        pub fn red(&self) -> f32 {
            self.r
        }
        pub fn green(&self) -> f32 {
            self.g
        }
        pub fn blue(&self) -> f32 {
            self.b
        }
        pub fn alpha(&self) -> f32 {
            self.a
        }
        pub fn set_alpha(&mut self, alpha: f32) {
            self.a = alpha;
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum MemoryFormat {
        R8g8b8,
        R8g8b8a8,
    }

    #[derive(Clone, Debug)]
    pub struct Texture {
        pub(crate) source: ImageSource,
    }

    impl Texture {
        pub fn from_filename(path: &Path) -> Result<Self, String> {
            if !path.is_file() {
                return Err(format!("not a file: {}", path.display()));
            }
            Ok(Self {
                source: ImageSource::file(path),
            })
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum DragAction {
        Copy,
        Move,
        Link,
    }
}

/// Re-exported for `crate::ui::IconTheme` annotations after import rewrite.
pub type IconThemeRef = IconTheme;

// ---------------------------------------------------------------------------
// Widget handles.
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct Widget {
    pub(crate) doc: Rc<UiDoc>,
    pub(crate) id: NodeId,
}

impl std::fmt::Debug for Widget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Widget").field("node", &self.id).finish()
    }
}

impl PartialEq for Widget {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.doc, &other.doc) && self.id == other.id
    }
}

impl Eq for Widget {}

impl Widget {
    pub(crate) fn new_node(tag: &'static str) -> Self {
        let doc = current_doc();
        let id = doc.state.borrow_mut().dom.create_node(tag);
        Self { doc, id }
    }

    pub fn doc(&self) -> Rc<UiDoc> {
        Rc::clone(&self.doc)
    }

    /// Shows a popup menu anchored below this widget and invokes
    /// `on_activate(id)` when an enabled entry is clicked.
    pub fn show_popup_menu<F>(&self, entries: &[PopupMenuItem], on_activate: F)
    where
        F: Fn(i32) + 'static,
    {
        let doc = self.doc();
        let anchor = self.layout_rect().unwrap_or_default();
        doc.show_popup_entries(anchor, entries, Rc::new(on_activate));
    }

    /// Returns whether the underlying engine node has the given widget tag
    /// (`box`, `label`, `revealer`, ...), replacing GTK downcast checks.
    pub fn is_type(&self, tag: &str) -> bool {
        self.doc
            .state
            .borrow()
            .dom
            .node(self.id)
            .is_some_and(|node| node.tag == tag)
    }

    pub fn id(&self) -> NodeId {
        self.id
    }

    /// Changes the engine tag of a node (used to expose a module's event-box
    /// wrapper as `widget`, matching Waybar's `widget` CSS selector).
    pub fn set_tag(&self, tag: &'static str) {
        let mut changed = false;
        {
            let mut state = self.doc.state.borrow_mut();
            if let Some(node) = state.dom.node_mut(self.id) {
                if node.tag != tag {
                    node.tag = tag;
                    changed = true;
                }
            }
        }
        if changed {
            self.doc.invalidate_style();
            self.dirty();
        }
    }

    fn dirty(&self) {
        self.doc.refresh_custom_tooltip_for_content(self.id);
        self.doc.mark_dirty();
    }

    pub fn set_widget_name(&self, name: &str) {
        let mut changed = false;
        {
            let mut state = self.doc.state.borrow_mut();
            if let Some(node) = state.dom.node_mut(self.id) {
                let new_id = if name.is_empty() {
                    None
                } else {
                    Some(name.to_string())
                };
                if node.id != new_id {
                    node.id = new_id;
                    changed = true;
                }
            }
        }
        if changed {
            self.doc.invalidate_style();
            self.dirty();
        }
    }

    pub fn add_css_class(&self, class: &str) {
        let mut changed = false;
        if !class.is_empty() {
            let mut state = self.doc.state.borrow_mut();
            if state
                .dom
                .node(self.id)
                .is_some_and(|node| !node.has_class(class))
            {
                state.dom.add_class(self.id, class);
                changed = true;
            }
        }
        if changed {
            self.doc.invalidate_style();
            self.dirty();
        }
    }

    pub fn remove_css_class(&self, class: &str) {
        let mut changed = false;
        {
            let mut state = self.doc.state.borrow_mut();
            if state
                .dom
                .node(self.id)
                .is_some_and(|node| node.has_class(class))
            {
                state.dom.remove_class(self.id, class);
                changed = true;
            }
        }
        if changed {
            self.doc.invalidate_style();
            self.dirty();
        }
    }

    pub fn has_css_class(&self, class: &str) -> bool {
        self.doc
            .state
            .borrow()
            .dom
            .node(self.id)
            .is_some_and(|node| node.has_class(class))
    }

    pub fn css_classes(&self) -> Vec<String> {
        self.doc
            .state
            .borrow()
            .dom
            .node(self.id)
            .map(|node| node.classes.clone())
            .unwrap_or_default()
    }

    pub fn set_visible(&self, visible: bool) {
        let mut changed = false;
        {
            let mut state = self.doc.state.borrow_mut();
            let current = state.dom.is_visible(self.id);
            if current != visible {
                state.dom.set_visible(self.id, visible);
                changed = true;
            }
        }
        if changed {
            self.dirty();
            let doc = Rc::clone(&self.doc);
            let id = self.id;
            let callbacks = {
                let state = doc.state.borrow();
                state
                    .handlers
                    .get(&id)
                    .map(|h| h.visible_changed.clone())
                    .unwrap_or_default()
            };
            for cb in callbacks {
                cb(&Widget {
                    doc: Rc::clone(&doc),
                    id,
                });
            }
        }
    }

    pub fn is_visible(&self) -> bool {
        self.doc.state.borrow().dom.is_visible(self.id)
    }

    pub fn set_opacity(&self, opacity: f64) {
        let opacity = (opacity as f32).clamp(0.0, 1.0);
        let mut changed = false;
        {
            let mut state = self.doc.state.borrow_mut();
            if state.manual_opacity.get(&self.id) != Some(&opacity) {
                state.manual_opacity.insert(self.id, opacity);
                changed = true;
            }
        }
        if changed {
            self.doc.invalidate_style();
            self.dirty();
        }
    }

    pub fn set_size_request(&self, width: i32, height: i32) {
        let width = (width >= 0).then_some(width as f32);
        let height = (height >= 0).then_some(height as f32);
        let mut changed = false;
        {
            let mut state = self.doc.state.borrow_mut();
            if let Some(node) = state.dom.node(self.id) {
                if node.request_width != width || node.request_height != height {
                    state.dom.set_size_request(self.id, width, height);
                    changed = true;
                }
            }
        }
        if changed {
            self.dirty();
        }
    }

    /// Marks the bar's root box so its left/right sections hug opposite ends.
    pub fn set_bar_box(&self) {
        let mut state = self.doc.state.borrow_mut();
        if let Some(node) = state.dom.node_mut(self.id) {
            node.bar_box = true;
        }
    }

    /// Marks a CenterBox center section that must stay centered in the surface.
    pub fn set_fixed_center(&self, axis: Option<Axis>) {
        let mut state = self.doc.state.borrow_mut();
        if let Some(node) = state.dom.node_mut(self.id) {
            node.fixed_center = axis;
        }
        drop(state);
        self.dirty();
    }

    pub fn set_hexpand(&self, expand: bool) {
        let mut changed = false;
        {
            let mut state = self.doc.state.borrow_mut();
            if let Some(node) = state.dom.node_mut(self.id) {
                if node.hexpand != expand {
                    node.hexpand = expand;
                    changed = true;
                }
            }
        }
        if changed {
            self.dirty();
        }
    }

    pub fn set_vexpand(&self, expand: bool) {
        let mut changed = false;
        {
            let mut state = self.doc.state.borrow_mut();
            if let Some(node) = state.dom.node_mut(self.id) {
                if node.vexpand != expand {
                    node.vexpand = expand;
                    changed = true;
                }
            }
        }
        if changed {
            self.dirty();
        }
    }

    pub fn hexpand(&self) -> bool {
        self.doc
            .state
            .borrow()
            .dom
            .node(self.id)
            .is_some_and(|node| node.hexpand)
    }

    pub fn vexpand(&self) -> bool {
        self.doc
            .state
            .borrow()
            .dom
            .node(self.id)
            .is_some_and(|node| node.vexpand)
    }

    pub fn set_halign(&self, align: Align) {
        {
            let mut state = self.doc.state.borrow_mut();
            if let Some(node) = state.dom.node_mut(self.id) {
                node.halign = Some(align);
            }
        }
        self.dirty();
    }

    pub fn set_valign(&self, align: Align) {
        {
            let mut state = self.doc.state.borrow_mut();
            if let Some(node) = state.dom.node_mut(self.id) {
                node.valign = Some(align);
            }
        }
        self.dirty();
    }

    pub fn set_margin_top(&self, margin: i32) {
        {
            let mut state = self.doc.state.borrow_mut();
            if let Some(node) = state.dom.node_mut(self.id) {
                node.margin_top = Some(margin as f32);
            }
        }
        self.dirty();
    }

    pub fn set_margin_bottom(&self, margin: i32) {
        {
            let mut state = self.doc.state.borrow_mut();
            if let Some(node) = state.dom.node_mut(self.id) {
                node.margin_bottom = Some(margin as f32);
            }
        }
        self.dirty();
    }

    pub fn set_margin_start(&self, margin: i32) {
        {
            let mut state = self.doc.state.borrow_mut();
            if let Some(node) = state.dom.node_mut(self.id) {
                node.margin_start = Some(margin as f32);
            }
        }
        self.dirty();
    }

    pub fn set_margin_end(&self, margin: i32) {
        {
            let mut state = self.doc.state.borrow_mut();
            if let Some(node) = state.dom.node_mut(self.id) {
                node.margin_end = Some(margin as f32);
            }
        }
        self.dirty();
    }

    pub fn layout_rect(&self) -> Option<LayoutRect> {
        self.doc
            .state
            .borrow()
            .dom
            .node(self.id)
            .and_then(|node| node.layout)
    }

    pub fn width(&self) -> i32 {
        self.layout_rect()
            .map(|rect| rect.width.round() as i32)
            .unwrap_or(0)
    }

    pub fn height(&self) -> i32 {
        self.layout_rect()
            .map(|rect| rect.height.round() as i32)
            .unwrap_or(0)
    }

    pub fn scale_factor(&self) -> i32 {
        1
    }

    pub fn is_realized(&self) -> bool {
        true
    }

    pub fn set_cursor_from_name(&self, name: Option<&str>) {
        let mut apply = None;
        {
            let mut state = self.doc.state.borrow_mut();
            match name {
                Some(name) if !name.is_empty() => {
                    state.cursors.insert(self.id, name.to_string());
                    if state.hover_path.contains(&self.id) {
                        state.current_cursor = name.to_string();
                        apply = Some(name.to_string());
                    }
                }
                _ => {
                    state.cursors.remove(&self.id);
                    if state.hover_path.contains(&self.id) {
                        state.current_cursor = "default".to_string();
                        apply = Some("default".to_string());
                    }
                }
            }
        }
        if let Some(name) = apply {
            if let Some(surface) = self.doc.state.borrow_mut().surface.as_mut() {
                surface.set_cursor(&name);
            }
        }
    }

    pub fn queue_draw(&self) {
        self.dirty();
    }

    pub fn queue_resize(&self) {
        self.dirty();
    }

    /// Initializes the engine graph payload for this node (`AGraph`).
    pub fn init_graph(&self, graph_type: waybar_engine::dom::GraphType, datapoints: u16) {
        {
            let mut state = self.doc.state.borrow_mut();
            state.dom.set_graph(
                self.id,
                waybar_engine::dom::GraphData {
                    graph_type,
                    values: Vec::new(),
                    datapoints,
                },
            );
        }
        self.dirty();
    }

    /// Replaces the values painted by a graph node.
    pub fn set_graph_values(&self, values: &[i32]) {
        {
            let mut state = self.doc.state.borrow_mut();
            if let Some(graph) = state.dom.graph_mut(self.id) {
                graph.values.clear();
                graph.values.extend_from_slice(values);
            }
        }
        self.dirty();
    }

    pub fn set_visible_changed<F: Fn(&Widget) + 'static>(&self, f: F) {
        let mut state = self.doc.state.borrow_mut();
        state
            .handlers
            .entry(self.id)
            .or_default()
            .visible_changed
            .push(Rc::new(f));
    }

    // ---- hierarchy ----

    fn append_nodes(&self, child: NodeId, prepend: bool) {
        {
            let mut state = self.doc.state.borrow_mut();
            if !state.dom.contains(self.id) || !state.dom.contains(child) {
                return;
            }
            // Reject self- and ancestor-appends before detaching: otherwise a
            // cycle would be created in the DOM arena.
            let mut cursor = Some(self.id);
            while let Some(id) = cursor {
                if id == child {
                    return;
                }
                cursor = state.dom.node(id).and_then(|node| node.parent);
            }
            let current_parent = state.dom.node(child).and_then(|node| node.parent);
            if current_parent.is_some() {
                detach_from_parent(&mut state.dom, child);
            }
            state.dom.append_child(self.id, child);
            if prepend {
                // Dom prepends are simulated by adding the child and moving
                // it to the front of the parent's child list.
                if let Some(parent) = state.dom.node_mut(self.id) {
                    if let Some(position) = parent.children.iter().position(|c| *c == child) {
                        if position != 0 {
                            let id = parent.children.remove(position);
                            parent.children.insert(0, id);
                        }
                    }
                }
            }
            state.dom.refresh_child_pseudos(self.id);
        }
        self.doc.invalidate_style();
        self.dirty();
    }

    pub fn append(&self, child: &Widget) {
        if !Rc::ptr_eq(&self.doc, &child.doc) {
            log::warn!("ui: refusing to append widget from another document");
            return;
        }
        self.append_nodes(child.id, false);
    }

    pub fn prepend(&self, child: &Widget) {
        if !Rc::ptr_eq(&self.doc, &child.doc) {
            log::warn!("ui: refusing to prepend widget from another document");
            return;
        }
        self.append_nodes(child.id, true);
    }

    pub fn remove(&self, child: &Widget) {
        if !Rc::ptr_eq(&self.doc, &child.doc) {
            return;
        }
        {
            let mut state = self.doc.state.borrow_mut();
            if let Some(node) = state.dom.node(child.id) {
                if node.parent == Some(self.id) {
                    detach_from_parent(&mut state.dom, child.id);
                    state.dom.refresh_child_pseudos(self.id);
                }
            }
        }
        self.doc.invalidate_style();
        self.dirty();
    }

    /// Destroys this widget and its descendants, releasing DOM nodes and all
    /// per-node UI state (handlers, tooltips, animations). Reparenting uses
    /// `remove` instead.
    pub fn destroy(&self) {
        self.doc.destroy_node(self.id);
    }

    pub fn set_child(&self, child: Option<&Widget>) {
        let existing = {
            let state = self.doc.state.borrow();
            state
                .dom
                .node(self.id)
                .map(|node| node.children.clone())
                .unwrap_or_default()
        };
        for id in existing {
            let child = Widget {
                doc: Rc::clone(&self.doc),
                id,
            };
            self.remove(&child);
        }
        if let Some(child) = child {
            if Rc::ptr_eq(&self.doc, &child.doc) {
                self.append(child);
            } else {
                log::warn!("ui: refusing to adopt widget from another document");
            }
        }
    }

    pub fn child(&self) -> Option<Widget> {
        let state = self.doc.state.borrow();
        let id = state.dom.node(self.id)?.children.first().copied()?;
        Some(Widget {
            doc: Rc::clone(&self.doc),
            id,
        })
    }

    pub fn first_child(&self) -> Option<Widget> {
        self.child()
    }

    pub fn children(&self) -> Vec<Widget> {
        let state = self.doc.state.borrow();
        state
            .dom
            .node(self.id)
            .map(|node| node.children.clone())
            .unwrap_or_default()
            .into_iter()
            .map(|id| Widget {
                doc: Rc::clone(&self.doc),
                id,
            })
            .collect()
    }

    pub fn next_sibling(&self) -> Option<Widget> {
        let state = self.doc.state.borrow();
        let node = state.dom.node(self.id)?;
        let parent = node.parent?;
        let siblings = &state.dom.node(parent)?.children;
        let position = siblings.iter().position(|id| *id == self.id)?;
        let next = siblings.get(position + 1).copied()?;
        Some(Widget {
            doc: Rc::clone(&self.doc),
            id: next,
        })
    }

    pub fn parent(&self) -> Option<Widget> {
        let state = self.doc.state.borrow();
        let parent = state.dom.node(self.id)?.parent?;
        Some(Widget {
            doc: Rc::clone(&self.doc),
            id: parent,
        })
    }

    pub fn root(&self) -> Option<Widget> {
        let state = self.doc.state.borrow();
        let root = state.dom.root()?;
        Some(Widget {
            doc: Rc::clone(&self.doc),
            id: root,
        })
    }

    pub fn reorder_child_after(&self, child: &Widget, sibling: Option<&Widget>) {
        if !Rc::ptr_eq(&self.doc, &child.doc)
            || sibling.is_some_and(|sibling| !Rc::ptr_eq(&self.doc, &sibling.doc))
        {
            return;
        }
        {
            let mut state = self.doc.state.borrow_mut();
            let siblings = match state.dom.node(self.id) {
                Some(node) => node.children.clone(),
                None => return,
            };
            if !siblings.contains(&child.id) {
                return;
            }
            let mut order: Vec<NodeId> =
                siblings.into_iter().filter(|id| *id != child.id).collect();
            let position = match sibling {
                None => order.len(),
                Some(sibling) => order
                    .iter()
                    .position(|id| *id == sibling.id)
                    .map(|index| index + 1)
                    .unwrap_or(order.len()),
            };
            order.insert(position.min(order.len()), child.id);
            if let Some(node) = state.dom.node_mut(self.id) {
                node.children = order;
            }
            state.dom.refresh_child_pseudos(self.id);
        }
        self.doc.invalidate_style();
        self.dirty();
    }

    // ---- state / tooltip ----

    pub fn set_state_flags(&self, flags: StateFlags, clear: bool) {
        let mut changed = false;
        {
            let mut state = self.doc.state.borrow_mut();
            let entry = state.state_flags.entry(self.id).or_default();
            if clear {
                *entry = StateFlags::default();
            }
            entry.insert(flags);
            if let Some(node) = state.dom.node_mut(self.id) {
                if flags.contains(StateFlags::PRELIGHT) && !node.pseudo.contains(PseudoState::HOVER)
                {
                    node.pseudo.insert(PseudoState::HOVER);
                    changed = true;
                }
                if flags.contains(StateFlags::ACTIVE) && !node.pseudo.contains(PseudoState::ACTIVE)
                {
                    node.pseudo.insert(PseudoState::ACTIVE);
                    changed = true;
                }
            }
            if changed {
                state.style_epoch = state.style_epoch.wrapping_add(1);
            }
        }
        if changed {
            self.dirty();
        }
    }

    pub fn unset_state_flags(&self, flags: StateFlags) {
        let mut changed = false;
        {
            let mut state = self.doc.state.borrow_mut();
            if let Some(entry) = state.state_flags.get_mut(&self.id) {
                entry.remove(flags);
            }
            if let Some(node) = state.dom.node_mut(self.id) {
                if flags.contains(StateFlags::PRELIGHT) && node.pseudo.contains(PseudoState::HOVER)
                {
                    node.pseudo.remove(PseudoState::HOVER);
                    changed = true;
                }
                if flags.contains(StateFlags::ACTIVE) && node.pseudo.contains(PseudoState::ACTIVE) {
                    node.pseudo.remove(PseudoState::ACTIVE);
                    changed = true;
                }
            }
            if changed {
                state.style_epoch = state.style_epoch.wrapping_add(1);
            }
        }
        if changed {
            self.dirty();
        }
    }

    pub fn state_flags(&self) -> StateFlags {
        let state = self.doc.state.borrow();
        state.state_flags.get(&self.id).copied().unwrap_or_default()
    }

    pub fn set_has_tooltip(&self, enabled: bool) {
        if !enabled {
            let was_target = {
                let mut state = self.doc.state.borrow_mut();
                state.tooltips.remove(&self.id);
                state.plain_tooltips.remove(&self.id);
                state.custom_tooltips.remove(&self.id);
                state.tooltip_target == Some(self.id)
            };
            if was_target {
                self.doc.dismiss_tooltip();
            }
        }
    }

    pub fn set_tooltip_markup(&self, markup: Option<&str>) {
        {
            let mut state = self.doc.state.borrow_mut();
            match markup {
                Some(markup) if !markup.is_empty() => {
                    state.plain_tooltips.remove(&self.id);
                    state.custom_tooltips.remove(&self.id);
                    state.tooltips.insert(self.id, markup.to_string());
                }
                _ => {
                    state.tooltips.remove(&self.id);
                    state.plain_tooltips.remove(&self.id);
                    state.custom_tooltips.remove(&self.id);
                }
            }
        }
        let doc = Rc::clone(&self.doc);
        doc.refresh_tooltip_target(self.id);
    }

    pub fn tooltip_markup(&self) -> Option<String> {
        self.doc.state.borrow().tooltips.get(&self.id).cloned()
    }

    pub fn set_tooltip_text(&self, text: Option<&str>) {
        {
            let mut state = self.doc.state.borrow_mut();
            match text {
                Some(text) if !text.is_empty() => {
                    state.tooltips.remove(&self.id);
                    state.custom_tooltips.remove(&self.id);
                    state.plain_tooltips.insert(self.id, text.to_string());
                }
                _ => {
                    state.plain_tooltips.remove(&self.id);
                    state.tooltips.remove(&self.id);
                    state.custom_tooltips.remove(&self.id);
                }
            }
        }
        let doc = Rc::clone(&self.doc);
        doc.refresh_tooltip_target(self.id);
    }

    pub fn trigger_tooltip_query(&self) {
        let doc = Rc::clone(&self.doc);
        doc.refresh_tooltip_target(self.id);
    }

    pub fn color(&self) -> gdk::RGBA {
        let state = self.doc.state.borrow();
        let style = state.dom.node(self.id).map(|node| node.style.clone());
        match style {
            Some(style) => {
                gdk::RGBA::new(style.color.r, style.color.g, style.color.b, style.color.a)
            }
            None => gdk::RGBA::default(),
        }
    }

    // ---- event handler registration ----

    /// Registers a widget tree as the custom tooltip content (GTK
    /// `GtkTooltip::set_custom`); the tooltip runtime renders it like a
    /// popup. Replaces the old `connect_query_tooltip` callbacks.
    pub fn set_custom_tooltip(&self, content: &Widget) {
        if !Rc::ptr_eq(&self.doc, &content.doc) {
            log::warn!("ui: refusing custom tooltip from another document");
            return;
        }
        {
            let mut state = self.doc.state.borrow_mut();
            state.custom_tooltips.insert(self.id, content.id);
            state.tooltips.remove(&self.id);
            state.plain_tooltips.remove(&self.id);
        }
        let doc = Rc::clone(&self.doc);
        doc.refresh_tooltip_target(self.id);
    }

    pub fn on_press<F: Fn(&Widget, u32, i32, f64, f64) -> bool + 'static>(&self, f: F) {
        let mut state = self.doc.state.borrow_mut();
        state
            .handlers
            .entry(self.id)
            .or_default()
            .press
            .push(Rc::new(f));
    }

    pub fn on_release<F: Fn(&Widget, u32, f64, f64) + 'static>(&self, f: F) {
        let mut state = self.doc.state.borrow_mut();
        state
            .handlers
            .entry(self.id)
            .or_default()
            .release
            .push(Rc::new(f));
    }

    pub fn connect_clicked<F: Fn(&Widget) + 'static>(&self, f: F) {
        let mut state = self.doc.state.borrow_mut();
        state
            .handlers
            .entry(self.id)
            .or_default()
            .click
            .push(Rc::new(f));
    }

    pub fn on_scroll<F: Fn(&Widget, f64, f64, f64, f64) -> bool + 'static>(&self, f: F) {
        let mut state = self.doc.state.borrow_mut();
        state
            .handlers
            .entry(self.id)
            .or_default()
            .scroll
            .push(Rc::new(f));
    }

    pub fn on_scroll_capture<F: Fn(&Widget, f64, f64, f64, f64) -> bool + 'static>(&self, f: F) {
        let mut state = self.doc.state.borrow_mut();
        state
            .handlers
            .entry(self.id)
            .or_default()
            .scroll_capture
            .push(Rc::new(f));
    }

    pub fn on_enter<F: Fn(&Widget) + 'static>(&self, f: F) {
        let mut state = self.doc.state.borrow_mut();
        state
            .handlers
            .entry(self.id)
            .or_default()
            .enter
            .push(Rc::new(f));
    }

    pub fn on_leave<F: Fn(&Widget) + 'static>(&self, f: F) {
        let mut state = self.doc.state.borrow_mut();
        state
            .handlers
            .entry(self.id)
            .or_default()
            .leave
            .push(Rc::new(f));
    }

    pub fn on_motion<F: Fn(&Widget, f64, f64) + 'static>(&self, f: F) {
        let mut state = self.doc.state.borrow_mut();
        state
            .handlers
            .entry(self.id)
            .or_default()
            .motion
            .push(Rc::new(f));
    }

    pub(crate) fn set_value_internal(&self, value: f32) -> bool {
        let moved = {
            let mut state = self.doc.state.borrow_mut();
            match state.dom.slider_mut(self.id) {
                Some(slider) => {
                    let clamped = value.clamp(slider.min, slider.max);
                    let changed = (slider.value - clamped).abs() > f32::EPSILON;
                    slider.value = clamped;
                    changed
                }
                None => false,
            }
        };
        if moved {
            self.dirty();
        }
        let value = self.slider_value();
        if moved {
            let callbacks = {
                let state = self.doc.state.borrow();
                state
                    .handlers
                    .get(&self.id)
                    .map(|h| h.value_changed.clone())
                    .unwrap_or_default()
            };
            for cb in callbacks {
                cb(self, value);
            }
        }
        moved
    }

    pub(crate) fn slider_value(&self) -> f64 {
        self.doc
            .state
            .borrow()
            .dom
            .node(self.id)
            .and_then(|node| node.slider.as_ref())
            .map(|slider| f64::from(slider.value))
            .unwrap_or(0.0)
    }

    pub(crate) fn add_value_changed<F: Fn(&Widget, f64) + 'static>(&self, f: F) {
        let mut state = self.doc.state.borrow_mut();
        state
            .handlers
            .entry(self.id)
            .or_default()
            .value_changed
            .push(Rc::new(f));
    }
}

fn detach_from_parent(dom: &mut Dom, child: NodeId) {
    let Some(parent) = dom.node(child).and_then(|node| node.parent) else {
        return;
    };
    if let Some(parent_node) = dom.node_mut(parent) {
        parent_node.children.retain(|id| *id != child);
    }
    if let Some(node) = dom.node_mut(child) {
        node.parent = None;
    }
    dom.refresh_child_pseudos(parent);
}

impl AsRef<Widget> for Widget {
    fn as_ref(&self) -> &Widget {
        self
    }
}

// ---------------------------------------------------------------------------
// Concrete widget newtypes.
// ---------------------------------------------------------------------------

macro_rules! widget_newtype {
    ($name:ident) => {
        #[derive(Clone, Debug, PartialEq, Eq)]
        pub struct $name(pub Widget);

        impl $name {
            pub fn inner(&self) -> &Widget {
                &self.0
            }
        }

        impl std::ops::Deref for $name {
            type Target = Widget;
            fn deref(&self) -> &Widget {
                &self.0
            }
        }

        impl AsRef<Widget> for $name {
            fn as_ref(&self) -> &Widget {
                &self.0
            }
        }

        impl From<$name> for Widget {
            fn from(value: $name) -> Widget {
                value.0
            }
        }
    };
}

widget_newtype!(Box);
widget_newtype!(Label);
widget_newtype!(Image);
widget_newtype!(Button);
widget_newtype!(Revealer);
widget_newtype!(DrawingArea);
widget_newtype!(Scale);
widget_newtype!(Window);
widget_newtype!(Overlay);
widget_newtype!(PopoverMenu);

impl Box {
    pub fn new(orientation: Orientation, spacing: i32) -> Self {
        let widget = Widget::new_node("box");
        {
            let mut state = widget.doc.state.borrow_mut();
            state.dom.set_axis(
                widget.id,
                match orientation {
                    Orientation::Horizontal => Axis::Horizontal,
                    Orientation::Vertical => Axis::Vertical,
                },
            );
            state.dom.set_spacing(widget.id, spacing.max(0) as f32);
        }
        Self(widget)
    }

    pub fn set_orientation(&self, orientation: Orientation) {
        {
            let mut state = self.0.doc.state.borrow_mut();
            state.dom.set_axis(
                self.0.id,
                match orientation {
                    Orientation::Horizontal => Axis::Horizontal,
                    Orientation::Vertical => Axis::Vertical,
                },
            );
        }
        self.0.dirty();
    }

    pub fn orientation(&self) -> Orientation {
        let state = self.0.doc.state.borrow();
        match state.dom.node(self.0.id).map(|node| node.axis) {
            Some(Axis::Vertical) => Orientation::Vertical,
            _ => Orientation::Horizontal,
        }
    }

    pub fn set_homogeneous(&self, homogeneous: bool) {
        let mut changed = false;
        {
            let mut state = self.0.doc.state.borrow_mut();
            if let Some(node) = state.dom.node_mut(self.0.id) {
                if node.homogeneous != homogeneous {
                    node.homogeneous = homogeneous;
                    changed = true;
                }
            }
        }
        if changed {
            self.0.dirty();
        }
    }

    pub fn set_spacing(&self, spacing: i32) {
        let spacing = spacing.max(0) as f32;
        let mut changed = false;
        {
            let mut state = self.0.doc.state.borrow_mut();
            let same = state
                .dom
                .node(self.0.id)
                .is_some_and(|node| (node.spacing - spacing).abs() < f32::EPSILON);
            if !same {
                state.dom.set_spacing(self.0.id, spacing);
                changed = true;
            }
        }
        if changed {
            self.0.dirty();
        }
    }

    pub fn spacing(&self) -> i32 {
        self.0
            .doc
            .state
            .borrow()
            .dom
            .node(self.0.id)
            .map(|node| node.spacing.round() as i32)
            .unwrap_or(0)
    }

    pub fn append(&self, child: &impl AsRef<Widget>) {
        self.0.append(child.as_ref());
    }

    pub fn prepend(&self, child: &impl AsRef<Widget>) {
        self.0.prepend(child.as_ref());
    }

    pub fn remove(&self, child: &impl AsRef<Widget>) {
        self.0.remove(child.as_ref());
    }

    pub fn first_child(&self) -> Option<Widget> {
        self.0.first_child()
    }
}

impl Label {
    pub fn new(text: Option<&str>) -> Self {
        let widget = Widget::new_node("label");
        if let Some(text) = text {
            {
                let mut state = widget.doc.state.borrow_mut();
                state.dom.set_text(widget.id, text);
            }
        }
        Self(widget)
    }

    pub fn set_label(&self, text: &str) {
        let mut changed = false;
        {
            let mut state = self.0.doc.state.borrow_mut();
            let same = state
                .dom
                .node(self.0.id)
                .is_some_and(|node| node.text == text && !node.markup);
            if !same {
                state.dom.set_text(self.0.id, text);
                changed = true;
            }
        }
        if changed {
            self.0.dirty();
        }
    }

    pub fn label(&self) -> String {
        self.0
            .doc
            .state
            .borrow()
            .dom
            .node(self.0.id)
            .map(|node| {
                if node.markup {
                    waybar_engine::markup::parse(&node.text)
                        .into_iter()
                        .map(|run| run.text)
                        .collect::<String>()
                } else {
                    node.text.clone()
                }
            })
            .unwrap_or_default()
    }

    pub fn set_markup(&self, markup: &str) {
        let mut changed = false;
        {
            let mut state = self.0.doc.state.borrow_mut();
            let same = state
                .dom
                .node(self.0.id)
                .is_some_and(|node| node.text == markup && node.markup);
            if !same {
                state.dom.set_markup(self.0.id, markup);
                changed = true;
            }
        }
        if changed {
            self.0.dirty();
        }
    }

    pub fn set_ellipsize(&self, mode: pango::EllipsizeMode) {
        {
            let mut state = self.0.doc.state.borrow_mut();
            if let Some(node) = state.dom.node_mut(self.0.id) {
                node.ellipsize = !matches!(mode, pango::EllipsizeMode::None);
            }
        }
        self.0.dirty();
    }

    pub fn set_max_width_chars(&self, chars: i32) {
        {
            let mut state = self.0.doc.state.borrow_mut();
            if let Some(node) = state.dom.node_mut(self.0.id) {
                node.max_width_chars = (chars >= 0).then_some(chars as u32);
            }
        }
        self.0.dirty();
    }

    pub fn max_width_chars(&self) -> i32 {
        self.0
            .doc
            .state
            .borrow()
            .dom
            .node(self.0.id)
            .and_then(|node| node.max_width_chars)
            .map(|chars| chars as i32)
            .unwrap_or(-1)
    }

    pub fn set_width_chars(&self, chars: i32) {
        {
            let mut state = self.0.doc.state.borrow_mut();
            if let Some(node) = state.dom.node_mut(self.0.id) {
                node.width_chars = (chars >= 0).then_some(chars as u32);
            }
        }
        self.0.dirty();
    }

    pub fn set_single_line_mode(&self, single: bool) {
        {
            let mut state = self.0.doc.state.borrow_mut();
            if let Some(node) = state.dom.node_mut(self.0.id) {
                node.single_line = single;
            }
        }
        self.0.dirty();
    }

    pub fn set_wrap(&self, _wrap: bool) {}

    pub fn set_justify(&self, justify: Justification) {
        {
            let mut state = self.0.doc.state.borrow_mut();
            if let Some(node) = state.dom.node_mut(self.0.id) {
                node.justify = match justify {
                    Justification::Left => DomJustify::Left,
                    Justification::Center => DomJustify::Center,
                    Justification::Right => DomJustify::Right,
                };
            }
        }
        self.0.dirty();
    }

    pub fn set_xalign(&self, align: f32) {
        {
            let mut state = self.0.doc.state.borrow_mut();
            if let Some(node) = state.dom.node_mut(self.0.id) {
                node.xalign = Some(align.clamp(0.0, 1.0));
            }
        }
        self.0.dirty();
    }

    pub fn set_yalign(&self, align: f32) {
        {
            let mut state = self.0.doc.state.borrow_mut();
            if let Some(node) = state.dom.node_mut(self.0.id) {
                node.yalign = Some(align.clamp(0.0, 1.0));
            }
        }
        self.0.dirty();
    }

    pub fn set_angle(&self, angle: f32) {
        let degrees = angle.rem_euclid(360.0).round() as u16;
        {
            let mut state = self.0.doc.state.borrow_mut();
            if let Some(node) = state.dom.node_mut(self.0.id) {
                node.rotate = match degrees {
                    90 | 180 | 270 => degrees,
                    _ => 0,
                };
            }
        }
        self.0.dirty();
    }

    pub fn set_fit_height(&self, fit_height: bool) {
        {
            let mut state = self.0.doc.state.borrow_mut();
            if let Some(node) = state.dom.node_mut(self.0.id) {
                node.fit_height = fit_height;
            }
        }
        self.0.dirty();
    }

    pub fn fit_height(&self) -> bool {
        self.0
            .doc
            .state
            .borrow()
            .dom
            .node(self.0.id)
            .is_some_and(|node| node.fit_height)
    }
}

impl Image {
    pub fn new() -> Self {
        Self(Widget::new_node("image"))
    }

    pub fn from_icon_name(name: &str) -> Self {
        let image = Self::new();
        image.set_icon_name(Some(name));
        image
    }

    pub fn set_pixel_size(&self, size: i32) {
        {
            let mut state = self.0.doc.state.borrow_mut();
            if let Some(node) = state.dom.node_mut(self.0.id) {
                node.image_size = (size > 0).then_some((size as f32, size as f32));
            }
        }
        self.0.dirty();
    }

    pub fn set_icon_name(&self, name: Option<&str>) {
        let Some(name) = name else {
            self.clear();
            return;
        };
        let resolved = self.0.doc.resolve_icon(name);
        {
            let mut state = self.0.doc.state.borrow_mut();
            if let Some((source, symbolic)) = resolved {
                let size = state.dom.node(self.0.id).and_then(|node| node.image_size);
                state.dom.set_image(self.0.id, source);
                if let Some(node) = state.dom.node_mut(self.0.id) {
                    node.image_recolor = symbolic;
                    node.image_size = size;
                    node.visible = true;
                }
            } else {
                // Keep the requested pixel size so a later successful lookup
                // (theme ready, icon appears) is visible instead of 0×0.
                let size = state.dom.node(self.0.id).and_then(|node| node.image_size);
                state.dom.clear_image(self.0.id);
                if let Some(node) = state.dom.node_mut(self.0.id) {
                    node.image_size = size;
                }
            }
        }
        self.0.dirty();
    }

    pub fn set_from_file(&self, path: Option<&Path>) {
        let Some(path) = path else {
            self.clear();
            return;
        };
        let source = ImageSource::file(path);
        let symbolic = is_symbolic_path(path);
        {
            let mut state = self.0.doc.state.borrow_mut();
            let size = state.dom.node(self.0.id).and_then(|node| node.image_size);
            state.dom.set_image(self.0.id, source);
            if let Some(node) = state.dom.node_mut(self.0.id) {
                node.image_recolor = symbolic;
                node.image_size = size;
                node.visible = true;
            }
        }
        self.0.dirty();
    }

    pub fn set_paintable(&self, texture: Option<&gdk::Texture>) {
        let Some(texture) = texture else {
            self.clear();
            return;
        };
        {
            let mut state = self.0.doc.state.borrow_mut();
            let size = state.dom.node(self.0.id).and_then(|node| node.image_size);
            state.dom.set_image(self.0.id, texture.source.clone());
            if let Some(node) = state.dom.node_mut(self.0.id) {
                node.image_size = size;
                node.image_recolor = false;
                node.visible = true;
            }
        }
        self.0.dirty();
    }

    pub fn set_pixels(
        &self,
        key: &str,
        width: u32,
        height: u32,
        pixels: impl Into<std::sync::Arc<[u8]>>,
    ) {
        {
            let mut state = self.0.doc.state.borrow_mut();
            let size = state.dom.node(self.0.id).and_then(|node| node.image_size);
            state
                .dom
                .set_image(self.0.id, ImageSource::pixels(key, width, height, pixels));
            if let Some(node) = state.dom.node_mut(self.0.id) {
                node.image_size = size.or(Some((width as f32, height as f32)));
                node.image_recolor = false;
                node.visible = true;
            }
        }
        self.0.dirty();
    }

    pub fn clear(&self) {
        {
            let mut state = self.0.doc.state.borrow_mut();
            state.dom.clear_image(self.0.id);
            if let Some(node) = state.dom.node_mut(self.0.id) {
                node.image_recolor = false;
            }
        }
        self.0.dirty();
    }
}

impl Default for Image {
    fn default() -> Self {
        Self::new()
    }
}

impl Button {
    pub fn new() -> Self {
        Self(Widget::new_node("button"))
    }

    pub fn new_with_label(label: &str) -> Self {
        let button = Self::new();
        let label = Label::new(Some(label));
        button.0.set_child(Some(&label));
        button
    }

    pub fn set_label(&self, label: &str) {
        if let Some(child) = self.0.child() {
            let label_widget = Label(child);
            label_widget.set_label(label);
        } else {
            let label_widget = Label::new(Some(label));
            self.0.set_child(Some(&label_widget));
        }
    }

    pub fn set_has_frame(&self, frame: bool) {
        if frame {
            self.0.remove_css_class("flat");
        } else {
            self.0.add_css_class("flat");
        }
    }

    pub fn connect_clicked<F: Fn(&Button) + 'static>(&self, f: F) {
        let inner = self.0.clone();
        self.0.connect_clicked(move |_| {
            let button = Button(inner.clone());
            f(&button);
        });
    }
}

impl Default for Button {
    fn default() -> Self {
        Self::new()
    }
}

impl Revealer {
    pub fn new() -> Self {
        Self(Widget::new_node("revealer"))
    }

    pub fn set_transition_type(&self, _transition: RevealerTransitionType) {}
    pub fn set_transition_duration(&self, _duration: u32) {}

    pub fn set_reveal_child(&self, reveal: bool) {
        self.0.set_visible(reveal);
    }

    pub fn is_child_revealed(&self) -> bool {
        self.0.is_visible()
    }

    pub fn set_child(&self, child: Option<&impl AsRef<Widget>>) {
        self.0.set_child(child.map(AsRef::as_ref));
    }

    pub fn child(&self) -> Option<Widget> {
        self.0.child()
    }
}

impl Default for Revealer {
    fn default() -> Self {
        Self::new()
    }
}

impl DrawingArea {
    pub fn new() -> Self {
        Self(Widget::new_node("drawing-area"))
    }

    pub fn set_draw_func<F: Fn(&DrawingArea, i32, i32) + 'static>(&self, f: F) {
        // Graphs are rendered natively by the engine; keep the callback for
        // API compatibility with the old GTK4 construction site.
        let _ = Rc::new(f);
    }
}

impl Default for DrawingArea {
    fn default() -> Self {
        Self::new()
    }
}

/// Minimal `GtkAdjustment` handle used to establish a slider's range.
#[derive(Clone, Debug)]
pub struct Adjustment {
    pub value: f64,
    pub lower: f64,
    pub upper: f64,
    pub step_increment: f64,
    pub page_increment: f64,
    pub page_size: f64,
}

impl Adjustment {
    pub fn new(
        value: f64,
        lower: f64,
        upper: f64,
        step_increment: f64,
        page_increment: f64,
        page_size: f64,
    ) -> Self {
        Self {
            value,
            lower,
            upper,
            step_increment,
            page_increment,
            page_size,
        }
    }

    pub fn value(&self) -> f64 {
        self.value
    }

    pub fn upper(&self) -> f64 {
        self.upper
    }

    pub fn lower(&self) -> f64 {
        self.lower
    }
}

impl Scale {
    pub fn new(orientation: Orientation, adjustment: Option<&Adjustment>) -> Self {
        let widget = Widget::new_node("scale");
        let vertical = orientation == Orientation::Vertical;
        widget.add_css_class(if vertical { "vertical" } else { "horizontal" });
        {
            let mut state = widget.doc.state.borrow_mut();
            state.dom.set_axis(
                widget.id,
                if vertical {
                    Axis::Vertical
                } else {
                    Axis::Horizontal
                },
            );
            let trough = state.dom.create_node("trough");
            let highlight = state.dom.create_node("highlight");
            let knob = state.dom.create_node("slider");
            state.dom.set_visible(highlight, false);
            state.dom.set_visible(knob, false);
            state.dom.append_child(widget.id, trough);
            state.dom.append_child(trough, highlight);
            state.dom.append_child(trough, knob);
        }
        let mut value = 0.0f32;
        let mut min = 0.0f32;
        let mut max = 100.0f32;
        if let Some(adjustment) = adjustment {
            value = adjustment.value as f32;
            min = adjustment.lower as f32;
            max = adjustment.upper as f32;
        }
        {
            let mut state = widget.doc.state.borrow_mut();
            state.dom.set_slider(
                widget.id,
                SliderData {
                    value,
                    min,
                    max,
                    vertical,
                    inverted: false,
                    ..SliderData::default()
                },
            );
        }
        Self(widget)
    }

    pub fn set_inverted(&self, inverted: bool) {
        {
            let mut state = self.0.doc.state.borrow_mut();
            if let Some(slider) = state.dom.slider_mut(self.0.id) {
                slider.inverted = inverted;
            }
        }
        self.0.dirty();
    }

    pub fn set_draw_value(&self, _draw: bool) {}

    pub fn set_adjustment(&self, adjustment: &Adjustment) {
        {
            let mut state = self.0.doc.state.borrow_mut();
            if let Some(slider) = state.dom.slider_mut(self.0.id) {
                slider.min = adjustment.lower as f32;
                let upper = adjustment.upper;
                let step = if adjustment.step_increment > 0.0 {
                    adjustment.step_increment
                } else {
                    1.0
                };
                slider.max = (upper - step).max(adjustment.lower) as f32;
                slider.value = (adjustment.value as f32).clamp(slider.min, slider.max);
            }
        }
        self.0.dirty();
    }

    pub fn value(&self) -> f64 {
        self.0.slider_value()
    }

    pub fn set_value(&self, value: f64) {
        self.0.set_value_internal(value as f32);
    }

    pub fn connect_value_changed<F: Fn(&Scale) + 'static>(&self, f: F) {
        let inner = self.0.clone();
        self.0.add_value_changed(move |_, _| {
            let scale = Scale(inner.clone());
            f(&scale);
        });
    }
}

impl Window {
    /// Creates a new window document with the root `window` node.
    pub fn new() -> Self {
        let (doc, root) = UiDoc::new_window();
        let widget = Widget {
            doc: doc.clone(),
            id: root,
        };
        CURRENT_DOC.with(|slot| {
            *slot.borrow_mut() = Some(Rc::downgrade(&doc));
        });
        Self(widget)
    }

    pub fn doc(&self) -> Rc<UiDoc> {
        Rc::clone(&self.0.doc)
    }

    pub fn set_title(&self, title: &str) {
        self.0.doc.set_title(title);
    }

    pub fn set_decorated(&self, _decorated: bool) {}

    pub fn set_default_size(&self, width: i32, height: i32) {
        self.0.set_size_request(width, height);
    }

    pub fn present(&self) {
        self.0.doc.set_surface_visible(true);
    }

    pub fn close(&self) {
        self.0.doc.set_surface_visible(false);
    }

    pub fn surface_size(&self) -> (u32, u32) {
        self.0.doc.surface_size()
    }

    pub fn attach_surface(&self, surface: impl Surface + 'static) {
        self.0.doc.attach_surface(surface);
    }

    pub fn configure_layer(&self, config: &WaylandLayerConfig) {
        self.0.doc.configure_layer(config);
    }

    pub fn set_geometry(&self, x: i32, y: i32, width: u32, height: u32) {
        self.0.doc.set_geometry(x, y, width, height);
    }

    pub fn set_monitor_bounds(&self, x: i32, y: i32, width: u32, height: u32) {
        self.0.doc.set_monitor_rect(x, y, width, height);
    }

    pub fn set_strut(&self, strut: [u32; 4], partial: [u32; 12]) {
        self.0.doc.set_strut(strut, partial);
    }

    pub fn set_stack_above(&self, above: bool) {
        self.0.doc.set_stack_above(above);
    }

    pub fn set_input_passthrough(&self, passthrough: bool) {
        self.0.doc.set_input_passthrough(passthrough);
    }

    pub fn set_surface_visible(&self, visible: bool) {
        self.0.doc.set_surface_visible(visible);
    }

    pub fn window_id(&self) -> Option<u32> {
        self.0.doc.window_id()
    }

    pub fn on_close<F: Fn(&Window) + 'static>(&self, f: F) {
        let widget = self.0.clone();
        let mut state = self.0.doc.state.borrow_mut();
        state.close_callbacks.push(Rc::new(move |_| {
            let window = Window(widget.clone());
            f(&window);
        }));
    }
}

impl Default for Window {
    fn default() -> Self {
        Self::new()
    }
}

impl Overlay {
    pub fn new() -> Self {
        Self(Widget::new_node("overlay"))
    }

    pub fn set_child(&self, child: Option<&impl AsRef<Widget>>) {
        self.0.set_child(child.map(AsRef::as_ref));
    }

    pub fn add_overlay(&self, child: &impl AsRef<Widget>) {
        self.0.append(child.as_ref());
    }
}

impl Default for Overlay {
    fn default() -> Self {
        Self::new()
    }
}

impl PopoverMenu {
    pub fn new() -> Self {
        Self(Widget::new_node("popover-menu"))
    }
}

impl Default for PopoverMenu {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Misc widget helpers used by existing module call sites.
// ---------------------------------------------------------------------------

pub fn widget_set_visible(widget: &impl AsRef<Widget>, visible: bool) {
    widget.as_ref().set_visible(visible);
}

pub fn markup_escape_text(text: &str) -> glib::GString {
    glib::markup_escape_text(text)
}

/// Small helper for `Widget::remove_from_parent` call sites.
pub fn remove_from_parent(widget: &impl AsRef<Widget>) {
    if let Some(parent) = widget.as_ref().parent() {
        parent.remove(widget.as_ref());
    }
}

/// Marker so `gtk4::IsA<Widget>`-style helper signatures can be replaced by
/// plain `&Widget` without changing call sites.
pub trait IsA<T> {}
impl<T> IsA<T> for Widget {}

/// A parsed `menu-file` (GtkBuilder XML subset): ordered item labels plus the
/// shell command executed when the item is activated.
#[derive(Clone, Debug, Default)]
pub struct Menu {
    /// Flattened item list kept for callers that inspect menu ids/labels.
    pub items: Vec<MenuItem>,
    /// Commands keyed by GtkBuilder object id (`Menu::execute`).
    pub commands: HashMap<String, String>,
    /// Hierarchical popup entries (ids assigned during parsing).
    pub entries: Vec<PopupMenuItem>,
    /// Commands keyed by `PopupMenuItem::id`.
    pub popup_commands: HashMap<i32, String>,
}

#[derive(Clone, Debug)]
pub struct MenuItem {
    pub id: String,
    pub label: String,
}

/// Entry rendered by popup menus (context menus, tray dbusmenu items).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PopupMenuItem {
    pub id: i32,
    pub label: String,
    pub enabled: bool,
    pub separator: bool,
    pub checked: Option<bool>,
    pub children: Vec<PopupMenuItem>,
}

impl Menu {
    pub fn execute(&self, id: &str) {
        if let Some(command) = self.commands.get(id) {
            if !command.is_empty() {
                let _ = crate::util::command::fork_exec(command, "GtkMenu");
            }
        }
    }

    /// Shows the popup menu anchored below `widget`. The UI runtime creates
    /// an override-redirect surface styled by the active stylesheet; clicking
    /// an item runs its `menu-actions` command.
    pub fn popup(&self, widget: &Widget) {
        let doc = widget.doc();
        let anchor = widget.layout_rect().unwrap_or_default();
        doc.show_menu(anchor, &self.entries, &self.popup_commands);
    }
}

/// Writes text to the X11 CLIPBOARD selection (`on-click-copy`).
pub fn clipboard_set_text(text: &str) {
    crate::util::x11_clipboard::set_text(text);
}

// Keep type inference for `ui::prelude` imports simple: modules only need the
// trait methods, which are inherent in this layer.
pub mod prelude {
    pub use gio::prelude::*;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_child_box_fills_surface_headlessly() {
        let (doc, root) = UiDoc::new_window();
        let root_widget = Widget {
            doc: Rc::clone(&doc),
            id: root,
        };
        with_current(Rc::clone(&doc), || {
            let bar = Box::new(Orientation::Horizontal, 0);
            let label = Label::new(Some("hi"));
            bar.append(&label);
            root_widget.set_child(Some(&bar));
        });
        {
            let mut state = doc.state.borrow_mut();
            let text = Rc::clone(&state.text);
            let mut text = text.borrow_mut();
            layout::compute(&mut state.dom, (200.0, 30.0), &mut text).unwrap();
        }
        let bar = root_widget.child().unwrap();
        let rect = bar.layout_rect().unwrap();
        assert_eq!((rect.width, rect.height), (200.0, 30.0));
    }

    #[test]
    fn box_append_deduplicates_and_reorders() {
        let (doc, _root) = UiDoc::new_window();
        with_current(Rc::clone(&doc), || {
            let parent = Box::new(Orientation::Horizontal, 0);
            let a = Label::new(Some("a"));
            let b = Label::new(Some("b"));
            parent.append(&a);
            parent.append(&b);
            // Re-appending moves an existing child instead of duplicating it.
            parent.append(&a);
            let names: Vec<String> = parent
                .children()
                .iter()
                .map(|child| Label(child.clone()).label())
                .collect();
            assert_eq!(names, ["b", "a"]);
            parent.reorder_child_after(&b, None);
            let names: Vec<String> = parent
                .children()
                .iter()
                .map(|child| Label(child.clone()).label())
                .collect();
            assert_eq!(names, ["a", "b"]);
        });
    }
}
