//! Modal overlays for Astra TUI v2: Help, Command Palette, Confirm, Input Prompt, Multiline Text Editor, and Unix Elevation.
use crate::kit::TextInput;
use crate::v2::{
    action::{DocKind, ElevationOffer, KeyOutcome, LoadedDoc, UiCommand, WorkspaceTab},
    i18n::{tr, Lang},
    state::AppState,
    theme::truncate_display,
};
use astra_model::{runtime::Mode, CoreKind};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::Modifier,
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, List, ListItem, Paragraph, Wrap},
    Frame,
};
use std::{cell::Cell, net::IpAddr, path::PathBuf};
use unicode_width::UnicodeWidthChar;

#[derive(Clone, Debug)]
pub enum ConfirmAction {
    Command(UiCommand),
    CancelElevation { instance: String, ticket: String },
    CloseDirtyEditor,
}

#[derive(Clone, Debug)]
pub enum PromptTarget {
    CreateInstance {
        kind: CoreKind,
    },
    AddInstanceConfig {
        name: String,
        kind: CoreKind,
    },
    CloneConfig {
        instance: String,
    },
    SetConfigPath {
        instance: String,
    },
    ImportConfig {
        instance: String,
    },
    ImportNodes {
        instance: String,
        path: Option<PathBuf>,
        replace: bool,
    },
    FakeIpLookup {
        instance: String,
    },
    ExplainRouteHost {
        instance: String,
    },
    WorkspaceCustom {
        tab: WorkspaceTab,
        key: String,
    },
}

#[derive(Clone, Debug)]
pub struct TextEditorModal {
    pub instance: String,
    pub kind: DocKind,
    pub path: PathBuf,
    pub lines: Vec<String>,
    pub original: String,
    pub cursor_line: usize,
    pub cursor_col: usize,
    pub scroll_y: usize,
    pub scroll_x: usize,
    pub writable: bool,
    pub dirty: bool,
    pub saving: bool,
    pub validation_error: Option<String>,
    pub confirm_discard: bool,
    pub view_size: Cell<(usize, usize)>,
}

impl TextEditorModal {
    pub fn from_doc(doc: LoadedDoc) -> Self {
        let mut lines: Vec<String> = doc.text.lines().map(str::to_owned).collect();
        if doc.text.ends_with('\n') || lines.is_empty() {
            lines.push(String::new());
        }
        Self {
            instance: doc.instance,
            kind: doc.kind,
            path: doc.path,
            lines,
            original: doc.original,
            cursor_line: 0,
            cursor_col: 0,
            scroll_y: 0,
            scroll_x: 0,
            writable: doc.writable,
            dirty: false,
            saving: false,
            validation_error: None,
            confirm_discard: false,
            view_size: Cell::new((20, 64)),
        }
    }

    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    fn current_line_len(&self) -> usize {
        self.lines
            .get(self.cursor_line)
            .map_or(0, |l| l.chars().count())
    }

    fn clamp_col(&mut self) {
        self.cursor_col = self.cursor_col.min(self.current_line_len());
    }

    fn char_to_byte(line: &str, col: usize) -> usize {
        line.char_indices()
            .nth(col)
            .map_or(line.len(), |(idx, _)| idx)
    }

    pub fn paste_text(&mut self, raw: &str) {
        if !self.writable || self.saving {
            return;
        }
        let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
        let parts: Vec<&str> = normalized.split('\n').collect();
        if parts.is_empty() {
            return;
        }

        let clean_segment = |seg: &str| -> String {
            let mut out = String::new();
            for ch in seg.chars() {
                if ch == '\t' {
                    out.push_str("  ");
                } else if !ch.is_control() {
                    out.push(ch);
                }
            }
            out
        };

        let first = clean_segment(parts[0]);
        if parts.len() == 1 {
            if first.is_empty() {
                return;
            }
            let line = &mut self.lines[self.cursor_line];
            let byte = Self::char_to_byte(line, self.cursor_col);
            line.insert_str(byte, &first);
            self.cursor_col += first.chars().count();
        } else {
            let line = &mut self.lines[self.cursor_line];
            let byte = Self::char_to_byte(line, self.cursor_col);
            let tail = line.split_off(byte);
            line.push_str(&first);

            let last_idx = parts.len() - 1;
            let mut cur_line = self.cursor_line;
            for middle in &parts[1..last_idx] {
                cur_line += 1;
                self.lines.insert(cur_line, clean_segment(middle));
            }
            let last_clean = clean_segment(parts[last_idx]);
            let end_col = last_clean.chars().count();
            cur_line += 1;
            self.lines.insert(cur_line, format!("{last_clean}{tail}"));
            self.cursor_line = cur_line;
            self.cursor_col = end_col;
        }

        self.dirty = true;
        self.confirm_discard = false;
        self.validation_error = None;
        let (vh, vw) = self.view_size.get();
        self.ensure_visible(vh, vw);
    }

    fn ensure_visible(&mut self, view_height: usize, view_width: usize) {
        let h = view_height.max(1);
        let w = view_width.max(1);
        if self.cursor_line < self.scroll_y {
            self.scroll_y = self.cursor_line;
        } else if self.cursor_line >= self.scroll_y + h {
            self.scroll_y = self.cursor_line + 1 - h;
        }
        if self.cursor_col < self.scroll_x {
            self.scroll_x = self.cursor_col;
        }
        if let Some(line) = self.lines.get(self.cursor_line) {
            let cursor_char_w = line
                .chars()
                .nth(self.cursor_col)
                .and_then(UnicodeWidthChar::width)
                .unwrap_or(1)
                .max(1);
            loop {
                let before_cols: usize = line
                    .chars()
                    .skip(self.scroll_x)
                    .take(self.cursor_col.saturating_sub(self.scroll_x))
                    .map(|c| UnicodeWidthChar::width(c).unwrap_or(0))
                    .sum();
                if before_cols.saturating_add(cursor_char_w) <= w || self.scroll_x >= self.cursor_col {
                    break;
                }
                self.scroll_x += 1;
            }
        }
    }
}

#[derive(Clone)]
pub enum ModalState {
    Help {
        scroll: usize,
    },
    Palette {
        input: TextInput,
        selected: usize,
    },
    Confirm {
        title: String,
        body: String,
        on_confirm: ConfirmAction,
        danger: bool,
        focused_confirm: bool,
    },
    InputPrompt {
        title: String,
        hint: String,
        input: TextInput,
        on_submit: PromptTarget,
        error: Option<String>,
    },
    TextEditor(TextEditorModal),
    UnixElevation(ElevationOffer),
}

#[derive(Clone)]
struct PaletteEntry {
    label: String,
    keywords: String,
    action: PaletteAction,
}

#[derive(Clone)]
enum PaletteAction {
    SwitchTab(WorkspaceTab),
    Command(UiCommand),
    OpenPrompt {
        title: String,
        hint: String,
        initial: String,
        target: PromptTarget,
    },
    OpenConfirm {
        title: String,
        body: String,
        cmd: UiCommand,
        danger: bool,
    },
    OpenEditor(LoadedDoc),
    ToggleLang,
    ToggleTheme,
    OpenHelp,
}

fn palette_entries(app: &AppState) -> Vec<PaletteEntry> {
    let l = app.lang;
    let mut entries = Vec::new();
    for tab in WorkspaceTab::ALL {
        entries.push(PaletteEntry {
            label: format!(
                "{} {} · {}",
                tr(l, "切换到工作区", "Switch workspace"),
                tab.index() + 1,
                tab.label(l)
            ),
            keywords: format!("tab workspace {} {}", tab.index() + 1, tab.label(Lang::En)),
            action: PaletteAction::SwitchTab(tab),
        });
    }

    if let Some(inst) = app.active_instance_name().map(str::to_owned) {
        let is_core = app.active_kind() == Some(CoreKind::Core);
        if app.is_running() {
            entries.push(PaletteEntry {
                label: format!("{} ({inst})", tr(l, "停止实例", "Stop instance")),
                keywords: "stop instance halt".into(),
                action: PaletteAction::Command(UiCommand::StopInstance {
                    instance: inst.clone(),
                }),
            });
            entries.push(PaletteEntry {
                label: format!("{} ({inst})", tr(l, "重启实例", "Restart instance")),
                keywords: "restart instance".into(),
                action: PaletteAction::Command(UiCommand::RestartInstance {
                    instance: inst.clone(),
                }),
            });
            entries.push(PaletteEntry {
                label: format!("{} ({inst})", tr(l, "重载配置", "Reload config")),
                keywords: "reload config".into(),
                action: PaletteAction::Command(UiCommand::ReloadInstance {
                    instance: inst.clone(),
                }),
            });
        } else {
            entries.push(PaletteEntry {
                label: format!("{} ({inst})", tr(l, "启动实例", "Start instance")),
                keywords: "start instance boot".into(),
                action: PaletteAction::Command(UiCommand::StartInstance {
                    instance: inst.clone(),
                }),
            });
        }
        entries.push(PaletteEntry {
            label: format!("{} ({inst})", tr(l, "校验配置", "Validate config")),
            keywords: "validate check config".into(),
            action: PaletteAction::Command(UiCommand::ValidateInstance {
                instance: inst.clone(),
            }),
        });

        if is_core {
            for (mode, zh, en) in [
                (Mode::Rule, "切换模式: 规则 (Rule)", "Set mode: Rule"),
                (Mode::Global, "切换模式: 全局 (Global)", "Set mode: Global"),
                (Mode::Direct, "切换模式: 直连 (Direct)", "Set mode: Direct"),
            ] {
                entries.push(PaletteEntry {
                    label: tr(l, zh, en).into(),
                    keywords: format!("mode {mode:?}").to_lowercase(),
                    action: PaletteAction::Command(UiCommand::SetMode {
                        instance: inst.clone(),
                        mode,
                    }),
                });
            }
            let sp = app.snapshot().is_some_and(|s| s.system_proxy);
            entries.push(PaletteEntry {
                label: tr(l, "切换系统代理 (SysProxy)", "Toggle System Proxy").into(),
                keywords: "system proxy sysproxy".into(),
                action: PaletteAction::Command(UiCommand::SetSystemProxy {
                    instance: inst.clone(),
                    enabled: !sp,
                }),
            });
            let tun = app.snapshot().is_some_and(|s| s.tun);
            entries.push(PaletteEntry {
                label: tr(l, "切换 TUN 模式", "Toggle TUN").into(),
                keywords: "tun virtual nic".into(),
                action: PaletteAction::Command(UiCommand::SetTun {
                    instance: inst.clone(),
                    enabled: !tun,
                }),
            });
            let lan = app.snapshot().is_some_and(|s| s.allow_lan);
            entries.push(PaletteEntry {
                label: tr(l, "切换局域网共享 (Allow LAN)", "Toggle Allow LAN").into(),
                keywords: "allow lan share".into(),
                action: PaletteAction::Command(UiCommand::SetAllowLan {
                    instance: inst.clone(),
                    enabled: !lan,
                }),
            });
            entries.push(PaletteEntry {
                label: tr(l, "更新订阅", "Update subscriptions").into(),
                keywords: "subscription update sync".into(),
                action: PaletteAction::Command(UiCommand::UpdateSubscriptions {
                    instance: inst.clone(),
                }),
            });
            entries.push(PaletteEntry {
                label: tr(l, "断开全部活跃连接", "Disconnect all connections").into(),
                keywords: "disconnect close connections".into(),
                action: PaletteAction::Command(UiCommand::Disconnect {
                    instance: inst.clone(),
                    boot_id: app.active_boot_id().map(str::to_owned),
                    id: None,
                }),
            });
            entries.push(PaletteEntry {
                label: tr(l, "运行代理组连通性诊断", "Run group diagnostics").into(),
                keywords: "diagnostics probe latency exit ip".into(),
                action: PaletteAction::Command(UiCommand::GroupDiagnostics {
                    instance: inst.clone(),
                    targets: None,
                }),
            });
            entries.push(PaletteEntry {
                label: tr(l, "Fake-IP 反查...", "Fake-IP lookup...").into(),
                keywords: "fakeip dns lookup ip".into(),
                action: PaletteAction::OpenPrompt {
                    title: tr(l, "Fake-IP 反查", "Fake-IP Lookup").into(),
                    hint: tr(l, "输入 IPv4/IPv6 地址（逗号或空格分隔）", "Enter IPv4/IPv6 addresses (comma or space separated)").into(),
                    initial: String::new(),
                    target: PromptTarget::FakeIpLookup {
                        instance: inst.clone(),
                    },
                },
            });
            entries.push(PaletteEntry {
                label: tr(l, "路由匹配测试 (ExplainRoute)...", "Test route match (ExplainRoute)...").into(),
                keywords: "explain route test domain host".into(),
                action: PaletteAction::OpenPrompt {
                    title: tr(l, "路由匹配测试", "Explain Route").into(),
                    hint: tr(l, "输入 host[:port]（例如 example.com:443）", "Enter host[:port] (e.g. example.com:443)").into(),
                    initial: "example.com:443".into(),
                    target: PromptTarget::ExplainRouteHost {
                        instance: inst.clone(),
                    },
                },
            });
            entries.push(PaletteEntry {
                label: tr(l, "提取内联节点到 .nodes.toml", "Split inline nodes to .nodes.toml").into(),
                keywords: "split inline nodes outbounds".into(),
                action: PaletteAction::Command(UiCommand::SplitInlineNodes {
                    instance: inst.clone(),
                }),
            });
            entries.push(PaletteEntry {
                label: tr(l, "导入 YAML / 分享链接...", "Import YAML / share links...").into(),
                keywords: "import yaml clash share links".into(),
                action: PaletteAction::OpenPrompt {
                    title: tr(l, "导入配置", "Import Configuration").into(),
                    hint: tr(l, "输入文件路径或粘贴 YAML / 分享链接", "Enter file path or paste YAML / share links").into(),
                    initial: String::new(),
                    target: PromptTarget::ImportConfig {
                        instance: inst.clone(),
                    },
                },
            });
            entries.push(PaletteEntry {
                label: tr(l, "导入节点 (追加到节点文件)...", "Import nodes (append)...").into(),
                keywords: "import nodes outbounds share links".into(),
                action: PaletteAction::OpenPrompt {
                    title: tr(l, "导入节点", "Import Nodes").into(),
                    hint: tr(l, "输入节点文件路径或分享链接", "Enter node file path or share links").into(),
                    initial: String::new(),
                    target: PromptTarget::ImportNodes {
                        instance: inst.clone(),
                        path: None,
                        replace: false,
                    },
                },
            });
            entries.push(PaletteEntry {
                label: format!("{} ({inst})", tr(l, "加载路由配置 (.routing.toml)", "Load routing config")),
                keywords: "load routing rules toml".into(),
                action: PaletteAction::Command(UiCommand::LoadRoutingDoc {
                    instance: inst.clone(),
                }),
            });
            entries.push(PaletteEntry {
                label: format!("{} ({inst})", tr(l, "加载节点配置 (.nodes.toml)", "Load nodes config")),
                keywords: "load nodes toml".into(),
                action: PaletteAction::Command(UiCommand::LoadNodesDoc {
                    instance: inst.clone(),
                    path: None,
                }),
            });
            for level in [
                astra_model::logging::LogLevel::Info,
                astra_model::logging::LogLevel::Debug,
                astra_model::logging::LogLevel::Trace,
                astra_model::logging::LogLevel::Warn,
                astra_model::logging::LogLevel::Error,
            ] {
                entries.push(PaletteEntry {
                    label: format!(
                        "{}: {}",
                        tr(l, "设置日志级别", "Set log level"),
                        level.as_str()
                    ),
                    keywords: format!("log level {}", level.as_str()),
                    action: PaletteAction::Command(UiCommand::SetLogLevel {
                        instance: inst.clone(),
                        level,
                    }),
                });
            }
        }
        entries.push(PaletteEntry {
            label: format!("{} ({inst})", tr(l, "加载核心配置 (core.toml)", "Load core config")),
            keywords: "load core config toml".into(),
            action: PaletteAction::Command(UiCommand::LoadCoreDoc {
                instance: inst.clone(),
            }),
        });
        entries.push(PaletteEntry {
            label: format!("{} ({inst})...", tr(l, "克隆配置文件", "Clone config")),
            keywords: "clone copy config path".into(),
            action: PaletteAction::OpenPrompt {
                title: tr(l, "克隆配置文件", "Clone Configuration").into(),
                hint: tr(l, "输入目标文件路径", "Enter destination file path").into(),
                initial: String::new(),
                target: PromptTarget::CloneConfig {
                    instance: inst.clone(),
                },
            },
        });
        entries.push(PaletteEntry {
            label: format!("{} ({inst})...", tr(l, "更改配置路径", "Set config path")),
            keywords: "set config path".into(),
            action: PaletteAction::OpenPrompt {
                title: tr(l, "更改配置路径", "Set Config Path").into(),
                hint: tr(l, "输入新的配置文件路径", "Enter new configuration path").into(),
                initial: String::new(),
                target: PromptTarget::SetConfigPath {
                    instance: inst.clone(),
                },
            },
        });
        entries.push(PaletteEntry {
            label: format!("{} ({inst})", tr(l, "移除实例", "Remove instance")),
            keywords: "remove delete instance profile".into(),
            action: PaletteAction::OpenConfirm {
                title: format!("{} ({inst})?", tr(l, "确认移除实例", "Remove instance")),
                body: tr(
                    l,
                    "将从管理器中注销此实例（配置文件保留在磁盘上）。",
                    "This unregisters the instance from the manager (files remain on disk).",
                )
                .into(),
                cmd: UiCommand::RemoveInstance {
                    instance: inst.clone(),
                },
                danger: true,
            },
        });
        entries.push(PaletteEntry {
            label: format!("{} ({inst})", tr(l, "采集运行指标", "Fetch monitor metrics")),
            keywords: "monitor cpu memory metrics".into(),
            action: PaletteAction::Command(UiCommand::FetchMonitor {
                instance: inst.clone(),
            }),
        });
    }

    if let Some(doc) = &app.loaded_doc {
        entries.push(PaletteEntry {
            label: format!(
                "{}: {}",
                tr(l, "打开内置编辑器", "Open built-in editor"),
                doc.path.display()
            ),
            keywords: "edit editor toml".into(),
            action: PaletteAction::OpenEditor(doc.clone()),
        });
    }
    if let Some(doc) = &app.routing_doc {
        entries.push(PaletteEntry {
            label: format!(
                "{}: {}",
                tr(l, "编辑路由配置", "Edit routing config"),
                doc.path.display()
            ),
            keywords: "edit routing rules".into(),
            action: PaletteAction::OpenEditor(doc.clone()),
        });
    }

    entries.push(PaletteEntry {
        label: tr(l, "新建 Core 实例...", "Create Core instance...").into(),
        keywords: "new create core instance".into(),
        action: PaletteAction::OpenPrompt {
            title: tr(l, "新建 Core 实例", "Create Core Instance").into(),
            hint: tr(l, "输入新实例名称（字母、数字、-_）", "Enter instance name").into(),
            initial: String::new(),
            target: PromptTarget::CreateInstance {
                kind: CoreKind::Core,
            },
        },
    });
    entries.push(PaletteEntry {
        label: tr(l, "新建 Server 实例...", "Create Server instance...").into(),
        keywords: "new create server instance".into(),
        action: PaletteAction::OpenPrompt {
            title: tr(l, "新建 Server 实例", "Create Server Instance").into(),
            hint: tr(l, "输入新服务端实例名称", "Enter server instance name").into(),
            initial: String::new(),
            target: PromptTarget::CreateInstance {
                kind: CoreKind::Server,
            },
        },
    });
    entries.push(PaletteEntry {
        label: tr(l, "切换 TUI 内部日志", "Toggle TUI activity log").into(),
        keywords: "tui log internal".into(),
        action: PaletteAction::Command(UiCommand::ToggleTuiLog(!app.tui_log_enabled)),
    });
    entries.push(PaletteEntry {
        label: tr(l, "查询本机网络状态", "Query OS network state").into(),
        keywords: "network state interfaces dns routes".into(),
        action: PaletteAction::Command(UiCommand::QueryNetworkState),
    });
    entries.push(PaletteEntry {
        label: tr(l, "切换界面语言 (简中/EN/繁中)", "Toggle language (ZH/EN)").into(),
        keywords: "language i18n zh en".into(),
        action: PaletteAction::ToggleLang,
    });
    entries.push(PaletteEntry {
        label: tr(l, "切换主题 (Dark/Mono)", "Toggle theme (Dark/Mono)").into(),
        keywords: "theme color dark mono".into(),
        action: PaletteAction::ToggleTheme,
    });
    entries.push(PaletteEntry {
        label: tr(l, "刷新全部状态", "Refresh all state").into(),
        keywords: "refresh reload sync".into(),
        action: PaletteAction::Command(UiCommand::Refresh),
    });
    entries.push(PaletteEntry {
        label: tr(l, "打开快捷键帮助 (?)", "Open help cheatsheet (?)").into(),
        keywords: "help shortcuts keys".into(),
        action: PaletteAction::OpenHelp,
    });
    entries.push(PaletteEntry {
        label: tr(l, "停止所有实例并关闭管理器", "Shutdown all instances & manager").into(),
        keywords: "shutdown stop all manager".into(),
        action: PaletteAction::OpenConfirm {
            title: tr(l, "确认停止所有实例？", "Shutdown all instances?").into(),
            body: tr(
                l,
                "这将停止全部正在运行的代理核心实例并退出管理器。",
                "This stops all running cores and shuts down the local manager.",
            )
            .into(),
            cmd: UiCommand::ShutdownAll,
            danger: true,
        },
    });
    entries
}

fn filter_palette<'a>(entries: &'a [PaletteEntry], query: &str) -> Vec<&'a PaletteEntry> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return entries.iter().collect();
    }
    entries
        .iter()
        .filter(|e| {
            e.label.to_ascii_lowercase().contains(&q)
                || e.keywords.to_ascii_lowercase().contains(&q)
        })
        .collect()
}

pub fn centered_rect(area: Rect, percent_x: u16, percent_y: u16, min_w: u16, min_h: u16) -> Rect {
    let w = ((u32::from(area.width) * u32::from(percent_x)) / 100)
        .max(u32::from(min_w))
        .min(u32::from(area.width)) as u16;
    let h = ((u32::from(area.height) * u32::from(percent_y)) / 100)
        .max(u32::from(min_h))
        .min(u32::from(area.height)) as u16;
    let x = area.x.saturating_add(area.width.saturating_sub(w) / 2);
    let y = area.y.saturating_add(area.height.saturating_sub(h) / 2);
    Rect::new(x, y, w, h)
}

pub fn render(app: &AppState, frame: &mut Frame<'_>, area: Rect) {
    let Some(modal) = &app.modal else {
        return;
    };
    match modal {
        ModalState::Help { scroll } => render_help(app, frame, area, *scroll),
        ModalState::Palette { input, selected } => render_palette(app, frame, area, input, *selected),
        ModalState::Confirm {
            title,
            body,
            danger,
            focused_confirm,
            ..
        } => render_confirm(app, frame, area, title, body, *danger, *focused_confirm),
        ModalState::InputPrompt {
            title,
            hint,
            input,
            error,
            ..
        } => render_input_prompt(app, frame, area, title, hint, input, error.as_deref()),
        ModalState::TextEditor(ed) => render_text_editor(app, frame, area, ed),
        ModalState::UnixElevation(offer) => render_unix_elevation(app, frame, area, offer),
    }
}

fn render_help(app: &AppState, frame: &mut Frame<'_>, area: Rect, scroll: usize) {
    let t = &app.theme;
    let l = app.lang;
    let popup = centered_rect(area, 72, 78, 44, 12);
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(t.border_style(true))
        .style(t.surface_style())
        .title(
            Line::from(tr(l, " 快捷键与操作指南 (?) ", " Keyboard & Mouse Help (?) "))
                .style(t.title_style(true)),
        );
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let mut lines = vec![
        Line::styled(
            tr(l, "全局快捷键 (输入模式下不拦截)", "Global Shortcuts (bypassed during text input)"),
            t.accent_style(),
        ),
        Line::from(vec![
            Span::styled("  1..6        ", t.info_style()),
            Span::raw(tr(l, "切换工作区 (控制/流量/路由/配置/日志/设置)", "Switch workspace (Control/Traffic/Routing/Profiles/Logs/Settings)")),
        ]),
        Line::from(vec![
            Span::styled("  m           ", t.info_style()),
            Span::raw(tr(l, "循环切换模式 (规则/全局/直连)", "Cycle mode (Rule/Global/Direct)")),
        ]),
        Line::from(vec![
            Span::styled("  s / t / l   ", t.info_style()),
            Span::raw(tr(l, "开关 系统代理 / TUN / 局域网共享", "Toggle System Proxy / TUN / Allow LAN")),
        ]),
        Line::from(vec![
            Span::styled("  : / Ctrl+P  ", t.info_style()),
            Span::raw(tr(l, "打开命令面板", "Open command palette")),
        ]),
        Line::from(vec![
            Span::styled("  ? / q       ", t.info_style()),
            Span::raw(tr(l, "打开帮助 / 退出界面 (核心继续运行)", "Toggle help / Quit UI (cores keep running)")),
        ]),
        Line::raw(""),
        Line::styled(
            tr(l, "当前工作区快捷键", "Active Workspace Shortcuts"),
            t.accent_style(),
        ),
    ];
    for (k, desc) in crate::v2::shell::active_ws_shortcuts(app) {
        lines.push(Line::from(vec![
            Span::styled(format!("  {k:<11} "), t.info_style()),
            Span::raw(*desc),
        ]));
    }
    lines.push(Line::raw(""));
    lines.push(Line::styled(
        tr(l, "各工作区核心键位总览", "All Workspaces Keybindings"),
        t.accent_style(),
    ));
    for (ws, keys) in [
        (
            tr(l, "1 控制", "1 Control"),
            tr(
                l,
                "x 启停 · r/R 重载重启 · Enter 选节点 · u/p 测速 · i 出口IP · S 订阅 · / 筛选 · c 链重置",
                "x Start/Stop · r/R Reload/Restart · Enter Select · u/p Probe · i ExitIP · S Subs · / Filter · c Chain",
            ),
        ),
        (
            tr(l, "2 流量", "2 Traffic"),
            tr(
                l,
                "v/Tab 连接/DNS · / 筛选 · Space 暂停 · o 排序 · Enter 详情 · f Fake-IP · d/D 断开",
                "v/Tab Conns/DNS · / Filter · Space Pause · o Sort · Enter Inspect · f Fake-IP · d/D Close",
            ),
        ),
        (
            tr(l, "3 路由", "3 Routing"),
            tr(
                l,
                "v 规则/诊断 · x 测试/运行 · a/e/d 增改删 · K/J 移动 · Space 直连 · o 默认 · Ctrl+S 保存 · E 源码 · c 取消",
                "v Rules/Diag · x Run · a/e/d Add/Edit/Del · K/J Move · Space Direct · o Default · Ctrl+S Save · E Editor · c Cancel",
            ),
        ),
        (
            tr(l, "4 配置", "4 Profiles"),
            tr(
                l,
                "Enter/x 启停 · r/R 重载重启 · v 校验 · S 订阅 · n/N/a 新建添加 · i/I 导入 · c/p 克隆路径 · D 删除 · d/e/E 编辑 · X 拆分",
                "Enter/x Start/Stop · r/R Reload/Restart · v Validate · S Subs · n/N/a New/Add · i/I Import · c/p Clone/Path · D Del · d/e/E Edit · X Split",
            ),
        ),
        (
            tr(l, "5 日志", "5 Logs"),
            tr(
                l,
                "T TUI日志 · [/] 会话 · L 级别 · Space 实时/暂停 · / 过滤 · ↑/↓/g/G 滚动 · y 复制 · C 清屏",
                "T TUI log · [/] Session · L Level · Space Live/Pause · / Filter · ↑/↓/g/G Scroll · y Copy · C Clear",
            ),
        ),
        (
            tr(l, "6 设置", "6 Settings"),
            tr(
                l,
                "Tab 切焦 · Space/Enter 切换 · e 编辑终端 · Ctrl+S 保存偏好 · r 刷新系统信息 · ↑/↓ 滚动",
                "Tab Focus · Space/Enter Change · e Edit Term · Ctrl+S Save · r Refresh · ↑/↓ Scroll",
            ),
        ),
        (
            tr(l, "编辑器", "Editor"),
            tr(
                l,
                "配置页 e 内置/E 外部 · 路由页 e 改规则/E 源码 · Ctrl+S 保存 · Ctrl+E $EDITOR · Esc 关闭",
                "Profiles e Built-in/E $EDITOR · Routing e Rule/E Raw · Ctrl+S Save · Esc Close",
            ),
        ),
    ] {
        lines.push(Line::from(vec![
            Span::styled(format!("  {ws:<11} "), t.info_style()),
            Span::raw(keys),
        ]));
    }
    lines.push(Line::raw(""));
    lines.push(Line::styled(
        tr(
            l,
            "提示: 点击顶部栏标签、模式分段、开关胶囊或底部快捷键即可鼠标操作。",
            "Tip: Click top tabs, mode segments, toggle pills, or workspace panels with mouse.",
        ),
        t.muted_style(),
    ));
    lines.push(Line::styled(
        tr(l, "↑/↓ 滚动 · Esc / ? 关闭", "↑/↓ Scroll · Esc / ? Close"),
        t.muted_style(),
    ));

    let max_scroll = lines.len().saturating_sub(inner.height as usize);
    let offset = scroll.min(max_scroll) as u16;
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((offset, 0)),
        inner,
    );
}

fn render_palette(
    app: &AppState,
    frame: &mut Frame<'_>,
    area: Rect,
    input: &TextInput,
    selected: usize,
) {
    let t = &app.theme;
    let l = app.lang;
    let popup = centered_rect(area, 70, 70, 44, 10);
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(t.border_style(true))
        .style(t.surface_style())
        .title(Line::from(tr(l, " 命令面板 (:) ", " Command Palette (:) ")).style(t.title_style(true)));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    if inner.height < 3 {
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Length(1), Constraint::Min(1)])
        .split(inner);

    let prompt_line = Line::from(vec![
        Span::styled("> ", t.accent_style()),
        Span::styled(&input.text, t.text_style()),
        Span::styled("█", t.accent_style()),
    ]);
    frame.render_widget(Paragraph::new(prompt_line), chunks[0]);
    frame.render_widget(
        Paragraph::new(Line::styled(
            "─".repeat(chunks[1].width as usize),
            t.border_style(false),
        )),
        chunks[1],
    );

    let entries = palette_entries(app);
    let filtered = filter_palette(&entries, &input.text);
    let view_rows = chunks[2].height as usize;
    let sel = selected.min(filtered.len().saturating_sub(1));
    let start = sel.saturating_sub(view_rows.saturating_sub(1));
    let items: Vec<ListItem<'_>> = filtered
        .iter()
        .enumerate()
        .skip(start)
        .take(view_rows)
        .map(|(idx, e)| {
            let text = truncate_display(&e.label, chunks[2].width.saturating_sub(2) as usize);
            let style = if idx == sel {
                t.selection_style()
            } else {
                t.text_style()
            };
            ListItem::new(Line::styled(format!(" {text}"), style))
        })
        .collect();
    if items.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::styled(
                tr(l, "  无匹配命令", "  No matching commands"),
                t.muted_style(),
            )),
            chunks[2],
        );
    } else {
        frame.render_widget(List::new(items), chunks[2]);
    }
}

fn render_confirm(
    app: &AppState,
    frame: &mut Frame<'_>,
    area: Rect,
    title: &str,
    body: &str,
    danger: bool,
    focused_confirm: bool,
) {
    let t = &app.theme;
    let l = app.lang;
    let popup = centered_rect(area, 58, 36, 42, 9);
    frame.render_widget(Clear, popup);
    let border_style = if danger && !t.is_mono() {
        ratatui::style::Style::default().fg(t.danger)
    } else {
        t.border_style(true)
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border_style)
        .style(t.surface_style())
        .title(Line::from(format!(" {title} ")).style(if danger { t.danger_style() } else { t.title_style(true) }));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    if inner.height < 3 {
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(inner);

    frame.render_widget(
        Paragraph::new(body.to_owned())
            .style(t.text_style())
            .wrap(Wrap { trim: true }),
        chunks[0],
    );

    let confirm_label = format!(" [Y] {} ", tr(l, "确认", "Confirm"));
    let cancel_label = format!(" [N] {} ", tr(l, "取消", "Cancel"));
    let confirm_style = if focused_confirm {
        if danger && !t.is_mono() {
            ratatui::style::Style::default()
                .fg(t.bg)
                .bg(t.danger)
                .add_modifier(Modifier::BOLD)
        } else {
            t.pill_style(true)
        }
    } else {
        t.pill_style(false)
    };
    let cancel_style = if !focused_confirm {
        t.pill_style(true)
    } else {
        t.pill_style(false)
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(confirm_label, confirm_style),
            Span::raw("   "),
            Span::styled(cancel_label, cancel_style),
        ])),
        chunks[1],
    );
}

fn render_input_prompt(
    app: &AppState,
    frame: &mut Frame<'_>,
    area: Rect,
    title: &str,
    hint: &str,
    input: &TextInput,
    error: Option<&str>,
) {
    let t = &app.theme;
    let l = app.lang;
    let popup = centered_rect(area, 64, 34, 44, 8);
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(t.border_style(true))
        .style(t.surface_style())
        .title(Line::from(format!(" {title} ")).style(t.title_style(true)));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    if inner.height < 3 {
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .split(inner);

    frame.render_widget(
        Paragraph::new(Line::styled(hint, t.muted_style())),
        chunks[0],
    );
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("› ", t.accent_style()),
            Span::styled(&input.text, t.text_style()),
            Span::styled("█", t.accent_style()),
        ]))
        .style(t.surface_alt_style()),
        chunks[1],
    );
    let bottom = if let Some(err) = error {
        Line::styled(err, t.danger_style())
    } else {
        Line::styled(
            tr(l, "Enter 提交 · Esc 取消 · Ctrl+U 清空", "Enter submit · Esc cancel · Ctrl+U clear"),
            t.muted_style(),
        )
    };
    frame.render_widget(Paragraph::new(bottom), chunks[2]);
}

fn render_text_editor(app: &AppState, frame: &mut Frame<'_>, area: Rect, ed: &TextEditorModal) {
    let t = &app.theme;
    let l = app.lang;
    let popup = centered_rect(area, 92, 90, 46, 11);
    frame.render_widget(Clear, popup);

    let dirty_mark = if ed.dirty { "*" } else { "" };
    let ro_mark = if ed.writable { "" } else { " [RO]" };
    let title = format!(
        " {} · {}{}{} ",
        ed.instance,
        ed.path.file_name().and_then(|n| n.to_str()).unwrap_or("config"),
        dirty_mark,
        ro_mark
    );
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(t.border_style(true))
        .style(t.surface_style())
        .title(Line::from(title).style(t.title_style(true)));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    if inner.height < 3 {
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(inner);

    let body = chunks[0];
    let gutter_w = 5usize;
    let content_w = (body.width as usize).saturating_sub(gutter_w).max(1);
    let view_h = body.height as usize;
    ed.view_size.set((view_h, content_w));

    let mut rendered_lines = Vec::with_capacity(view_h);
    for row in 0..view_h {
        let line_idx = ed.scroll_y + row;
        if let Some(line) = ed.lines.get(line_idx) {
            let num = format!("{:>4} ", line_idx + 1);
            let mut slice = String::new();
            let mut used_cols = 0usize;
            for ch in line.chars().skip(ed.scroll_x) {
                let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
                if used_cols.saturating_add(cw) > content_w && !(slice.is_empty() && cw > content_w)
                {
                    break;
                }
                slice.push(ch);
                used_cols = used_cols.saturating_add(cw);
            }
            if line_idx == ed.cursor_line {
                let rel_col = ed.cursor_col.saturating_sub(ed.scroll_x);
                let before: String = slice.chars().take(rel_col).collect();
                let cursor_ch: String = slice
                    .chars()
                    .nth(rel_col)
                    .map_or_else(|| " ".into(), |c| c.to_string());
                let after: String = slice.chars().skip(rel_col + 1).collect();
                rendered_lines.push(Line::from(vec![
                    Span::styled(num, t.accent_style()),
                    Span::styled(before, t.text_style()),
                    Span::styled(cursor_ch, t.selection_style()),
                    Span::styled(after, t.text_style()),
                ]));
            } else {
                rendered_lines.push(Line::from(vec![
                    Span::styled(num, t.muted_style()),
                    Span::styled(slice, t.text_style()),
                ]));
            }
        } else {
            rendered_lines.push(Line::styled("   ~", t.muted_style()));
        }
    }
    frame.render_widget(Paragraph::new(rendered_lines), body);

    let footer = if ed.saving {
        Line::styled(
            tr(l, "正在保存并验证配置...", "Saving and validating configuration..."),
            t.accent_style(),
        )
    } else if let Some(err) = &ed.validation_error {
        Line::styled(truncate_display(err, chunks[1].width as usize), t.danger_style())
    } else if ed.confirm_discard {
        Line::styled(
            tr(
                l,
                "存在未保存修改！再按一次 Esc 放弃，或按 Ctrl+S 保存",
                "Unsaved changes! Press Esc again to discard, or Ctrl+S to save",
            ),
            t.warning_style(),
        )
    } else {
        Line::styled(
            format!(
                "Ln {}, Col {} · {}",
                ed.cursor_line + 1,
                ed.cursor_col + 1,
                tr(
                    l,
                    "Ctrl+S 保存 · Ctrl+E 外部编辑器 · Esc 关闭",
                    "Ctrl+S Save · Ctrl+E $EDITOR · Esc Close"
                )
            ),
            t.muted_style(),
        )
    };
    frame.render_widget(Paragraph::new(footer), chunks[1]);
}

fn render_unix_elevation(app: &AppState, frame: &mut Frame<'_>, area: Rect, offer: &ElevationOffer) {
    let t = &app.theme;
    let l = app.lang;
    let popup = centered_rect(area, 74, 42, 46, 10);
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(t.border_style(true))
        .style(t.surface_style())
        .title(
            Line::from(tr(l, " TUN 权限提升 (sudo) ", " TUN Elevation (sudo) "))
                .style(t.title_style(true)),
        );
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let cmd = format!(
        "{} {} --unix-elevated {} {}",
        offer.sudo.display(),
        offer.binary.display(),
        offer.socket.display(),
        offer.ticket
    );
    let lines = vec![
        Line::styled(
            tr(
                l,
                "启用 TUN 需要管理员权限。Astra 不会读取您的密码。",
                "Enabling TUN requires elevated privileges. Astra never reads your password.",
            ),
            t.text_style(),
        ),
        Line::raw(""),
        Line::styled(cmd, t.accent_style()),
        Line::raw(""),
        Line::styled(
            tr(
                l,
                "Enter 挂起界面并在终端运行 sudo · c 复制命令 · Esc 取消",
                "Enter suspend TUI & run sudo · c copy command · Esc cancel",
            ),
            t.muted_style(),
        ),
    ];
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
}

pub fn handle_key(app: &mut AppState, key: KeyEvent) -> KeyOutcome {
    let Some(mut modal) = app.modal.take() else {
        return KeyOutcome::Ignored;
    };
    let mut keep_modal = true;
    let mut outcome = KeyOutcome::Handled;

    match &mut modal {
        ModalState::Help { scroll } => match key.code {
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') | KeyCode::Char('?') => {
                keep_modal = false;
            }
            KeyCode::Down | KeyCode::Char('j') => *scroll = scroll.saturating_add(1),
            KeyCode::Up | KeyCode::Char('k') => *scroll = scroll.saturating_sub(1),
            KeyCode::PageDown => *scroll = scroll.saturating_add(8),
            KeyCode::PageUp => *scroll = scroll.saturating_sub(8),
            _ => {}
        },
        ModalState::Palette { input, selected } => {
            let entries = palette_entries(app);
            let filtered = filter_palette(&entries, &input.text);
            match key.code {
                KeyCode::Esc => keep_modal = false,
                KeyCode::Up => *selected = selected.saturating_sub(1),
                KeyCode::Down => {
                    if !filtered.is_empty() {
                        *selected = (*selected + 1).min(filtered.len() - 1);
                    }
                }
                KeyCode::Enter => {
                    let sel = (*selected).min(filtered.len().saturating_sub(1));
                    if let Some(entry) = filtered.get(sel) {
                        keep_modal = false;
                        execute_palette_action(app, entry.action.clone());
                    }
                }
                _ => {
                    input.key(key);
                    *selected = 0;
                }
            }
        }
        ModalState::Confirm {
            on_confirm,
            focused_confirm,
            ..
        } => match key.code {
            KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                if let ConfirmAction::CancelElevation { instance, ticket } = on_confirm.clone() {
                    app.send(UiCommand::CancelElevation { instance, ticket });
                }
                keep_modal = false;
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Tab => {
                *focused_confirm = !*focused_confirm;
            }
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                keep_modal = false;
                execute_confirm(app, on_confirm.clone());
            }
            KeyCode::Enter => {
                keep_modal = false;
                if *focused_confirm {
                    execute_confirm(app, on_confirm.clone());
                } else if let ConfirmAction::CancelElevation { instance, ticket } =
                    on_confirm.clone()
                {
                    app.send(UiCommand::CancelElevation { instance, ticket });
                }
            }
            _ => {}
        },
        ModalState::InputPrompt {
            input,
            on_submit,
            error,
            ..
        } => match key.code {
            KeyCode::Esc => keep_modal = false,
            KeyCode::Enter => match submit_prompt(app, on_submit.clone(), &input.text) {
                Ok(()) => keep_modal = false,
                Err(msg) => *error = Some(msg),
            },
            _ => {
                *error = None;
                input.key(key);
            }
        },
        ModalState::TextEditor(ed) => {
            outcome = handle_editor_key(app, ed, key, &mut keep_modal);
        }
        ModalState::UnixElevation(offer) => match key.code {
            KeyCode::Esc => {
                app.send(UiCommand::CancelElevation {
                    instance: offer.instance.clone(),
                    ticket: offer.ticket.clone(),
                });
                keep_modal = false;
            }
            KeyCode::Char('q') => {
                app.send(UiCommand::CancelElevation {
                    instance: offer.instance.clone(),
                    ticket: offer.ticket.clone(),
                });
                app.cancel_pending_elevation();
                app.should_quit = true;
                keep_modal = false;
                outcome = KeyOutcome::Quit;
            }
            KeyCode::Char('c') => {
                let cmd = format!(
                    "{} {} --unix-elevated {} {}",
                    offer.sudo.display(),
                    offer.binary.display(),
                    offer.socket.display(),
                    offer.ticket
                );
                app.send(UiCommand::CopyToClipboard {
                    label: tr(app.lang, "sudo 命令", "sudo command").into(),
                    text: cmd,
                });
            }
            KeyCode::Enter => {
                app.pending_elevation_handoff = Some(offer.clone());
                keep_modal = false;
            }
            _ => {}
        },
    }

    if keep_modal && app.modal.is_none() {
        app.modal = Some(modal);
    } else if !keep_modal && app.modal.is_none() {
        app.drain_queued_modal();
    }
    outcome
}

pub fn handle_paste(app: &mut AppState, text: &str) -> KeyOutcome {
    let Some(mut modal) = app.modal.take() else {
        return KeyOutcome::Ignored;
    };
    let outcome = match &mut modal {
        ModalState::Palette { input, selected } => {
            input.insert(text);
            *selected = 0;
            KeyOutcome::Handled
        }
        ModalState::InputPrompt { input, error, .. } => {
            input.insert(text);
            *error = None;
            KeyOutcome::Handled
        }
        ModalState::TextEditor(ed) => {
            if ed.writable && !ed.saving {
                ed.paste_text(text);
            }
            KeyOutcome::Handled
        }
        ModalState::Help { .. }
        | ModalState::Confirm { .. }
        | ModalState::UnixElevation(_) => KeyOutcome::Ignored,
    };
    if app.modal.is_none() {
        app.modal = Some(modal);
    }
    outcome
}

fn handle_editor_key(
    app: &mut AppState,
    ed: &mut TextEditorModal,
    key: KeyEvent,
    keep_modal: &mut bool,
) -> KeyOutcome {
    if ed.saving {
        return KeyOutcome::Handled;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        match key.code {
            KeyCode::Char('s') => {
                if !ed.writable {
                    ed.validation_error = Some(
                        tr(app.lang, "此文档为只读，无法保存", "Document is read-only").into(),
                    );
                    return KeyOutcome::Handled;
                }
                let text = ed.text();
                let validation = match &ed.kind {
                    DocKind::Core => {
                        let kind = app.active_kind().unwrap_or(CoreKind::Core);
                        astra_model::config::validate_core_text(kind, &text)
                            .map_err(|e| format!("{e:#}"))
                    }
                    DocKind::Routing => {
                        astra_model::config::validate_routing_text(&text).map_err(|e| format!("{e:#}"))
                    }
                    DocKind::Nodes(_) => astra_model::config::nodes::validate_nodes_text(&text)
                        .map(|_| ()),
                };
                if let Err(err) = validation {
                    ed.validation_error = Some(err);
                    return KeyOutcome::Handled;
                }
                ed.saving = true;
                ed.validation_error = None;
                ed.confirm_discard = false;
                match &ed.kind {
                    DocKind::Core => app.send(UiCommand::SaveConfig {
                        instance: ed.instance.clone(),
                        original: ed.original.clone(),
                        text,
                    }),
                    DocKind::Routing => app.send(UiCommand::SaveRouting {
                        instance: ed.instance.clone(),
                        original: ed.original.clone(),
                        text,
                    }),
                    DocKind::Nodes(path) => app.send(UiCommand::SaveNodes {
                        instance: ed.instance.clone(),
                        path: path.clone(),
                        original: Some(ed.original.clone()),
                        text,
                    }),
                }
                return KeyOutcome::Handled;
            }
            KeyCode::Char('e') => {
                let draft_text = ed.text();
                let original = ed.original.clone();
                *keep_modal = false;
                return KeyOutcome::OpenExternalEditor {
                    path: ed.path.clone(),
                    instance: ed.instance.clone(),
                    kind: ed.kind.clone(),
                    draft_text: Some(draft_text),
                    original: Some(original),
                };
            }
            _ => return KeyOutcome::Handled,
        }
    }

    ed.confirm_discard = match key.code {
        KeyCode::Esc => {
            if ed.dirty && !ed.confirm_discard {
                true
            } else {
                *keep_modal = false;
                return KeyOutcome::Handled;
            }
        }
        _ => false,
    };
    if matches!(key.code, KeyCode::Esc) {
        return KeyOutcome::Handled;
    }

    ed.validation_error = None;
    match key.code {
        KeyCode::Up => {
            ed.cursor_line = ed.cursor_line.saturating_sub(1);
            ed.clamp_col();
        }
        KeyCode::Down => {
            if ed.cursor_line + 1 < ed.lines.len() {
                ed.cursor_line += 1;
            }
            ed.clamp_col();
        }
        KeyCode::Left => {
            if ed.cursor_col > 0 {
                ed.cursor_col -= 1;
            } else if ed.cursor_line > 0 {
                ed.cursor_line -= 1;
                ed.cursor_col = ed.current_line_len();
            }
        }
        KeyCode::Right => {
            if ed.cursor_col < ed.current_line_len() {
                ed.cursor_col += 1;
            } else if ed.cursor_line + 1 < ed.lines.len() {
                ed.cursor_line += 1;
                ed.cursor_col = 0;
            }
        }
        KeyCode::Home => ed.cursor_col = 0,
        KeyCode::End => ed.cursor_col = ed.current_line_len(),
        KeyCode::PageUp => {
            ed.cursor_line = ed.cursor_line.saturating_sub(12);
            ed.clamp_col();
        }
        KeyCode::PageDown => {
            ed.cursor_line = (ed.cursor_line + 12).min(ed.lines.len().saturating_sub(1));
            ed.clamp_col();
        }
        KeyCode::Enter if ed.writable => {
            let line = &mut ed.lines[ed.cursor_line];
            let byte = TextEditorModal::char_to_byte(line, ed.cursor_col);
            let tail = line.split_off(byte);
            ed.cursor_line += 1;
            ed.cursor_col = 0;
            ed.lines.insert(ed.cursor_line, tail);
            ed.dirty = true;
        }
        KeyCode::Backspace if ed.writable => {
            if ed.cursor_col > 0 {
                let line = &mut ed.lines[ed.cursor_line];
                let end = TextEditorModal::char_to_byte(line, ed.cursor_col);
                let start = TextEditorModal::char_to_byte(line, ed.cursor_col - 1);
                line.replace_range(start..end, "");
                ed.cursor_col -= 1;
                ed.dirty = true;
            } else if ed.cursor_line > 0 {
                let removed = ed.lines.remove(ed.cursor_line);
                ed.cursor_line -= 1;
                ed.cursor_col = ed.lines[ed.cursor_line].chars().count();
                ed.lines[ed.cursor_line].push_str(&removed);
                ed.dirty = true;
            }
        }
        KeyCode::Delete if ed.writable => {
            let len = ed.current_line_len();
            if ed.cursor_col < len {
                let line = &mut ed.lines[ed.cursor_line];
                let start = TextEditorModal::char_to_byte(line, ed.cursor_col);
                let end = TextEditorModal::char_to_byte(line, ed.cursor_col + 1);
                line.replace_range(start..end, "");
                ed.dirty = true;
            } else if ed.cursor_line + 1 < ed.lines.len() {
                let next = ed.lines.remove(ed.cursor_line + 1);
                ed.lines[ed.cursor_line].push_str(&next);
                ed.dirty = true;
            }
        }
        KeyCode::Tab if ed.writable => {
            let line = &mut ed.lines[ed.cursor_line];
            let byte = TextEditorModal::char_to_byte(line, ed.cursor_col);
            line.insert_str(byte, "  ");
            ed.cursor_col += 2;
            ed.dirty = true;
        }
        KeyCode::Char(c) if ed.writable && !c.is_control() => {
            let line = &mut ed.lines[ed.cursor_line];
            let byte = TextEditorModal::char_to_byte(line, ed.cursor_col);
            line.insert(byte, c);
            ed.cursor_col += 1;
            ed.dirty = true;
        }
        _ => {}
    }
    let (vh, vw) = ed.view_size.get();
    ed.ensure_visible(vh, vw);
    KeyOutcome::Handled
}

fn execute_palette_action(app: &mut AppState, action: PaletteAction) {
    match action {
        PaletteAction::SwitchTab(tab) => app.switch_tab(tab),
        PaletteAction::Command(cmd) => app.send(cmd),
        PaletteAction::OpenPrompt {
            title,
            hint,
            initial,
            target,
        } => app.open_input_prompt(title, hint, initial, target),
        PaletteAction::OpenConfirm {
            title,
            body,
            cmd,
            danger,
        } => app.open_confirm(title, body, ConfirmAction::Command(cmd), danger),
        PaletteAction::OpenEditor(doc) => app.open_text_editor(doc),
        PaletteAction::ToggleLang => app.toggle_lang(),
        PaletteAction::ToggleTheme => app.toggle_theme(),
        PaletteAction::OpenHelp => app.open_help(),
    }
}

fn execute_confirm(app: &mut AppState, action: ConfirmAction) {
    match action {
        ConfirmAction::Command(cmd) => app.send(cmd),
        ConfirmAction::CancelElevation { instance, ticket } => {
            app.send(UiCommand::CancelElevation { instance, ticket });
        }
        ConfirmAction::CloseDirtyEditor => {}
    }
}

fn submit_prompt(app: &mut AppState, target: PromptTarget, raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    match target {
        PromptTarget::CreateInstance { kind } => {
            if trimmed.is_empty() {
                return Err(tr(app.lang, "实例名称不能为空", "Instance name is required").into());
            }
            app.send(UiCommand::CreateInstance {
                name: trimmed.to_owned(),
                kind,
            });
            Ok(())
        }
        PromptTarget::AddInstanceConfig { name, kind } => {
            if trimmed.is_empty() {
                return Err(tr(app.lang, "配置路径不能为空", "Config path is required").into());
            }
            app.send(UiCommand::AddInstance {
                name,
                kind,
                config: PathBuf::from(trimmed),
            });
            Ok(())
        }
        PromptTarget::CloneConfig { instance } => {
            if trimmed.is_empty() {
                return Err(tr(app.lang, "目标路径不能为空", "Destination path is required").into());
            }
            app.send(UiCommand::CloneConfig {
                instance,
                destination: PathBuf::from(trimmed),
            });
            Ok(())
        }
        PromptTarget::SetConfigPath { instance } => {
            if trimmed.is_empty() {
                return Err(tr(app.lang, "配置路径不能为空", "Config path is required").into());
            }
            app.send(UiCommand::SetConfigPath {
                instance,
                path: PathBuf::from(trimmed),
            });
            Ok(())
        }
        PromptTarget::ImportConfig { instance } => {
            if trimmed.is_empty() {
                return Err(tr(app.lang, "请输入路径或配置文本", "Enter path or config text").into());
            }
            app.send(UiCommand::ImportConfig {
                instance,
                input: raw.to_owned(),
            });
            Ok(())
        }
        PromptTarget::ImportNodes {
            instance,
            path,
            replace,
        } => {
            if trimmed.is_empty() {
                return Err(tr(app.lang, "请输入节点路径或分享链接", "Enter node path or share links").into());
            }
            app.send(UiCommand::ImportNodes {
                instance,
                path,
                input: raw.to_owned(),
                replace,
            });
            Ok(())
        }
        PromptTarget::FakeIpLookup { instance } => {
            let mut addrs = Vec::new();
            for token in trimmed.split(|c: char| c == ',' || c.is_whitespace()) {
                if token.is_empty() {
                    continue;
                }
                let ip: IpAddr = token.parse().map_err(|_| {
                    format!(
                        "{}: {token}",
                        tr(app.lang, "无效 IP 地址", "Invalid IP address")
                    )
                })?;
                addrs.push(ip);
            }
            if addrs.is_empty() {
                return Err(tr(app.lang, "至少输入一个 IP 地址", "Enter at least one IP address").into());
            }
            app.send(UiCommand::FakeIpLookup {
                instance,
                addresses: addrs,
            });
            Ok(())
        }
        PromptTarget::ExplainRouteHost { instance } => {
            if trimmed.is_empty() {
                return Err(tr(app.lang, "请输入域名或 IP[:端口]", "Enter host[:port]").into());
            }
            let (host, port) = parse_host_port(trimmed, 443)?;
            app.send(UiCommand::ExplainRoute {
                instance,
                request: astra_model::RouteRequest {
                    destination_ip: host.parse().ok(),
                    target: astra_model::Target { host, port },
                    network: astra_model::Network::Tcp,
                    inbound: astra_model::Inbound::Socks5,
                    process: None,
                },
            });
            Ok(())
        }
        PromptTarget::WorkspaceCustom { tab, key } => {
            app.last_prompt_value = Some((tab, key, raw.to_owned()));
            Ok(())
        }
    }
}

fn parse_host_port(input: &str, default_port: u16) -> Result<(String, u16), String> {
    if let Some(rest) = input.strip_prefix('[') {
        if let Some((host, after)) = rest.split_once(']') {
            let port = if let Some(p) = after.strip_prefix(':') {
                p.parse::<u16>().map_err(|_| "Invalid port".to_owned())?
            } else {
                default_port
            };
            return Ok((host.to_owned(), port));
        }
    }
    if input.matches(':').count() == 1 {
        if let Some((host, p)) = input.split_once(':') {
            let port = p.parse::<u16>().map_err(|_| "Invalid port".to_owned())?;
            return Ok((host.to_owned(), port));
        }
    }
    Ok((input.to_owned(), default_port))
}

pub fn handle_mouse(app: &mut AppState, mouse: MouseEvent, area: Rect) -> bool {
    if matches!(
        mouse.kind,
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
    ) {
        let up = matches!(mouse.kind, MouseEventKind::ScrollUp);
        let palette_max_idx = if let Some(ModalState::Palette { input, .. }) = &app.modal {
            let entries = palette_entries(app);
            filter_palette(&entries, &input.text).len().saturating_sub(1)
        } else {
            0
        };
        match app.modal.as_mut() {
            Some(ModalState::Help { scroll }) => {
                *scroll = if up {
                    scroll.saturating_sub(2)
                } else {
                    scroll.saturating_add(2)
                };
                return true;
            }
            Some(ModalState::Palette { selected, .. }) => {
                let cur = (*selected).min(palette_max_idx);
                *selected = if up {
                    cur.saturating_sub(1)
                } else {
                    cur.saturating_add(1).min(palette_max_idx)
                };
                return true;
            }
            Some(ModalState::TextEditor(ed)) => {
                if up {
                    ed.cursor_line = ed.cursor_line.saturating_sub(2);
                } else {
                    ed.cursor_line = ed
                        .cursor_line
                        .saturating_add(2)
                        .min(ed.lines.len().saturating_sub(1));
                }
                ed.clamp_col();
                let (vh, vw) = ed.view_size.get();
                ed.ensure_visible(vh, vw);
                return true;
            }
            _ => {}
        }
    }
    let MouseEventKind::Down(MouseButton::Left) = mouse.kind else {
        return false;
    };
    let Some(modal) = app.modal.clone() else {
        return false;
    };
    match modal {
        ModalState::Help { .. } => {
            let popup = centered_rect(area, 72, 78, 44, 12);
            if !rect_contains(popup, mouse.column, mouse.row) {
                app.modal = None;
                app.drain_queued_modal();
            }
            true
        }
        ModalState::Palette { input, selected } => {
            let popup = centered_rect(area, 70, 70, 44, 10);
            if !rect_contains(popup, mouse.column, mouse.row) {
                app.modal = None;
                app.drain_queued_modal();
                return true;
            }
            let list_y = popup.y.saturating_add(3);
            let list_bottom = popup.y.saturating_add(popup.height).saturating_sub(1);
            if mouse.row >= list_y && mouse.row < list_bottom {
                let row = (mouse.row - list_y) as usize;
                let view_rows = list_bottom.saturating_sub(list_y) as usize;
                let entries = palette_entries(app);
                let filtered = filter_palette(&entries, &input.text);
                let sel = selected.min(filtered.len().saturating_sub(1));
                let start = sel.saturating_sub(view_rows.saturating_sub(1));
                if let Some(entry) = filtered.get(start + row) {
                    app.modal = None;
                    execute_palette_action(app, entry.action.clone());
                    app.drain_queued_modal();
                }
            }
            true
        }
        ModalState::Confirm { on_confirm, .. } => {
            let popup = centered_rect(area, 58, 36, 42, 9);
            if !rect_contains(popup, mouse.column, mouse.row) {
                if let ConfirmAction::CancelElevation { instance, ticket } = on_confirm {
                    app.send(UiCommand::CancelElevation { instance, ticket });
                }
                app.modal = None;
                app.drain_queued_modal();
                return true;
            }
            let btn_row = popup.y.saturating_add(popup.height).saturating_sub(2);
            if mouse.row == btn_row {
                let rel_x = mouse.column.saturating_sub(popup.x + 1);
                if rel_x < 14 {
                    app.modal = None;
                    execute_confirm(app, on_confirm);
                    app.drain_queued_modal();
                } else if rel_x < 28 {
                    if let ConfirmAction::CancelElevation { instance, ticket } = on_confirm {
                        app.send(UiCommand::CancelElevation { instance, ticket });
                    }
                    app.modal = None;
                    app.drain_queued_modal();
                }
            }
            true
        }
        ModalState::InputPrompt { .. } => {
            let popup = centered_rect(area, 64, 34, 44, 8);
            if !rect_contains(popup, mouse.column, mouse.row) {
                app.modal = None;
                app.drain_queued_modal();
            }
            true
        }
        ModalState::TextEditor(_) => true,
        ModalState::UnixElevation(offer) => {
            let popup = centered_rect(area, 74, 42, 46, 10);
            if !rect_contains(popup, mouse.column, mouse.row) {
                app.send(UiCommand::CancelElevation {
                    instance: offer.instance,
                    ticket: offer.ticket,
                });
                app.modal = None;
                app.drain_queued_modal();
            }
            true
        }
    }
}

fn rect_contains(rect: Rect, col: u16, row: u16) -> bool {
    col >= rect.x
        && col < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}
