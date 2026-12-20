//! Parity tests ported from upstream `test/utils/*` Catch2 suites.

use waybar::util::css_class::is_bar_state_class;
use waybar::util::fit_label::fit_scale;
use waybar::util::json::JsonParser;
use waybar::util::rewrite_string::rewrite_string;
use waybar::util::string::{rfind_outside_parens, to_single_line};
use waybar::util::tooltip::{limit_tooltip_markup, limit_tooltip_text};
use waybar::util::utf8_string::{utf8_truncate, utf8_width};

fn repeat(s: &str, n: usize) -> String {
    s.repeat(n)
}

#[test]
fn string_rfind_outside_parens() {
    assert_eq!(rfind_outside_parens("abc", ','), None);
    assert_eq!(rfind_outside_parens("", ','), None);
    assert_eq!(rfind_outside_parens("a,b,c", ','), Some(3));
    assert_eq!(rfind_outside_parens("a,b(c,d)", ','), Some(1));
    assert_eq!(rfind_outside_parens("a(b,c)d(e,f)", ','), None);
    assert_eq!(rfind_outside_parens("a,b(c(d,e),f)", ','), Some(1));
    assert_eq!(rfind_outside_parens("a(b,c", ','), Some(3));
    assert_eq!(rfind_outside_parens("a)b,c", ','), Some(3));
}

#[test]
fn string_to_single_line() {
    assert_eq!(to_single_line(""), "");
    assert_eq!(to_single_line("a b\tc é·ؚ"), "a b\tc é·ؚ");
    assert_eq!(to_single_line("a\nb\rc\u{2028}d\u{2029}e"), "a b c d e");
    assert_eq!(to_single_line("\n\r\n\u{2028}\u{2028}"), "     ");
}

#[test]
fn utf8_width_parity() {
    assert_eq!(utf8_width(""), 0);
    assert_eq!(utf8_width("Kopfhörer"), 9);
    assert_eq!(utf8_width("音楽"), 4);
    assert_eq!(utf8_width("e\u{301}"), 1);
    assert_eq!(utf8_width("soft\u{ad}hyphen"), 10);
    assert_eq!(utf8_width("\u{200e}abc"), 3);
    assert_eq!(utf8_width("\u{1100}\u{1161}\u{11a8}"), 2);
    assert_eq!(utf8_width("\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}"), 6);
    let england = "\u{1f3f4}\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}";
    assert_eq!(utf8_width(england), 6);
    assert_eq!(utf8_width(&format!("{england} England")), 10);
    assert_eq!(utf8_width(&repeat("W\u{489}", 400)), 400);
    assert_eq!(utf8_width(&repeat("\u{200b}", 400)), 400);
}

fn truncate(s: &str, max: usize) -> String {
    let mut value = s.to_string();
    utf8_truncate(&mut value, ".", max);
    value
}

#[test]
fn utf8_truncate_parity() {
    assert_eq!(truncate("short", 20), "short");
    assert_eq!(truncate(&repeat("W", 20), 20), repeat("W", 20));
    assert_eq!(
        truncate(&repeat("W", 401), 20),
        format!("{}.", repeat("W", 19))
    );
    assert_eq!(
        truncate(&repeat("音", 401), 20),
        format!("{}.", repeat("音", 9))
    );
    assert_eq!(
        truncate(&repeat("e\u{301}", 20), 20),
        repeat("e\u{301}", 20)
    );
    assert_eq!(
        truncate(&repeat("e\u{301}", 401), 20),
        format!("{}.", repeat("e\u{301}", 19))
    );
    assert_eq!(truncate("ab cdef", 4), "ab.");
    assert_eq!(truncate("    abcdef", 4), ".");
}

#[test]
fn tooltip_text_limits() {
    let mut text = repeat("W", 128);
    assert!(!limit_tooltip_text(&mut text));
    assert_eq!(text, repeat("W", 128));

    let mut text = repeat("W", 129);
    assert!(limit_tooltip_text(&mut text));
    assert_eq!(text, format!("{}...", repeat("W", 128)));

    let mut text = repeat(" ", 3000);
    limit_tooltip_text(&mut text);
    assert_eq!(text.len(), 131);

    let mut text = repeat("\u{a0}", 3000);
    limit_tooltip_text(&mut text);
    assert_eq!(text, format!("{}...", repeat("\u{a0}", 128)));

    let mut text = repeat("\n", 3000);
    limit_tooltip_text(&mut text);
    assert_eq!(text, format!("{}...", repeat("\n", 128)));
}

#[test]
fn tooltip_markup_limits() {
    let mut markup = "<b>ok</b>".to_string();
    limit_tooltip_markup(&mut markup);
    assert_eq!(markup, "<b>ok</b>");

    let mut markup = "<i>a</i>\n".to_string().repeat(3000);
    limit_tooltip_markup(&mut markup);
    assert_eq!(markup, format!("{}...", "a\n".repeat(128)));

    let mut markup = format!("<a href=\"\">{}</a>", repeat("W", 3000));
    limit_tooltip_markup(&mut markup);
    assert_eq!(markup, format!("{}...", repeat("W", 128)));
}

#[test]
fn css_state_classes() {
    for name in [
        "hidden",
        "top",
        "bottom",
        "left",
        "right",
        "empty",
        "solo",
        "tabbed",
        "stacked",
        "tiled",
        "floating",
        "swallowing",
    ] {
        assert!(is_bar_state_class(name), "{name}");
    }
    assert!(!is_bar_state_class("module"));
    assert!(!is_bar_state_class("battery"));
}

#[test]
fn json_parser_parity() {
    let parser = JsonParser;
    let value = parser
        .parse(r#"{"number": 5, "string": "test"}"#)
        .expect("simple json");
    assert_eq!(value["number"].as_i64(), Some(5));
    assert_eq!(value["string"].as_str(), Some("test"));

    let value = parser.parse(r#"{"test": "\xab"}"#).expect("unicode json");
    assert_eq!(value["test"].as_str(), Some("\u{ab}"));

    let value = parser.parse(r#"{"test": "😊"}"#).expect("emoji json");
    assert_eq!(value["test"].as_str(), Some("😊"));

    let value = parser.parse(r#"{"test": "你好"}"#).expect("chinese json");
    assert_eq!(value["test"].as_str(), Some("你好"));
}

fn rewrite_rules() -> serde_json::Value {
    serde_json::json!({
        "(.*) - Mozilla Firefox": "F $1",
        "(.*) - (.*) - (.*) - Visual Studio Code": "$2 ($3): $1",
    })
}

#[test]
fn rewrite_string_parity() {
    let rules = rewrite_rules();
    assert_eq!(
        rewrite_string("Waybar - Mozilla Firefox", &rules),
        "F Waybar"
    );
    assert_eq!(
        rewrite_string("a.cpp - src - work - Visual Studio Code", &rules),
        "src (work): a.cpp"
    );
    assert_eq!(rewrite_string("foot", &rules), "foot");

    let long_title = "a_-_".repeat(1000);
    assert_eq!(
        rewrite_string(&format!("{long_title} - Mozilla Firefox"), &rules),
        format!("F {long_title}")
    );
}

#[test]
fn fit_scale_parity() {
    assert_eq!(fit_scale(1.0, 20, 32), 1.0);
    assert_eq!(fit_scale(1.0, 36, 27), 0.75);
    assert_eq!(fit_scale(0.5, 18, 27), 0.75);
    assert_eq!(fit_scale(0.5, 18, 100), 1.0);
    assert_eq!(fit_scale(0.5, 0, 27), 1.0);
    assert_eq!(fit_scale(0.5, 18, 0), 0.5);
}

#[test]
fn format_automatic_indexing_counts_named_args_in_call_order() {
    use waybar::util::format::{format, ArgStore};
    let mut args = ArgStore::new();
    args.add("submap", "resize");
    args.add("icon", "I");
    assert_eq!(format("{}", &args), "resize");
    assert_eq!(format("{0}-{1}", &args), "resize-I");
    assert_eq!(format("{icon}:{submap}", &args), "I:resize");

    // Named keys are indexed in insertion order, not alphabetically.
    let mut args = ArgStore::new();
    args.add("z", "first");
    args.add("a", "second");
    assert_eq!(format("{}|{}", &args), "first|second");

    // pushed positional args share the same sequence.
    let mut args = ArgStore::new();
    args.push(12i64);
    args.add("unit", "C");
    assert_eq!(format("{} {unit}", &args), "12 C");
}
