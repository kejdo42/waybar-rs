//! Selector parsing and matching on top of Mozilla's `selectors` crate.
//!
//! `NodeHandle` is a cheap `Copy` view into the [`crate::dom::Dom`] arena;
//! `EngineSelectorImpl` wires our string/pseudo-class types into the
//! `selectors` machinery. Cascade order follows CSS: specificity, then
//! source order.

use std::borrow::Borrow;
use std::fmt;
use std::hash::{Hash, Hasher};

use cssparser::{ParseError, Parser as CssParser, ToCss};
use precomputed_hash::PrecomputedHash;
use selectors::attr::{AttrSelectorOperation, CaseSensitivity, NamespaceConstraint};
use selectors::bloom::BloomFilter;
use selectors::context::{
    MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags, QuirksMode,
    SelectorCaches,
};
use selectors::matching::matches_selector;
use selectors::parser::{
    NonTSPseudoClass, ParseRelative, Parser, PseudoElement, SelectorImpl, SelectorList,
    SelectorParseErrorKind,
};
use selectors::{Element, OpaqueElement};

use crate::css::animation::KeyframesSet;
use crate::css::style::{ComputedStyle, Declaration, apply_declaration, parse_declarations};
use crate::dom::{Dom, NodeId, PseudoState};

/// One parsed rule: selector list + declarations + source order.
pub struct StyleRule {
    pub selectors: SelectorList<EngineSelectorImpl>,
    pub declarations: Vec<Declaration>,
    pub order: usize,
}

/// Parses a preprocessed stylesheet into rules.
///
/// Blocks are located by brace matching on the raw text so declaration
/// values keep their commas and parentheses (`linear-gradient(...)`,
/// `cubic-bezier(...)`); selectors are still parsed by `selectors`.
pub fn parse_stylesheet(css: &str) -> Vec<StyleRule> {
    let css = strip_comments(css);
    let mut rules = Vec::new();
    let mut order = 0usize;
    let mut rest = css.as_str();

    while let Some(open) = rest.find('{') {
        let prelude = rest[..open].trim();
        let selector_text = prelude_selector(prelude);
        if selector_text.is_empty() {
            // Malformed input such as stray `{` prefixes can balance against
            // synthesized closing braces and swallow every later rule. A
            // brace with no selector cannot start a rule; step past just it
            // and keep scanning inside.
            rest = &rest[open + 1..];
            continue;
        }
        let Some(close) = matching_brace(rest, open) else {
            // A stray/unclosed `{` earlier in the stylesheet must not discard
            // every valid rule that follows it. Skip just this brace and keep
            // scanning for the next balanced block.
            rest = &rest[open + 1..];
            continue;
        };
        let declarations_text = &rest[open + 1..close];

        if let Ok(selectors) = SelectorList::parse(
            &WaybarParser,
            &mut CssParser::new(selector_text),
            ParseRelative::No,
        ) {
            rules.push(StyleRule {
                selectors,
                declarations: parse_declarations(declarations_text),
                order,
            });
            order += 1;
        }

        rest = &rest[close + 1..];
    }
    rules
}

/// Drops leading at-rule statements that end with `;` (`@charset`, …) and
/// whitespace before the actual selector list.
fn prelude_selector(prelude: &str) -> &str {
    let mut text = prelude;
    while let Some(semicolon) = text.rfind(';') {
        let tail = text[semicolon + 1..].trim();
        if tail.is_empty() {
            text = &text[..semicolon];
            continue;
        }
        text = tail;
        break;
    }
    let mut text = text.trim();
    while let Some(stripped) = text.strip_prefix('}') {
        text = stripped.trim_start();
    }
    text
}

fn strip_comments(css: &str) -> String {
    // Quote-aware: `content: "/*"` / `url(".../*")` must not start a comment.
    let bytes = css.as_bytes();
    let mut out = String::with_capacity(css.len());
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                let ch = css[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                if i < bytes.len() {
                    let next = css[i..].chars().next().unwrap();
                    out.push(next);
                    i += next.len_utf8();
                }
                continue;
            }
            let ch = css[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
            out.push(b as char);
            i += 1;
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            match css[i + 2..].find("*/") {
                Some(end) => i += 2 + end + 2,
                None => break,
            }
        } else {
            let ch = css[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Parses normal rules and `@keyframes` blocks in one pass.
pub fn parse_stylesheet_with_keyframes(css: &str) -> (Vec<StyleRule>, KeyframesSet) {
    let keyframes = extract_keyframes(css);
    (parse_stylesheet(css), keyframes)
}

/// Collects top-level `@keyframes name { … }` rules; the remaining CSS is
/// handled by [`parse_stylesheet`], whose at-rule skipper ignores them.
pub fn extract_keyframes(css: &str) -> KeyframesSet {
    let stripped = strip_comments(css);
    let mut set = KeyframesSet::default();
    let mut rest = stripped.as_str();
    while let Some((_start, keyword_end)) = find_keyframes_start(rest) {
        let after_keyword = &rest[keyword_end..];
        let Some(brace) = after_keyword.find('{') else {
            break;
        };
        let name = after_keyword[..brace].trim();
        if name.is_empty() {
            rest = &after_keyword[brace + 1..];
            continue;
        }
        let body_start = keyword_end + brace + 1;
        let Some(body_end) = matching_brace(rest, body_start - 1) else {
            break;
        };
        if let Some(keyframes) = KeyframesSet::parse_body(name, &rest[body_start..body_end]) {
            set.insert(keyframes);
        }
        rest = &rest[body_end + 1..];
    }
    set
}

/// `(start of '@', byte index just after the keyword)`.
fn find_keyframes_start(input: &str) -> Option<(usize, usize)> {
    let bytes = input.as_bytes();
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = Some(b);
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            match input[i + 2..].find("*/") {
                Some(end) => {
                    i += 2 + end + 2;
                    continue;
                }
                None => return None,
            }
        }
        if b == b'@' {
            let rest = &bytes[i..];
            for keyword in [b"@keyframes".as_slice(), b"@-webkit-keyframes".as_slice()] {
                if rest.len() >= keyword.len()
                    && rest[..keyword.len()].eq_ignore_ascii_case(keyword)
                {
                    let next = rest.get(keyword.len()).copied();
                    let is_boundary =
                        next.is_none_or(|c| !(c.is_ascii_alphanumeric() || c == b'_' || c == b'-'));
                    if is_boundary {
                        return Some((i, i + keyword.len()));
                    }
                }
            }
        }
        i += 1;
    }
    None
}

/// Index of the `}` matching the `{` at `open`.
fn matching_brace(input: &str, open: usize) -> Option<usize> {
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    for (offset, ch) in input[open..].char_indices() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                }
            }
            None => match ch {
                '"' | '\'' => quote = Some(ch),
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(open + offset);
                    }
                }
                _ => {}
            },
        }
    }
    None
}

/// Newtype satisfying every string associated type of `SelectorImpl`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Str(String);

impl From<&str> for Str {
    fn from(value: &str) -> Self {
        Self(value.to_string())
    }
}

impl Borrow<str> for Str {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for Str {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl ToCss for Str {
    fn to_css<W: fmt::Write>(&self, dest: &mut W) -> fmt::Result {
        dest.write_str(&self.0)
    }
}

impl PrecomputedHash for Str {
    fn precomputed_hash(&self) -> u32 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.0.hash(&mut hasher);
        hasher.finish() as u32
    }
}

/// Pseudo-classes Waybar themes use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pseudo {
    Hover,
    Active,
    Focus,
    FirstChild,
    LastChild,
    OnlyChild,
    Disabled,
    Checked,
    Backdrop,
}

impl ToCss for Pseudo {
    fn to_css<W: fmt::Write>(&self, dest: &mut W) -> fmt::Result {
        dest.write_str(match self {
            Self::Hover => ":hover",
            Self::Active => ":active",
            Self::Focus => ":focus",
            Self::FirstChild => ":first-child",
            Self::LastChild => ":last-child",
            Self::OnlyChild => ":only-child",
            Self::Disabled => ":disabled",
            Self::Checked => ":checked",
            Self::Backdrop => ":backdrop",
        })
    }
}

impl NonTSPseudoClass for Pseudo {
    fn is_active_or_hover(&self) -> bool {
        matches!(self, Self::Active | Self::Hover)
    }

    fn is_user_action_state(&self) -> bool {
        matches!(self, Self::Active | Self::Hover)
    }
}

impl PseudoElement for Pseudo {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineSelectorImpl;

impl SelectorImpl for EngineSelectorImpl {
    type ExtraMatchingData<'a> = ();
    type AttrValue = Str;
    type Identifier = Str;
    type LocalName = Str;
    type NamespaceUrl = Str;
    type NamespacePrefix = Str;
    type BorrowedNamespaceUrl = str;
    type BorrowedLocalName = str;
    type NonTSPseudoClass = Pseudo;
    type PseudoElement = Pseudo;
}

pub struct WaybarParser;

impl<'i> Parser<'i> for WaybarParser {
    type Impl = EngineSelectorImpl;
    type Error = SelectorParseErrorKind;

    fn parse_non_ts_pseudo_class(&self, name: &str) -> Result<Pseudo, ParseError<Self::Error>> {
        match name {
            "hover" => Ok(Pseudo::Hover),
            "active" => Ok(Pseudo::Active),
            "focus" => Ok(Pseudo::Focus),
            "first-child" => Ok(Pseudo::FirstChild),
            "last-child" => Ok(Pseudo::LastChild),
            "only-child" => Ok(Pseudo::OnlyChild),
            "disabled" => Ok(Pseudo::Disabled),
            "checked" => Ok(Pseudo::Checked),
            "backdrop" => Ok(Pseudo::Backdrop),
            _ => Err(ParseError::custom(
                SelectorParseErrorKind::UnsupportedPseudoClassOrElement,
            )),
        }
    }
}

/// Cheap `Copy` element handle over the arena.
#[derive(Clone, Copy)]
pub struct NodeHandle<'a> {
    pub dom: &'a Dom,
    pub id: NodeId,
}

impl fmt::Debug for NodeHandle<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.dom.node(self.id) {
            Some(node) => write!(f, "<{}#{:?}>", node.tag, self.id),
            None => write!(f, "<stale {:?}>", self.id),
        }
    }
}

impl<'a> NodeHandle<'a> {
    fn node(&self) -> &'a crate::dom::Node {
        self.dom
            .node(self.id)
            .expect("NodeHandle always references a live node")
    }
}

impl<'a> Element for NodeHandle<'a> {
    type Impl = EngineSelectorImpl;

    fn opaque(&self) -> OpaqueElement {
        OpaqueElement::new(self.node())
    }

    fn parent_element(&self) -> Option<Self> {
        self.node()
            .parent
            .map(|id| NodeHandle { dom: self.dom, id })
    }

    fn parent_node_is_shadow_root(&self) -> bool {
        false
    }

    fn containing_shadow_host(&self) -> Option<Self> {
        None
    }

    fn is_pseudo_element(&self) -> bool {
        false
    }

    fn prev_sibling_element(&self) -> Option<Self> {
        let index = self.dom.index_in_parent(self.id)?;
        let parent = self.node().parent?;
        index.checked_sub(1).and_then(|index| {
            self.dom
                .node(parent)?
                .children
                .get(index)
                .map(|id| NodeHandle {
                    dom: self.dom,
                    id: *id,
                })
        })
    }

    fn next_sibling_element(&self) -> Option<Self> {
        let index = self.dom.index_in_parent(self.id)?;
        let parent = self.node().parent?;
        self.dom
            .node(parent)?
            .children
            .get(index + 1)
            .map(|id| NodeHandle {
                dom: self.dom,
                id: *id,
            })
    }

    fn first_element_child(&self) -> Option<Self> {
        self.node().children.first().map(|id| NodeHandle {
            dom: self.dom,
            id: *id,
        })
    }

    fn is_html_element_in_html_document(&self) -> bool {
        true
    }

    fn has_local_name(&self, local_name: &str) -> bool {
        self.node().tag == local_name
    }

    fn has_namespace(&self, namespace: &str) -> bool {
        namespace.is_empty()
    }

    fn is_same_type(&self, other: &Self) -> bool {
        self.node().tag == other.node().tag
    }

    fn attr_matches(
        &self,
        _namespace: &NamespaceConstraint<&Str>,
        _local_name: &Str,
        _operation: &AttrSelectorOperation<&Str>,
    ) -> bool {
        // Waybar's widget tree has no HTML attributes.
        false
    }

    fn match_non_ts_pseudo_class(
        &self,
        pseudo: &Pseudo,
        _context: &mut MatchingContext<Self::Impl>,
    ) -> bool {
        let state = self.node().pseudo;
        match pseudo {
            Pseudo::Hover => state.contains(PseudoState::HOVER),
            Pseudo::Active => state.contains(PseudoState::ACTIVE),
            Pseudo::Focus => state.contains(PseudoState::FOCUS),
            Pseudo::FirstChild => state.contains(PseudoState::FIRST_CHILD),
            Pseudo::LastChild => state.contains(PseudoState::LAST_CHILD),
            Pseudo::OnlyChild => state.contains(PseudoState::ONLY_CHILD),
            Pseudo::Disabled => state.contains(PseudoState::DISABLED),
            Pseudo::Checked => state.contains(PseudoState::CHECKED),
            // Bar/tooltip windows are not keyboard-focused toplevels, so
            // GTK's backdrop rules apply rather than being dropped entirely.
            Pseudo::Backdrop => true,
        }
    }

    fn match_pseudo_element(
        &self,
        _pseudo: &Pseudo,
        _context: &mut MatchingContext<Self::Impl>,
    ) -> bool {
        false
    }

    fn apply_selector_flags(&self, _flags: selectors::matching::ElementSelectorFlags) {}

    fn is_link(&self) -> bool {
        false
    }

    fn is_html_slot_element(&self) -> bool {
        false
    }

    fn has_id(&self, id: &Str, _case_sensitivity: CaseSensitivity) -> bool {
        self.node().id.as_deref() == Some(id.as_ref())
    }

    fn has_class(&self, name: &Str, _case_sensitivity: CaseSensitivity) -> bool {
        self.node().has_class(name.as_ref())
    }

    fn has_custom_state(&self, _name: &Str) -> bool {
        false
    }

    fn imported_part(&self, _name: &Str) -> Option<Str> {
        None
    }

    fn is_part(&self, _name: &Str) -> bool {
        false
    }

    fn is_empty(&self) -> bool {
        let node = self.node();
        node.children.is_empty() && node.text.is_empty() && node.image.is_none()
    }

    fn is_root(&self) -> bool {
        self.node().parent.is_none()
    }

    fn add_element_unique_hashes(&self, filter: &mut BloomFilter) -> bool {
        let node = self.node();
        for value in node.id.iter().chain(node.classes.iter()) {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            value.hash(&mut hasher);
            filter.insert_hash(hasher.finish() as u32);
        }
        node.id.is_some() || !node.classes.is_empty()
    }
}

/// Reusable matcher (owns the selector caches).
#[derive(Default)]
pub struct Matcher {
    caches: SelectorCaches,
}

impl Matcher {
    pub fn new() -> Self {
        Self::default()
    }

    /// Highest specificity among the rule's selectors matching `handle`.
    pub fn matches(&mut self, rule: &StyleRule, handle: NodeHandle<'_>) -> Option<u32> {
        let mut context = MatchingContext::new(
            MatchingMode::Normal,
            None,
            &mut self.caches,
            QuirksMode::NoQuirks,
            NeedsSelectorFlags::No,
            MatchingForInvalidation::No,
        );
        rule.selectors
            .slice()
            .iter()
            .filter(|selector| matches_selector(selector, 0, None, handle, &mut context))
            .map(|selector| selector.specificity())
            .max()
    }
}

/// Returns whether any stylesheet rule matches `id` (used to distinguish
/// explicit slider subnode styling from defaults).
pub fn has_matching_rule(
    dom: &Dom,
    rules: &[StyleRule],
    matcher: &mut Matcher,
    id: NodeId,
) -> bool {
    if !dom.contains(id) {
        return false;
    }
    let handle = NodeHandle { dom, id };
    rules
        .iter()
        .any(|rule| matcher.matches(rule, handle).is_some())
}

/// Computes the style for one node, inheriting from `parent` and applying
/// matching rules in ascending cascade order.
pub fn cascade(
    dom: &Dom,
    rules: &[StyleRule],
    matcher: &mut Matcher,
    id: NodeId,
    parent: Option<&ComputedStyle>,
) -> ComputedStyle {
    let mut style = ComputedStyle::default();
    if let Some(parent) = parent {
        style.inherit_from(parent);
    } else {
        style.root_font_size = ComputedStyle::default().font_size;
    }
    if !dom.contains(id) {
        return style;
    }
    let handle = NodeHandle { dom, id };

    // Collect individual declarations so `!important` outranks normal
    // declarations regardless of selector specificity/source order, while
    // preserving CSS order within each importance tier.
    let mut matched: Vec<(bool, u32, usize, usize, &Declaration)> = Vec::new();
    for rule in rules {
        if let Some(specificity) = matcher.matches(rule, handle) {
            for (index, declaration) in rule.declarations.iter().enumerate() {
                matched.push((
                    declaration.important,
                    specificity,
                    rule.order,
                    index,
                    declaration,
                ));
            }
        }
    }
    matched.sort_by_key(|(important, specificity, order, index, _)| {
        (*important, *specificity, *order, *index)
    });
    for (_, _, _, _, declaration) in matched {
        if super::style::apply_css_wide(&mut style, &declaration.name, &declaration.value, parent) {
            continue;
        }
        apply_declaration(&mut style, &declaration.name, &declaration.value);
    }
    if parent.is_none() {
        style.root_font_size = style.font_size;
    }
    style.resolve_current_color();
    style
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::css::style::Display;

    fn sample() -> (Dom, NodeId, NodeId) {
        let mut dom = Dom::new();
        let root = dom.create_node("window");
        dom.set_id(root, "waybar");
        dom.add_class(root, "top");
        let child = dom.create_node("box");
        dom.set_id(child, "clock");
        dom.add_class(child, "module");
        dom.append_child(root, child);
        dom.set_root(root);
        (dom, root, child)
    }

    #[test]
    fn matches_id_class_and_child() {
        let (dom, root, child) = sample();
        let rules = parse_stylesheet("#waybar.top > box#clock.module { color: #ff0000; }");
        assert_eq!(rules.len(), 1);
        let mut matcher = Matcher::new();
        let handle = NodeHandle {
            dom: &dom,
            id: child,
        };
        assert!(matcher.matches(&rules[0], handle).is_some());
        let handle = NodeHandle {
            dom: &dom,
            id: root,
        };
        assert!(matcher.matches(&rules[0], handle).is_none());
    }

    #[test]
    fn nth_child_and_not_pseudo_classes_match() {
        let (mut dom, root, first) = sample();
        let second = dom.create_node("button");
        dom.append_child(root, second);
        let rules = parse_stylesheet(
            "window > button:nth-child(2) { color: #00ff00; } button:not(:first-child) { opacity: 0.5; }",
        );
        let mut matcher = Matcher::new();
        let root_style = cascade(&dom, &rules, &mut matcher, root, None);
        let first_style = cascade(&dom, &rules, &mut matcher, first, Some(&root_style));
        let second_style = cascade(&dom, &rules, &mut matcher, second, Some(&root_style));
        assert_eq!(first_style.color, ComputedStyle::default().color);
        assert_eq!(
            second_style.color,
            crate::css::color::Rgba::from_rgba8(0, 255, 0, 255)
        );
        assert_eq!(second_style.opacity, 0.5);
    }

    #[test]
    fn cascade_specificity_and_order() {
        let (dom, _root, child) = sample();
        let rules = parse_stylesheet(
            "box { color: #00ff00; }\n#clock { color: #ff0000; }\n.module { color: #0000ff; }",
        );
        let mut matcher = Matcher::new();
        let style = cascade(&dom, &rules, &mut matcher, child, None);
        // id selector wins over class and tag.
        assert_eq!(style.color.to_css(), "#ff0000");
    }

    #[test]
    fn hover_pseudo_class() {
        let (mut dom, _root, child) = sample();
        dom.set_pseudo(child, PseudoState::HOVER, true);
        let rules = parse_stylesheet("#clock:hover { background-color: #123456; }");
        let mut matcher = Matcher::new();
        let handle = NodeHandle {
            dom: &dom,
            id: child,
        };
        assert!(matcher.matches(&rules[0], handle).is_some());
        dom.set_pseudo(child, PseudoState::HOVER, false);
        let handle = NodeHandle {
            dom: &dom,
            id: child,
        };
        assert!(matcher.matches(&rules[0], handle).is_none());
    }

    #[test]
    fn keyframes_are_extracted_next_to_rules() {
        let css = "@keyframes blink { from { background-color: #ff0000; } to { background-color: #000000; } }\n#clock { animation: blink 1s infinite; }";
        let (rules, keyframes) = parse_stylesheet_with_keyframes(css);
        assert_eq!(rules.len(), 1);
        let blink = keyframes.get("blink").expect("blink keyframes");
        assert_eq!(blink.blocks.len(), 2);
        assert!(blink.sample(0.0).background_color.is_some());
        let (dom, _root, child) = sample();
        let mut matcher = Matcher::new();
        let style = cascade(&dom, &rules, &mut matcher, child, None);
        assert_eq!(style.animations.len(), 1);
        assert_eq!(style.animations[0].name, "blink");
        assert!(style.animations[0].iterations.is_infinite());
    }

    #[test]
    fn comments_respect_strings_and_webkit_keyframes() {
        let css = r#"label { content: "/* not a comment */"; color: red; }
/* @keyframes disabled { from { opacity: 0 } to { opacity: 1 } } */
@keyframes élan { from { opacity: 0 } to { opacity: 1 } }
@-webkit-keyframes spin { from { opacity: 0 } to { opacity: 1 } }"#;
        let (rules, keyframes) = parse_stylesheet_with_keyframes(css);
        assert_eq!(rules.len(), 1);
        assert!(keyframes.get("élan").is_some());
        assert!(keyframes.get("spin").is_some());
        assert!(keyframes.get("disabled").is_none());
    }

    #[test]
    fn malformed_css_preprocessor_keeps_following_rules() {
        let css = "{{{ bad css : ; color: nope; }\nwindow#waybar { background: #123456; color: #ffffff; }\n#clock { padding: 0 8px; } /* unclosed";
        let processed =
            crate::css::preprocess::preprocess(css, std::path::Path::new(".")).expect("preprocess");
        let rules = parse_stylesheet(&processed);
        assert_eq!(rules.len(), 2, "processed={processed:?}");
    }

    #[test]
    fn malformed_blocks_do_not_drop_following_rules() {
        let css = "{{{ bad css : ; color: nope; }\nwindow#waybar { background: #123456; color: #ffffff; }\n#clock { padding: 0 8px; } /* unclosed";
        let rules = parse_stylesheet(css);
        assert_eq!(rules.len(), 2);
        let (dom, root, child) = sample();
        let mut matcher = Matcher::new();
        let root_style = cascade(&dom, &rules, &mut matcher, root, None);
        assert_eq!(
            root_style.background_color,
            crate::css::color::Rgba::from_rgba8(0x12, 0x34, 0x56, 255)
        );
        let child_style = cascade(&dom, &rules, &mut matcher, child, Some(&root_style));
        assert_eq!(child_style.padding.left, 8.0);
    }

    #[test]
    fn rem_uses_root_font_size_and_current_color_resolves_late() {
        let (mut dom, root, child) = sample();
        let rules = parse_stylesheet(
            "window { font-size: 20px; } box { padding: 1rem; font-size: 10px; margin: 2rem; color: #00ff00; background-color: currentColor; }",
        );
        dom.add_class(child, "x");
        let mut matcher = Matcher::new();
        let root_style = cascade(&dom, &rules, &mut matcher, root, None);
        assert_eq!(root_style.root_font_size, 20.0);
        let child_style = cascade(&dom, &rules, &mut matcher, child, Some(&root_style));
        assert_eq!(child_style.padding.top, 20.0);
        assert_eq!(child_style.margin.top, 40.0);
        assert_eq!(
            child_style.background_color,
            crate::css::color::Rgba::from_rgba8(0, 255, 0, 255)
        );
        let rules2 = parse_stylesheet(
            "box { background-color: currentColor; color: #ff0000; border-color: currentColor #00ff00; }",
        );
        let style = cascade(&dom, &rules2, &mut matcher, child, Some(&root_style));
        assert_eq!(
            style.background_color,
            crate::css::color::Rgba::from_rgba8(255, 0, 0, 255)
        );
        assert!(style.border_current[0]);
        assert!(!style.border_current[1]);
    }

    #[test]
    fn display_and_inheritance() {
        let (dom, root, child) = sample();
        let rules =
            parse_stylesheet("window { color: #abcdef; font-size: 20px; }\nbox { display: flex; }");
        let mut matcher = Matcher::new();
        let root_style = cascade(&dom, &rules, &mut matcher, root, None);
        let child_style = cascade(&dom, &rules, &mut matcher, child, Some(&root_style));
        assert_eq!(child_style.color.to_css(), "#abcdef");
        assert_eq!(child_style.font_size, 20.0);
        assert_eq!(child_style.display, Display::Flex);
    }

    #[test]
    fn important_wins_over_specificity_and_backdrop_parses() {
        let (dom, _root, child) = sample();
        let rules =
            parse_stylesheet("#clock { color: #ff0000; }\n.module { color: #00ff00 !important; }");
        let mut matcher = Matcher::new();
        let style = cascade(&dom, &rules, &mut matcher, child, None);
        assert_eq!(style.color.to_css(), "#00ff00");
        let rules = parse_stylesheet("tooltip decoration:backdrop { box-shadow: none; }");
        assert_eq!(rules.len(), 1);
    }

    #[test]
    fn css_wide_typography_keywords_are_not_swallowed() {
        let (dom, root, child) = sample();
        let rules = parse_stylesheet(
            "window { color: #112233; font-size: 14px; }\
             box { font-size: 0px; color: #ff0000; letter-spacing: 2px; text-shadow: 1px 1px #000; }\
             box { font-size: initial; color: unset; letter-spacing: initial; text-shadow: unset; }",
        );
        let mut matcher = Matcher::new();
        let root_style = cascade(&dom, &rules, &mut matcher, root, None);
        let child_style = cascade(&dom, &rules, &mut matcher, child, Some(&root_style));
        assert_eq!(child_style.font_size, 12.0);
        assert_eq!(child_style.color.to_css(), "#112233");
        assert_eq!(child_style.letter_spacing, None);
        assert!(child_style.text_shadows.is_empty());

        let rules = parse_stylesheet(
            "window { font-size: 18px; }\nbox { font-size: 0px; }\nbox { font-size: inherit; }",
        );
        let mut matcher = Matcher::new();
        let root_style = cascade(&dom, &rules, &mut matcher, root, None);
        let child_style = cascade(&dom, &rules, &mut matcher, child, Some(&root_style));
        assert_eq!(child_style.font_size, 18.0);
    }

    #[test]
    fn all_unset_inherits_inherited_props_and_resets_rest() {
        let (dom, root, child) = sample();
        let rules = parse_stylesheet(
            "window { color: #abcdef; font-size: 18px; background-color: #101010; }\
             box { all: unset; }",
        );
        let mut matcher = Matcher::new();
        let root_style = cascade(&dom, &rules, &mut matcher, root, None);
        let child_style = cascade(&dom, &rules, &mut matcher, child, Some(&root_style));
        assert_eq!(child_style.color.to_css(), "#abcdef");
        assert_eq!(child_style.font_size, 18.0);
        assert_eq!(child_style.background_color.a, 0.0);

        let rules = parse_stylesheet(
            "window { background-color: #123456; color: #ffffff; }\nbox { all: inherit; }",
        );
        let mut matcher = Matcher::new();
        let root_style = cascade(&dom, &rules, &mut matcher, root, None);
        let child_style = cascade(&dom, &rules, &mut matcher, child, Some(&root_style));
        assert_eq!(child_style.background_color.to_css(), "#123456");
        assert_eq!(child_style.color.to_css(), "#ffffff");
    }

    #[test]
    fn background_inherit_copies_parent() {
        let (mut dom, root, child) = sample();
        let rules = parse_stylesheet(
            "window { background-color: #123456; }\nbox:hover { background: inherit; }",
        );
        dom.set_pseudo(child, PseudoState::HOVER, true);
        let mut matcher = Matcher::new();
        let root_style = cascade(&dom, &rules, &mut matcher, root, None);
        let child_style = cascade(&dom, &rules, &mut matcher, child, Some(&root_style));
        assert_eq!(child_style.background_color.to_css(), "#123456");
    }
}
