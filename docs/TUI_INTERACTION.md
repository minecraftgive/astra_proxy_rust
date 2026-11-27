# TUI interaction and status

The eight main pages share a region focus model (`Main`, `Secondary`, `Controls`, `Tasks`). `Tab` / `Shift-Tab` change focus regions within the page; arrows select within the region and `Enter` activates the focused item. **7 Profiles** presents a unified list of Core (`[C]`) and Server (`[S]`) profiles; browsing rows in Profiles does not change the active configuration until `Enter` activates a profile.

| Key | Action |
| --- | --- |
| Ctrl-K / F2 / : | Command palette (`:` outside text inputs) |
| F1 / ? | Keyboard help |
| 1–8 | Change pages directly outside text input |
| ↑↓ / hjkl, gg / G, Ctrl-D / Ctrl-U | Navigate lists, fold/expand (`h`/`l`), jump to top/bottom, and scroll; editor also supports `zc`/`zo`/`zM`/`zR` folds |
| /, F3 / Shift-F3 | Find / search, next / previous match |
| c | Connect or disconnect (start / stop) the active or selected profile from any page, including editor browse mode |
| r / R | Hot reload / restart |
| 6 | Switch to Logs (also available via `1–8`; `L` is not used on Overview/Profiles) |
| Ctrl-S, Ctrl-Z / Ctrl-Y | Save and apply, undo / redo |
| Space | Pause the connection/log display, or toggle a focused control |
| F6, F7 | Tasks status, TUI log |
| Esc | Single `Esc` exits editor browse mode (retaining in-session draft) or closes an overlay/palette |
| Ctrl-C, q in browse mode | Close this interface (prompts `y` save / `n` discard / `Esc` cancel if unsaved drafts exist; cores keep running) |

In **7 Profiles**, `[C]` and `[S]` badges distinguish Core and Server instances in one unified list: `Enter` activates the selected profile, `e` edits its configuration, `o` changes/binds its config path, `c` starts/stops it, `r` reloads, `R` restarts, `n` creates a new profile, and `d` deletes its registration (preserving the config file). There is no separate `Ctrl-P`/`p` configuration chooser, no Core/Server tab switcher, and no action menu popup on `Enter`. Low-frequency operations (such as copying configs, force-starting, or changing capture log level) live in the `Ctrl-K` / `F2` command palette.

Confirmation dialogs use single-key `y` (confirm) and `n` / `Esc` (cancel), with `Enter` safely defaulting to Cancel. Legacy `Ctrl-PgUp`/`Ctrl-PgDn` and `Tabs` page-cycling, `Ctrl-F`, and `Q`/`0` hints have been removed; common and iconic Vim bindings (`hjkl`, `gg`/`G`, `Ctrl-D`/`Ctrl-U`, `:`, `zc`/`zo`/`zM`/`zR`) remain always active outside text inputs without requiring a settings toggle. Cross-launch `ui-session.json` persistence and the full-screen `Paused` error recovery screen have also been removed: unsaved drafts live in memory for the current TUI session (with quit confirmation on unsaved drafts), field validation errors render inline inside the editor input, and save errors render in an editor error banner. Source files use optimistic concurrency checks via single-RPC `SaveConfig` (and `SaveRouting` for companion `.routing.toml` files): an external edit is never silently overwritten (conflicts prompt `o` overwrite / `l` reload).

In the **7 Profiles** (`core.toml`) node editor, `v` selects the current node and `V` selects all or clears
the selection. `Ctrl-E` exports selected nodes as TOML; `Ctrl-Shift-E` exports
share links. Both offer **File or folder** and **Clipboard**, also available in
the F2 command palette. Node file exports default to the current user's Documents
folder (including redirected Windows Documents folders); the path can be edited.
Relative export paths are resolved from that folder. File exports create missing parent directories and keep
existing files intact. A directory (or a path without a filename extension) uses
`nodes.toml` or `nodes.txt`; supply a full filename to choose another name.

`Ctrl-I` accepts node files, pasted TOML/YAML, or multiple share links (in **5 Rules**, the interactive rule editor `Client::rule_editor` backed by `<name>.routing.toml` edits routing rules, rule sets, and GeoIP/GeoSite independently of `core.toml`: `n` add, `Enter` edit, `d` delete, `K`/`J` and `v`/`V`/`m` reorder, `e` toggle rule set, `r` rename rule set, `/` search, `t`/`Ctrl-T` test route, `Ctrl-O`/`Ctrl-I`/`Ctrl-E` import/export rules or `.routing.toml`/Mihomo YAML, and `Ctrl-S` saves `<name>.routing.toml` & hot-reloads `astra-core` without touching `core.toml`). Multiple
file paths can be pasted together, quoting paths that contain spaces. Review the
node list before importing: Space selects a row, `a` selects all or clears, Enter
imports, and Esc cancels. Only selected nodes are appended to the draft; save
with `Ctrl-S`. Imports remain undoable, and export selection clears after edits
so it cannot silently point at changed nodes.

Starting a profile uses `Command::Start` returning **`StartOutcome`** (merging `PrepareConfig`, `Start`, and `StaleSession`). If a stopped Core or Server profile has an unrecoverable previous session (`StartOutcome::StaleSession`), the TUI immediately prompts `Force start? (y/n)` (`Enter` safely cancels). Confirming discards old session markers and identity records for the profile and starts a replacement; normal Start retains its safety checks, never kills a PID from an unverified record, and an active or inaccessible OS endpoint may still prevent replacement.

Pause freezes a view, not the collectors. Logs tail local session files under `<state_dir>/logs/<instance>/` directly; runtime health outcomes and core state are queried directly via `astra-core` control IPC (`astra-ipc::control`). Resume shows the
latest state without replaying intermediate frames. A missing connection remains
an unavailable selection instead of selecting its neighbor. The bounded runtime
list is a sample, not a complete list of active connections.

## Runtime freshness and version matching

F6 shows active and recent bounded background task records in the current
`astra-tui --manager` (or `astra-server-tui --manager`) daemon session (there is no separate `astra-manager` executable). Each mutating request has an operation ID; repeating
that ID observes the same bounded in-memory outcome instead of starting a
duplicate execution. After an unknown or partial result, refresh status before
retrying. Runtime queries go directly to `astra-core` control IPC (`astra-ipc::control`), remaining responsive while mutations
proceed.

Runtime data carries the core's boot identity, sample sequence, and source time.
Repeated cached samples do not add zero-speed points. Partial or stale samples
are explicitly marked; management connections require matching `v2::VERSION == 6`
and `build_id`.

## Settings information

Settings opens with read-only program information above the preferences. The
local TUI build and system are labeled separately from the selected management
node. Build timestamps are UTC; platform support describes implementation support,
while TUN, system proxy and LAN indicators reflect fresh runtime samples. Missing
or stale runtime data is shown as unknown. A failed metadata refresh retains the
previous information with a cache warning.

Use `Page Up` / `Page Down` or the mouse wheel to scroll the information and
preferences, `Home` to return to the top, and `r` to refresh node information.
Arrow keys still select and change preferences, keeping the selected row visible.

## Motion

The command palette offers **Motion: normal**, **Motion: reduced**, and
**Motion: off**, persisted per interface session. Normal uses interruptible focus
and page indicators, row reveals for overlays, and real-sample chart emphasis.
Input takes effect on the first frame. Reduced and Off use immediate geometry
and static waiting indicators.

Normal is capped at 30 fps locally and 15 fps when `SSH_CONNECTION` or `SSH_TTY`
is present. Core sampling and IPC requests are independent of drawing. Idle
frames are not rendered, and `NO_COLOR` disables color without changing motion.
External editors and terminal elevation receive terminal input after the TUI
releases its event stream.
