# One IDE vs OpenIDEA — side-by-side comparison (2026-12-20)

Both apps opened on the same Go project, windows tiled left (OpenIDEA) / right (One IDE),
driven with real keys and clicks. Each row: what OpenIDEA does → what One IDE does → fix.

## Main window
| Area | OpenIDEA | One IDE | Fix |
|---|---|---|---|
| Editor breadcrumb row | none inside the editor (path is in the status-bar nav bar) | Zed's toolbar row `main.go › func sum` + search/selection/filter icons above the code | hide the editor toolbar breadcrumbs by default (nav bar already shows the path) |
| Editor tabs | file-type icon + name + × close button, active tab boxed | name only | show file icons and close buttons on tabs |
| Code font size | smaller (13 px CSS) | visibly ~10% larger, taller lines | calibrate buffer font size / line height to match |
| Line numbers | dim, small; current line brighter | brighter, larger | dim line numbers via theme |
| Code vision | `1 usage` / `no usages` above declarations | none yet | in progress (code vision workstream) |
| Run gutter icon | green ▶ on `func main` | grey ▷ on line 1 and 17 | green run icon, only on runnable entries |
| Inspection widget | ✓ at the editor's top-right | none | later |
| Project tree header | "Project ▾" header; root shows path; External Libraries, Scratches, Database Consoles | no header; no extra roots | header + External Libraries in progress (workbench) |
| File icons | coloured Go gopher, go.mod icon, folder icons | monochrome link-style icons | colour file-type icons (needs coloured icon support) |
| Toolbar | project ▾, Version Control ▾ (no repo), hammer, config with Go icon, green Run, green Debug, ⋮, New Task (agent) ▾, Search, gear | project ▾, config, small play, debug, stop, search, gear | hammer, file icon, ⋮ in progress (workbench); green Run/Debug; "Version Control" widget when no repo |
| Left stripe | Project, Commit, Structure, ⋯ (more); bottom: Terminal, Problems, Git | Project, Git, Outline; bottom: Terminal, Debug | add Problems and a "more" overflow; Commit as its own stripe button |
| Right stripe | Notifications, AI, history | AI, Collab | add Notifications |
| Status bar right | `1:1`, indexing indicator, `LF`, `UTF-8`, `Vim`, `Tab (4)`, lock | `24:1 (n characters)`, `Tab`, `Go` | show LF and UTF-8 by default, `Tab (4)` with size, drop language name, cursor as `line:col` only |
| Status bar left | nav bar with folder/file icons | panel toggle, search, ⚡, ✓ icons then plain-text nav bar | icons in nav bar segments; move/remove the extra left icons |
| Islands | clearly separated rounded panels | subtle (user: fine for now) | — |
| Project tabs | several projects as tabs in one window | none | later |

## Search Everywhere
| OpenIDEA | One IDE | Fix |
|---|---|---|
| Tabs incl. **Endpoints**; selected tab is a boxed pill | no Endpoints; selected tab is blue text | pill style; Endpoints later |
| Search icon with history ▾ and "Type / to see commands" hint | plain field | add icon + hint |
| Empty query → **Recent Files** incl. current file | "No matches" | show recent files on empty query |
| One mixed ranked list, no group headers; kind icon (red `f` for func); name `sum()`; right column file / category (Agents, Debug, Window, Settings path); shortcuts inline | grouped with headers (Symbols / Actions); actions in Zed form `editor: submit diff review comment` | flat ranked list, kind icons, humanised action names with category column |
| Matching: contiguous / word-start; highlight as filled boxes | loose fuzzy (s…u…m anywhere) → noisy action matches; highlight as blue text | stricter matching for actions; box highlight |
| Settings and text matches appear in All | not in All | include settings + text results in All |

## Find in Files
| OpenIDEA | One IDE | Fix |
|---|---|---|
| Large popup (≈ window width, tall) | narrow, short | enlarge |
| File mask **checkbox + dropdown** (`*.go`), filter + pin icons | text input "Include: e.g. src/" | checkbox + recent masks dropdown; filter + pin |
| Query row: search icon, clear ×, newline toggle, Cc W .* | Cc W .* + extra icon | add icon, ×, newline toggle |
| Scope tabs: pill "In Project", Module, Directory, Scope | plain text In Project / Directory / Open Files | pill style; Module + Scope |
| Rows: snippet left, `main.go 10` right; no per-file groups | per-file group header, line numbers left | flat rows with file + line on the right |
| Preview: file-name header, whole file with green highlights | "Preview ⌥⌘P" toggles + "Actions… ⌘⇧A" | header with file name; drop extra controls |
| Footer: "Open results in new tab" checkbox, ⌘↵, "Open in Find Window" | none visible | add footer |

## Editor context menu
OpenIDEA's menu matches IntelliJ (Show Context Actions, Paste, Copy/Paste Special, Column Selection Mode, Find Usages ⌥F7, Go To, Folding, Rename ⇧F6, Refactor, Generate ⌘N, Go Generate File/Package, Run/Debug 'config', More Run/Debug, Send to Agent, Split Right, Open In, Local History, Git, Compare With…, Compare with Clipboard). In One IDE a synthetic right-click did not open the menu during this session (it extended the selection instead) — needs a manual check.

## Project widget
OpenIDEA: New Project…, Open…, Clone Repository…, Remote Development…, Open Projects, Recent Projects with coloured avatars. One IDE: Zed's recent-projects picker (search, Recent Projects, Open Local Folders, Open Remote Folder). In progress (workbench).
