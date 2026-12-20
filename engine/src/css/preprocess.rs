//! GTK CSS preprocessor.
//!
//! 1. Expand `@import` recursively and collect every `@define-color` into one
//!    table (so forward references and imports resolve like GTK).
//! 2. Substitute `@name` references and evaluate GTK's color functions
//!    (`alpha`, `shade`, `lighter`, `darker`, `mix`) with `cssparser` tokens.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use cssparser::{Parser, ToCss, Token};

use super::color::{Rgba, parse_color};

const MAX_INCLUDE_DEPTH: usize = 100;
const MAX_SUBSTITUTION_DEPTH: usize = 32;

#[derive(Default)]
struct Context {
    defines: HashMap<String, String>,
    stack: Vec<String>,
    warned_missing: HashSet<String>,
}

/// Named colors GTK/Adwaita exposes before any theme `@define-color`; a
/// stylesheet's own definitions overwrite these during import expansion.
const DEFAULT_DEFINES: &[(&str, &str)] = &[
    ("theme_bg_color", "#f6f5f4"),
    ("theme_fg_color", "#2e3436"),
    ("theme_base_color", "#ffffff"),
    ("theme_text_color", "#2e3436"),
    ("theme_selected_bg_color", "#3584e4"),
    ("theme_selected_fg_color", "#ffffff"),
    ("insensitive_bg_color", "#f6f5f4"),
    ("insensitive_fg_color", "#939695"),
    ("insensitive_base_color", "#ffffff"),
    ("borders", "#cdc7c2"),
    ("unfocused_borders", "#d5d0cc"),
    ("warning_color", "#f57900"),
    ("error_color", "#cc0000"),
    ("success_color", "#73d216"),
    ("warning_fg_color", "#ffffff"),
    ("error_fg_color", "#ffffff"),
    ("success_fg_color", "#ffffff"),
];

/// Preprocesses a stylesheet string; imports resolve against `base_dir`.
pub fn preprocess(css: &str, base_dir: &Path) -> Result<String> {
    let mut context = Context::default();
    for (name, value) in DEFAULT_DEFINES {
        context
            .defines
            .insert((*name).to_string(), (*value).to_string());
    }
    let mut expanded = String::with_capacity(css.len());
    expand_imports(css, base_dir, &mut context.defines, &mut expanded, 0)?;
    Ok(resolve(&expanded, &mut context))
}

/// Preprocesses a stylesheet file (imports resolve relative to it).
pub fn preprocess_file(path: &Path) -> Result<String> {
    let css = std::fs::read_to_string(path)
        .with_context(|| format!("cannot read stylesheet {}", path.display()))?;
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    preprocess(&css, base)
}

/// cssparser 0.38 exposes `Parser`, not `Tokenizer`; nested blocks are
/// flattened back into a token stream with their synthesized closing tokens.
fn tokenize(input: &str) -> Vec<Token<'_>> {
    let mut parser = Parser::new(input);
    let mut tokens = Vec::new();
    collect_tokens(&mut parser, &mut tokens);
    tokens
}

fn collect_tokens<'i>(parser: &mut Parser<'i>, out: &mut Vec<Token<'i>>) {
    loop {
        let token = match parser.next_including_whitespace_and_comments() {
            Ok(token) => token.clone(),
            Err(_) => break,
        };
        let close = match token {
            Token::Function(_) | Token::ParenthesisBlock => Some(Token::CloseParenthesis),
            Token::SquareBracketBlock => Some(Token::CloseSquareBracket),
            Token::CurlyBracketBlock => Some(Token::CloseCurlyBracket),
            _ => None,
        };
        out.push(token);
        if let Some(close) = close {
            let _ = parser.parse_nested_block(|nested| {
                collect_tokens(nested, out);
                Ok::<(), cssparser::ParseError<()>>(())
            });
            out.push(close);
        }
    }
}

fn expand_imports(
    css: &str,
    base_dir: &Path,
    defines: &mut HashMap<String, String>,
    out: &mut String,
    depth: usize,
) -> Result<()> {
    if depth > MAX_INCLUDE_DEPTH {
        anyhow::bail!("recursive @import detected");
    }
    let tokens = tokenize(css);
    let mut index = 0;
    while index < tokens.len() {
        match &tokens[index] {
            Token::AtKeyword(keyword) if keyword.as_ref() == "define-color" => {
                let end = find_semicolon(&tokens, index + 1);
                let slice = &tokens[index + 1..end];
                let mut name = None;
                let mut value = String::new();
                for token in slice {
                    if name.is_none()
                        && let Token::Ident(ident) = token
                    {
                        name = Some(ident.to_string());
                        continue;
                    }
                    token.to_css(&mut value).unwrap_or_default();
                }
                if let Some(name) = name {
                    defines.insert(name, value.trim().to_string());
                }
                index = end + 1;
            }
            Token::AtKeyword(keyword) if keyword.as_ref() == "import" => {
                let end = find_semicolon(&tokens, index + 1);
                let target = import_target(&tokens[index + 1..end]);
                if let Some(target) = target {
                    let path = resolve_import(&target, base_dir);
                    match path {
                        Some(path) => {
                            let contents = std::fs::read_to_string(&path).with_context(|| {
                                format!("cannot read imported stylesheet {}", path.display())
                            })?;
                            let base = path.parent().unwrap_or_else(|| Path::new("."));
                            expand_imports(&contents, base, defines, out, depth + 1)?;
                        }
                        None => log::warn!("Unable to find resource file: {target}"),
                    }
                }
                index = end + 1;
            }
            Token::UnquotedUrl(url) => {
                write_resolved_url(url, base_dir, out);
                index += 1;
            }
            Token::Function(name) if name.eq_ignore_ascii_case("url") => {
                // `url("...")` arrives as Function + QuotedString +
                // CloseParenthesis. Resolve file paths so the renderer sees
                // stable absolute paths regardless of the current directory.
                let mut depth = 1i32;
                let mut end = index + 1;
                let mut target: Option<String> = None;
                while end < tokens.len() {
                    match &tokens[end] {
                        Token::Function(_)
                        | Token::ParenthesisBlock
                        | Token::SquareBracketBlock => depth += 1,
                        Token::CloseParenthesis => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        Token::QuotedString(value) if target.is_none() => {
                            target = Some(value.to_string());
                        }
                        Token::UnquotedUrl(value) if target.is_none() => {
                            target = Some(value.to_string());
                        }
                        _ => {}
                    }
                    end += 1;
                }
                if let Some(target) = target {
                    write_resolved_url(&target, base_dir, out);
                    index = end.saturating_add(1);
                } else {
                    tokens[index].to_css(out).unwrap_or_default();
                    index += 1;
                }
            }
            token => {
                token.to_css(out).unwrap_or_default();
                index += 1;
            }
        }
    }
    Ok(())
}

fn resolved_url(target: &str, base_dir: &Path) -> Option<String> {
    let trimmed = target.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("data:")
        || trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("file://")
    {
        return None;
    }
    let expanded = expand_home(trimmed);
    let path = PathBuf::from(&expanded);
    let candidate = if path.is_absolute() {
        path
    } else {
        base_dir.join(&path)
    };
    if candidate.is_file() {
        let resolved = std::fs::canonicalize(&candidate).unwrap_or(candidate);
        return Some(resolved.to_string_lossy().into_owned());
    }
    None
}

fn write_resolved_url(target: &str, base_dir: &Path, out: &mut String) {
    let resolved = resolved_url(target, base_dir);
    let value = resolved.as_deref().unwrap_or(target);
    out.push_str("url(\"");
    for ch in value.chars() {
        if ch == '\\' || ch == '"' {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push_str("\")");
}

fn find_semicolon(tokens: &[Token<'_>], start: usize) -> usize {
    let mut depth = 0i32;
    for (offset, token) in tokens[start..].iter().enumerate() {
        match token {
            Token::Function(_) | Token::ParenthesisBlock | Token::SquareBracketBlock => depth += 1,
            Token::CloseParenthesis | Token::CloseSquareBracket => depth -= 1,
            Token::Semicolon if depth <= 0 => return start + offset,
            _ => {}
        }
    }
    tokens.len()
}

fn import_target(tokens: &[Token<'_>]) -> Option<String> {
    for token in tokens {
        match token {
            Token::QuotedString(value) | Token::UnquotedUrl(value) => {
                return Some(value.to_string());
            }
            _ => {}
        }
    }
    None
}

fn resolve_import(target: &str, base_dir: &Path) -> Option<PathBuf> {
    let expanded = expand_home(target);
    let path = PathBuf::from(&expanded);
    if path.is_absolute() && path.exists() {
        return Some(path);
    }
    let relative = base_dir.join(&expanded);
    if relative.exists() {
        return Some(relative);
    }
    let cwd = PathBuf::from(&expanded);
    if cwd.exists() {
        return Some(cwd);
    }
    if let Ok(dir) = std::env::var("XDG_CONFIG_HOME") {
        let candidate = PathBuf::from(dir).join("waybar").join(&expanded);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let candidate = PathBuf::from(home)
            .join(".config")
            .join("waybar")
            .join(&expanded);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

fn expand_home(path: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    if let Some(rest) = path.strip_prefix("~/") {
        format!("{home}/{rest}")
    } else if path == "~" {
        home
    } else {
        path.to_string()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    Parenthesis,
    Square,
    Curly,
}

impl Stop {
    fn matches(self, token: &Token<'_>) -> bool {
        matches!(
            (self, token),
            (Stop::Parenthesis, Token::CloseParenthesis)
                | (Stop::Square, Token::CloseSquareBracket)
                | (Stop::Curly, Token::CloseCurlyBracket)
        )
    }
}

fn resolve(css: &str, context: &mut Context) -> String {
    let tokens = tokenize(css);
    let mut out = String::with_capacity(css.len());
    render_range(&tokens, 0, None, context, &mut out);
    out
}

/// Renders `tokens[start..]` until `stop` (consumed) or the end; returns the
/// number of tokens consumed.
fn render_range(
    tokens: &[Token<'_>],
    start: usize,
    stop: Option<Stop>,
    context: &mut Context,
    out: &mut String,
) -> usize {
    let mut index = start;
    while index < tokens.len() {
        let token = &tokens[index];
        if stop.is_some_and(|stop| stop.matches(token)) {
            return index - start + 1;
        }
        match token {
            Token::Ident(name) => {
                let name = name.to_string();
                let mut next = index + 1;
                while matches!(
                    tokens.get(next),
                    Some(Token::WhiteSpace(_) | Token::Comment(_))
                ) {
                    next += 1;
                }
                if matches!(tokens.get(next), Some(Token::ParenthesisBlock)) {
                    let mut inner = String::new();
                    let consumed = render_range(
                        tokens,
                        next + 1,
                        Some(Stop::Parenthesis),
                        context,
                        &mut inner,
                    );
                    if let Some(color) = evaluate_color_function(&name, &inner) {
                        out.push_str(&color.to_css());
                        index = next + 1 + consumed;
                        continue;
                    }
                }
                out.push_str(&name);
                index += 1;
            }
            Token::AtKeyword(name) => {
                let name = name.to_string();
                if let Some(value) = context.defines.get(&name).cloned() {
                    if context.stack.contains(&name)
                        || context.stack.len() >= MAX_SUBSTITUTION_DEPTH
                    {
                        log::warn!("Recursive @define-color reference: @{name}");
                        out.push('@');
                        out.push_str(&name);
                    } else {
                        context.stack.push(name);
                        let nested = tokenize(&value);
                        render_range(&nested, 0, None, context, out);
                        context.stack.pop();
                    }
                } else {
                    // Other CSS at-rules (@keyframes, @media, ...) pass through
                    // untouched; only unknown color-like references warn.
                    const AT_RULES: &[&str] = &[
                        "keyframes",
                        "media",
                        "supports",
                        "font-face",
                        "page",
                        "charset",
                        "namespace",
                        "layer",
                        "container",
                        "property",
                        "document",
                    ];
                    if !AT_RULES.iter().any(|rule| rule.eq_ignore_ascii_case(&name))
                        && context.warned_missing.insert(name.clone())
                    {
                        log::warn!("Unknown @define-color reference: @{name}");
                    }
                    out.push('@');
                    out.push_str(&name);
                }
                index += 1;
            }
            Token::Function(name) => {
                let name = name.to_string();
                let mut inner = String::new();
                let consumed = render_range(
                    tokens,
                    index + 1,
                    Some(Stop::Parenthesis),
                    context,
                    &mut inner,
                );
                if let Some(color) = evaluate_color_function(&name, &inner) {
                    out.push_str(&color.to_css());
                } else {
                    out.push_str(&name);
                    out.push('(');
                    out.push_str(&inner);
                    out.push(')');
                }
                index += 1 + consumed;
            }
            Token::ParenthesisBlock => {
                let mut inner = String::new();
                let consumed = render_range(
                    tokens,
                    index + 1,
                    Some(Stop::Parenthesis),
                    context,
                    &mut inner,
                );
                out.push('(');
                out.push_str(&inner);
                out.push(')');
                index += 1 + consumed;
            }
            Token::SquareBracketBlock => {
                let mut inner = String::new();
                let consumed =
                    render_range(tokens, index + 1, Some(Stop::Square), context, &mut inner);
                out.push('[');
                out.push_str(&inner);
                out.push(']');
                index += 1 + consumed;
            }
            Token::CurlyBracketBlock => {
                let mut inner = String::new();
                let consumed =
                    render_range(tokens, index + 1, Some(Stop::Curly), context, &mut inner);
                out.push('{');
                out.push_str(&inner);
                out.push('}');
                index += 1 + consumed;
            }
            token => {
                token.to_css(out).unwrap_or_default();
                index += 1;
            }
        }
    }
    tokens.len() - start
}

fn split_args(input: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut depth = 0i32;
    let mut current = String::new();
    for ch in input.chars() {
        match ch {
            '(' => {
                depth += 1;
                current.push(ch);
            }
            ')' => {
                depth -= 1;
                current.push(ch);
            }
            ',' if depth == 0 => {
                args.push(current.trim().to_string());
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    if !current.trim().is_empty() || !args.is_empty() {
        args.push(current.trim().to_string());
    }
    args
}

fn parse_factor(input: &str) -> Option<f32> {
    let input = input.trim();
    if let Some(percent) = input.strip_suffix('%') {
        percent.trim().parse::<f32>().ok().map(|v| v / 100.0)
    } else {
        input.parse::<f32>().ok()
    }
}

fn evaluate_color_function(name: &str, inner: &str) -> Option<Rgba> {
    let args = split_args(inner);
    let color = |index: usize| args.get(index).and_then(|arg| parse_color(arg));
    match name {
        "alpha" => Some(color(0)?.alpha(parse_factor(args.get(1)?)?)),
        "shade" => Some(color(0)?.shade(parse_factor(args.get(1)?)?)),
        "lighter" => Some(color(0)?.lighter()),
        "darker" => Some(color(0)?.darker()),
        "mix" => Some(color(0)?.mix(color(1)?, parse_factor(args.get(2)?)?)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "waybar-engine-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn define_color_substitution() {
        let css = "@define-color fg #ff0000;\nlabel { color: @fg; }";
        let out = preprocess(css, Path::new(".")).unwrap();
        assert!(out.contains("color: #ff0000;"), "{out}");
        assert!(!out.contains("@define-color"));
    }

    #[test]
    fn nested_and_forward_references() {
        let css = "@define-color a @b;\n@define-color b #00ff00;\nbox { color: @a; }";
        let out = preprocess(css, Path::new(".")).unwrap();
        assert!(out.contains("color: #00ff00;"), "{out}");
    }

    #[test]
    fn recursive_definition_does_not_loop() {
        let css = "@define-color a @b;\n@define-color b @a;\nbox { color: @a; }";
        let out = preprocess(css, Path::new(".")).unwrap();
        assert!(out.contains("@a") || out.contains("@b"));
    }

    #[test]
    fn color_functions() {
        let css = "box {\n  color: alpha(#ff000080, 0.5);\n  background: shade(#808080, 0.5);\n  border-color: mix(#000, #fff, 0.5);\n}";
        let out = preprocess(css, Path::new(".")).unwrap();
        assert!(out.contains("rgba(255, 0, 0, 0.251)"), "{out}");
        assert!(out.contains("#404040"), "{out}");
        assert!(out.contains("#808080"), "{out}");
        assert!(!out.contains("alpha("));
        assert!(!out.contains("mix("));
    }

    #[test]
    fn color_functions_allow_space_before_parenthesis() {
        let css = "@define-color fg #ffffff;\nbox { color: alpha (@fg, 0.75); background: shade (@fg, 0.5); }";
        let out = preprocess(css, Path::new(".")).unwrap();
        assert!(out.contains("rgba(255, 255, 255, 0.749)"), "{out}");
        assert!(out.contains("#808080"), "{out}");
        assert!(!out.contains("alpha ("), "{out}");
    }

    #[test]
    fn import_inlines_and_shares_defines() {
        let dir = temp_dir("import");
        std::fs::write(
            dir.join("colors.css"),
            "@define-color accent #123456;\n@define-color base #000000;",
        )
        .unwrap();
        std::fs::write(
            dir.join("style.css"),
            "@import \"colors.css\";\nwindow { color: @accent; background: @base; }",
        )
        .unwrap();
        let out = preprocess_file(&dir.join("style.css")).unwrap();
        assert!(out.contains("color: #123456;"), "{out}");
        assert!(out.contains("background: #000000;"), "{out}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn strings_and_unknown_properties_preserved() {
        let css = "label { content: \"a;b\"; -gtk-icon-source: none; }";
        let out = preprocess(css, Path::new(".")).unwrap();
        assert!(out.contains("\"a;b\""), "{out}");
        assert!(out.contains("-gtk-icon-source"), "{out}");
    }
}

#[cfg(test)]
mod url_resolution_tests {
    use super::preprocess;

    #[test]
    fn relative_url_paths_resolve_against_stylesheet_dir() {
        let dir = std::env::temp_dir().join(format!("waybar-css-url-{}", std::process::id()));
        let icons = dir.join("icons");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&icons).unwrap();
        let icon = icons.join("cpu.svg");
        std::fs::write(&icon, "<svg/>").unwrap();
        let css = "#cpu { background-image: url('../icons/cpu.svg'); }";
        let style_dir = dir.join("style");
        std::fs::create_dir_all(&style_dir).unwrap();
        let out = preprocess(css, &style_dir).unwrap();
        let canonical = std::fs::canonicalize(&icon).unwrap();
        assert!(
            out.contains(&canonical.to_string_lossy().to_string()),
            "out={out}"
        );
        let out2 = preprocess(
            "box { background-image: url('data:image/png;base64,AAAA'); }",
            &style_dir,
        )
        .unwrap();
        assert!(out2.contains("data:image/png;base64,AAAA"), "out={out2}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
