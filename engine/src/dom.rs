//! DOM arena mirroring Waybar's GTK widget hierarchy.
//!
//! Nodes are stored in a `Vec` with a free list and per-slot generation
//! counters, so removing a subtree invalidates stale [`NodeId`]s without
//! `Rc<RefCell<_>>` cycles.

use crate::css::style::ComputedStyle;
use crate::image::ImageSource;

/// Stable handle: slot index + generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NodeId {
    index: u32,
    generation: u32,
}

impl NodeId {
    pub fn index(self) -> u32 {
        self.index
    }
}

/// CSS pseudo-class state stored as bit flags.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PseudoState(u8);

impl PseudoState {
    pub const HOVER: Self = Self(1 << 0);
    pub const ACTIVE: Self = Self(1 << 1);
    pub const FOCUS: Self = Self(1 << 2);
    pub const FIRST_CHILD: Self = Self(1 << 3);
    pub const LAST_CHILD: Self = Self(1 << 4);
    pub const ONLY_CHILD: Self = Self(1 << 5);
    pub const DISABLED: Self = Self(1 << 6);
    pub const CHECKED: Self = Self(1 << 7);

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

/// Main axis of a container (GTK `GtkBox` orientation).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Axis {
    #[default]
    Horizontal,
    Vertical,
}

/// Rectangle in surface coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LayoutRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Mini graph modes mirroring `AGraph::GraphType`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GraphType {
    #[default]
    Line,
    Bar,
    Gauge,
}

/// Data painted by a graph node (`AGraph`, `cpu_graph`, `custom-graph`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphData {
    pub graph_type: GraphType,
    pub values: Vec<i32>,
    pub datapoints: u16,
}

/// Style resolved for GTK's synthetic slider subnodes (`trough`,
/// `highlight`, `slider`). Keeping these styles on the slider payload lets the
/// renderer paint themed tracks/fills/knobs without adding extra layout nodes
/// for the highlight and knob.
#[derive(Clone, Debug, PartialEq)]
pub struct SliderPartStyle {
    pub style: ComputedStyle,
    /// Whether at least one stylesheet rule matched the subnode.
    pub matched: bool,
}

/// State painted by a slider node (`ASlider`, `backlight/slider`,
/// `pulseaudio/slider`).
#[derive(Clone, Debug, PartialEq)]
pub struct SliderData {
    pub value: f32,
    pub min: f32,
    pub max: f32,
    pub vertical: bool,
    pub inverted: bool,
    pub trough_style: Option<SliderPartStyle>,
    pub highlight_style: Option<SliderPartStyle>,
    pub knob_style: Option<SliderPartStyle>,
}

impl Default for SliderData {
    fn default() -> Self {
        Self {
            value: 0.0,
            min: 0.0,
            max: 100.0,
            vertical: false,
            inverted: false,
            trough_style: None,
            highlight_style: None,
            knob_style: None,
        }
    }
}

/// Horizontal text justification for multi-line labels (`GtkJustification`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Justify {
    #[default]
    Left,
    Center,
    Right,
}

pub struct Node {
    generation: u32,
    pub tag: &'static str,
    pub id: Option<String>,
    pub classes: Vec<String>,
    pub pseudo: PseudoState,
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    pub axis: Axis,
    /// Spacing between flex children (`GtkBox::set_spacing`), in pixels.
    pub spacing: f32,
    /// `GtkBox::set_homogeneous` — children receive equal main-axis space.
    pub homogeneous: bool,
    pub text: String,
    /// `text` is Pango markup (Waybar's `set_markup`).
    pub markup: bool,
    /// Optional image/icon painted inside the node's content box.
    pub image: Option<ImageSource>,
    /// Tint the image's alpha coverage with the computed CSS `color`
    /// (GTK symbolic icon recoloring).
    pub image_recolor: bool,
    /// Intrinsic pixel size for flex layout (`GtkImage::pixel-size`).
    pub image_size: Option<(f32, f32)>,
    /// `GtkWidget::set_visible`.
    pub visible: bool,
    /// `GtkWidget::set_size_request` minimums; `None` means unset.
    pub request_width: Option<f32>,
    pub request_height: Option<f32>,
    /// `GtkLabel` presentation options.
    pub ellipsize: bool,
    pub single_line: bool,
    pub max_width_chars: Option<u32>,
    pub width_chars: Option<u32>,
    pub justify: Justify,
    /// `GtkLabel::set_xalign` / `set_yalign` (0.0..=1.0).
    pub xalign: Option<f32>,
    pub yalign: Option<f32>,
    /// Label rotation in degrees (0, 90, 180, 270).
    pub rotate: u16,
    /// `FitLabel` shrink-to-height support.
    pub fit_height: bool,
    /// `GtkWidget::set_hexpand` / `set_vexpand`.
    pub hexpand: bool,
    pub vexpand: bool,
    /// `GtkWidget::set_halign` / `set_valign`.
    pub halign: Option<crate::css::style::Align>,
    pub valign: Option<crate::css::style::Align>,
    /// `GtkWidget` per-side margins set from code (override CSS margins).
    pub margin_top: Option<f32>,
    pub margin_bottom: Option<f32>,
    pub margin_start: Option<f32>,
    pub margin_end: Option<f32>,
    /// Graph/slider widget payloads.
    pub graph: Option<GraphData>,
    pub slider: Option<SliderData>,
    /// Root bar box: left/right sections stick to opposite ends.
    pub bar_box: bool,
    /// Center section that must stay at the surface center (GtkCenterBox).
    pub fixed_center: Option<Axis>,
    pub style: ComputedStyle,
    pub layout: Option<LayoutRect>,
}

impl Node {
    pub fn has_class(&self, class: &str) -> bool {
        self.classes.iter().any(|item| item == class)
    }
}

pub struct Dom {
    nodes: Vec<Option<Node>>,
    /// `(slot index, generation to use when reused)`.
    free: Vec<(u32, u32)>,
    root: Option<NodeId>,
}

impl Default for Dom {
    fn default() -> Self {
        Self::new()
    }
}

impl Dom {
    pub fn new() -> Self {
        Self {
            nodes: Vec::new(),
            free: Vec::new(),
            root: None,
        }
    }

    pub fn create_node(&mut self, tag: &'static str) -> NodeId {
        let node = Node {
            generation: 0,
            tag,
            id: None,
            classes: Vec::new(),
            pseudo: PseudoState::default(),
            parent: None,
            children: Vec::new(),
            axis: Axis::default(),
            spacing: 0.0,
            homogeneous: false,
            text: String::new(),
            markup: false,
            image: None,
            image_recolor: false,
            image_size: None,
            visible: true,
            request_width: None,
            request_height: None,
            ellipsize: false,
            single_line: false,
            max_width_chars: None,
            width_chars: None,
            justify: Justify::default(),
            xalign: None,
            yalign: None,
            rotate: 0,
            fit_height: false,
            hexpand: false,
            vexpand: false,
            halign: None,
            valign: None,
            margin_top: None,
            margin_bottom: None,
            margin_start: None,
            margin_end: None,
            graph: None,
            slider: None,
            bar_box: false,
            fixed_center: None,
            style: ComputedStyle::default(),
            layout: None,
        };
        if let Some((index, generation)) = self.free.pop() {
            self.nodes[index as usize] = Some(Node { generation, ..node });
            NodeId { index, generation }
        } else {
            let index = self.nodes.len() as u32;
            self.nodes.push(Some(node));
            NodeId {
                index,
                generation: 0,
            }
        }
    }

    fn slot(&self, id: NodeId) -> Option<&Node> {
        self.nodes
            .get(id.index as usize)
            .and_then(Option::as_ref)
            .filter(|node| node.generation == id.generation)
    }

    fn slot_mut(&mut self, id: NodeId) -> Option<&mut Node> {
        self.nodes
            .get_mut(id.index as usize)
            .and_then(Option::as_mut)
            .filter(|node| node.generation == id.generation)
    }

    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.slot(id)
    }

    pub fn node_mut(&mut self, id: NodeId) -> Option<&mut Node> {
        self.slot_mut(id)
    }

    pub fn contains(&self, id: NodeId) -> bool {
        self.slot(id).is_some()
    }

    pub fn root(&self) -> Option<NodeId> {
        self.root
    }

    pub fn set_root(&mut self, id: NodeId) {
        debug_assert!(self.slot(id).is_some());
        self.root = Some(id);
    }

    pub fn append_child(&mut self, parent: NodeId, child: NodeId) {
        if parent == child || !self.contains(parent) || !self.contains(child) {
            return;
        }
        // Reject appending an ancestor below its own descendant.
        let mut cursor = Some(parent);
        while let Some(id) = cursor {
            if id == child {
                return;
            }
            cursor = self.slot(id).and_then(|node| node.parent);
        }
        if let Some(node) = self.slot_mut(child) {
            node.parent = Some(parent);
        }
        if let Some(node) = self.slot_mut(parent) {
            node.children.push(child);
        }
        self.refresh_child_pseudos(parent);
    }

    pub fn set_axis(&mut self, id: NodeId, axis: Axis) {
        if let Some(node) = self.slot_mut(id) {
            node.axis = axis;
        }
    }

    /// Sets spacing between children, mirroring `GtkBox::set_spacing`.
    pub fn set_spacing(&mut self, id: NodeId, spacing: f32) {
        if let Some(node) = self.slot_mut(id) {
            node.spacing = spacing.max(0.0);
        }
    }

    pub fn set_text(&mut self, id: NodeId, text: &str) {
        if let Some(node) = self.slot_mut(id) {
            node.text.clear();
            node.text.push_str(text);
            node.markup = false;
        }
    }

    /// Sets Pango markup; [`crate::markup::parse`] runs at layout time.
    pub fn set_markup(&mut self, id: NodeId, markup: &str) {
        if let Some(node) = self.slot_mut(id) {
            node.text.clear();
            node.text.push_str(markup);
            node.markup = true;
        }
    }

    /// Sets an image/icon on a node and clears any text on it.
    pub fn set_image(&mut self, id: NodeId, source: ImageSource) {
        if let Some(node) = self.slot_mut(id) {
            node.image = Some(source);
            node.text.clear();
            node.markup = false;
        }
    }

    pub fn clear_image(&mut self, id: NodeId) {
        if let Some(node) = self.slot_mut(id) {
            // GTK preserves `pixel-size` when clearing an image source.
            node.image = None;
        }
    }

    pub fn set_image_recolor(&mut self, id: NodeId, recolor: bool) {
        if let Some(node) = self.slot_mut(id) {
            node.image_recolor = recolor;
        }
    }

    pub fn set_image_size(&mut self, id: NodeId, width: f32, height: f32) {
        if let Some(node) = self.slot_mut(id) {
            node.image_size = Some((width.max(0.0), height.max(0.0)));
        }
    }

    /// `GtkWidget::set_visible`.
    pub fn set_visible(&mut self, id: NodeId, visible: bool) {
        if let Some(node) = self.slot_mut(id) {
            node.visible = visible;
        }
    }

    pub fn is_visible(&self, id: NodeId) -> bool {
        self.slot(id).is_some_and(|node| node.visible)
    }

    /// `GtkWidget::set_size_request`; `None` clears the request.
    pub fn set_size_request(&mut self, id: NodeId, width: Option<f32>, height: Option<f32>) {
        if let Some(node) = self.slot_mut(id) {
            node.request_width = width.filter(|value| *value >= 0.0);
            node.request_height = height.filter(|value| *value >= 0.0);
        }
    }

    pub fn set_graph(&mut self, id: NodeId, graph: GraphData) {
        if let Some(node) = self.slot_mut(id) {
            node.graph = Some(graph);
        }
    }

    pub fn set_slider(&mut self, id: NodeId, slider: SliderData) {
        if let Some(node) = self.slot_mut(id) {
            node.slider = Some(slider);
        }
    }

    pub fn graph_mut(&mut self, id: NodeId) -> Option<&mut GraphData> {
        self.slot_mut(id).and_then(|node| node.graph.as_mut())
    }

    pub fn slider_mut(&mut self, id: NodeId) -> Option<&mut SliderData> {
        self.slot_mut(id).and_then(|node| node.slider.as_mut())
    }

    pub fn set_id(&mut self, id: NodeId, value: &str) {
        if let Some(node) = self.slot_mut(id) {
            node.id = Some(value.to_string());
        }
    }

    pub fn add_class(&mut self, id: NodeId, class: &str) {
        if class.is_empty() {
            return;
        }
        if let Some(node) = self.slot_mut(id)
            && !node.has_class(class)
        {
            node.classes.push(class.to_string());
        }
    }

    pub fn remove_class(&mut self, id: NodeId, class: &str) {
        if let Some(node) = self.slot_mut(id) {
            node.classes.retain(|item| item != class);
        }
    }

    pub fn toggle_class(&mut self, id: NodeId, class: &str, on: bool) {
        if on {
            self.add_class(id, class);
        } else {
            self.remove_class(id, class);
        }
    }

    pub fn set_pseudo(&mut self, id: NodeId, state: PseudoState, on: bool) {
        if let Some(node) = self.slot_mut(id) {
            if on {
                node.pseudo.insert(state);
            } else {
                node.pseudo.remove(state);
            }
        }
    }

    pub fn refresh_child_pseudos(&mut self, parent: NodeId) {
        let children = match self.slot(parent) {
            Some(node) => node.children.clone(),
            None => return,
        };
        let count = children.len();
        for (index, child) in children.into_iter().enumerate() {
            if let Some(node) = self.slot_mut(child) {
                node.pseudo.remove(PseudoState::FIRST_CHILD);
                node.pseudo.remove(PseudoState::LAST_CHILD);
                node.pseudo.remove(PseudoState::ONLY_CHILD);
                if index == 0 {
                    node.pseudo.insert(PseudoState::FIRST_CHILD);
                }
                if index + 1 == count {
                    node.pseudo.insert(PseudoState::LAST_CHILD);
                }
                if count == 1 {
                    node.pseudo.insert(PseudoState::ONLY_CHILD);
                }
            }
        }
    }

    /// Removes `id` and its subtree; returns removed ids.
    pub fn remove(&mut self, id: NodeId) -> Vec<NodeId> {
        let mut removed = Vec::new();
        if !self.contains(id) {
            return removed;
        }
        if let Some(parent) = self.slot(id).and_then(|node| node.parent) {
            if let Some(parent_node) = self.slot_mut(parent) {
                parent_node.children.retain(|child| *child != id);
            }
            self.refresh_child_pseudos(parent);
        }
        let mut stack = vec![id];
        while let Some(current) = stack.pop() {
            let Some(node) = self.nodes[current.index as usize].take() else {
                continue;
            };
            stack.extend(node.children.iter().copied());
            self.free.push((current.index, node.generation + 1));
            removed.push(current);
        }
        if self.root == Some(id) {
            self.root = None;
        }
        removed
    }

    /// Depth-first pre-order traversal from the root.
    pub fn traverse(&self) -> Vec<NodeId> {
        let mut order = Vec::new();
        let Some(root) = self.root else {
            return order;
        };
        let mut stack = vec![root];
        while let Some(current) = stack.pop() {
            if self.slot(current).is_none() {
                continue;
            }
            order.push(current);
            if let Some(node) = self.slot(current) {
                for child in node.children.iter().rev() {
                    stack.push(*child);
                }
            }
        }
        order
    }

    pub fn is_ancestor(&self, ancestor: NodeId, mut node: NodeId) -> bool {
        while let Some(parent) = self.node(node).and_then(|n| n.parent) {
            if parent == ancestor {
                return true;
            }
            node = parent;
        }
        false
    }

    pub fn is_sibling(&self, a: NodeId, b: NodeId) -> bool {
        let (Some(a), Some(b)) = (self.node(a), self.node(b)) else {
            return false;
        };
        a.parent.is_some() && a.parent == b.parent
    }

    pub fn index_in_parent(&self, id: NodeId) -> Option<usize> {
        let parent = self.node(id)?.parent?;
        self.node(parent)?
            .children
            .iter()
            .position(|child| *child == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_and_traverse_preorder() {
        let mut dom = Dom::new();
        let root = dom.create_node("window");
        let left = dom.create_node("box");
        let center = dom.create_node("box");
        let right = dom.create_node("box");
        let label = dom.create_node("label");
        dom.set_root(root);
        dom.append_child(root, left);
        dom.append_child(root, center);
        dom.append_child(root, right);
        dom.append_child(center, label);
        assert_eq!(dom.traverse(), vec![root, left, center, label, right]);
    }

    #[test]
    fn child_pseudo_states() {
        let mut dom = Dom::new();
        let root = dom.create_node("box");
        let a = dom.create_node("label");
        let b = dom.create_node("label");
        dom.append_child(root, a);
        dom.append_child(root, b);
        assert!(
            dom.node(a)
                .unwrap()
                .pseudo
                .contains(PseudoState::FIRST_CHILD)
        );
        assert!(
            dom.node(b)
                .unwrap()
                .pseudo
                .contains(PseudoState::LAST_CHILD)
        );
        assert!(
            !dom.node(a)
                .unwrap()
                .pseudo
                .contains(PseudoState::ONLY_CHILD)
        );
    }

    #[test]
    fn remove_invalidates_handles_and_reuses_slot() {
        let mut dom = Dom::new();
        let root = dom.create_node("box");
        let child = dom.create_node("label");
        dom.append_child(root, child);
        let removed = dom.remove(child);
        assert_eq!(removed, vec![child]);
        assert!(!dom.contains(child));
        let reused = dom.create_node("image");
        assert_eq!(reused.index(), child.index());
        assert_ne!(reused, child);
        assert!(dom.contains(reused));
        assert!(!dom.contains(child));
    }

    #[test]
    fn ancestor_and_sibling() {
        let mut dom = Dom::new();
        let root = dom.create_node("box");
        let a = dom.create_node("box");
        let b = dom.create_node("label");
        let c = dom.create_node("label");
        dom.append_child(root, a);
        dom.append_child(a, b);
        dom.append_child(a, c);
        assert!(dom.is_ancestor(root, b));
        assert!(dom.is_ancestor(a, b));
        assert!(!dom.is_ancestor(b, a));
        assert!(dom.is_sibling(b, c));
        assert!(!dom.is_sibling(a, b));
    }
}
