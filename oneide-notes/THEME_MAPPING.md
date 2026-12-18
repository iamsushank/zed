# Islands theme mapping

Source: /Users/sushank/openidea/src/styles/tokens.css (`:root` = Islands Dark, `:root[data-theme="light"]` overlaid on shared `:root` blocks = Islands Light). Hex values are 8-digit RRGGBBAA as emitted in islands.json. Token names are CSS custom properties; `var()` and `color-mix()` were resolved by script.

| Zed key | OpenIDEA token | Light | Dark |
|---|---|---|---|
| `border` | --border-strong | `#d1d3d9ff` | `#40434aff` |
| `border.variant` | --border | `#e9eaeeff` | `#26282cff` |
| `border.focused` | --accent | `#3871e1ff` | `#3871e1ff` |
| `border.selected` | --border-tab-selected | `#a7c5ffff` | `#2e4d89ff` |
| `border.transparent` | transparent | `#00000000` | `#00000000` |
| `border.disabled` | --border | `#e9eaeeff` | `#26282cff` |
| `elevated_surface.background` | --bg-popup | `#ffffffff` | `#26282cff` |
| `surface.background` | --bg-elev | `#f7f8f9ff` | `#212326ff` |
| `background` | --bg-frame | `#e9eaeeff` | `#26282cff` |
| `element.background` | --bg-field | `#ffffffff` | `#191a1cff` |
| `element.hover` | --bg-hover | `#edededff` | `#2e2f30ff` |
| `element.active` | --bg-toolbar-pressed | `#00000020` | `#ffffff29` |
| `element.selected` | --bg-selected | `#d0dffeff` | `#2a4371ff` |
| `element.disabled` | --bg-elev | `#f7f8f9ff` | `#212326ff` |
| `drop_target.background` | --bg-selected-strong @alpha 0.5 | `#bdd3ff80` | `#2e4d8980` |
| `ghost_element.background` | transparent | `#00000000` | `#00000000` |
| `ghost_element.hover` | --bg-toolbar-hover | `#00000012` | `#ffffff17` |
| `ghost_element.active` | --bg-toolbar-pressed | `#00000020` | `#ffffff29` |
| `ghost_element.selected` | --bg-tree-selected | `#d0dffeff` | `#2a4371ff` |
| `ghost_element.disabled` | transparent | `#00000000` | `#00000000` |
| `text` | --fg | `#000000ff` | `#d1d3d9ff` |
| `text.muted` | --fg-secondary | `#5f6269ff` | `#9fa2a8ff` |
| `text.placeholder` | --fg-muted | `#6c707eff` | `#8c8f95ff` |
| `text.disabled` | --fg-faint | `#9fa2a8ff` | `#5f6269ff` |
| `text.accent` | --link | `#2f5eb9ff` | `#71a1feff` |
| `icon` | --fg-icon | `#6c707eff` | `#ced0d6ff` |
| `icon.muted` | --fg-muted | `#6c707eff` | `#8c8f95ff` |
| `icon.disabled` | --fg-faint | `#9fa2a8ff` | `#5f6269ff` |
| `icon.placeholder` | --fg-muted | `#6c707eff` | `#8c8f95ff` |
| `icon.accent` | --link | `#2f5eb9ff` | `#71a1feff` |
| `status_bar.background` | --bg-frame | `#e9eaeeff` | `#26282cff` |
| `title_bar.background` | --bg-frame | `#e9eaeeff` | `#26282cff` |
| `title_bar.inactive_background` | --bg-frame | `#e9eaeeff` | `#26282cff` |
| `toolbar.background` | --bg-island | `#ffffffff` | `#191a1cff` |
| `tab_bar.background` | --bg-frame | `#e9eaeeff` | `#26282cff` |
| `tab.inactive_background` | --bg-frame | `#e9eaeeff` | `#26282cff` |
| `tab.active_background` | --bg-island | `#ffffffff` | `#191a1cff` |
| `search.match_background` | --bg-search-match (dark: alpha 0.4/0.6) | `#fee6b1ff` | `#ba975266` |
| `search.active_match_background` | --bg-search-match-current (dark: alpha 0.4/0.6) | `#fcd47eff` | `#f2c55c99` |
| `panel.background` | --bg-island | `#ffffffff` | `#191a1cff` |
| `panel.focused_border` | (none: null, as one.json) | `null` | `null` |
| `pane.focused_border` | (none: null, as one.json) | `null` | `null` |
| `scrollbar.thumb.background` | --scrollbar-thumb | `#00000033` | `#ffffff33` |
| `scrollbar.thumb.hover_background` | --scrollbar-thumb-hover | `#00000080` | `#ffffff59` |
| `scrollbar.thumb.border` | transparent | `#00000000` | `#00000000` |
| `scrollbar.track.background` | transparent | `#00000000` | `#00000000` |
| `scrollbar.track.border` | transparent | `#00000000` | `#00000000` |
| `editor.foreground` | --fg-editor | `#080808ff` | `#bcbec4ff` |
| `editor.background` | --bg-editor | `#ffffffff` | `#191a1cff` |
| `editor.gutter.background` | --bg-editor-gutter | `#ffffffff` | `#191a1cff` |
| `editor.subheader.background` | --bg-elev | `#f7f8f9ff` | `#212326ff` |
| `editor.active_line.background` | --bg-current-line | `#f5f8feff` | `#1f2024ff` |
| `editor.highlighted_line.background` | --bg-tab-selected | `#e3ebfeff` | `#233558ff` |
| `editor.line_number` | --fg-line-number | `#aeb3c2ff` | `#4b5059ff` |
| `editor.active_line_number` | --fg-line-number-current | `#767a8aff` | `#a1a3abff` |
| `editor.hover_line_number` | --fg-line-number-current | `#767a8aff` | `#a1a3abff` |
| `editor.invisible` | --fg-whitespace | `#b5b7bdff` | `#6f737aff` |
| `editor.wrap_guide` | --border-right-margin | `#ebecf0ff` | `#323438ff` |
| `editor.active_wrap_guide` | --border-indent-guide-active | `#aeb3c2ff` | `#4e5157ff` |
| `editor.document_highlight.read_background` | --bg-identifier-under-caret | `#edebfcff` | `#373b39ff` |
| `editor.document_highlight.write_background` | --bg-identifier-under-caret-write | `#fce8f4ff` | `#402f33ff` |
| `terminal.background` | --bg-console | `#ffffffff` | `#191a1cff` |
| `terminal.foreground` | --fg-editor | `#080808ff` | `#bcbec4ff` |
| `terminal.bright_foreground` | --fg-strong | `#000000ff` | `#dfe1e5ff` |
| `terminal.dim_foreground` | --fg-muted | `#6c707eff` | `#8c8f95ff` |
| `terminal.ansi.black` | --terminal-ansi-black | `#000000ff` | `#000000ff` |
| `terminal.ansi.bright_black` | --terminal-ansi-bright-black | `#6c707eff` | `#4e5157ff` |
| `terminal.ansi.dim_black` | derived: --terminal-ansi-black 62% over --bg-console (no token) | `#616161ff` | `#0a0a0bff` |
| `terminal.ansi.red` | --terminal-ansi-red | `#c93645ff` | `#f27481ff` |
| `terminal.ansi.bright_red` | --terminal-ansi-bright-red | `#ff5462ff` | `#ff6b7aff` |
| `terminal.ansi.dim_red` | derived: --terminal-ansi-red 62% over --bg-console (no token) | `#de828cff` | `#a0525bff` |
| `terminal.ansi.green` | --terminal-ansi-green | `#357d1fff` | `#6bcc62ff` |
| `terminal.ansi.bright_green` | --terminal-ansi-bright-green | `#3dcc3dff` | `#67ff59ff` |
| `terminal.ansi.dim_green` | derived: --terminal-ansi-green 62% over --bg-console (no token) | `#82ae74ff` | `#4c8847ff` |
| `terminal.ansi.yellow` | --terminal-ansi-yellow | `#b2a400ff` | `#e0ce70ff` |
| `terminal.ansi.bright_yellow` | --terminal-ansi-bright-yellow | `#d4bb00ff` | `#ffec1aff` |
| `terminal.ansi.dim_yellow` | derived: --terminal-ansi-yellow 62% over --bg-console (no token) | `#cfc761ff` | `#948a50ff` |
| `terminal.ansi.blue` | --terminal-ansi-blue | `#225cd6ff` | `#5594faff` |
| `terminal.ansi.bright_blue` | --terminal-ansi-bright-blue | `#009dffff` | `#3399ffff` |
| `terminal.ansi.dim_blue` | derived: --terminal-ansi-blue 62% over --bg-console (no token) | `#769ae6ff` | `#3e66a6ff` |
| `terminal.ansi.magenta` | --terminal-ansi-magenta | `#6e32e5ff` | `#c092faff` |
| `terminal.ansi.bright_magenta` | --terminal-ansi-bright-magenta | `#d659ffff` | `#d970ffff` |
| `terminal.ansi.dim_magenta` | derived: --terminal-ansi-magenta 62% over --bg-console (no token) | `#a580efff` | `#8164a6ff` |
| `terminal.ansi.cyan` | --terminal-ansi-cyan | `#007a80ff` | `#47ccbdff` |
| `terminal.ansi.bright_cyan` | --terminal-ansi-bright-cyan | `#31c4b3ff` | `#40ffe9ff` |
| `terminal.ansi.dim_cyan` | derived: --terminal-ansi-cyan 62% over --bg-console (no token) | `#61adb0ff` | `#368880ff` |
| `terminal.ansi.white` | --terminal-ansi-white | `#bec0c5ff` | `#ced0d6ff` |
| `terminal.ansi.bright_white` | --terminal-ansi-bright-white | `#d2d4d9ff` | `#ffffffff` |
| `terminal.ansi.dim_white` | derived: --terminal-ansi-white 62% over --bg-console (no token) | `#d7d8dbff` | `#898b8fff` |
| `link_text.hover` | --link-hover | `#2e4d89ff` | `#92b7ffff` |
| `version_control.added` | --vcs-added | `#067d17ff` | `#73bd79ff` |
| `version_control.modified` | --vcs-modified | `#0033b3ff` | `#70aeffff` |
| `version_control.deleted` | --vcs-deleted | `#6c707eff` | `#6f737aff` |
| `version_control.word_added` | --diff-inserted-stripe | `#aadeaaff` | `#447152ff` |
| `version_control.word_deleted` | --diff-conflict-stripe | `#ffc8bdff` | `#8f5247ff` |
| `version_control.conflict_marker.ours` | --diff-inserted | `#bee6beff` | `#294436ff` |
| `version_control.conflict_marker.theirs` | --diff-modified | `#c2d8f2ff` | `#385570ff` |
| `conflict` | --vcs-conflict | `#de1b2eff` | `#de6a66ff` |
| `conflict.background` | --bg-feedback-error | `#fff6f5ff` | `#56272bff` |
| `conflict.border` | --border-feedback-error | `#ffc4c5ff` | `#80383eff` |
| `created` | --vcs-added | `#067d17ff` | `#73bd79ff` |
| `created.background` | --bg-feedback-success | `#f5faf3ff` | `#203b2aff` |
| `created.border` | --border-feedback-success | `#bbdbc2ff` | `#29583cff` |
| `deleted` | --danger | `#c54e58ff` | `#f57e84ff` |
| `deleted.background` | --bg-feedback-error | `#fff6f5ff` | `#56272bff` |
| `deleted.border` | --border-feedback-error | `#ffc4c5ff` | `#80383eff` |
| `error` | --danger | `#c54e58ff` | `#f57e84ff` |
| `error.background` | --bg-feedback-error | `#fff6f5ff` | `#56272bff` |
| `error.border` | --border-feedback-error | `#ffc4c5ff` | `#80383eff` |
| `hidden` | --fg-faint | `#9fa2a8ff` | `#5f6269ff` |
| `hidden.background` | --bg-frame | `#e9eaeeff` | `#26282cff` |
| `hidden.border` | --border | `#e9eaeeff` | `#26282cff` |
| `hint` | --fg-inlay | `#73767cff` | `#868a91ff` |
| `hint.background` | --bg-inlay | `#00000012` | `#393b40ff` |
| `hint.border` | --border | `#e9eaeeff` | `#26282cff` |
| `ignored` | --fg-subtle | `#73767cff` | `#73767cff` |
| `ignored.background` | --bg-frame | `#e9eaeeff` | `#26282cff` |
| `ignored.border` | --border-strong | `#d1d3d9ff` | `#40434aff` |
| `info` | --info | `#3871e1ff` | `#548af7ff` |
| `info.background` | --bg-feedback-info | `#f7f8ffff` | `#233558ff` |
| `info.border` | --border-feedback-info | `#bdd3ffff` | `#2e4d89ff` |
| `modified` | --vcs-modified | `#0033b3ff` | `#70aeffff` |
| `modified.background` | --bg-feedback-info | `#f7f8ffff` | `#233558ff` |
| `modified.border` | --border-feedback-info | `#bdd3ffff` | `#2e4d89ff` |
| `predictive` | --fg-faint | `#9fa2a8ff` | `#5f6269ff` |
| `predictive.background` | --bg-inlay | `#00000012` | `#393b40ff` |
| `predictive.border` | --border | `#e9eaeeff` | `#26282cff` |
| `renamed` | --link | `#2f5eb9ff` | `#71a1feff` |
| `renamed.background` | --bg-feedback-info | `#f7f8ffff` | `#233558ff` |
| `renamed.border` | --border-feedback-info | `#bdd3ffff` | `#2e4d89ff` |
| `success` | --success | `#338555ff` | `#6db083ff` |
| `success.background` | --bg-feedback-success | `#f5faf3ff` | `#203b2aff` |
| `success.border` | --border-feedback-success | `#bbdbc2ff` | `#29583cff` |
| `unreachable` | --fg-unused | `#8c8c8cff` | `#6f737aff` |
| `unreachable.background` | --bg-frame | `#e9eaeeff` | `#26282cff` |
| `unreachable.border` | --border | `#e9eaeeff` | `#26282cff` |
| `warning` | --warning | `#a56906ff` | `#d59637ff` |
| `warning.background` | --bg-feedback-warning | `#fff6e9ff` | `#44321dff` |
| `warning.border` | --border-feedback-warning | `#f4cd9aff` | `#694820ff` |
| `players[0]` | cursor/background --accent; selection --bg-editor-selection | `#3871e1ff / sel #a6d2ffff` | `#3871e1ff / sel #214283ff` |
| `players[1]` | cursor/background --syn-rainbow-4; selection --syn-rainbow-4 @ alpha 0x3d | `#005910ff / sel #0059103d` | `#c98bc6ff / sel #c98bc63d` |
| `players[2]` | cursor/background --syn-rainbow-2; selection --syn-rainbow-2 @ alpha 0x3d | `#114d77ff / sel #114d773d` | `#d79b6eff / sel #d79b6e3d` |
| `players[3]` | cursor/background --syn-rainbow-3; selection --syn-rainbow-3 @ alpha 0x3d | `#9c6a2cff / sel #9c6a2c3d` | `#9fbf6bff / sel #9fbf6b3d` |
| `players[4]` | cursor/background --syn-rainbow-1; selection --syn-rainbow-1 @ alpha 0x3d | `#9b3b6aff / sel #9b3b6a3d` | `#6fafbdff / sel #6fafbd3d` |
| `players[5]` | cursor/background --danger; selection --danger @ alpha 0x3d | `#c54e58ff / sel #c54e583d` | `#f57e84ff / sel #f57e843d` |
| `players[6]` | cursor/background --warning; selection --warning @ alpha 0x3d | `#a56906ff / sel #a569063d` | `#d59637ff / sel #d596373d` |
| `players[7]` | cursor/background --success; selection --success @ alpha 0x3d | `#338555ff / sel #3385553d` | `#6db083ff / sel #6db0833d` |
| `syntax.attribute` | --syn-annotation | `#9e880dff` | `#b3ae60ff` |
| `syntax.boolean` | --syn-keyword | `#0033b3ff` | `#cf8e6dff` |
| `syntax.comment` | --syn-comment + --syn-comment-style (font_style) | `#8c8c8cff italic` | `#7a7e85ff` |
| `syntax.comment.doc` | --syn-doc-comment + --syn-comment-style (font_style) | `#8c8c8cff italic` | `#5f826bff` |
| `syntax.constant` | --syn-constant | `#871094ff` | `#c77dbbff` |
| `syntax.constructor` | --syn-go-type | `#007083ff` | `#6bb7c8ff` |
| `syntax.embedded` | --fg-editor | `#080808ff` | `#bcbec4ff` |
| `syntax.emphasis` | --fg-editor | `#080808ff italic` | `#bcbec4ff italic` |
| `syntax.emphasis.strong` | --fg-editor | `#080808ff` | `#bcbec4ff` |
| `syntax.enum` | --syn-go-type | `#007083ff` | `#6bb7c8ff` |
| `syntax.function` | --syn-function | `#00627aff` | `#56a8f5ff` |
| `syntax.hint` | --syn-inline-value | `#8c8c8cff` | `#868a91ff` |
| `syntax.keyword` | --syn-keyword | `#0033b3ff` | `#cf8e6dff` |
| `syntax.label` | --syn-keyword-arg | `#660099ff` | `#aa4926ff` |
| `syntax.link_text` | --syn-link | `#006dccff italic` | `#548af7ff italic` |
| `syntax.link_uri` | --syn-link | `#006dccff` | `#548af7ff` |
| `syntax.namespace` | --syn-namespace | `#080808ff` | `#bcbec4ff` |
| `syntax.number` | --syn-number | `#1750ebff` | `#2aacb8ff` |
| `syntax.operator` | --syn-punct | `#080808ff` | `#bcbec4ff` |
| `syntax.predictive` | --fg-faint | `#9fa2a8ff italic` | `#5f6269ff italic` |
| `syntax.preproc` | --syn-annotation | `#9e880dff` | `#b3ae60ff` |
| `syntax.primary` | --fg-editor | `#080808ff` | `#bcbec4ff` |
| `syntax.property` | --syn-property | `#871094ff` | `#c77dbbff` |
| `syntax.punctuation` | --syn-punct | `#080808ff` | `#bcbec4ff` |
| `syntax.punctuation.bracket` | --syn-punct | `#080808ff` | `#bcbec4ff` |
| `syntax.punctuation.delimiter` | --syn-punct | `#080808ff` | `#bcbec4ff` |
| `syntax.punctuation.list_marker` | --syn-markup-heading | `#871094ff` | `#cf8e6dff` |
| `syntax.punctuation.markup` | --syn-markup-heading | `#871094ff` | `#cf8e6dff` |
| `syntax.punctuation.special` | --syn-escape | `#0037a6ff` | `#cf8e6dff` |
| `syntax.selector` | --syn-tag | `#0033b3ff` | `#d5b778ff` |
| `syntax.selector.pseudo` | --syn-attribute | `#174ad4ff` | `#bcbec4ff` |
| `syntax.string` | --syn-string | `#067d17ff` | `#6aab73ff` |
| `syntax.string.escape` | --syn-escape | `#0037a6ff` | `#cf8e6dff` |
| `syntax.string.regex` | --syn-regexp | `#264effff` | `#42c3d4ff` |
| `syntax.string.special` | --syn-escape | `#0037a6ff` | `#cf8e6dff` |
| `syntax.string.special.symbol` | --syn-constant | `#871094ff` | `#c77dbbff` |
| `syntax.tag` | --syn-tag | `#0033b3ff` | `#d5b778ff` |
| `syntax.text.literal` | --syn-markup-code | `#067d17ff` | `#6aab73ff` |
| `syntax.title` | --syn-markup-heading | `#871094ff` | `#cf8e6dff` |
| `syntax.type` | --syn-go-type | `#007083ff` | `#6bb7c8ff` |
| `syntax.variable` | --syn-variable | `#080808ff` | `#bcbec4ff` |
| `syntax.variable.parameter` | --syn-param | `#080808ff` | `#bcbec4ff` |
| `syntax.variable.special` | --syn-self | `#94558dff` | `#94558dff` |
| `syntax.variant` | --syn-constant | `#871094ff` | `#c77dbbff` |
| `syntax.diff.plus` | --vcs-added | `#067d17ff` | `#73bd79ff` |
| `syntax.diff.minus` | --danger | `#c54e58ff` | `#f57e84ff` |

## Keys with no direct token (choice and reason)

- `terminal.ansi.dim_*` (8 keys): no dim palette exists. Derived as the matching `--terminal-ansi-*` colour at 62% over `--bg-console`.
- `scrollbar.thumb.border`, `scrollbar.track.background`, `scrollbar.track.border`: no token. Set to fully transparent to keep the low-contrast, borderless look.
- `border.transparent`, `ghost_element.background`, `ghost_element.disabled`: transparent by definition.
- `panel.focused_border`, `pane.focused_border`: no token for a panel focus border (islands rely on the focus ring only inside controls). Left `null`, as in the template.
- `text.accent`, `icon.accent`, `renamed`: `--accent` (#3871e1) is low contrast as text on the dark island, so the lighter `--link` token (light #2f5eb9, dark #71a1fe) is used. `border.focused` and `players[0].cursor` use `--accent` as specified.
- `search.match_background` / `search.active_match_background` (dark): `--bg-search-match*` are opaque amber designed with dark text; applied at alpha 0.4 / 0.6 so light text stays legible. Light uses the opaque tokens.
- `drop_target.background`: no token. `--bg-selected-strong` at 50% alpha.
- `element.background`: `--bg-field` (white / near-black input fill) so controls read against the island; `surface.background`: `--bg-elev` (raised paper).
- `tab_bar.background` / `tab.inactive_background`: `--bg-frame` with `tab.active_background` = island surface, so the active tab visually merges with the island. (The IDE itself tints the selected tab with `--bg-tab-selected`; that token is used for `editor.highlighted_line.background`.)
- `version_control.word_added` / `word_deleted`: no word-diff tokens; `--diff-inserted-stripe` and `--diff-conflict-stripe`. `version_control.deleted` follows `--vcs-deleted` (grey, as in the IDE) while the `deleted` status key uses `--danger` for legibility.
- `version_control.conflict_marker.ours/theirs`: not in the light theme of the template (only in the dark one); included in both here, so both themes carry all 141 style keys. Tokens `--diff-inserted` / `--diff-modified`.
- `players[1..7]`: the design has one accent only. Collaborator colours borrow `--syn-rainbow-4/2/3/1`, `--danger`, `--warning`, `--success`; selection = colour at alpha 0x3d. `players[0].selection` = `--bg-editor-selection`.
- `hint*`, `predictive*`, `hidden*`, `ignored*`, `unreachable*`: no dedicated tokens; muted ink/inlay tokens and frame/hairline surfaces were chosen as listed above.
- Syntax keys without an exact IDE scope: `type`, `constructor`, `enum` use `--syn-go-type` (the only teal type colour; `--syn-type` is plain ink); `operator`, `punctuation*` use `--syn-punct`; `boolean`/`keyword` share `--syn-keyword`; `attribute`/`preproc` use `--syn-annotation`; `string.special` uses `--syn-escape`; `variant`/`string.special.symbol` use `--syn-constant`; `diff.minus` uses `--danger`; `emphasis`/`emphasis.strong` are ink with italic / weight 700; `title` is `--syn-markup-heading` weight 700; `predictive` is `--fg-faint` italic. Comments are italic in light and upright in dark, from `--syn-comment-style`.
