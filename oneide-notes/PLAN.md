# Plan: a JetBrains-style IDE built on a Zed fork

Goal: keep Zed's engine (GPUI, editor, AI/agents, collaboration, remote dev, extensions) and add
OpenIDEA's look and its JetBrains-style IDE features, all in Rust, with no WebView.

Inputs on this machine:

- `~/zed` — upstream Zed, clean, at `76b8ab814f` (2026-10-14). 249 crates, ~1.76M lines of Rust.
- `~/openidea` — OpenIDEA. 50 backend crates `crates/ide-*` (~844k lines of Rust) plus a
  React/TypeScript frontend (~607k lines of app code, ~428k lines of tests).

## Key facts that shape the plan

1. **The OpenIDEA backend can be reused as is.** The `ide-*` crates don't depend on Tauri. The only
   tie is `specta` derives (40 crates) for TypeScript bindings, and those can be dropped or put
   behind a feature. They run on tokio; Zed already has `gpui_tokio` to bridge into GPUI's executor.
2. **The OpenIDEA frontend has to be rewritten, not ported.** Each TSX view becomes a GPUI view in
   Rust. The behaviour (what each feature does) is already defined by the TS code and its tests, so
   that code is the spec.
3. **Zed already has the extension points we need.** `workspace::Panel` (icon, tooltip, toggle
   action, dock position Left/Bottom/Right), `StatusBar`, `title_bar`, `settings_ui`, `debugger_ui`,
   `tasks_ui`, `git_ui`, `outline_panel`, `repl`, `terminal_view`, and a ready-made JetBrains keymap
   (`assets/keymaps/macos/jetbrains.json`).
4. **Licensing.**
   - Zed's app crates are GPL-3.0, so the fork is distributed under GPL-3.0.
   - OpenIDEA is Apache-2.0, which is compatible with GPL-3.0. Keep its LICENSE and NOTICE and the
     copyright headers.
   - GPUI and some other crates are Apache-2.0.
   - The fork needs its **own name, icon and update server**: the Zed name and logo are trademarks.
   - Zed's hosted services (sign-in, Zed's AI models, collaboration servers) belong to Zed
     Industries. Use your own API keys and model providers, and self-host `crates/collab`
     (check its licence) or turn collaboration off.

## Architecture

```
fork/
  crates/            <- upstream Zed crates (patch as little as possible)
  crates/ide-*/      <- OpenIDEA backend crates (vendored, specta made optional)
  crates/islands_theme/   <- theme + fonts + icons from OpenIDEA
  crates/tool_stripes/    <- JetBrains tool window stripes (restyled dock buttons)
  crates/main_toolbar/    <- run config widget, VCS widget, Search Everywhere
  crates/run_ui/          <- run configurations + Run tool window (on ide-run)
  crates/database_ui/     <- Database tool window + data grid (on ide-db)
  crates/vcs_ui_plus/     <- Commit window, Log graph, shelves, 3-way merge (on ide-vcs)
  crates/http_client_ui/, services_ui/, profiler_ui/, ...
```

Rule: **new behaviour goes in new crates**. Patches to upstream crates stay small and are grouped
together, so pulling in upstream Zed stays a routine merge.

## Phases

### Phase 0: Setup (about 1 week)
- Fork `zed-industries/zed` to your GitHub. Work on a `main` branch and pull upstream weekly.
- Build and run the fork unchanged (`cargo run`). Record baseline startup time, memory and typing
  latency.
- Rebrand: app name, bundle id, icon, data directory, release channel, update URL. Turn off
  telemetry and Zed sign-in by default.
- Vendor the OpenIDEA crates into the workspace, make `specta` optional, and get
  `cargo check --workspace` to pass. Expect version conflicts (tree-sitter, lsp-types, tokio
  features) and settle them here.

### Phase 1: Look and feel, Islands (about 3–4 weeks)
- **Theme:** generate Islands Light and Islands Dark Zed themes from
  `openidea/src/styles/tokens.css` with a script, so the tokens stay the single source.
- **Fonts:** bundle the same UI and editor fonts OpenIDEA uses (`ide-fonts`) and match line
  height and letter spacing.
- **Icons:** import OpenIDEA's SVG set (`src/ui/icons.tsx`) as GPUI icons.
- **Islands layout:** a grey frame with rounded content islands for the editor area, the docks and
  the panels (gaps and corner radius in `workspace` / `pane_group` rendering).
- **Check:** screenshot-diff tests comparing the same screens with OpenIDEA, in Light and Dark.

### Phase 2: Workspace chrome (about 3–4 weeks)
Order: (1) Search Everywhere + Find Action and the IntelliJ keymap, (2) tool window stripes,
(3) main toolbar, (4) status bar. Then Phase 3a (code navigation) starts.
- **Tool window stripes:** vertical icon bars on the left and right edges and along the bottom,
  replacing Zed's status-bar dock buttons. Drag a button to move its panel to another stripe;
  numbered shortcuts (⌘1 Project, ⌘9 Git and so on).
- **Main toolbar** in `title_bar`:
  - project widget
  - VCS branch widget
  - run configuration dropdown with Run, Debug and Stop
  - Search Everywhere and settings
- **Status bar:**
  - background tasks / indexing progress
  - line:column, line separator, encoding, indent
  - language server status
  - Git branch, read-only lock
- **IntelliJ keymap as the default.** Start from Zed's `jetbrains.json` and fill gaps from
  `openidea/src/platform/keymaps/`.
- **Search Everywhere** (double ⇧) with All / Classes / Files / Symbols / Actions tabs, and Find
  Action (⌘⇧A), built on Zed's `picker`, `file_finder`, `project_symbols` and `command_palette`.

### Phase 3: IDE features, in priority order (about 6–12 months in total)

Each feature combines an OpenIDEA backend crate with a new GPUI view. Order goes by user value and
by how independent the feature is.

**Phase 3a — code navigation, first (requested by the user, 2026-12-18).** These come before the
table below, right after Phase 2's Search Everywhere:

| # | Feature | How |
|---|---------|-----|
| A1 | Find Usages popup: "Usages of X — N found", scope picker (Project Files / All), file + line + highlighted snippet rows, live code preview below the list, open-in-tool-window button | LSP `textDocument/references` (Zed already queries it); new picker-style popup in GPUI |
| A2 | Gutter implementation markers: "I↓" (has implementations) and "I↑" (implements / overrides), click → popup of targets | LSP `textDocument/implementation` + `typeHierarchy`; gopls supports both. Computed lazily for visible lines |
| A3 | Inline code vision above declarations: "N usages · N implementations · author date" | references/implementation counts (cached, recomputed on save), git blame for author/date (Zed has blame) |
| A4 | External Libraries in the project tree: SDK node (e.g. "< Go SDK 1.27.4 >") and dependency node (Go Modules, Cargo crates, npm, Maven/Gradle jars) listing each library@version, browsable and searchable like project files | per-language providers: `go list -m -json all` + GOMODCACHE, `cargo metadata`, node_modules, Maven/Gradle classpath (OpenIDEA's `ide-build`/`ide-sdk` have these resolvers); new nodes in Zed's project panel |

| # | Feature | Backend (reuse) | Zed today | Work |
|---|---------|-----------------|-----------|------|
| 1 | Run configurations + Run tool window (console, test tree) | `ide-run`, `ide-build`, `ide-coverage` | tasks, no run configs | New `run_ui`; map run configs onto Zed tasks and the debugger |
| 2 | Debugger at JetBrains depth (frames, variables, watches, inline values) | `ide-dap`, `ide-jdwp` | `debugger_ui` (good) | Extend Zed's version; restyle |
| 3 | VCS: Commit window with changelists, Git Log graph, shelves, 3-way merge, gutter blame | `ide-vcs` | `git_ui` (basic) | New `vcs_ui_plus` |
| 4 | Database client: connections, schema tree, console, data grid | `ide-db`, `java/jdbc-bridge` | none | New `database_ui`; build a fast GPUI grid |
| 5 | Structure tool window + popup, gutter markers (implements/overrides, run icons) | `ide-index`, `ide-lsp` | `outline_panel` | Extend |
| 6 | Settings dialog as a tree (Appearance, Keymap, Editor, Languages & Frameworks, Tools) | `ide-workspace` settings | `settings_ui` (pages) | Restyle as a tree; add OpenIDEA pages |
| 7 | Java tooling: JDT LS extensions, Lombok, Maven/Gradle sync | `ide-sdk`, `ide-tools`, `java/*` | Java via extension | Integrate as a built-in |
| 8 | HTTP client (`.http` files) | `ide-http` | none | New view |
| 9 | Services (Docker, processes) | `ide-docker`, `ide-run` | none | New tool window |
| 10 | Profiler, heap viewer | `ide-profiler`, `ide-heap` | none | New views |
| 11 | Notebook, Python console, packages | `ide-notebook` | `repl` | Merge into Zed's repl |
| 12 | .NET / NuGet, Android / Logcat, Unity, Flutter | `ide-*` per platform | none | Later |
| 13 | TODO, scratch files, templates, coverage gutter | various | partial | Small ports |

### Phase 4: AI and overlap decisions

Ship one version of each overlapping feature:

| Area | Keep | Port from the other |
|------|------|---------------------|
| Agent panel, agentic editing, edit predictions | Zed | OpenIDEA agent automations, extra tools |
| External agents (via ACP) | Zed | — |
| MCP servers | Zed (`context_server`) | OpenIDEA `ide-mcp` extras if any |
| Collaboration (shared projects, calls) | Zed | — |
| Remote development | Zed (`remote_server`) | OpenIDEA SSH configs UI |
| Terminal | Zed (`terminal_view`, alacritty) | JetBrains tab/toolbar styling |
| Extensions / plugins | Zed WASM extensions | OpenIDEA `wit/` plugin ideas, if needed |
| Vim | Zed | — |

### Phase 5: Hardening (ongoing)
- Pixel parity: screenshot-diff tests against OpenIDEA for every ported screen, on macOS, Linux and
  Windows.
- Performance: keep Zed's budgets for startup, typing and scrolling; port OpenIDEA's
  `perf/budgets.json` scenarios.
- Accessibility and IME: test Chinese and Japanese input and VoiceOver on every new view.
- Upstream sync: merge upstream Zed weekly; CI fails if a patch to an upstream crate grows past an
  agreed size.

## First milestone (proof of concept, about 4–6 weeks)

The fork builds and runs under its own name, with:
1. the Islands Light and Dark themes, fonts and icons applied
2. tool window stripes and the main toolbar
3. **one** ported feature end to end: the **Database tool window** on `ide-db`, because Zed has
   nothing like it and it covers the hardest UI piece (a large data grid)
4. screenshot comparison with OpenIDEA for those screens

If that looks and feels right, continue with Phase 3 in order. If the grid or the stripes turn out
to be too costly in GPUI, re-plan before investing more.

## Risks

- **Size:** this is a multi-month to multi-year effort. Zed moves fast, and conflicts grow with
  every upstream patch.
- **Dependency conflicts** between the two workspaces (tree-sitter grammars, lsp-types, tokio).
- **GPUI** is built for Zed's needs: thin docs and API churn. Some widgets (a data grid,
  tree tables) must be built from scratch.
- **Licensing and branding:** GPL-3.0 for the whole app; no Zed name or logo; your own services.
- **Pixel-perfect** parity needs font-rendering tuning per platform.
