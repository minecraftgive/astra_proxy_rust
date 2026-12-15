use super::*;
use crate::client::activity::ActivitySubview;
use crate::client::doctor::DoctorSubview;
use crate::client::navigation::{
    PaneFocus, ResponsiveLayout, ACTIVITY, DOCTOR, PROFILES, PROXIES, RULES, SETTINGS,
};
use crate::client::proxies::ProxiesSubview;
use crate::client::rules::RulesSubview;
use crate::client::undo::InverseRuntimeOp;
use crate::client::wizard::{WizardImportMethod, WizardStep};
use astra_ipc::management::v2::{
    ConfigRevisionInfo, DryRunOutcome, DualExitStatus, EffectKind, ExitEndpointInfo,
    HealthCheckItem, HealthReport, HealthSeverity, ImportPreview, InboundTakeover, PortConflict,
    ProfileInspection, Remedy,
};
use astra_model::runtime::{Command, Connection, Group, Member, Snapshot};
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;

fn press(ui: &mut Ui, code: KeyCode) -> Input {
    ui.key(event::KeyEvent::new(code, KeyModifiers::NONE))
}

fn ctrl(ui: &mut Ui, c: char) -> Input {
    ui.key(event::KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
}

fn shift(ui: &mut Ui, c: char) -> Input {
    ui.key(event::KeyEvent::new(KeyCode::Char(c), KeyModifiers::SHIFT))
}

fn draw_screen(ui: &Ui, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| ui.render(f)).unwrap();
    let buf = terminal.backend().buffer();
    (0..height)
        .map(|y| {
            let mut row = String::new();
            let mut x = 0u16;
            while x < width {
                let sym = buf[(x, y)].symbol();
                row.push_str(sym);
                let step = crate::kit::text::width(sym).max(1) as u16;
                x += step;
            }
            row
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn fixture_ui() -> Ui {
    let mut ui = Ui::new();
    ui.wizard.open = false;
    ui.rows.push(Row {
        instance: Instance {
            name: "hk-main".into(),
            config: "/profiles/hk-main.toml".into(),
        },
        pid: Some(7001),
        state: "Running".into(),
        uptime: 180,
        changed: false,
    });
    ui.rows.push(Row {
        instance: Instance {
            name: "work".into(),
            config: "/profiles/work.toml".into(),
        },
        pid: None,
        state: "Stopped".into(),
        uptime: 0,
        changed: false,
    });
    ui.active_profile = Some("hk-main".into());
    ui.accept_runtime(
        "hk-main".into(),
        Snapshot {
            pid: 7001,
            upload: 2048,
            download: 16384,
            active: 1,
            total: 12,
            connections: vec![Connection {
                id: 101,
                source: Some("127.0.0.1:52000".into()),
                process: None,
                host: "api.github.com".into(),
                port: 443,
                network: "Tcp".into(),
                inbound: "Mixed".into(),
                outbound: "HK-Edge".into(),
                upload: 2048,
                download: 16384,
                elapsed_ms: 42_000,
            }],
            groups: vec![Group {
                name: "PROXY".into(),
                mode: "select".into(),
                selected: Some("HK-Edge".into()),
                testing: false,
                members: vec![
                    Member {
                        name: "HK-Edge".into(),
                        delay_ms: Some(38),
                        alive: Some(true),
                    },
                    Member {
                        name: "SG-Backup".into(),
                        delay_ms: Some(95),
                        alive: Some(true),
                    },
                ],
            }],
            ..Default::default()
        },
    );
    ui.runtime.rates = [1024, 8192];
    ui
}

#[test]
fn responsive_dual_pane_breakpoints_and_active_borders() {
    let mut ui = fixture_ui();
    ui.navigate(PROXIES);

    // >= 110 cols: 34% / 66%, active Rounded + ●, inactive Plain + ○
    let wide = draw_screen(&ui, 120, 28);
    assert!(wide.contains("╭─ ● 策略组") || wide.contains("╭ ● 策略组"), "{wide}");
    assert!(wide.contains("┌ ○ PROXY"), "{wide}");
    let area = Rect::new(0, 0, 120, 28);
    let (left, right, layout) = crate::kit::layout::split_dual_pane(area, true);
    assert_eq!(
        layout,
        ResponsiveLayout::Wide {
            left_percent: 34,
            right_percent: 66
        }
    );
    assert_eq!(left.unwrap().width, 41); // 34% of 120 = 40.8 -> 41
    assert_eq!(right.unwrap().width, 79);

    // 85..=109 cols: 40% / 60%
    let mid_area = Rect::new(0, 0, 100, 26);
    let (mid_l, mid_r, mid_layout) = crate::kit::layout::split_dual_pane(mid_area, true);
    assert_eq!(
        mid_layout,
        ResponsiveLayout::Compact {
            left_percent: 40,
            right_percent: 60
        }
    );
    assert_eq!(mid_l.unwrap().width, 40);
    assert_eq!(mid_r.unwrap().width, 60);

    // < 85 cols: single-pane collapsed view + Tab/h/l flip
    let narrow_left = draw_screen(&ui, 76, 24);
    assert!(narrow_left.contains("策略组") && !narrow_left.contains("节点列表"), "{narrow_left}");
    press(&mut ui, KeyCode::Tab);
    assert_eq!(ui.client.pane_focus, PaneFocus::Right);
    let narrow_right = draw_screen(&ui, 76, 24);
    assert!(narrow_right.contains("节点列表"), "{narrow_right}");
    press(&mut ui, KeyCode::Char('h'));
    assert_eq!(ui.client.pane_focus, PaneFocus::Left);
    press(&mut ui, KeyCode::Char('l'));
    assert_eq!(ui.client.pane_focus, PaneFocus::Right);
}

#[test]
fn header_tabs_toasts_and_conflict_free_global_keybindings() {
    let mut ui = fixture_ui();
    let home = draw_screen(&ui, 130, 26);
    assert!(home.contains("Astra Client") && home.contains("● hk-main"), "{home}");
    for tab in ["1:概览", "2:节点", "3:活动", "4:规则", "5:诊断", "6:配置档", ",:设置", "?:帮助"] {
        assert!(home.contains(tab), "missing tab {tab} in:\n{home}");
    }

    // Space on Home NEVER triggers main connection Stop/Start (toggles inbound checkbox instead); `c` disconnects/connects.
    let space_out = press(&mut ui, KeyCode::Char(' '));
    assert!(
        !matches!(
            space_out,
            Input::Run(Action::Stop(_) | Action::Start(_) | Action::Connect { .. } | Action::Disconnect(_), _)
        ),
        "Space must not toggle main connection"
    );
    assert!(matches!(
        press(&mut ui, KeyCode::Char('c')),
        Input::Run(Action::Disconnect(name), _) if name == "hk-main"
    ));

    // Transient Undo [u] & Persistent Rollback [Ctrl-Z] toast rendering + keys
    ui.client.record_transient_undo(
        "已切换 PROXY -> HK-Edge",
        InverseRuntimeOp::Select {
            instance: "hk-main".into(),
            group: "PROXY".into(),
            previous_member: "SG-Backup".into(),
        },
    );
    let with_toast = draw_screen(&ui, 130, 26);
    assert!(with_toast.contains("[u] 撤销切换"), "{with_toast}");
    assert!(matches!(
        press(&mut ui, KeyCode::Char('u')),
        Input::Run(Action::Runtime { command: Command::Select { group, member }, .. }, _)
            if group == "PROXY" && member == "SG-Backup"
    ));

    ui.client.persistent_rollback.set_revisions(
        "hk-main".into(),
        vec![
            ConfigRevisionInfo {
                revision: 12,
                created_at_ms: 2000,
                summary: "current".into(),
                files: vec!["routing.toml".into()],
            },
            ConfigRevisionInfo {
                revision: 11,
                created_at_ms: 1000,
                summary: "previous".into(),
                files: vec!["routing.toml".into()],
            },
        ],
    );
    ui.client.set_persistent_rollback_toast("规则已保存并热重载");
    let rb_toast = draw_screen(&ui, 130, 26);
    assert!(rb_toast.contains("[Ctrl-Z] 回滚配置"), "{rb_toast}");
    assert!(matches!(
        ctrl(&mut ui, 'z'),
        Input::Run(Action::Rollback { name, revision: 11 }, _) if name == "hk-main"
    ));

    // `:` / `Ctrl-K` open Command Palette; `q` quits keeping service; `Q` triggers Shutdown.
    press(&mut ui, KeyCode::Char(':'));
    assert!(ui.palette.is_some());
    press(&mut ui, KeyCode::Esc);
    ctrl(&mut ui, 'k');
    assert!(ui.palette.is_some());
    press(&mut ui, KeyCode::Esc);
    assert!(matches!(press(&mut ui, KeyCode::Char('q')), Input::Quit));
    shift(&mut ui, 'Q');
    assert!(matches!(ui.prompt, Some(Prompt::Shutdown)));
    assert!(matches!(
        press(&mut ui, KeyCode::Char('y')),
        Input::Run(Action::Shutdown, _)
    ));
}

#[test]
fn first_run_onboarding_wizard_renders_three_steps() {
    let mut ui = Ui::new();
    ui.wizard.open_for(Some("default".into()));
    ui.wizard.method = WizardImportMethod::SubscriptionUrl;
    ui.wizard.source_input = "https://sub.example.com/clash.yaml".into();
    ui.wizard.preview = Some(ImportPreview {
        valid_count: 18,
        invalid_count: 1,
        regions: [("HK".into(), 10), ("SG".into(), 8)].into_iter().collect(),
        sample_tags: vec!["HK-Edge".into()],
        warnings: vec!["1 node skipped".into()],
    });
    let step1 = draw_screen(&ui, 120, 30);
    assert!(step1.contains("订阅") && step1.contains("18"), "{step1}");

    ui.wizard.step = WizardStep::InboundTakeover;
    let step2 = draw_screen(&ui, 120, 30);
    assert!(step2.contains("System Proxy") || step2.contains("系统代理"), "{step2}");

    ui.wizard.step = WizardStep::Complete;
    let step3 = draw_screen(&ui, 120, 30);
    assert!(step3.contains("default") && step3.contains("Enter"), "{step3}");
}

#[test]
fn home_proxies_activity_rules_doctor_profiles_settings_views_and_modals_render() {
    let mut ui = fixture_ui();

    // 1:概览 + DualExitProbe + inbound checkboxes + Mode
    ui.runtime.dual_exit = Some(DualExitStatus {
        instance: "hk-main".into(),
        probing: false,
        sampled_at_ms: 1000,
        direct: Some(ExitEndpointInfo {
            ip: Some("203.0.113.10".into()),
            country: Some("CN".into()),
            city: None,
            region: None,
            latency_ms: Some(15),
            error: None,
        }),
        proxy: Some(ExitEndpointInfo {
            ip: Some("198.51.100.88".into()),
            country: Some("HK".into()),
            city: None,
            region: None,
            latency_ms: Some(38),
            error: None,
        }),
        error: None,
    });
    let home = draw_screen(&ui, 130, 32);
    assert!(
        home.contains("198.51.100.88")
            && home.contains("203.0.113.10")
            && home.contains("Rule")
            && home.contains("TUN"),
        "{home}"
    );
    assert!(matches!(
        press(&mut ui, KeyCode::Char('p')),
        Input::Run(Action::DualExitProbe { .. }, _)
    ));
    assert!(matches!(
        press(&mut ui, KeyCode::Char('m')),
        Input::Run(Action::Runtime { command: Command::SetMode(astra_model::runtime::Mode::Global), .. }, _)
    ));

    // 2:节点 (`w` NodeSelect/Sources + QUIC hop-1 note + [E] ChainEditor modal)
    ui.navigate(PROXIES);
    let proxies = draw_screen(&ui, 130, 32);
    assert!(proxies.contains("QUIC") && proxies.contains("链式"), "{proxies}");
    press(&mut ui, KeyCode::Char('w'));
    assert_eq!(ui.proxies.subview, ProxiesSubview::Sources);
    press(&mut ui, KeyCode::Char('w'));
    assert_eq!(ui.proxies.subview, ProxiesSubview::NodeSelect);
    shift(&mut ui, 'E');
    let chain_modal = draw_screen(&ui, 130, 32);
    assert!(ui.proxies.chain_editor.open && chain_modal.contains("QUIC"), "{chain_modal}");
    press(&mut ui, KeyCode::Esc);

    // 3:活动 (`[`/`]`/`w` + `m`/`p`/`o`/`b` quick rule + `x` disconnect)
    ui.navigate(ACTIVITY);
    let act = draw_screen(&ui, 130, 32);
    assert!(act.contains("api.github.com") && act.contains("Fake-IP") || act.contains("快捷创建路由规则"), "{act}");
    assert!(matches!(
        press(&mut ui, KeyCode::Char('o')),
        Input::Run(Action::AddRule { .. }, _)
    ));
    press(&mut ui, KeyCode::Char('w'));
    assert_eq!(ui.activity.subview, ActivitySubview::Dns);
    press(&mut ui, KeyCode::Char(']'));
    assert_eq!(ui.activity.subview, ActivitySubview::Logs);
    press(&mut ui, KeyCode::Char('['));
    assert_eq!(ui.activity.subview, ActivitySubview::Dns);
    press(&mut ui, KeyCode::Char('['));
    assert_eq!(ui.activity.subview, ActivitySubview::Connections);

    // 4:规则 (`e` subviews + DryRunSave bottom bar + ExplainRoute 198.18.0.0/15 Fake-IP warning + H ConfigHistory)
    ui.navigate(RULES);
    ui.rules.dry_run.outcome = Some(DryRunOutcome {
        valid: true,
        effect: EffectKind::Applied,
        total_bytes: 512,
        message: "热重载 3 条规则".into(),
        errors: Vec::new(),
        diffs: Vec::new(),
    });
    ui.rules.simulator.input = "198.18.0.42:443".into();
    let rules_screen = draw_screen(&ui, 130, 32);
    assert!(rules_screen.contains("198.18.0.0/15") && rules_screen.contains("Fake-IP"), "{rules_screen}");
    assert!(rules_screen.contains("保存后立即热重载"), "{rules_screen}");
    press(&mut ui, KeyCode::Char('e'));
    assert_eq!(ui.rules.subview, RulesSubview::Toml);
    press(&mut ui, KeyCode::Char('e'));
    assert_eq!(ui.rules.subview, RulesSubview::Diff);
    press(&mut ui, KeyCode::Char('e'));
    assert_eq!(ui.rules.subview, RulesSubview::Structured);
    shift(&mut ui, 'H');
    assert!(ui.persistent_rollback.picker_open);
    ui.client.persistent_rollback.set_revisions(
        "hk-main".into(),
        vec![ConfigRevisionInfo {
            revision: 11,
            created_at_ms: 1000,
            summary: "previous".into(),
            files: vec!["routing.toml".into()],
        }],
    );
    let history = draw_screen(&ui, 130, 32);
    assert!(history.contains("routing.toml") && history.contains("11"), "{history}");
    press(&mut ui, KeyCode::Esc);

    // 5:诊断 (`incomplete=true` banner + `ApplyFix` diff preview + `x` ignore + `a` ABComparison)
    ui.navigate(DOCTOR);
    ui.doctor.set_report(HealthReport {
        instance: "hk-main".into(),
        sampled_at_ms: 1000,
        incomplete: true,
        items: vec![HealthCheckItem {
            id: "dns-leak".into(),
            title: "DNS 泄漏风险".into(),
            severity: HealthSeverity::Warn,
            summary: "Fake-IP 未接管".into(),
            explanation: Some("建议开启 Fake-IP".into()),
            category: Some("dns".into()),
            confidence: Some("high".into()),
            fix_id: Some("enable-fake-ip".into()),
            fix_summary: Some("启用 Fake-IP".into()),
            fix_diff: Some("+ dns_mode = \"fake-ip\"".into()),
        }],
    });
    let doc = draw_screen(&ui, 130, 32);
    assert!(doc.contains("DNS 泄漏风险") && doc.contains("fake-ip"), "{doc}");
    assert!(matches!(
        press(&mut ui, KeyCode::Enter),
        Input::Run(Action::ApplyFix { fix_id, .. }, _) if fix_id == "enable-fake-ip"
    ));
    press(&mut ui, KeyCode::Char('x'));
    assert!(ui.doctor.ignored_ids.contains("dns-leak"));
    press(&mut ui, KeyCode::Char('a'));
    assert_eq!(ui.doctor.subview, DoctorSubview::ABComparison);

    // 6:配置档 (`InspectProfile` right pane + `ActivateProfile` + `F` ForceTakeover)
    ui.navigate(PROFILES);
    ui.profiles.set_inspection(ProfileInspection {
        instance: "hk-main".into(),
        config_path: "/profiles/hk-main.toml".into(),
        valid: true,
        validation_error: None,
        config_bytes: 1024,
        limit_bytes: 65536,
        listeners: vec!["Mixed :7890".into()],
        ports: vec![7890],
        handoff_ports: vec![7890],
        port_conflicts: vec![PortConflict {
            listener: "mixed".into(),
            port: 7890,
            occupant_name: Some("clash".into()),
            occupant_pid: Some(999),
            suggested_port: Some(17890),
        }],
        requires_elevation: false,
        inbound_takeover: InboundTakeover {
            system_proxy: true,
            tun: false,
            allow_lan: false,
        },
        group_count: 2,
        node_count: 10,
        rule_count: 5,
        auto_start: true,
    });
    let prof = draw_screen(&ui, 130, 32);
    assert!(prof.contains("hk-main") && prof.contains("7890"), "{prof}");
    assert!(matches!(
        press(&mut ui, KeyCode::Enter),
        Input::Run(Action::ActivateProfile { name, force: false }, _) if name == "hk-main"
    ));
    assert!(matches!(
        shift(&mut ui, 'F'),
        Input::Run(Action::ActivateProfile { name, force: true }, _) if name == "hk-main"
    ));

    // ,:设置 (5 categories + `K` ClearLatch + `/ 104` + audit_trail in category 5)
    ui.navigate(SETTINGS);
    ui.record_audit("op-999", "ApplyFix", "OK", true);
    press(&mut ui, KeyCode::Tab);
    press(&mut ui, KeyCode::End);
    press(&mut ui, KeyCode::PageDown);
    let set = draw_screen(&ui, 130, 56);
    assert!(set.contains("/ 104") && set.contains("op-999"), "{set}");
    assert!(matches!(
        shift(&mut ui, 'K'),
        Input::Run(Action::ClearLatch, _)
    ));

    // Unified modals: ReallocatePort & ForceTakeover & ConfirmDelete
    ui.prompt(Prompt::Remedy(Remedy::ReallocatePort {
        instance: "hk-main".into(),
        listener: "mixed".into(),
        occupied_port: 7890,
        suggested_port: 17890,
        occupant_name: Some("clash".into()),
        occupant_pid: Some(999),
    }));
    let modal1 = draw_screen(&ui, 120, 30);
    assert!(modal1.contains("7890") && modal1.contains("17890"), "{modal1}");
    press(&mut ui, KeyCode::Esc);

    ui.prompt(Prompt::ForceTakeover {
        instance: "hk-main".into(),
        stale_pid: Some(999),
    });
    let modal2 = draw_screen(&ui, 120, 30);
    assert!(modal2.contains("999"), "{modal2}");
}

#[test]
fn home_renders_top_hosts_module_hides_when_disabled_and_shows_empty_state() {
    use crate::client::layout::{ModuleId, PageId};
    use astra_model::runtime::RuntimeTelemetry;

    let mut ui = fixture_ui();
    ui.runtime.telemetry = Some(RuntimeTelemetry {
        top_hosts: vec![
            ("api.github.com".into(), 12, 4096, 65536),
            ("cdn.example.net".into(), 5, 1024, 16384),
        ],
        ..Default::default()
    });

    // Default layout has ModuleId::TopHosts visible -> renders host, flow count, and up/down bytes.
    let screen_with_hosts = draw_screen(&ui, 130, 34);
    assert!(
        screen_with_hosts.contains("Top Hosts")
            && screen_with_hosts.contains("api.github.com")
            && screen_with_hosts.contains("12 flows")
            && screen_with_hosts.contains("cdn.example.net"),
        "{screen_with_hosts}"
    );

    // Toggle TopHosts off -> card disappears.
    ui.preferences
        .layout
        .toggle_module_visible(PageId::Home, ModuleId::TopHosts);
    let screen_without_hosts = draw_screen(&ui, 130, 34);
    assert!(
        !screen_without_hosts.contains("Top Hosts")
            && !screen_without_hosts.contains("api.github.com"),
        "{screen_without_hosts}"
    );

    // Hide all remaining Home modules -> shows clean empty state mentioning Settings -> 界面布局.
    for mid in [
        ModuleId::Status,
        ModuleId::Kpi,
        ModuleId::TrafficChart,
        ModuleId::Events,
        ModuleId::Monitor,
    ] {
        if ui.preferences.layout.is_module_visible(PageId::Home, mid) {
            ui.preferences.layout.toggle_module_visible(PageId::Home, mid);
        }
    }
    let empty_home = draw_screen(&ui, 130, 30);
    assert!(
        empty_home.contains("Settings -> 界面布局"),
        "expected empty state hint in:\n{empty_home}"
    );
}
