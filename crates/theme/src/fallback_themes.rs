use std::sync::Arc;

use gpui::{FontStyle, FontWeight, HighlightStyle, Hsla, WindowBackgroundAppearance, rgba};

use crate::{
    AccentColors, Appearance, DEFAULT_DARK_THEME, PlayerColor, PlayerColors, StatusColors,
    StatusColorsRefinement, SyntaxTheme, SystemColors, Theme, ThemeColors, ThemeColorsRefinement,
    ThemeFamily, ThemeStyles, default_color_scales,
};

/// The theme family built into the binary.
///
/// This is the fallback until the bundled themes are loaded, and the theme tests run with.
pub fn built_in_themes() -> ThemeFamily {
    ThemeFamily {
        id: "islands".to_string(),
        name: "Islands".into(),
        author: "OneIDE".into(),
        themes: vec![islands_dark()],
        scales: default_color_scales(),
    }
}

// If a theme customizes a foreground version of a status color, but does not
// customize the background color, then use a partly-transparent version of the
// foreground color for the background color.
/// Applies default status color backgrounds from their foreground counterparts.
pub fn apply_status_color_defaults(status: &mut StatusColorsRefinement) {
    for (fg_color, bg_color) in [
        (&status.deleted, &mut status.deleted_background),
        (&status.created, &mut status.created_background),
        (&status.modified, &mut status.modified_background),
        (&status.conflict, &mut status.conflict_background),
        (&status.error, &mut status.error_background),
        (&status.hidden, &mut status.hidden_background),
    ] {
        if bg_color.is_none()
            && let Some(fg_color) = fg_color
        {
            *bg_color = Some(fg_color.opacity(0.25));
        }
    }
}

/// Applies default theme color values derived from player colors.
pub fn apply_theme_color_defaults(
    theme_colors: &mut ThemeColorsRefinement,
    player_colors: &PlayerColors,
) {
    if theme_colors.element_selection_background.is_none() {
        let mut selection = player_colors.local().selection;
        if selection.a == 1.0 {
            selection.a = 0.25;
        }
        theme_colors.element_selection_background = Some(selection);
    }
}

pub(crate) fn islands_dark() -> Theme {
    let player = PlayerColors(vec![
        PlayerColor {
            cursor: rgba(0x3871e1ff).into(),
            background: rgba(0x3871e1ff).into(),
            selection: rgba(0x214283ff).into(),
        },
        PlayerColor {
            cursor: rgba(0xc98bc6ff).into(),
            background: rgba(0xc98bc6ff).into(),
            selection: rgba(0xc98bc63d).into(),
        },
        PlayerColor {
            cursor: rgba(0xd79b6eff).into(),
            background: rgba(0xd79b6eff).into(),
            selection: rgba(0xd79b6e3d).into(),
        },
        PlayerColor {
            cursor: rgba(0x9fbf6bff).into(),
            background: rgba(0x9fbf6bff).into(),
            selection: rgba(0x9fbf6b3d).into(),
        },
        PlayerColor {
            cursor: rgba(0x6fafbdff).into(),
            background: rgba(0x6fafbdff).into(),
            selection: rgba(0x6fafbd3d).into(),
        },
        PlayerColor {
            cursor: rgba(0xf57e84ff).into(),
            background: rgba(0xf57e84ff).into(),
            selection: rgba(0xf57e843d).into(),
        },
        PlayerColor {
            cursor: rgba(0xd59637ff).into(),
            background: rgba(0xd59637ff).into(),
            selection: rgba(0xd596373d).into(),
        },
        PlayerColor {
            cursor: rgba(0x6db083ff).into(),
            background: rgba(0x6db083ff).into(),
            selection: rgba(0x6db0833d).into(),
        },
    ]);
    Theme {
        id: "islands_dark".to_string(),
        name: DEFAULT_DARK_THEME.into(),
        appearance: Appearance::Dark,
        styles: ThemeStyles {
            window_background_appearance: WindowBackgroundAppearance::Opaque,
            system: SystemColors::default(),
            accents: AccentColors::dark(),
            colors: ThemeColors {
                border: rgba(0x40434aff).into(),
                border_variant: rgba(0x26282cff).into(),
                border_focused: rgba(0x3871e1ff).into(),
                border_selected: rgba(0x2e4d89ff).into(),
                border_transparent: rgba(0x00000000).into(),
                border_disabled: rgba(0x26282cff).into(),
                elevated_surface_background: rgba(0x26282cff).into(),
                surface_background: rgba(0x212326ff).into(),
                background: rgba(0x26282cff).into(),
                element_background: rgba(0x191a1cff).into(),
                element_hover: rgba(0x2e2f30ff).into(),
                element_active: rgba(0xffffff29).into(),
                element_selected: rgba(0x2a4371ff).into(),
                element_disabled: rgba(0x212326ff).into(),
                element_selection_background: player.local().selection.alpha(0.25),
                drop_target_background: rgba(0x2e4d8980).into(),
                drop_target_border: rgba(0x3871e1ff).into(),
                ghost_element_background: rgba(0x00000000).into(),
                ghost_element_hover: rgba(0xffffff17).into(),
                ghost_element_active: rgba(0xffffff29).into(),
                ghost_element_selected: rgba(0x2a4371ff).into(),
                ghost_element_disabled: rgba(0x00000000).into(),
                text: rgba(0xd1d3d9ff).into(),
                text_strong: rgba(0xdfe1e5ff).into(),
                text_muted: rgba(0x9fa2a8ff).into(),
                text_placeholder: rgba(0x8c8f95ff).into(),
                text_subtle: rgba(0x73767cff).into(),
                text_disabled: rgba(0x5f6269ff).into(),
                text_accent: rgba(0x71a1feff).into(),
                icon: rgba(0xced0d6ff).into(),
                icon_muted: rgba(0x8c8f95ff).into(),
                icon_disabled: rgba(0x5f6269ff).into(),
                icon_placeholder: rgba(0x8c8f95ff).into(),
                icon_accent: rgba(0x71a1feff).into(),
                debugger_accent: rgba(0xdb5c5cff).into(),
                status_bar_background: rgba(0x26282cff).into(),
                title_bar_background: rgba(0x26282cff).into(),
                title_bar_inactive_background: rgba(0x26282cff).into(),
                toolbar_background: rgba(0x191a1cff).into(),
                tab_bar_background: rgba(0x191a1cff).into(),
                tab_inactive_background: rgba(0x191a1cff).into(),
                tab_active_background: rgba(0x233558ff).into(),
                search_match_background: rgba(0xba975266).into(),
                search_active_match_background: rgba(0xf2c55c99).into(),
                editor_background: rgba(0x191a1cff).into(),
                editor_gutter_background: rgba(0x191a1cff).into(),
                editor_subheader_background: rgba(0x212326ff).into(),
                editor_active_line_background: rgba(0x1f2024ff).into(),
                editor_highlighted_line_background: rgba(0x233558ff).into(),
                editor_debugger_active_line_background: rgba(0x2a5091ff).into(),
                editor_line_number: rgba(0x4b5059ff).into(),
                editor_active_line_number: rgba(0xa1a3abff).into(),
                editor_hover_line_number: rgba(0xa1a3abff).into(),
                editor_invisible: rgba(0x6f737aff).into(),
                editor_wrap_guide: rgba(0x323438ff).into(),
                editor_active_wrap_guide: rgba(0x4e5157ff).into(),
                editor_indent_guide: rgba(0x323438ff).into(),
                editor_indent_guide_active: rgba(0x4e5157ff).into(),
                editor_document_highlight_read_background: rgba(0x373b39ff).into(),
                editor_document_highlight_write_background: rgba(0x402f33ff).into(),
                editor_document_highlight_bracket_background: rgba(0x43454aff).into(),
                editor_diff_hunk_added_background: Hsla::from(rgba(0x73bd79ff)).opacity(0.12),
                editor_diff_hunk_added_hollow_background: Hsla::from(rgba(0x73bd79ff))
                    .opacity(0.06),
                editor_diff_hunk_added_hollow_border: Hsla::from(rgba(0x73bd79ff)).opacity(0.36),
                editor_diff_hunk_deleted_background: Hsla::from(rgba(0x6f737aff)).opacity(0.12),
                editor_diff_hunk_deleted_hollow_background: Hsla::from(rgba(0x6f737aff))
                    .opacity(0.06),
                editor_diff_hunk_deleted_hollow_border: Hsla::from(rgba(0x6f737aff)).opacity(0.36),
                terminal_background: rgba(0x191a1cff).into(),
                terminal_ansi_background: rgba(0x191a1cff).into(),
                terminal_foreground: rgba(0xbcbec4ff).into(),
                terminal_bright_foreground: rgba(0xdfe1e5ff).into(),
                terminal_dim_foreground: rgba(0x8c8f95ff).into(),
                terminal_ansi_black: rgba(0x000000ff).into(),
                terminal_ansi_red: rgba(0xf27481ff).into(),
                terminal_ansi_green: rgba(0x6bcc62ff).into(),
                terminal_ansi_yellow: rgba(0xe0ce70ff).into(),
                terminal_ansi_blue: rgba(0x5594faff).into(),
                terminal_ansi_magenta: rgba(0xc092faff).into(),
                terminal_ansi_cyan: rgba(0x47ccbdff).into(),
                terminal_ansi_white: rgba(0xced0d6ff).into(),
                terminal_ansi_bright_black: rgba(0x4e5157ff).into(),
                terminal_ansi_bright_red: rgba(0xff6b7aff).into(),
                terminal_ansi_bright_green: rgba(0x67ff59ff).into(),
                terminal_ansi_bright_yellow: rgba(0xffec1aff).into(),
                terminal_ansi_bright_blue: rgba(0x3399ffff).into(),
                terminal_ansi_bright_magenta: rgba(0xd970ffff).into(),
                terminal_ansi_bright_cyan: rgba(0x40ffe9ff).into(),
                terminal_ansi_bright_white: rgba(0xffffffff).into(),
                terminal_ansi_dim_black: rgba(0x0a0a0bff).into(),
                terminal_ansi_dim_red: rgba(0xa0525bff).into(),
                terminal_ansi_dim_green: rgba(0x4c8847ff).into(),
                terminal_ansi_dim_yellow: rgba(0x948a50ff).into(),
                terminal_ansi_dim_blue: rgba(0x3e66a6ff).into(),
                terminal_ansi_dim_magenta: rgba(0x8164a6ff).into(),
                terminal_ansi_dim_cyan: rgba(0x368880ff).into(),
                terminal_ansi_dim_white: rgba(0x898b8fff).into(),
                panel_background: rgba(0x191a1cff).into(),
                panel_focused_border: rgba(0x3871e1ff).into(),
                panel_indent_guide: rgba(0x323438ff).into(),
                panel_indent_guide_hover: rgba(0x4e5157ff).into(),
                panel_indent_guide_active: rgba(0x4e5157ff).into(),
                panel_overlay_background: rgba(0x191a1cff).into(),
                panel_overlay_hover: rgba(0x2e2f30ff).into(),
                pane_focused_border: rgba(0x3871e1ff).into(),
                pane_group_border: rgba(0x26282cff).into(),
                scrollbar_thumb_background: rgba(0xffffff33).into(),
                scrollbar_thumb_hover_background: rgba(0xffffff59).into(),
                scrollbar_thumb_active_background: rgba(0xffffff59).into(),
                scrollbar_thumb_border: rgba(0x00000000).into(),
                scrollbar_track_background: rgba(0x00000000).into(),
                scrollbar_track_border: rgba(0x00000000).into(),
                minimap_thumb_background: rgba(0xffffff33).into(),
                minimap_thumb_hover_background: rgba(0xffffff59).into(),
                minimap_thumb_active_background: rgba(0xffffff59).into(),
                minimap_thumb_border: rgba(0x00000000).into(),
                editor_foreground: rgba(0xbcbec4ff).into(),
                editor_code_lens_foreground: None,
                link_text_hover: rgba(0x92b7ffff).into(),
                version_control_added: rgba(0x73bd79ff).into(),
                version_control_deleted: rgba(0x6f737aff).into(),
                version_control_modified: rgba(0x70aeffff).into(),
                version_control_renamed: rgba(0x71a1feff).into(),
                version_control_conflict: rgba(0xde6a66ff).into(),
                version_control_ignored: rgba(0xd69a6bff).into(),
                version_control_word_added: rgba(0x447152ff).into(),
                version_control_word_deleted: rgba(0x8f5247ff).into(),
                version_control_conflict_marker_ours: rgba(0x294436ff).into(),
                version_control_conflict_marker_theirs: rgba(0x385570ff).into(),
                vim_normal_background: SystemColors::default().transparent,
                vim_insert_background: SystemColors::default().transparent,
                vim_replace_background: SystemColors::default().transparent,
                vim_visual_background: SystemColors::default().transparent,
                vim_visual_line_background: SystemColors::default().transparent,
                vim_visual_block_background: SystemColors::default().transparent,
                vim_yank_background: Hsla::from(rgba(0x3871e1ff)).opacity(0.2),
                vim_helix_jump_label_foreground: rgba(0xf57e84ff).into(),
                vim_helix_normal_background: SystemColors::default().transparent,
                vim_helix_select_background: SystemColors::default().transparent,
                vim_normal_foreground: SystemColors::default().transparent,
                vim_insert_foreground: SystemColors::default().transparent,
                vim_replace_foreground: SystemColors::default().transparent,
                vim_visual_foreground: SystemColors::default().transparent,
                vim_visual_line_foreground: SystemColors::default().transparent,
                vim_visual_block_foreground: SystemColors::default().transparent,
                vim_helix_normal_foreground: SystemColors::default().transparent,
                vim_helix_select_foreground: SystemColors::default().transparent,
            },
            status: StatusColors {
                conflict: rgba(0xde6a66ff).into(),
                conflict_background: rgba(0x56272bff).into(),
                conflict_border: rgba(0x80383eff).into(),
                created: rgba(0x73bd79ff).into(),
                created_background: rgba(0x203b2aff).into(),
                created_border: rgba(0x29583cff).into(),
                deleted: rgba(0xf57e84ff).into(),
                deleted_background: rgba(0x56272bff).into(),
                deleted_border: rgba(0x80383eff).into(),
                error: rgba(0xf57e84ff).into(),
                error_background: rgba(0x56272bff).into(),
                error_border: rgba(0x80383eff).into(),
                hidden: rgba(0x5f6269ff).into(),
                hidden_background: rgba(0x26282cff).into(),
                hidden_border: rgba(0x26282cff).into(),
                hint: rgba(0x868a91ff).into(),
                hint_background: rgba(0x393b40ff).into(),
                hint_border: rgba(0x26282cff).into(),
                ignored: rgba(0x73767cff).into(),
                ignored_background: rgba(0x26282cff).into(),
                ignored_border: rgba(0x40434aff).into(),
                info: rgba(0x548af7ff).into(),
                info_background: rgba(0x233558ff).into(),
                info_border: rgba(0x2e4d89ff).into(),
                modified: rgba(0x70aeffff).into(),
                modified_background: rgba(0x233558ff).into(),
                modified_border: rgba(0x2e4d89ff).into(),
                predictive: rgba(0x5f6269ff).into(),
                predictive_background: rgba(0x393b40ff).into(),
                predictive_border: rgba(0x26282cff).into(),
                renamed: rgba(0x71a1feff).into(),
                renamed_background: rgba(0x233558ff).into(),
                renamed_border: rgba(0x2e4d89ff).into(),
                success: rgba(0x6db083ff).into(),
                success_background: rgba(0x203b2aff).into(),
                success_border: rgba(0x29583cff).into(),
                unreachable: rgba(0x6f737aff).into(),
                unreachable_background: rgba(0x26282cff).into(),
                unreachable_border: rgba(0x26282cff).into(),
                warning: rgba(0xd59637ff).into(),
                warning_background: rgba(0x44321dff).into(),
                warning_border: rgba(0x694820ff).into(),
            },
            player,
            syntax: Arc::new(SyntaxTheme::new(vec![
                ("attribute".into(), Hsla::from(rgba(0xb3ae60ff)).into()),
                ("boolean".into(), Hsla::from(rgba(0xcf8e6dff)).into()),
                ("comment".into(), Hsla::from(rgba(0x7a7e85ff)).into()),
                (
                    "comment.doc".into(),
                    HighlightStyle {
                        color: Some(rgba(0x5f826bff).into()),
                        font_style: Some(FontStyle::Italic),
                        ..HighlightStyle::default()
                    },
                ),
                (
                    "constant".into(),
                    HighlightStyle {
                        color: Some(rgba(0xc77dbbff).into()),
                        font_style: Some(FontStyle::Italic),
                        ..HighlightStyle::default()
                    },
                ),
                ("constructor".into(), Hsla::from(rgba(0xbcbec4ff)).into()),
                ("embedded".into(), Hsla::from(rgba(0xbcbec4ff)).into()),
                (
                    "emphasis".into(),
                    HighlightStyle {
                        color: Some(rgba(0xbcbec4ff).into()),
                        font_style: Some(FontStyle::Italic),
                        ..HighlightStyle::default()
                    },
                ),
                (
                    "emphasis.strong".into(),
                    HighlightStyle {
                        color: Some(rgba(0xbcbec4ff).into()),
                        font_weight: Some(FontWeight(700.0)),
                        ..HighlightStyle::default()
                    },
                ),
                ("enum".into(), Hsla::from(rgba(0xbcbec4ff)).into()),
                ("function".into(), Hsla::from(rgba(0x56a8f5ff)).into()),
                ("hint".into(), Hsla::from(rgba(0x868a91ff)).into()),
                ("keyword".into(), Hsla::from(rgba(0xcf8e6dff)).into()),
                ("label".into(), Hsla::from(rgba(0xaa4926ff)).into()),
                (
                    "link_text".into(),
                    HighlightStyle {
                        color: Some(rgba(0x548af7ff).into()),
                        font_style: Some(FontStyle::Italic),
                        ..HighlightStyle::default()
                    },
                ),
                ("link_uri".into(), Hsla::from(rgba(0x548af7ff)).into()),
                ("namespace".into(), Hsla::from(rgba(0xbcbec4ff)).into()),
                ("number".into(), Hsla::from(rgba(0x2aacb8ff)).into()),
                ("operator".into(), Hsla::from(rgba(0xbcbec4ff)).into()),
                (
                    "predictive".into(),
                    HighlightStyle {
                        color: Some(rgba(0x5f6269ff).into()),
                        font_style: Some(FontStyle::Italic),
                        ..HighlightStyle::default()
                    },
                ),
                ("preproc".into(), Hsla::from(rgba(0xb3ae60ff)).into()),
                ("primary".into(), Hsla::from(rgba(0xbcbec4ff)).into()),
                ("property".into(), Hsla::from(rgba(0xc77dbbff)).into()),
                ("punctuation".into(), Hsla::from(rgba(0xbcbec4ff)).into()),
                (
                    "punctuation.bracket".into(),
                    Hsla::from(rgba(0xbcbec4ff)).into(),
                ),
                (
                    "punctuation.delimiter".into(),
                    Hsla::from(rgba(0xbcbec4ff)).into(),
                ),
                (
                    "punctuation.list_marker".into(),
                    Hsla::from(rgba(0xcf8e6dff)).into(),
                ),
                (
                    "punctuation.markup".into(),
                    Hsla::from(rgba(0xcf8e6dff)).into(),
                ),
                (
                    "punctuation.special".into(),
                    Hsla::from(rgba(0xcf8e6dff)).into(),
                ),
                ("selector".into(), Hsla::from(rgba(0xd5b778ff)).into()),
                (
                    "selector.pseudo".into(),
                    Hsla::from(rgba(0xbcbec4ff)).into(),
                ),
                ("string".into(), Hsla::from(rgba(0x6aab73ff)).into()),
                ("string.escape".into(), Hsla::from(rgba(0xcf8e6dff)).into()),
                ("string.regex".into(), Hsla::from(rgba(0x42c3d4ff)).into()),
                ("string.special".into(), Hsla::from(rgba(0xcf8e6dff)).into()),
                (
                    "string.special.symbol".into(),
                    Hsla::from(rgba(0xc77dbbff)).into(),
                ),
                ("tag".into(), Hsla::from(rgba(0xd5b778ff)).into()),
                ("text.literal".into(), Hsla::from(rgba(0x6aab73ff)).into()),
                (
                    "title".into(),
                    HighlightStyle {
                        color: Some(rgba(0xcf8e6dff).into()),
                        font_weight: Some(FontWeight(700.0)),
                        ..HighlightStyle::default()
                    },
                ),
                ("type".into(), Hsla::from(rgba(0xbcbec4ff)).into()),
                ("variable".into(), Hsla::from(rgba(0xbcbec4ff)).into()),
                (
                    "variable.parameter".into(),
                    Hsla::from(rgba(0xbcbec4ff)).into(),
                ),
                (
                    "variable.special".into(),
                    Hsla::from(rgba(0x94558dff)).into(),
                ),
                ("variant".into(), Hsla::from(rgba(0xc77dbbff)).into()),
                ("diff.plus".into(), Hsla::from(rgba(0x73bd79ff)).into()),
                ("diff.minus".into(), Hsla::from(rgba(0xf57e84ff)).into()),
                (
                    "constant.builtin".into(),
                    Hsla::from(rgba(0x8888c6ff)).into(),
                ),
                (
                    "function.builtin".into(),
                    Hsla::from(rgba(0x8888c6ff)).into(),
                ),
                ("function.call".into(), Hsla::from(rgba(0xbcbec4ff)).into()),
                (
                    "function.method.call".into(),
                    Hsla::from(rgba(0xbcbec4ff)).into(),
                ),
                (
                    "function.decorator".into(),
                    Hsla::from(rgba(0xb3ae60ff)).into(),
                ),
                (
                    "function.predefined".into(),
                    Hsla::from(rgba(0xb200b2ff)).into(),
                ),
                (
                    "string.doc".into(),
                    HighlightStyle {
                        color: Some(rgba(0x5f826bff).into()),
                        font_style: Some(FontStyle::Italic),
                        ..HighlightStyle::default()
                    },
                ),
                ("type.builtin".into(), Hsla::from(rgba(0x8888c6ff)).into()),
                ("type.go".into(), Hsla::from(rgba(0x6bb7c8ff)).into()),
                ("namespace.go".into(), Hsla::from(rgba(0xa9bb75ff)).into()),
                (
                    "function.call.go".into(),
                    Hsla::from(rgba(0xbda77aff)).into(),
                ),
                ("type.rust".into(), Hsla::from(rgba(0x86985dff)).into()),
                (
                    "type.enum.rust".into(),
                    HighlightStyle {
                        color: Some(rgba(0x86985dff).into()),
                        font_style: Some(FontStyle::Italic),
                        ..HighlightStyle::default()
                    },
                ),
                (
                    "type.trait.rust".into(),
                    Hsla::from(rgba(0x8d91dcff)).into(),
                ),
                (
                    "type.parameter.rust".into(),
                    Hsla::from(rgba(0x20999dff)).into(),
                ),
                ("namespace.rust".into(), Hsla::from(rgba(0x8d91dcff)).into()),
                (
                    "variant.rust".into(),
                    HighlightStyle {
                        color: Some(rgba(0x6da1abff).into()),
                        font_style: Some(FontStyle::Italic),
                        ..HighlightStyle::default()
                    },
                ),
                (
                    "variable.special.rust".into(),
                    Hsla::from(rgba(0xd98eb3ff)).into(),
                ),
                (
                    "function.macro.rust".into(),
                    Hsla::from(rgba(0x4eade5ff)).into(),
                ),
                (
                    "function.trait.rust".into(),
                    HighlightStyle {
                        color: Some(rgba(0x56a8f5ff).into()),
                        font_style: Some(FontStyle::Italic),
                        ..HighlightStyle::default()
                    },
                ),
                (
                    "lifetime.rust".into(),
                    HighlightStyle {
                        color: Some(rgba(0x20999dff).into()),
                        font_style: Some(FontStyle::Italic),
                        ..HighlightStyle::default()
                    },
                ),
                (
                    "property.static".into(),
                    HighlightStyle {
                        color: Some(rgba(0xc77dbbff).into()),
                        font_style: Some(FontStyle::Italic),
                        ..HighlightStyle::default()
                    },
                ),
                (
                    "constant.python".into(),
                    Hsla::from(rgba(0xc77dbbff)).into(),
                ),
                ("string.fstring".into(), Hsla::from(rgba(0xa5c261ff)).into()),
            ])),
        },
    }
}
