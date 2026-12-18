# Fonts: OpenIDEA vs Zed (oneide)

## Summary (5 lines)

1. OpenIDEA UI font is Inter Variable (`--font-ui`); editor, console, terminal and monospace use JetBrains Mono Variable (`--font-mono`). Both are npm `@fontsource-variable` packages, not vendored in git.
2. Zed bundles IBM Plex Sans (UI, `.ZedSans`) and Lilex (editor, `.ZedMono`) under `assets/fonts/`; neither OpenIDEA font is bundled by Zed.
3. OpenIDEA sizes: UI 13px (`--fs-ui`), small 12px, tiny 11px, code/editor 13px (`--fs-code`), code line height 22px (`--lh-code`).
4. Zed defaults: `ui_font_size` 16, `buffer_font_size` 15, both weight 400 (`assets/settings/default.json`).
5. `crates/ide-fonts` (OpenIDEA) embeds and downloads no fonts; it only lists installed families for the font pickers (CoreText, DirectWrite, fontconfig).

## OpenIDEA (`/Users/sushank/openidea`)

| Font | Where used | File / source | Licence | Zed bundles it? |
|---|---|---|---|---|
| Inter Variable | UI (`--font-ui`: "Inter Variable", Inter, platform fonts, `--font-icons`) | npm `@fontsource-variable/inter` ^5.3.0 (`package.json:75`), woff2 subsets loaded by `src/styles/fonts.css` (latin, latin-ext, cyrillic). Not in git. | SIL OFL 1.1 (upstream; no LICENSE file in the repo, `node_modules` not installed) | No |
| JetBrains Mono Variable | Editor, console, terminal, every monospace preview (`--font-mono`: "JetBrains Mono", "JetBrains Mono Variable", ui-monospace, Menlo) | npm `@fontsource-variable/jetbrains-mono` ^5.3.0 (`package.json:76`), woff2 subsets in `src/styles/fonts.css`. Not in git. | SIL OFL 1.1 (upstream; no LICENSE file in the repo) | No |
| Windows UI Kana | Japanese kana fallback on Windows | `src/styles/tokens.css:18-28`, `local()` only (Yu Gothic UI, Meiryo UI). Not bundled. | Microsoft system font, not redistributed | No |
| Windows UI Bopomofo | Bopomofo fallback on Windows | `src/styles/tokens.css:30-40`, `local()` only (Microsoft JhengHei UI). Not bundled. | Microsoft system font, not redistributed | No |
| System UI font | Shortcut glyphs (`--font-keys`: -apple-system, BlinkMacSystemFont, Segoe UI Symbol, system-ui) and the UI fallback (`--ui-system-fonts`) | OS-provided | OS | No |
| Nerd Font (optional) | Agent task title icons (`--font-icons: sans-serif` placeholder) | Installed by user at runtime, not bundled | Varies | No |

Notes:
- `fonts.css` says there is no CJK subset in either package, so Korean and Chinese fall back to system fonts.
- `crates/ide-fonts/src/lib.rs` (and `Cargo.toml`) embeds nothing and downloads nothing. It reads installed families from CoreText (macOS), DirectWrite (Windows) and fontconfig (Linux/BSD).
- `DESIGN.md` lines 200-202 and 213 confirm: UI = Inter Variable, code = JetBrains Mono, key glyphs = system UI font.

### OpenIDEA sizes (`src/styles/tokens.css`)

| Token | Value | Use |
|---|---|---|
| `--fs-ui` | 13px | UI text (`--fs-chrome` follows it) |
| `--fs-small` | 12px | small UI text |
| `--fs-tiny` | 11px | tiny UI text |
| `--fs-code` | 13px | editor / code font size |
| `--lh-code` | 22px | editor / code line height |
| `--fs-input-large` | 15px | large input |
| `--fw-code` / `--fw-code-bold` | 400 / 700 | code weights (`tokens.css:14-15`) |

## Zed (`/Users/sushank/oneide`)

Bundled files (from `git ls-files assets/fonts`):

| Font | Files | Licence file | Used as | Default settings (`assets/settings/default.json`) |
|---|---|---|---|---|
| IBM Plex Sans | `assets/fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf`, `-Italic.ttf`, `-SemiBold.ttf`, `-SemiBoldItalic.ttf` | `assets/fonts/ibm-plex-sans/license.txt` (OFL, "Copyright 2017 IBM Corp.") | UI: `.ZedSans` maps to "IBM Plex Sans" (`crates/settings/src/content_into_gpui.rs:98`) | `ui_font_family": ".ZedSans"`, `ui_font_size": 16`, `ui_font_weight": 400` |
| Lilex | `assets/fonts/lilex/Lilex-Regular.ttf`, `-Bold.ttf`, `-Italic.ttf`, `-BoldItalic.ttf` | `assets/fonts/lilex/OFL.txt` (SIL OFL 1.1, "The Lilex Project Authors") | Editor: `.ZedMono` maps to "Lilex" (`content_into_gpui.rs:99`) | `buffer_font_family": ".ZedMono"`, `buffer_font_size": 15`, `buffer_font_weight": 400` |

Zed also loads `fonts/lilex/Lilex-Regular.ttf` directly (`crates/zed/src/zed.rs:6423`).

## Comparison

- Neither OpenIDEA UI font (Inter) nor editor font (JetBrains Mono) is in Zed's bundle. Zed uses IBM Plex Sans and Lilex.
- OpenIDEA's sizes are smaller than Zed's defaults: UI 13px vs 16px, editor 13px vs 15px. Line height 22px is an OpenIDEA token; Zed's `default.json` has `buffer_line_height` only as a commented example (line 54), so Zed's built-in default applies.
- If you wanted to match OpenIDEA's fonts in Zed, you would add Inter and JetBrains Mono files under `assets/fonts/` with their OFL texts. Nothing was changed in either repo.
