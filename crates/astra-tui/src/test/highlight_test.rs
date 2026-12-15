use super::*;
use crate::kit::tokens::{self, Role};
use ratatui::style::Color;

fn colored(spans: &[Span]) -> Vec<(String, Option<Color>)> {
    spans
        .iter()
        .map(|s| (s.content.to_string(), s.style.fg))
        .collect()
}
fn text(spans: &[Span]) -> String {
    spans.iter().map(|s| s.content.as_ref()).collect()
}

#[test]
fn lists_keep_their_text_and_color_each_item() {
    let address = tokens::color(Role::Info);
    let number = tokens::color(Role::Warning);
    let mark = tokens::color(Role::Upload);
    let punct = tokens::color(Role::TextMuted);
    let comment = tokens::color(Role::TextFaint);

    let source = r#"["10.0.0.0/8", "+.example.com", "fc00::/7"]"#;
    let list = spans(source, Flavor::Auto);
    assert_eq!(text(&list), source);
    let colors = colored(&list);
    assert!(colors.contains(&("10.0.0.0".into(), Some(address))));
    assert!(colors.contains(&("8".into(), Some(number))));
    assert!(colors.contains(&("+.".into(), Some(mark))));
    assert!(colors.contains(&("fc00::".into(), Some(address))));
    assert!(colors.contains(&("[".into(), Some(punct))));
    // Unfinished input while typing still renders every character.
    let partial = r#"["a.example", "b.exa"#;
    assert_eq!(text(&spans(partial, Flavor::Auto)), partial);
    // Trailing TOML comments are dimmed and never parsed as data.
    let commented = r#"[]    # e.g. ["127.0.0.0/8"]"#;
    let colors = colored(&spans(commented, Flavor::Auto));
    assert_eq!(colors.last().unwrap().1, Some(comment));
    assert!(!colors.iter().any(|(_, c)| *c == Some(address)));
    let num = colored(&spans("8      # 1..128", Flavor::Number));
    assert_eq!(num[0].1, Some(number));
    assert_eq!(num[1], ("# 1..128".into(), Some(comment)));
    // A # inside plain strings (URLs, regex) stays part of the value.
    assert_eq!(
        colored(&spans("https://a.example/#x", Flavor::Auto))[0].1,
        Some(mark)
    );
    assert!(!colored(&spans("a #b", Flavor::Regex))
        .iter()
        .any(|(_, c)| *c == Some(comment)));
}

#[test]
fn addresses_urls_actions_and_matchers() {
    let address = tokens::color(Role::Info);
    let number = tokens::color(Role::Warning);
    let mark = tokens::color(Role::Upload);
    let punct = tokens::color(Role::TextMuted);
    let ok = tokens::color(Role::Success);
    let danger = tokens::color(Role::Danger);

    assert_eq!(
        colored(&item("127.0.0.1:7890", Flavor::Auto)),
        [
            ("127.0.0.1".into(), Some(address)),
            (":".into(), Some(punct)),
            ("7890".into(), Some(number))
        ]
    );
    assert_eq!(text(&spans("[::1]:443", Flavor::Auto)), "[::1]:443");
    assert_eq!(
        colored(&spans("[::1]:443", Flavor::Auto))[0].1,
        Some(address)
    );
    let url = item(
        "https://user@sub.example.net:8443/api?token=1",
        Flavor::Auto,
    );
    assert_eq!(text(&url), "https://user@sub.example.net:8443/api?token=1");
    assert_eq!(colored(&url)[0], ("https://".into(), Some(mark)));
    assert!(colored(&url).contains(&("8443".into(), Some(number))));
    assert_eq!(colored(&action("direct"))[0].1, Some(ok));
    assert_eq!(colored(&action("block"))[0].1, Some(danger));
    assert_eq!(text(&action("proxy:PROXY")), "proxy:PROXY");
    assert_eq!(colored(&geosite("cn@!ads"))[1], ("@!ads".into(), Some(mark)));
    assert_eq!(
        colored(&regex(r"^ad\.example$"))
            .iter()
            .filter(|(_, color)| *color == Some(mark))
            .count(),
        3
    );
    assert_eq!(text(&marks("*.cdn.*", &['*'], mark)), "*.cdn.*");
    let path = item(r"C:\Program Files\Browser\browser.exe", Flavor::Auto);
    assert_eq!(text(&path), r"C:\Program Files\Browser\browser.exe");
    assert_eq!(flavor("value", false, Some("domain_regex")), Flavor::Regex);
    assert_eq!(flavor("default_action", false, None), Flavor::Action);
    assert_eq!(flavor("port", true, None), Flavor::Number);
}

#[test]
fn cursor_lands_between_characters_of_any_span() {
    let spans = item("127.0.0.1:80", Flavor::Auto);
    for cursor in 0..=12 {
        let with = with_cursor(spans.clone(), cursor);
        let text = text(&with);
        assert_eq!(text.chars().position(|c| c == '▏'), Some(cursor));
        assert_eq!(text.replace('▏', ""), "127.0.0.1:80");
    }
    assert_eq!(text(&with_cursor(vec![], 0)), "▏");
}
