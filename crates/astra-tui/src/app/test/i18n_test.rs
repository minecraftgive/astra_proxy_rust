use super::*;
#[test]
fn regional_locales_and_fallback() {
    for locale in ["zh-Hant", "zh_TW.UTF-8", "zh-HK", "zh-MO"] {
        assert_eq!(Language::resolve(locale), Language::Traditional);
    }
    for locale in ["zh-CN", "zh_Hans", "zh"] {
        assert_eq!(Language::resolve(locale), Language::Simplified);
    }
    for locale in ["en-US", "C", "de_DE.UTF-8"] {
        assert_eq!(Language::resolve(locale), Language::English);
    }
}
#[test]
fn indexed_translations_match_every_catalog_entry_and_preserve_unknown_text() {
    for &(source, english, simplified, traditional) in CATALOG {
        assert_eq!(translate(source, Language::English), english);
        assert_eq!(translate(source, Language::Simplified), simplified);
        assert_eq!(translate(source, Language::Traditional), traditional);
    }
    assert_eq!(
        translate("unknown translation key", Language::Simplified),
        "unknown translation key"
    );
}
#[test]
fn translations_keep_all_placeholders() {
    let mut keys = std::collections::HashSet::new();
    for (source, english, simplified, traditional) in CATALOG {
        assert!(keys.insert(source), "Duplicate translation: {source}");
        let count = source.matches("{}").count();
        for translation in [english, simplified, traditional] {
            assert_eq!(translation.matches("{}").count(), count, "{source}");
        }
    }
}

#[test]
fn ux_polish_manifest_keys_are_translated_in_all_languages() {
    let manifest_keys = [
        "F2 / Ctrl-K commands · F1 help",
        "F1 more",
        "Tab focus",
        "Content",
        "Details / members",
        "Controls",
        "Save draft",
        "Import",
        "Rule mode",
        "Global mode",
        "Direct mode",
        "Conns",
        "DNS",
        "↑↓ select · Enter run · Tab list · Esc close",
        "Scope",
        "Command",
        "Key",
        "Ctrl-U clear",
        "Page and profile actions · F2 / Ctrl-K opens these commands",
        "Unsaved changes",
        "File changed on disk",
        "y confirm · n / Esc cancel",
        "o overwrite · l reload · n / Esc cancel",
        "y save & quit · d / n discard & quit · Esc cancel",
        "The configuration changed on disk since this draft was opened.\no overwrite disk with draft · l reload from disk · n / Esc cancel",
        "You have unsaved configuration drafts.\ny save and quit · d / n discard and quit · Esc cancel",
        "File changed on disk. o overwrite with draft · l reload from disk · n/Esc cancel",
        "Changed on disk but not applied · r reload",
        "Loading routing rules…",
        "No profile yet.",
        "n new profile · : all commands",
        "Task details",
        "F6 / Esc back · ↑↓ scroll",
        "Live connections",
        "Snapshot",
        "Proxy groups · {}",
        "Proxy traffic",
        "z collapse",
        "z chart",
        "Tab groups · 7 profiles",
        "b period",
        "partial sample",
        "Elapsed",
        "Worker generation",
        "Connection details",
        "↑↓ scroll · Esc back",
        "Selected connection is not present in this sample",
        "Selection not in sample · ↑↓ choose another",
        "No matches in the loaded sample",
        "x close · 5 then t explains a route",
        "Core stopped unexpectedly ({}) · 6 logs · e edit · c retry",
        "Proxy (short)",
        "Direct (short)",
        "Monitor",
        "Sampled at",
        "Now",
        "Starting",
        "Error",
    ];
    for key in manifest_keys {
        assert!(
            CATALOG.iter().any(|&(source, _, _, _)| source == key),
            "Missing §7 manifest key in CATALOG: {key}"
        );
        for lang in [
            Language::English,
            Language::Simplified,
            Language::Traditional,
        ] {
            assert!(!translate(key, lang).is_empty(), "{key} empty for {lang:?}");
        }
    }
    assert_eq!(translate("Proxy (short)", Language::English), "P");
    assert_eq!(translate("Proxy (short)", Language::Simplified), "代");
    assert_eq!(translate("Direct (short)", Language::English), "D");
    assert_eq!(translate("Direct (short)", Language::Simplified), "直");
}
