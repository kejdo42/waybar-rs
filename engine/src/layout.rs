//! Flexbox layout (taffy) bridged from the Waybar DOM.
//!
//! Waybar's `GtkBox` containers map to flex rows/columns; `expand` maps to
//! `flex-grow`. Text leaves are measured by [`crate::text::TextEngine`].

use std::collections::HashMap;

use taffy::prelude::*;
use taffy::{AvailableSpace, TaffyTree, compute_leaf_layout};

use crate::css::style::{Align, Justify};
use crate::dom::{Axis, Dom, LayoutRect, NodeId};
use crate::text::{FontSpec, TextEngine};

struct MeasureContext {
    text: String,
    font_size: f32,
    markup: bool,
    font: FontSpec,
    image_size: Option<(f32, f32)>,
    widget_size: Option<(f32, f32)>,
    single_line: bool,
    ellipsize: bool,
    rotate: u16,
    fit_height: bool,
}

/// Lays out the whole DOM at `viewport` and stores absolute rectangles in
/// each node's `layout` field.
pub fn compute(dom: &mut Dom, viewport: (f32, f32), text: &mut TextEngine) -> anyhow::Result<()> {
    compute_with(
        dom,
        Some(viewport),
        None,
        None,
        Size {
            width: AvailableSpace::Definite(viewport.0),
            height: AvailableSpace::Definite(viewport.1),
        },
        text,
    )?;
    Ok(())
}

/// Lays out the DOM in a surface of width `width` with unconstrained height,
/// returning the natural surface size (including the root CSS margins). Used
/// by the bar to derive its height when the config does not set one.
pub fn compute_fixed_width(
    dom: &mut Dom,
    width: f32,
    text: &mut TextEngine,
) -> anyhow::Result<(f32, f32)> {
    let (size, _) = compute_with(
        dom,
        None,
        Some(width),
        None,
        Size {
            width: AvailableSpace::Definite(width),
            height: AvailableSpace::MaxContent,
        },
        text,
    )?;
    Ok(size)
}

/// Lays out the DOM at a fixed height with unconstrained width, returning the
/// natural surface width (including the root CSS margins). Used by vertical
/// bars to derive their thickness when the config does not pin one.
pub fn compute_fixed_height(
    dom: &mut Dom,
    height: f32,
    text: &mut TextEngine,
) -> anyhow::Result<(f32, f32)> {
    let root_margins = dom
        .root()
        .and_then(|root| dom.node(root))
        .map(|node| {
            (
                node.margin_start.unwrap_or(node.style.margin.left),
                node.margin_end.unwrap_or(node.style.margin.right),
                node.margin_top.unwrap_or(node.style.margin.top),
                node.margin_bottom.unwrap_or(node.style.margin.bottom),
            )
        })
        .unwrap_or((0.0, 0.0, 0.0, 0.0));
    let Some(root) = dom.root() else {
        return Ok((0.0, 0.0));
    };
    let mut tree: TaffyTree<MeasureContext> = TaffyTree::new();
    let mut pairs: Vec<(NodeId, taffy::NodeId)> = Vec::new();
    let root_taffy = build(dom, root, &mut tree, &mut pairs, None, None, Some(height))?;
    tree.compute_layout_with_measure(
        root_taffy,
        Size {
            width: AvailableSpace::MaxContent,
            height: AvailableSpace::Definite(height),
        },
        |inputs, _node, context, style| {
            compute_leaf_layout(
                inputs,
                style,
                |_calc, _parent| 0.0,
                |known, _available| {
                    let Some(context) = context else {
                        return Size::ZERO;
                    };
                    let rotated = matches!(context.rotate, 90 | 270);
                    let (mut width, mut height) = if !context.text.is_empty() {
                        let measured = if context.markup {
                            text.measure_markup_styled(
                                &context.text,
                                context.font_size,
                                100_000.0,
                                &context.font,
                            )
                        } else {
                            text.measure_styled(
                                &context.text,
                                context.font_size,
                                100_000.0,
                                &context.font,
                            )
                        };
                        if context.fit_height {
                            (measured.0, measured.1.min(context.font_size * 1.2))
                        } else {
                            measured
                        }
                    } else if let Some(size) = context.image_size {
                        size
                    } else {
                        context.widget_size.unwrap_or((0.0, 0.0))
                    };
                    if rotated && !context.text.is_empty() {
                        std::mem::swap(&mut width, &mut height);
                    }
                    Size {
                        width: known.width.unwrap_or(width),
                        height: known.height.unwrap_or(height),
                    }
                },
            )
        },
    )?;
    let map: HashMap<NodeId, taffy::NodeId> = pairs.into_iter().collect();
    write_back(dom, &tree, &map, root, (0.0, 0.0));
    clamp_fixed_center(dom, root);
    let (ml, mr, _, _) = root_margins;
    let width = tree
        .layout(root_taffy)
        .map(|layout| layout.size.width + ml + mr)
        .unwrap_or(0.0);
    Ok((width, height))
}

/// Lays out the DOM at its natural (intrinsic) content size, for popup
/// surfaces that size themselves to their children. Returns the root size and
/// stores absolute rectangles in each node's `layout` field.
pub fn compute_intrinsic(
    dom: &mut Dom,
    max_width: f32,
    max_height: f32,
    text: &mut TextEngine,
) -> anyhow::Result<(f32, f32)> {
    let (size, _) = compute_with(
        dom,
        None,
        None,
        None,
        Size {
            width: AvailableSpace::MaxContent,
            height: AvailableSpace::MaxContent,
        },
        text,
    )?;
    let width = size.0.clamp(1.0, max_width.max(1.0));
    let height = size.1.clamp(1.0, max_height.max(1.0));
    Ok((width, height))
}

fn compute_with(
    dom: &mut Dom,
    root_size: Option<(f32, f32)>,
    fixed_width: Option<f32>,
    fixed_height: Option<f32>,
    available: Size<AvailableSpace>,
    text: &mut TextEngine,
) -> anyhow::Result<((f32, f32), Option<taffy::NodeId>)> {
    let Some(root) = dom.root() else {
        return Ok(((0.0, 0.0), None));
    };
    let root_margins = dom
        .node(root)
        .map(|node| {
            (
                node.margin_start.unwrap_or(node.style.margin.left),
                node.margin_end.unwrap_or(node.style.margin.right),
                node.margin_top.unwrap_or(node.style.margin.top),
                node.margin_bottom.unwrap_or(node.style.margin.bottom),
            )
        })
        .unwrap_or((0.0, 0.0, 0.0, 0.0));
    let mut tree: TaffyTree<MeasureContext> = TaffyTree::new();
    let mut pairs: Vec<(NodeId, taffy::NodeId)> = Vec::new();
    let root_taffy = build(
        dom,
        root,
        &mut tree,
        &mut pairs,
        root_size,
        fixed_width,
        fixed_height,
    )?;

    tree.compute_layout_with_measure(root_taffy, available, |inputs, _node, context, style| {
        compute_leaf_layout(
            inputs,
            style,
            |_calc, _parent| 0.0,
            |known, available| {
                let Some(context) = context else {
                    return Size::ZERO;
                };
                let rotated = matches!(context.rotate, 90 | 270);
                // GtkLabel defaults to no soft wrapping (`wrap = false`):
                // measure the natural single-line (or explicit-newline) width
                // so flex parents expand sideways instead of squashing the
                // label and wrapping digits downward. Ellipsized labels are
                // still clamped by `max_size` below and truncated in render.
                let _ = (&available, context.single_line || context.ellipsize);
                let measure_width = 100_000.0;
                let (mut width, mut height) = if !context.text.is_empty() {
                    let measured = if context.markup {
                        text.measure_markup_styled(
                            &context.text,
                            context.font_size,
                            measure_width,
                            &context.font,
                        )
                    } else {
                        text.measure_styled(
                            &context.text,
                            context.font_size,
                            measure_width,
                            &context.font,
                        )
                    };
                    if context.fit_height {
                        (measured.0, measured.1.min(context.font_size * 1.2))
                    } else {
                        measured
                    }
                } else if let Some(size) = context.image_size {
                    size
                } else {
                    context.widget_size.unwrap_or((0.0, 0.0))
                };
                if rotated && !context.text.is_empty() {
                    std::mem::swap(&mut width, &mut height);
                }
                Size {
                    width: known.width.unwrap_or(width),
                    height: known.height.unwrap_or(height),
                }
            },
        )
    })?;

    let map: HashMap<NodeId, taffy::NodeId> = pairs.into_iter().collect();
    write_back(dom, &tree, &map, root, (0.0, 0.0));
    clamp_fixed_center(dom, root);
    let size = tree
        .layout(root_taffy)
        .map(|layout| {
            let x = layout.location.x;
            let y = layout.location.y;
            if root_size.is_none() {
                // Natural sizing: include the root's CSS margins in the
                // surface size regardless of how taffy positions the root.
                let (ml, mr, mt, mb) = root_margins;
                let _ = (ml, mt);
                (x + layout.size.width + mr, y + layout.size.height + mb)
            } else {
                (layout.size.width, layout.size.height)
            }
        })
        .unwrap_or((0.0, 0.0));
    Ok((size, Some(root_taffy)))
}

fn build(
    dom: &Dom,
    id: NodeId,
    tree: &mut TaffyTree<MeasureContext>,
    pairs: &mut Vec<(NodeId, taffy::NodeId)>,
    root_size: Option<(f32, f32)>,
    fixed_width: Option<f32>,
    fixed_height: Option<f32>,
) -> anyhow::Result<taffy::NodeId> {
    build_with_parent_axis(
        dom,
        id,
        tree,
        pairs,
        root_size,
        fixed_width,
        fixed_height,
        None,
        None,
        false,
    )
}

fn build_with_parent_axis(
    dom: &Dom,
    id: NodeId,
    tree: &mut TaffyTree<MeasureContext>,
    pairs: &mut Vec<(NodeId, taffy::NodeId)>,
    root_size: Option<(f32, f32)>,
    fixed_width: Option<f32>,
    fixed_height: Option<f32>,
    parent_axis: Option<Axis>,
    parent_is_window: Option<bool>,
    parent_homogeneous: bool,
) -> anyhow::Result<taffy::NodeId> {
    let node = dom
        .node(id)
        .ok_or_else(|| anyhow::anyhow!("layout: stale node"))?;
    let mut style = to_taffy_style(node, parent_axis);
    if node.bar_box {
        style.justify_content = JustifyContent::SPACE_BETWEEN;
    }
    if let Some(axis) = node.fixed_center {
        use taffy::prelude::{Dimension, LengthPercentageAuto, Position};
        style.position = Position::Absolute;
        if axis == Axis::Horizontal {
            if node.style.width.is_none() {
                style.size.width = Dimension::max_content();
            }
            style.inset.left = LengthPercentageAuto::length(0.0);
            style.inset.right = LengthPercentageAuto::length(0.0);
            style.margin.left = LengthPercentageAuto::auto();
            style.margin.right = LengthPercentageAuto::auto();
            style.inset.top = LengthPercentageAuto::length(0.0);
            style.inset.bottom = LengthPercentageAuto::length(0.0);
            if node.style.height.is_some() {
                style.margin.top = LengthPercentageAuto::auto();
                style.margin.bottom = LengthPercentageAuto::auto();
            }
        } else {
            if node.style.height.is_none() {
                style.size.height = Dimension::max_content();
            }
            style.inset.top = LengthPercentageAuto::length(0.0);
            style.inset.bottom = LengthPercentageAuto::length(0.0);
            style.margin.top = LengthPercentageAuto::auto();
            style.margin.bottom = LengthPercentageAuto::auto();
            style.inset.left = LengthPercentageAuto::length(0.0);
            style.inset.right = LengthPercentageAuto::length(0.0);
            if node.style.width.is_some() {
                style.margin.left = LengthPercentageAuto::auto();
                style.margin.right = LengthPercentageAuto::auto();
            }
        }
    }
    if parent_is_window == Some(true) && node.tag == "box" {
        // The bar's root box is allocated the full window content area.
        style.flex_grow = style.flex_grow.max(1.0);
        style.align_self = Some(AlignSelf::STRETCH);
    }
    if parent_homogeneous {
        // GtkBox homogeneous mode gives every child an equal share.
        style.flex_grow = style.flex_grow.max(1.0);
        style.flex_basis = length(0.0);
    }
    if let Some(parent_axis) = parent_axis {
        let cross = match parent_axis {
            Axis::Horizontal => node.valign,
            Axis::Vertical => node.halign,
        };
        if let Some(align) = cross {
            style.align_self = Some(match align {
                Align::Center => AlignSelf::CENTER,
                Align::End => AlignSelf::FLEX_END,
                Align::Start => AlignSelf::FLEX_START,
                Align::Stretch => AlignSelf::STRETCH,
            });
        }
    }
    if root_size.is_some() || fixed_width.is_some() || fixed_height.is_some() {
        let ml = node.margin_start.unwrap_or(node.style.margin.left);
        let mr = node.margin_end.unwrap_or(node.style.margin.right);
        let mt = node.margin_top.unwrap_or(node.style.margin.top);
        let mb = node.margin_bottom.unwrap_or(node.style.margin.bottom);
        if let Some((width, height)) = root_size {
            // The root fills the surface content box; CSS margins on the window
            // shrink that box and inset it rather than overflowing the surface.
            let horizontal = ml + mr;
            let vertical = mt + mb;
            let content_width = (width - horizontal).max(0.0);
            let content_height = (height - vertical).max(0.0);
            if style.size.width == auto() {
                style.size.width = length(content_width);
            }
            if style.size.height == auto() {
                style.size.height = length(content_height);
            }
            // A window size request is a minimum for the whole surface, not for
            // its CSS content box; margins must not push the root past it.
            style.min_size.width = length(content_width);
            style.min_size.height = length(content_height);
        } else {
            if let Some(width) = fixed_width {
                let content_width = (width - (ml + mr)).max(0.0);
                if style.size.width == auto() {
                    style.size.width = length(content_width);
                }
                style.min_size.width = length(content_width);
            }
            if let Some(height) = fixed_height {
                let content_height = (height - (mt + mb)).max(0.0);
                if style.size.height == auto() {
                    style.size.height = length(content_height);
                }
                style.min_size.height = length(content_height);
            }
        }
    }

    let children: Vec<taffy::NodeId> = node
        .children
        .iter()
        .map(|child| {
            build_with_parent_axis(
                dom,
                *child,
                tree,
                pairs,
                None,
                None,
                None,
                Some(node.axis),
                Some(node.tag == "window"),
                node.homogeneous,
            )
        })
        .collect::<anyhow::Result<_>>()?;

    let widget_size = if let Some(graph) = &node.graph {
        let _ = graph;
        Some((
            node.request_width.unwrap_or(100.0),
            node.request_height.unwrap_or(20.0),
        ))
    } else if let Some(slider) = &node.slider {
        if slider.vertical {
            Some((
                node.request_width.unwrap_or(20.0),
                node.request_height.unwrap_or(100.0),
            ))
        } else {
            Some((
                node.request_width.unwrap_or(100.0),
                node.request_height.unwrap_or(20.0),
            ))
        }
    } else if node.request_width.is_some() || node.request_height.is_some() {
        Some((
            node.request_width.unwrap_or(0.0),
            node.request_height.unwrap_or(0.0),
        ))
    } else {
        None
    };

    let has_leaf_content = !node.text.is_empty()
        || node.image.is_some()
        || node.graph.is_some()
        || node.slider.is_some()
        || widget_size.is_some();

    let taffy_id = if children.is_empty() && has_leaf_content {
        tree.new_leaf_with_context(
            style,
            MeasureContext {
                text: node.text.clone(),
                font_size: node.style.font_size,
                markup: node.markup,
                font: FontSpec::from_style(&node.style),
                image_size: node.image_size,
                widget_size,
                single_line: node.single_line,
                ellipsize: node.ellipsize,
                rotate: node.rotate,
                fit_height: node.fit_height,
            },
        )?
    } else if children.is_empty() {
        tree.new_leaf(style)?
    } else {
        tree.new_with_children(style, &children)?
    };
    pairs.push((id, taffy_id));
    Ok(taffy_id)
}

fn to_taffy_style(node: &crate::dom::Node, parent_axis: Option<Axis>) -> Style {
    let css = &node.style;
    let mut style = Style::default();
    style.display = if !node.visible {
        Display::None
    } else {
        match css.display {
            crate::css::style::Display::None => Display::None,
            // GTK containers (`GtkBox`) are always flex; our DOM axis selects
            // the direction, so block is only correct for leaves.
            _ if !node.children.is_empty() => Display::Flex,
            crate::css::style::Display::Flex => Display::Flex,
            _ => Display::Block,
        }
    };
    style.flex_direction = match node.axis {
        Axis::Horizontal => FlexDirection::Row,
        Axis::Vertical => FlexDirection::Column,
    };
    style.size = Size {
        width: css.width.map_or_else(auto, length),
        height: css.height.map_or_else(auto, length),
    };
    // `GtkWidget::set_size_request` is a minimum size; CSS `min-width` and
    // `min-height` stay in effect when they are larger.
    let request_width = node.request_width;
    let request_height = node.request_height;
    let min_width = match (css.min_width, request_width) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    let min_height = match (css.min_height, request_height) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    // `GtkLabel::set_width_chars`: reserve that many characters of width.
    if let Some(chars) = node.width_chars {
        let chars_width = chars as f32 * node.style.font_size.max(1.0) * 0.6;
        style.min_size.width = length(min_width.map_or(chars_width, |w| w.max(chars_width)));
    } else {
        style.min_size.width = min_width.map_or_else(auto, length);
    }
    style.min_size.height = min_height.map_or_else(auto, length);
    let mut max_width = css.max_width;
    // `GtkLabel::set_max_width_chars` bounds the measured width.
    if let Some(chars) = node.max_width_chars {
        let chars_width = chars as f32 * node.style.font_size.max(1.0) * 0.6;
        max_width = Some(max_width.map_or(chars_width, |w| w.min(chars_width)));
    }
    style.max_size = Size {
        width: max_width.map_or_else(auto, length),
        height: css.max_height.map_or_else(auto, length),
    };
    style.padding = Rect {
        left: length(css.padding.left),
        right: length(css.padding.right),
        top: length(css.padding.top),
        bottom: length(css.padding.bottom),
    };
    style.margin = Rect {
        left: length(node.margin_start.unwrap_or(css.margin.left)),
        right: length(node.margin_end.unwrap_or(css.margin.right)),
        top: length(node.margin_top.unwrap_or(css.margin.top)),
        bottom: length(node.margin_bottom.unwrap_or(css.margin.bottom)),
    };
    let border_widths = css.border_widths();
    style.border = Rect {
        left: length(border_widths.left),
        right: length(border_widths.right),
        top: length(border_widths.top),
        bottom: length(border_widths.bottom),
    };
    style.gap = Size {
        width: length(node.spacing),
        height: length(node.spacing),
    };
    // `GtkWidget::set_hexpand`/`set_vexpand` only expand along the parent
    // box's main axis (horizontal/vertical respectively).
    let main_expand = match parent_axis {
        Some(Axis::Horizontal) => node.hexpand,
        Some(Axis::Vertical) => node.vexpand,
        None => node.hexpand || node.vexpand,
    };
    let cross_expand = match parent_axis {
        Some(Axis::Horizontal) => node.vexpand,
        Some(Axis::Vertical) => node.hexpand,
        None => false,
    };
    // GTK's GtkScale trough fills the scale allocation; keep it expanding so
    // min-width/min-height rules on `trough` also size the scale widget.
    let trough_grow = if node.tag == "trough" { 1.0 } else { 0.0 };
    style.flex_grow = if main_expand {
        css.flex_grow.max(1.0)
    } else {
        css.flex_grow.max(trough_grow)
    };
    if cross_expand && style.align_self.is_none() {
        style.align_self = Some(AlignSelf::STRETCH);
    }
    if let Some(slider) = &node.slider {
        let (default_width, default_height) = if slider.vertical {
            (20.0, 100.0)
        } else {
            (100.0, 20.0)
        };
        if css.width.is_none() && css.min_width.is_none() && node.request_width.is_none() {
            style.min_size.width = length(default_width);
        }
        if css.height.is_none() && css.min_height.is_none() && node.request_height.is_none() {
            style.min_size.height = length(default_height);
        }
    }
    style.align_items = match css.align_items {
        Align::Center => AlignItems::CENTER,
        Align::End => AlignItems::FLEX_END,
        Align::Stretch => AlignItems::STRETCH,
        Align::Start => AlignItems::FLEX_START,
    };
    style.justify_content = match css.justify_content {
        Justify::Center => JustifyContent::CENTER,
        Justify::End => JustifyContent::FLEX_END,
        Justify::SpaceBetween => JustifyContent::SPACE_BETWEEN,
        Justify::SpaceAround => JustifyContent::SPACE_AROUND,
        Justify::SpaceEvenly => JustifyContent::SPACE_EVENLY,
        Justify::Start => JustifyContent::FLEX_START,
    };
    // GTK container alignment on an expanding box centers/aligns its
    // contents: map the main-axis halign/valign of a container to
    // justify-content when that alignment was set from code.
    if !node.children.is_empty() {
        let main_align = match node.axis {
            Axis::Horizontal => node.halign,
            Axis::Vertical => node.valign,
        };
        if let Some(align) = main_align {
            style.justify_content = match align {
                Align::Center => JustifyContent::CENTER,
                Align::End => JustifyContent::FLEX_END,
                Align::Start => JustifyContent::FLEX_START,
                Align::Stretch => style.justify_content,
            };
        }
        let cross_align = match node.axis {
            Axis::Horizontal => node.valign,
            Axis::Vertical => node.halign,
        };
        if let Some(align) = cross_align {
            style.align_items = match align {
                Align::Center => AlignItems::CENTER,
                Align::End => AlignItems::FLEX_END,
                Align::Start => AlignItems::FLEX_START,
                Align::Stretch => AlignItems::STRETCH,
            };
        }
    }
    style
}

/// Keeps `GtkCenterBox`-style fixed-center sections inside the bar's content
/// box. Taffy stretches an absolutely positioned `top:0;bottom:0` box against
/// the window padding box, which can include a border and overflow the
/// parent by its border width; that in turn looks like content overflow to
/// the natural-size refit loop. Snap the auto-stretched cross axis to the
/// parent's content rect instead.
fn clamp_fixed_center(dom: &mut Dom, root: NodeId) {
    let order: Vec<NodeId> = dom.traverse().into_iter().collect();
    for id in order {
        let Some((axis, parent, node_height, node_width)) = dom
            .node(id)
            .filter(|node| node.fixed_center.is_some())
            .and_then(|node| {
                Some((
                    node.fixed_center?,
                    node.parent?,
                    node.style.height,
                    node.style.width,
                ))
            })
        else {
            continue;
        };
        let Some(parent_rect) = dom.node(parent).and_then(|node| node.layout) else {
            continue;
        };
        let borders = dom
            .node(parent)
            .map(|node| node.style.border_widths())
            .unwrap_or_default();
        let padding = dom
            .node(parent)
            .map(|node| node.style.padding)
            .unwrap_or_default();
        let margin = dom
            .node(id)
            .map(|node| node.style.margin)
            .unwrap_or_default();
        let Some(node) = dom.node_mut(id) else {
            continue;
        };
        let Some(rect) = node.layout.as_mut() else {
            continue;
        };
        // Clamp the auto-stretched cross axis to the parent's content box
        // (inside border and padding), preserving the node's own margins.
        match axis {
            Axis::Horizontal if node_height.is_none() => {
                let content_y = parent_rect.y + borders.top + padding.top;
                let content_height = (parent_rect.height
                    - borders.top
                    - borders.bottom
                    - padding.top
                    - padding.bottom)
                    .max(0.0);
                rect.y = content_y + margin.top;
                rect.height = (content_height - margin.top - margin.bottom).max(0.0);
            }
            Axis::Vertical if node_width.is_none() => {
                let content_x = parent_rect.x + borders.left + padding.left;
                let content_width = (parent_rect.width
                    - borders.left
                    - borders.right
                    - padding.left
                    - padding.right)
                    .max(0.0);
                rect.x = content_x + margin.left;
                rect.width = (content_width - margin.left - margin.right).max(0.0);
            }
            _ => {}
        }
    }
    let _ = root;
}

fn write_back(
    dom: &mut Dom,
    tree: &TaffyTree<MeasureContext>,
    map: &HashMap<NodeId, taffy::NodeId>,
    id: NodeId,
    origin: (f32, f32),
) {
    let Some(taffy_id) = map.get(&id).copied() else {
        return;
    };
    let Ok(layout) = tree.layout(taffy_id) else {
        return;
    };
    let x = origin.0 + layout.location.x;
    let y = origin.1 + layout.location.y;

    let children = match dom.node_mut(id) {
        Some(node) => {
            node.layout = Some(LayoutRect {
                x,
                y,
                width: layout.size.width,
                height: layout.size.height,
            });
            node.children.clone()
        }
        None => return,
    };

    for child in children {
        write_back(dom, tree, map, child, (x, y));
    }
}

#[cfg(test)]
mod spacing_tests {
    use super::*;
    use crate::text::TextEngine;

    #[test]
    fn window_child_fills_surface() {
        let mut dom = Dom::new();
        let root = dom.create_node("window");
        dom.set_root(root);
        let child = dom.create_node("box");
        dom.append_child(root, child);
        let mut text = TextEngine::new();
        compute(&mut dom, (200.0, 30.0), &mut text).unwrap();
        let rect = dom.node(child).unwrap().layout.unwrap();
        assert_eq!((rect.width, rect.height), (200.0, 30.0));
    }

    #[test]
    fn intrinsic_layout_reports_content_size() {
        let mut dom = Dom::new();
        let root = dom.create_node("box");
        dom.set_root(root);
        dom.set_axis(root, Axis::Vertical);
        dom.node_mut(root).unwrap().style.padding = crate::css::style::Edges {
            left: 4.0,
            right: 4.0,
            top: 2.0,
            bottom: 2.0,
        };
        let label = dom.create_node("label");
        dom.set_text(label, "Hi");
        dom.node_mut(label).unwrap().style.font_size = 14.0;
        dom.append_child(root, label);
        let mut text = TextEngine::new();
        let (width, height) = compute_intrinsic(&mut dom, 500.0, 500.0, &mut text).unwrap();
        assert!(width > 8.0 && width < 500.0, "unexpected width {width}");
        assert!(height > 4.0 && height < 100.0, "unexpected height {height}");
    }

    #[test]
    fn narrow_label_box_does_not_wrap_text_downward() {
        let mut dom = Dom::new();
        let root = dom.create_node("window");
        dom.set_root(root);
        let box_node = dom.create_node("box");
        dom.set_axis(box_node, Axis::Horizontal);
        dom.node_mut(box_node).unwrap().style.align_items = crate::css::style::Align::Start;
        dom.append_child(root, box_node);
        let label = dom.create_node("label");
        dom.set_text(label, "100%");
        {
            let node = dom.node_mut(label).unwrap();
            node.style.font_size = 16.0;
            node.style.width = Some(18.0);
        }
        dom.append_child(box_node, label);
        let mut text = TextEngine::new();
        compute(&mut dom, (60.0, 40.0), &mut text).unwrap();
        let rect = dom.node(label).unwrap().layout.unwrap();
        assert!(
            rect.height < 30.0,
            "label wrapped to multiple lines: {rect:?}"
        );
    }

    #[test]
    fn vertical_bar_natural_width_fits_clock_text() {
        let mut dom = Dom::new();
        let root = dom.create_node("window");
        dom.set_root(root);
        dom.set_id(root, "waybar");
        dom.set_size_request(root, Some(30.0), Some(1080.0));
        let bar_box = dom.create_node("box");
        dom.set_axis(bar_box, Axis::Vertical);
        dom.node_mut(bar_box).unwrap().bar_box = true;
        dom.append_child(root, bar_box);
        let left = dom.create_node("box");
        dom.set_axis(left, Axis::Vertical);
        dom.append_child(bar_box, left);
        let wrapper = dom.create_node("box");
        dom.set_axis(wrapper, Axis::Vertical);
        dom.append_child(left, wrapper);
        let event = dom.create_node("box");
        dom.append_child(wrapper, event);
        let label = dom.create_node("label");
        dom.set_text(label, "18:25 WIDE");
        {
            let node = dom.node_mut(label).unwrap();
            node.style.font_size = 13.0;
            node.style.padding = crate::css::style::Edges::all(4.0);
            node.style.background_color = crate::css::color::Rgba::from_rgba8(255, 215, 0, 255);
        }
        dom.append_child(event, label);
        let center = dom.create_node("box");
        dom.set_axis(center, Axis::Vertical);
        dom.node_mut(center).unwrap().fixed_center = Some(Axis::Vertical);
        dom.append_child(bar_box, center);
        let right = dom.create_node("box");
        dom.set_axis(right, Axis::Vertical);
        dom.append_child(bar_box, right);
        let mut text = TextEngine::new();
        let (width, height) = compute_fixed_height(&mut dom, 1064.0, &mut text).unwrap();
        let rl = dom.node(label).unwrap().layout.unwrap();
        assert!(width > 50.0, "natural width {width}, label {rl:?}");
        assert!((height - 1064.0).abs() < 1.0, "height {height}");
    }

    #[test]
    fn fixed_center_is_centered_in_surface() {
        let mut dom = Dom::new();
        let root = dom.create_node("window");
        dom.set_root(root);
        dom.set_axis(root, Axis::Horizontal);
        let bar_box = dom.create_node("box");
        dom.set_axis(bar_box, Axis::Horizontal);
        dom.node_mut(bar_box).unwrap().bar_box = true;
        dom.append_child(root, bar_box);
        let left = dom.create_node("box");
        dom.node_mut(left).unwrap().style.width = Some(40.0);
        dom.node_mut(left).unwrap().style.height = Some(20.0);
        dom.append_child(bar_box, left);
        let center = dom.create_node("box");
        dom.node_mut(center).unwrap().style.width = Some(80.0);
        dom.node_mut(center).unwrap().style.height = Some(20.0);
        dom.node_mut(center).unwrap().fixed_center = Some(Axis::Horizontal);
        dom.append_child(bar_box, center);
        let right = dom.create_node("box");
        dom.node_mut(right).unwrap().style.width = Some(140.0);
        dom.node_mut(right).unwrap().style.height = Some(20.0);
        dom.append_child(bar_box, right);
        let mut text = TextEngine::new();
        compute(&mut dom, (400.0, 30.0), &mut text).unwrap();
        let rc = dom.node(center).unwrap().layout.unwrap();
        let rl = dom.node(left).unwrap().layout.unwrap();
        let rr = dom.node(right).unwrap().layout.unwrap();
        assert!((rc.x - 160.0).abs() < 1.0, "center rect {rc:?}");
        assert!((rc.width - 80.0).abs() < 1.0, "center width {rc:?}");
        assert!(rl.x.abs() < 1.0, "left {rl:?}");
        assert!((rr.x - 260.0).abs() < 1.0, "right {rr:?}");
    }

    #[test]
    fn fixed_center_stays_inside_root_border() {
        let mut dom = Dom::new();
        let root = dom.create_node("window");
        dom.set_root(root);
        dom.set_axis(root, Axis::Horizontal);
        {
            let node = dom.node_mut(root).unwrap();
            node.style.border_width.top = 1.0;
            node.style.border_styles[0] = crate::css::style::BorderStyle::Solid;
        }
        let bar_box = dom.create_node("box");
        dom.set_axis(bar_box, Axis::Horizontal);
        dom.node_mut(bar_box).unwrap().bar_box = true;
        dom.append_child(root, bar_box);
        let center = dom.create_node("box");
        dom.set_axis(center, Axis::Horizontal);
        dom.node_mut(center).unwrap().fixed_center = Some(Axis::Horizontal);
        let label = dom.create_node("label");
        dom.set_text(label, "12:34");
        dom.node_mut(label).unwrap().style.font_size = 14.0;
        dom.append_child(center, label);
        dom.append_child(bar_box, center);
        let mut text = TextEngine::new();
        compute(&mut dom, (400.0, 41.0), &mut text).unwrap();
        let rc = dom.node(center).unwrap().layout.unwrap();
        assert!(
            rc.height <= 40.5 && rc.y + rc.height <= 41.5,
            "fixed center overflowed root border: {rc:?}"
        );
        assert!(
            rc.height >= 39.5,
            "fixed center did not fill content box: {rc:?}"
        );
    }

    #[test]
    fn fixed_center_respects_parent_padding_and_own_margins() {
        let mut dom = Dom::new();
        let root = dom.create_node("window");
        dom.set_root(root);
        dom.set_axis(root, Axis::Horizontal);
        let bar_box = dom.create_node("box");
        dom.set_axis(bar_box, Axis::Horizontal);
        {
            let node = dom.node_mut(bar_box).unwrap();
            node.bar_box = true;
            node.style.padding.top = 4.0;
            node.style.padding.bottom = 4.0;
        }
        dom.append_child(root, bar_box);
        let center = dom.create_node("box");
        dom.set_axis(center, Axis::Horizontal);
        {
            let node = dom.node_mut(center).unwrap();
            node.fixed_center = Some(Axis::Horizontal);
            node.style.margin.top = 5.0;
            node.style.margin.bottom = 5.0;
        }
        let label = dom.create_node("label");
        dom.set_text(label, "12:34");
        dom.node_mut(label).unwrap().style.font_size = 14.0;
        dom.append_child(center, label);
        dom.append_child(bar_box, center);
        let mut text = TextEngine::new();
        compute(&mut dom, (400.0, 50.0), &mut text).unwrap();
        let rc = dom.node(center).unwrap().layout.unwrap();
        assert!(
            (rc.y - 9.0).abs() < 0.5,
            "center y ignored padding/margin: {rc:?}"
        );
        assert!((rc.height - 32.0).abs() < 0.5, "center height: {rc:?}");
        assert!(
            ((rc.x + rc.width / 2.0) - 200.0).abs() < 1.0,
            "center x: {rc:?}"
        );
    }

    #[test]
    fn fixed_center_natural_width_with_children() {
        let mut dom = Dom::new();
        let root = dom.create_node("window");
        dom.set_root(root);
        let bar_box = dom.create_node("box");
        dom.node_mut(bar_box).unwrap().bar_box = true;
        dom.append_child(root, bar_box);
        let left = dom.create_node("box");
        dom.node_mut(left).unwrap().style.width = Some(30.0);
        dom.append_child(bar_box, left);
        let center = dom.create_node("box");
        dom.set_axis(center, Axis::Horizontal);
        dom.node_mut(center).unwrap().fixed_center = Some(Axis::Horizontal);
        let label = dom.create_node("label");
        dom.set_text(label, "12:34");
        dom.node_mut(label).unwrap().style.font_size = 14.0;
        dom.append_child(center, label);
        dom.append_child(bar_box, center);
        let right = dom.create_node("box");
        dom.node_mut(right).unwrap().style.width = Some(120.0);
        dom.append_child(bar_box, right);
        let mut text = TextEngine::new();
        compute(&mut dom, (500.0, 30.0), &mut text).unwrap();
        let rc = dom.node(center).unwrap().layout.unwrap();
        let rl = dom.node(left).unwrap().layout.unwrap();
        let rr = dom.node(right).unwrap().layout.unwrap();
        assert!(rc.width < 100.0 && rc.width > 10.0, "center width {rc:?}");
        assert!(
            ((rc.x + rc.width / 2.0) - 250.0).abs() < 1.0,
            "center {rc:?}"
        );
        assert!(rl.x.abs() < 1.0, "left {rl:?}");
        assert!((rr.x + rr.width - 500.0).abs() < 1.0, "right {rr:?}");
    }

    #[test]
    fn gtkk_box_spacing_becomes_flex_gap() {
        let mut dom = Dom::new();
        let root = dom.create_node("box");
        dom.set_root(root);
        dom.set_axis(root, Axis::Horizontal);
        dom.set_spacing(root, 10.0);
        let a = dom.create_node("label");
        dom.set_text(a, "A");
        let b = dom.create_node("label");
        dom.set_text(b, "B");
        dom.append_child(root, a);
        dom.append_child(root, b);
        let mut text = TextEngine::new();
        compute(&mut dom, (200.0, 30.0), &mut text).unwrap();
        let ra = dom.node(a).unwrap().layout.unwrap();
        let rb = dom.node(b).unwrap().layout.unwrap();
        assert!(rb.x >= ra.x + ra.width + 9.5, "gap {ra:?} -> {rb:?}");
    }
}

#[cfg(test)]
mod root_margin_tests {
    use super::*;
    use crate::css::style::Edges;
    use crate::text::TextEngine;

    #[test]
    fn root_margin_insets_box_and_natural_height_includes_margins() {
        let mut dom = Dom::new();
        let root = dom.create_node("window");
        dom.set_root(root);
        let child = dom.create_node("box");
        dom.append_child(root, child);
        dom.node_mut(root).unwrap().style.margin = Edges {
            left: 10.0,
            right: 10.0,
            top: 10.0,
            bottom: 10.0,
        };
        dom.node_mut(child).unwrap().style.min_height = Some(20.0);
        let mut text = TextEngine::new();
        compute(&mut dom, (200.0, 100.0), &mut text).unwrap();
        let r = dom.node(root).unwrap().layout.unwrap();
        let c = dom.node(child).unwrap().layout.unwrap();
        assert_eq!((r.x, r.y), (10.0, 10.0));
        assert_eq!((r.width, r.height), (180.0, 80.0));
        assert_eq!((c.x, c.y), (10.0, 10.0));
        assert_eq!((c.width, c.height), (180.0, 80.0));
        let (w, h) = compute_fixed_width(&mut dom, 200.0, &mut text).unwrap();
        assert_eq!(w, 200.0);
        assert!((39.0..=41.0).contains(&h), "height={h}");
    }
}
