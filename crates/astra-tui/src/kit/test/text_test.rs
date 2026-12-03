use super::*;

#[test]
fn unicode_columns_fit_without_splitting_clusters() {
    for text in ["中文节点", "e\u{301}cole", "👩‍💻abc", "🇭🇰 香港", "plain"] {
        for columns in 0..15 {
            assert!(width(&truncate_cells(text, columns, "…")) <= columns);
            assert_eq!(width(&fit_column(text, columns)), columns);
        }
    }
    assert_eq!(truncate_cells("e\u{301}abcdef", 2, "…"), "e\u{301}…");
    assert_eq!(truncate_cells("中文", 1, "…"), "…");
    assert_eq!(truncate_cells("abc", 0, "…"), "");
}

#[test]
fn truncate_middle_preserves_both_ends_and_grapheme_clusters() {
    let host = "a-very-long-host.example.com";
    let truncated = truncate_middle(host, 12);
    assert!(width(&truncated) <= 12);
    assert!(truncated.contains('…'));
    assert!(truncated.starts_with("a-"));
    assert!(truncated.ends_with(".com"));
    assert_eq!(truncate_middle(host, 40), host);
    assert_eq!(truncate_middle(host, 0), "");
    assert_eq!(truncate_middle(host, 1), "…");

    for text in [
        "中文节点名称测试示例",
        "e\u{301}cole-very-long.example.com",
        "👩‍💻🇯🇵alpha-beta-gamma🇭🇰",
        "🇭🇰 香港节点-01.example.org:443",
        "plain",
    ] {
        for columns in 0..20 {
            let out = truncate_middle(text, columns);
            assert!(
                width(&out) <= columns,
                "width({}) = {} > {columns} for {text}",
                out,
                width(&out)
            );
            // Every non-ellipsis grapheme in output must come intact from the original clusters.
            let orig: Vec<&str> = text.graphemes(true).collect();
            for g in out.graphemes(true) {
                if g != "…" {
                    assert!(orig.contains(&g), "split grapheme {g:?} in {out:?}");
                }
            }
        }
    }

    let cjk = truncate_middle("中文节点名称测试", 7);
    assert_eq!(cjk, "中…测试");
    assert_eq!(width(&cjk), 7);
}
