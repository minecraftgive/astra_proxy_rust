# Astra TUI v2 User Guide

Astra TUI v2 is a clean-sheet terminal workspace for managing Astra proxy (`Core`) and server (`Server`) instances, monitoring live traffic and DNS, testing and editing routing rules, managing configuration profiles, and inspecting live logs.

## Quick Launch

Run the client TUI or server-focused TUI from the repository root:

```powershell
# Default client TUI (opens Workspace 1: Control)
cargo run --bin astra-tui

# Server-focused TUI (opens Workspace 4: Profiles by default)
cargo run --bin astra-server-tui
```

### CLI Flags & Environment Variables

| Flag / Variable | Description |
| :--- | :--- |
| `--view <VIEW>` | Jump directly to a page on startup (`overview`/`dashboard`, `proxies`, `connections`, `dns`, `rules`, `profiles`, `nodes`, `settings`, `logs`, `tui-log`, `diagnostics`). |
| `--instance <NAME>` | Pre-select a named instance on startup. |
| `--core core\|server` | Set default instance kind (`core` for proxy client, `server` for server node). |
| `--lang en\|zh-CN\|zh-TW` | Override UI language (English, Simplified Chinese, Traditional Chinese). |
| `--manager` | Run the background manager daemon directly instead of launching the TUI. |
| `--silent` | Start the manager and configured `auto_start` instances headlessly without opening the TUI (startup errors are written to `<STATE_DIR>/startup.log`). |
| `--shutdown` | Stop all running managed instances and shut down the background manager. |
| `--state-dir <DIR>` | Override the state/socket/log directory (defaults to `~/.astra/tui`). |
| `--config-dir <DIR>` | Override the configuration directory (defaults to `~/.astra/config`; must be separate from `--state-dir`). |
| `--bin-dir <DIR>` | Override the directory containing `astra-core` / `astra-server-core` binaries. |
| `--endpoint <PATH>` | Connect to an already-running trusted local manager IPC endpoint. |
| `--here` | Run in the invoking terminal rather than spawning a new terminal window (Unix/macOS; automatic over SSH). |
| `--native-console` | Open a native console window (Windows). |
| `NO_COLOR` / `ASTRA_NO_COLOR` | Disable palette colors and start in high-contrast monochrome (`Mono`) mode. |

> **Safe Quit**: Pressing `q` or `Ctrl+C` exits only the TUI frontend. Running proxy/server cores stay alive under the background manager unless you trigger **Shutdown All** (`--shutdown` or via the Command Palette).

---

## Interface Layout

### 1. Global Header Bar (Top 2 Rows)

- **Row 1 — Runtime Bar**:
  - `ASTRA` badge and active instance selector (`●` running / `○` stopped; click to cycle instances).
  - For `Core` instances: clickable **Mode** segmented pill (`Rule` · `Global` · `Direct`) and quick toggle pills (`Sys` System Proxy, `TUN`, `LAN` Allow LAN).
  - Right-aligned live telemetry: egress interface, last exit probe latency/IP, live `↑` / `↓` throughput rates, and active connection count (`C:<count>`).
- **Row 2 — Workspace Navigation & Utilities**:
  - 6 clickable workspace tabs: `1 Control`, `2 Traffic`, `3 Routing`, `4 Profiles`, `5 Logs`, `6 Settings`.
  - Right-aligned clickable utility pills: **Language** (`简中` / `EN` / `繁中`), **Theme** (`Dark` / `Mono`), and **Help** (`?`).

### 2. Six Workspaces

| Tab | Workspace | Focus |
| :--- | :--- | :--- |
| `1` | **Control** (`控制`) | Active instance overview, proxy policy groups, node selection, and latency probing. |
| `2` | **Traffic** (`流量`) | Live connections, throughput history, connection inspector, DNS records, and Fake-IP lookup. |
| `3` | **Routing** (`路由`) | Routing rules table, rule-sets, `ExplainRoute` simulator, `.routing.toml` editing, and network diagnostics. |
| `4` | **Profiles** (`配置`) | Master-detail profile manager, node sources, subscriptions, YAML/share-link import, and TOML/`$EDITOR` editing. |
| `5` | **Logs** (`日志`) | Real-time log tailing, session switcher, TUI internal logs, level control, and keyword highlighting. |
| `6` | **Settings** (`设置`) | UI preferences (`ui-preferences.json`), language/theme/preferred terminal, runtime internals (`PID`, `boot_id`, reload generations), IPC API versions, paths, and notes. |

### 3. Footer Status Bar

Displays toast notifications (`✓` / `!`), active background operation spinner, core status (`● Core online` / `○ Stopped`), and context-sensitive shortcuts for the active workspace.

---

## Keybinding & Mouse Cheatsheet

### Global Keys

> Single-key global hotkeys (`1`–`6`, `m`, `s`, `t`, `l`, `:`, `?`, `q`) are bypassed whenever an inline filter/input or modal overlay is capturing text input. `Ctrl+C` always quits safely from any state.

| Key | Action |
| :--- | :--- |
| `1` .. `6` | Switch to Workspace 1–6 |
| `m` | Cycle proxy mode (`Rule` → `Global` → `Direct`) on running `Core` |
| `s` | Toggle **System Proxy** on running `Core` |
| `t` | Toggle **TUN** virtual interface on running `Core` (triggers `sudo` hand-off modal on Unix if elevation is needed) |
| `l` | Toggle **Allow LAN** on running `Core` |
| `:` or `Ctrl+P` | Open the searchable **Command Palette** |
| `?` | Open/close the **Keyboard & Mouse Help** cheatsheet |
| `q` or `Ctrl+C` | Quit TUI safely (managed instances keep running) |

### Modals & Built-in Editor

- **Command Palette (`:` / `Ctrl+P`)**: Type to filter commands, `↑`/`↓` to navigate, `Enter` or mouse click to execute, `Esc` to close.
- **Built-in TOML Editor (`e` in Profiles, `E` in Routing)**:
  - Note: in **3 Routing**, `e` opens the inline rule editor form and `E` opens raw `.routing.toml` in the built-in editor; in **4 Profiles**, `e` opens the built-in editor and `E` opens external `$EDITOR`.
  - Arrow keys, `Home`, `End`, `PgUp`, `PgDn` to navigate; `Tab` inserts 2 spaces.
  - `Ctrl+S` validates TOML syntax (`core.toml` / `.routing.toml` / `.nodes.toml`) and saves to the manager.
  - `Ctrl+E` hands off the current draft to your external `$EDITOR`.
  - `Esc` closes (press `Esc` twice to discard unsaved edits).
### Confirm & Input Prompts
- **Confirm & Input Prompts**: `y` / `Enter` confirms, `n` / `Esc` cancels, `Ctrl+U` clears input text.

### Workspace 1 · Control (`1`)

| Key / Mouse | Action |
| :--- | :--- |
| `Tab` / `BackTab` | Cycle focus between Instances, Proxy Groups, and Nodes |
| `↑` / `↓` / `←` / `→` / `h` / `j` / `k` / `g` / `G` | Navigate instances, groups, or nodes (`→` enters groups/nodes; `l` toggles global Allow LAN) |
| `Enter` / `Space` | Select highlighted node in policy group (or open Profiles when empty / start stopped Core) |
| `u` / `p` | Test latency for selected proxy group |
| `i` | Probe Exit IP & TCP handshake for selected node/group |
| `/` | Filter nodes inline (`Enter` keeps filter, `Esc` clears) |
| `c` | Reset/clear customized runtime relay chain (or view relay note) |
| `x` / `r` / `R` | Start/Stop (`x`), Reload (`r`), or Restart (`R`) active instance |
| `S` / `[` / `]` | Update subscriptions (`S`); cycle previous/next instance (`[` / `]`) |
| `F5` / `Ctrl+R` | Force immediate state refresh |
| Mouse | Click instance chips, group rows, node rows, or action pills; wheel scrolls lists |

### Workspace 2 · Traffic (`2`)

| Key / Mouse | Action |
| :--- | :--- |
| `v` / `Tab` | Switch between **Connections** and **DNS Queries** sub-views |
| `/` | Focus inline search filter (`Enter`/`Esc` exits focus, `Ctrl+U` clears) |
| `Space` | Pause/resume live snapshot (`LIVE` / `PAUSED`) for steady inspection |
| `o` | Cycle connection sort order (`Bytes ↓` → `Newest` → `Host A-Z`) |
| `Enter` | Toggle Connection / DNS Inspector drawer |
| `f` | Run Fake-IP reverse lookup (auto-fills IP when selected, or opens prompt) |
| `d` / `D` | Close selected connection (`d`) or confirm close all (`D`) |
| `R` | Refresh OS network state snapshot |
| Mouse | Click sub-view pills, toolbar controls, or table rows; wheel scrolls rows |

### Workspace 3 · Routing & Diagnostics (`3`)

| Key / Mouse | Action |
| :--- | :--- |
| `v` | Switch between **Routing & Rules** and **Network Diagnostics** sub-views |
| `Tab` / `BackTab` | Navigate simulator fields, controls, and rules/results table |
| `x` | Run `ExplainRoute` simulator (Rules) or launch `NetworkDiagnostics` probe (Diagnostics) |
| `f` / `p` / `n` / `i` | Focus target (`f`), process (`p`), cycle TCP/UDP (`n`), or cycle inbound (`i`) in simulator |
| `a` / `e` / `d` | Add rule (`a`), edit selected rule (`e`/`Enter`), or delete rule (`d`/`Delete`) |
| `K` / `J` / `Alt+↑` / `Alt+↓` | Reorder selected rule up or down while preserving TOML comments |
| `Space` / `o` | Toggle `direct_local` (`Space`) or edit `default_action` (`o`) |
| `Ctrl+S` / `r` / `E` | Save `.routing.toml` (`Ctrl+S`), reload (`r`), or open raw `TextEditorModal` (`E`) |
| `p` / `g` / `w` / `c` | In Diagnostics: cycle probe (`p`), egress (`g`), preset (`w`), or cancel task (`c`/`Esc`) |
| Mouse | Click sub-view pills, simulator/diagnostic controls, or rule rows; wheel scrolls |

### Workspace 4 · Profiles (`4`)

| Key / Mouse | Action |
| :--- | :--- |
| `↑` / `↓` / `j` / `k` / Wheel | Select profile (or node source when Sources pane is focused) |
| `Tab` / `h` / `←` / `→` | Switch focus between Profiles list and Node Sources list |
| `/` | Filter profiles by name, kind, state, or path (`Esc` clears) |
| `Enter` / `x` | Start stopped profile or stop running profile (in Sources pane, `Enter` opens selected `.nodes.toml`) |
| `r` / `R` | Reload config (`r`) / Restart instance (`R`) |
| `v` | Validate active profile configuration |
| `n` / `N` | Create a new `Core` (`n`) or `Server` (`N`) profile |
| `a` | Add an existing `.toml` config file via inline 2-step prompt (`Tab` switches `Core`/`Server`) |
| `i` / `I` | Import Mihomo YAML / subscription URL / share link into profile (`i`) or append nodes (`I`) |
| `S` | Update subscriptions for active `Core` profile |
| `d` | Cycle target document (`Core` → `Routing` → `Nodes`) |
| `e` / `E` | Edit target document in built-in editor (`e`) or external `$EDITOR` (`E`) |
| `c` / `p` | Clone config (`c`) or change config file path (`p`) |
| `X` | Extract inline `[[outbounds]]` from `core.toml` into companion `.nodes.toml` |
| `Delete` / `D` | Unregister profile (with confirmation modal) |
| Mouse | Click profile rows, document pills, node sources, or bottom Quick Action pills |

### Workspace 5 · Logs (`5`)

| Key / Mouse | Action |
| :--- | :--- |
| `T` | Toggle between active instance logs and **TUI internal logs** |
| `[` / `]` | Switch to older (`[`) or newer (`]`) log session |
| `L` | Cycle runtime log level (`Error` → `Warn` → `Info` → `Debug` → `Trace`) |
| `Space` | Toggle **LIVE** (auto-tail) vs **PAUSED** |
| `/` | Focus inline keyword filter with live match highlighting (`Enter` keeps filter, `Esc` clears) |
| `↑` / `↓` / `j` / `k` / `PgUp` / `PgDn` | Scroll log lines (scrolling up automatically pauses follow) |
| `g` / `Home` · `G` / `End` | Jump to oldest line (`g`) or jump to bottom and resume follow (`G`) |
| `y` | Copy selected (or latest) log line to clipboard |
| `C` | Clear local visible display offset cleanly |
| Mouse | Click toolbar pills or any log line to select; scroll wheel up/down in log body |

### Workspace 6 · Settings (`6`)

| Key / Mouse | Action |
| :--- | :--- |
| `Tab` / `BackTab` | Switch focus between **Preferences** and **Runtime & Internals** |
| `↑` / `↓` / `j` / `k` | Navigate preference fields or scroll technical runtime info |
| `g` / `c` | Cycle UI language (`简中` / `繁中` / `EN`) (`g`) or theme (`Dark` / `Mono`) (`c`) |
| `n` / `e` | Cycle discovered terminal (`n`) or edit preferred terminal ID inline (`e`) |
| `Ctrl+S` | Save language and preferred terminal to `ui-preferences.json` |
| `r` / `F5` / `Ctrl+R` | Refresh local/manager `ProgramInfo`, `StoragePaths`, and terminal discovery |
| `PgUp` / `PgDn` / `Home` / `End` | Scroll technical details pane (`PID`, `boot_id`, generations, IPC, paths, notes) |
| Mouse | Click preference pills, terminal selector, `Save` / `Refresh`, or scroll internals pane |

### Mouse Support Summary

- **Header**: Click active instance pill to cycle profiles, click `Rule` / `Global` / `Direct` or `Sys` / `TUN` / `LAN` toggles, click tabs `1..6`, or click `Lang` / `Theme` / `?`.
- **Lists & Tables**: Left-click to select items or trigger action pills; scroll wheel up/down to navigate lists or scroll logs.
- **Modals**: Click outside a modal dialog (except the text editor) to dismiss it, or click confirm/cancel buttons and command palette rows.
