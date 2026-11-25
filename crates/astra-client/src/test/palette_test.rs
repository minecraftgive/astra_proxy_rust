use super::*;
use crate::protocol::{Instance, Row};
// Frontends own query/cursor state; the shared model receives only query and mode.
#[derive(Default)]
struct Palette {
    query: String,
    profiles: bool,
}
struct Ui {
    client: Client,
    palette: Option<Palette>,
}
impl std::ops::Deref for Ui {
    type Target = Client;
    fn deref(&self) -> &Client {
        &self.client
    }
}
impl std::ops::DerefMut for Ui {
    fn deref_mut(&mut self) -> &mut Client {
        &mut self.client
    }
}
impl Ui {
    fn new(session: Session) -> Self {
        Self {
            client: Client::from_session(session),
            palette: None,
        }
    }
    fn mode(&self) -> PaletteMode {
        if self.palette.as_ref().is_some_and(|p| p.profiles) {
            PaletteMode::Profiles(Kind::Core)
        } else {
            PaletteMode::Commands
        }
    }
    fn palette_entries(&self) -> Vec<Entry> {
        self.client.palette_entries_in(language(), self.mode())
    }
    fn palette_matches(&self) -> Vec<Entry> {
        self.client.palette_matches(
            self.mode(),
            self.palette.as_ref().map_or("", |p| p.query.as_str()),
        )
    }
    fn palette_run(&mut self, index: usize) -> Input {
        let entry = self.palette_matches().remove(index);
        self.client.run_palette_entry(entry)
    }
}
fn profile_ui() -> Ui {
    let mut ui = Ui::new(Session::default());
    for (name, kind) in [
        ("proxy-a", Kind::Core),
        ("proxy-b", Kind::Core),
        ("server-a", Kind::Server),
        ("server-b", Kind::Server),
    ] {
        ui.rows.push(Row {
            instance: Instance {
                name: name.into(),
                kind,
                config: format!("{name}.toml").into(),
            },
            pid: None,
            state: "Stopped".into(),
            uptime: 0,
            changed: false,
        });
    }
    ui.active_profile = Some("proxy-b".into());
    ui
}
#[test]
fn palette_searches_current_language_and_english() {
    for language in [
        Language::English,
        Language::Simplified,
        Language::Traditional,
    ] {
        crate::i18n::with_language(language, || {
            let mut ui = Ui::new(Session::default());
            ui.palette = Some(Palette::default());
            assert_eq!(ui.palette_matches().len(), ui.palette_entries().len());
            for source in [
                "Overview",
                "Full restart",
                "Command palette",
                "Import local update package",
            ] {
                for query in [t(source).to_owned(), source.to_uppercase()] {
                    ui.palette.as_mut().unwrap().query = query;
                    let entries = ui.palette_matches();
                    assert_eq!(entries.len(), 1, "{language:?}: {source}");
                    assert_eq!(entries[0].label, t(source));
                }
            }
            for query in [t("General"), "GENERAL"] {
                ui.palette.as_mut().unwrap().query = query.into();
                let entries = ui.palette_matches();
                assert!(!entries.is_empty());
                assert!(entries.iter().all(|entry| entry.scope == "General"));
            }
            for query in [
                format!("{} {}", t("Go to"), t("Overview")),
                "GO TO OVERVIEW".into(),
            ] {
                ui.palette.as_mut().unwrap().query = query;
                let entries = ui.palette_matches();
                assert_eq!(entries.len(), 1);
                assert!(matches!(entries[0].run, Intent::Page(OVERVIEW)));
            }
            ui.palette.as_mut().unwrap().query = "ctrl-k".into();
            assert_eq!(ui.palette_matches().len(), 1);
            ui.palette.as_mut().unwrap().query = "no matching command".into();
            assert!(ui.palette_matches().is_empty());
        });
    }
}
#[test]
fn palette_searches_dynamic_labels_in_both_languages() {
    for language in [
        Language::English,
        Language::Simplified,
        Language::Traditional,
    ] {
        crate::i18n::with_language(language, || {
            let mut ui = profile_ui();
            ui.rows[0].pid = Some(42);
            for profiles in [false, true] {
                ui.palette = Some(Palette {
                    profiles,
                    ..Default::default()
                });
                for (name, status) in [("proxy-a", "Running"), ("proxy-b", "Stopped")] {
                    for query in [
                        format!("{} {name} · {}", t("Profile"), t(status)),
                        format!("PROFILE {name} · {}", status.to_uppercase()),
                    ] {
                        ui.palette.as_mut().unwrap().query = query;
                        let entries = ui.palette_matches();
                        assert_eq!(entries.len(), 1);
                        assert_eq!(entries[0].label, format!("{name} · {}", t(status)));
                        assert!(
                            matches!(&entries[0].run, Intent::Activate { name: target, .. } if target == name)
                        );
                    }
                }
            }
            ui.palette = Some(Palette::default());
            for query in [
                format!("{} · proxy-b", t("Force start")),
                "FORCE START · proxy-b".into(),
            ] {
                ui.palette.as_mut().unwrap().query = query;
                let entries = ui.palette_matches();
                assert_eq!(entries.len(), 1);
                assert!(matches!(entries[0].run, Intent::ForceStart));
                assert_eq!(entries[0].label, format!("{} · proxy-b", t("Force start")));
            }
            ui.palette_run(0);
            assert!(matches!(&ui.prompt, Some(Prompt::ForceStart(name)) if name == "proxy-b"));
        });
    }
}
#[test]
fn force_start_palette_targets_the_selected_core_or_active_profile() {
    let mut ui = profile_ui();
    for (page, kind, expected) in [
        (PROFILES, Kind::Core, "proxy-a"),
        (OVERVIEW, Kind::Core, "proxy-b"),
    ] {
        ui.page = page;
        ui.kind = kind;
        ui.palette = Some(Palette::default());
        let entries = ui.palette_matches();
        let index = entries
            .iter()
            .position(|entry| matches!(entry.run, Intent::ForceStart))
            .unwrap();
        assert!(entries[index].label.ends_with(expected));
        assert!(matches!(ui.palette_run(index), Input::Idle));
        assert!(matches!(&ui.prompt, Some(Prompt::ForceStart(name)) if name == expected));
        assert!(!ui.overlays.confirmation_accept);
        ui.cancel_prompt();
    }
    ui.page = PROFILES;
    ui.kind = Kind::Server;
    assert!(!ui
        .palette_entries()
        .iter()
        .any(|entry| matches!(entry.run, Intent::ForceStart)));
    ui.kind = Kind::Core;
    ui.rows.iter_mut().for_each(|row| row.pid = Some(42));
    assert!(!ui
        .palette_entries()
        .iter()
        .any(|entry| matches!(entry.run, Intent::ForceStart)));
}
#[test]
fn palette_opens_package_installation_in_both_languages() {
    for language in [Language::English, Language::Simplified] {
        crate::i18n::with_language(language, || {
            for query in [t("Install current package").to_owned(), "install".into()] {
                let mut ui = Ui::new(Session::default());
                ui.palette = Some(Palette {
                    query,
                    profiles: false,
                });
                let index = ui
                    .palette_matches()
                    .iter()
                    .position(|entry| matches!(entry.run, Intent::Installation))
                    .expect("installation entry");
                assert!(!ui.installation.visible());
                assert!(matches!(ui.palette_run(index), Input::Idle));
                assert!(ui.installation.visible(), "{language:?}");
            }
        });
    }
}

#[test]
fn palette_supports_multi_token_bilingual_queries_and_ranks_available_first() {
    crate::i18n::with_language(Language::Simplified, || {
        let mut ui = profile_ui();
        ui.palette = Some(Palette::default());

        ui.palette.as_mut().unwrap().query = "update sub".into();
        let entries = ui.palette_matches();
        assert!(entries
            .iter()
            .any(|entry| matches!(entry.run, Intent::Op(Operation::UpdateSubscriptions))));

        ui.palette.as_mut().unwrap().query = "mode global".into();
        let mode_entries = ui.palette_matches();
        assert!(mode_entries
            .iter()
            .any(|entry| matches!(entry.run, Intent::Runtime(Command::SetMode(Mode::Global)))));
        assert_eq!(mode_entries[0].label, t("Mode: global"));

        ui.palette.as_mut().unwrap().query = "模式 global".into();
        let bilingual_entries = ui.palette_matches();
        assert!(bilingual_entries
            .iter()
            .any(|entry| matches!(entry.run, Intent::Runtime(Command::SetMode(Mode::Global)))));

        ui.palette.as_mut().unwrap().query = "全局".into();
        let availability_entries = ui.palette_matches();
        let first_unavailable = availability_entries
            .iter()
            .position(|entry| entry.unavailable.is_some());
        if let Some(first_unavailable) = first_unavailable {
            assert!(availability_entries[first_unavailable..]
                .iter()
                .all(|entry| entry.unavailable.is_some()));
        }

        ui.palette.as_mut().unwrap().query = "设置".into();
        let settings_entries = ui.palette_matches();
        assert!(settings_entries
            .iter()
            .any(|entry| matches!(entry.run, Intent::Page(SETTINGS))));
    });
}
