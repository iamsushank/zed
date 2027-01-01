use std::sync::Arc;

use gpui::{
    AnyElement, App, ClipboardItem, Context, FocusHandle, Focusable, Image, ImageFormat, Size,
    TitlebarOptions, Window, WindowBounds, WindowKind, WindowOptions, img, point, px,
};
use release_channel::{AppCommitSha, ReleaseChannel};
use settings::Settings as _;
use theme_settings::ThemeSettings;
use ui::{Navigable, NavigableEntry, TintColor, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::with_active_or_new_workspace;

const LICENSE_LINE: &str = "Licensed under the GNU General Public License v3.0 or later";
const THIRD_PARTY_LINE: &str =
    "Includes icons from the IntelliJ Platform (Apache-2.0). Not affiliated with JetBrains.";

struct AboutFacts {
    product: &'static str,
    version: &'static str,
    build_id: Option<&'static str>,
    profile: &'static str,
    commit: Option<String>,
    platform: String,
    configuration_directory: String,
}

impl AboutFacts {
    fn current(cx: &App) -> Self {
        let operating_system = match std::env::consts::OS {
            "macos" => "macOS",
            "linux" => "Linux",
            "windows" => "Windows",
            other => other,
        };
        Self {
            product: ReleaseChannel::global(cx).display_name(),
            version: env!("CARGO_PKG_VERSION"),
            build_id: option_env!("ZED_BUILD_ID"),
            profile: if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            },
            commit: AppCommitSha::try_global(cx)
                .map(|sha| sha.full())
                .filter(|commit| !commit.is_empty()),
            platform: format!("{operating_system} {}", std::env::consts::ARCH),
            configuration_directory: paths::config_dir().display().to_string(),
        }
    }

    fn build(&self) -> String {
        let number = match (self.build_id, &self.commit) {
            (Some(build_id), _) => format!("#{build_id} "),
            (None, Some(commit)) => format!("{} ", commit.chars().take(7).collect::<String>()),
            (None, None) => String::new(),
        };
        format!("{number}({})", self.profile)
    }

    /// The facts listed under the product and build lines.
    fn details(&self) -> Vec<(&'static str, String)> {
        let mut details = vec![("Platform", self.platform.clone())];
        if let Some(commit) = &self.commit {
            details.push(("Commit", commit.clone()));
        }
        details.push(("Configuration", self.configuration_directory.clone()));
        details
    }

    fn copied_text(&self) -> String {
        let mut text = format!(
            "About {}\nVersion: {}\nBuild: {}",
            self.product,
            self.version,
            self.build()
        );
        for (label, value) in self.details() {
            text.push_str(&format!("\n{label}: {value}"));
        }
        text
    }
}

fn app_icon(release_channel: ReleaseChannel) -> Arc<Image> {
    let bytes = match release_channel {
        ReleaseChannel::Dev => include_bytes!("../../resources/app-icon-dev.png").as_slice(),
        ReleaseChannel::Nightly => {
            include_bytes!("../../resources/app-icon-nightly.png").as_slice()
        }
        ReleaseChannel::Preview => {
            include_bytes!("../../resources/app-icon-preview.png").as_slice()
        }
        ReleaseChannel::Stable => include_bytes!("../../resources/app-icon.png").as_slice(),
    };

    Arc::new(Image::from_bytes(ImageFormat::PNG, bytes.to_vec()))
}

fn link(
    id: &'static str,
    label: &'static str,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let color = cx.theme().colors().text_accent;
    div()
        .id(id)
        .debug_selector(move || id.into())
        .cursor_pointer()
        .text_color(color)
        .hover(|style| style.underline())
        .child(label)
        .on_click(move |_, window, cx| on_click(window, cx))
}

struct AboutWindow {
    focus_handle: FocusHandle,
    close_entry: NavigableEntry,
    copy_entry: NavigableEntry,
    app_icon: Arc<Image>,
    facts: AboutFacts,
    copied: bool,
}

impl AboutWindow {
    fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            close_entry: NavigableEntry::focusable(cx),
            copy_entry: NavigableEntry::focusable(cx),
            app_icon: app_icon(ReleaseChannel::global(cx)),
            facts: AboutFacts::current(cx),
            copied: false,
        }
    }

    fn copy_facts(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(self.facts.copied_text()));
        self.copied = true;
        cx.notify();
    }

    fn render_facts(&self, cx: &App) -> AnyElement {
        let subtle = cx.theme().colors().text_placeholder;
        v_flex()
            .flex_1()
            .min_w_0()
            .gap(spec_rems(2.))
            .child(
                div()
                    .mb(spec_rems(4.))
                    .text_size(spec_rems(15.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(format!("{} {}", self.facts.product, self.facts.version)),
            )
            .child(div().child(format!("Build {}", self.facts.build())))
            .child(
                v_flex().my(spec_rems(10.)).children(
                    self.facts
                        .details()
                        .into_iter()
                        .enumerate()
                        .map(|(index, (label, value))| {
                            let value = SharedString::from(value);
                            h_flex()
                                .id(("fact", index))
                                .gap(spec_rems(4.))
                                .min_w_0()
                                .child(div().flex_none().child(format!("{label}:")))
                                .child(div().min_w_0().truncate().child(value.clone()))
                                .tooltip(Tooltip::text(value))
                        }),
                ),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_x(spec_rems(16.))
                    .gap_y(spec_rems(4.))
                    .child(link(
                        "about-keymap",
                        "Keymap Reference",
                        |window, cx| {
                            window.remove_window();
                            cx.defer(|cx| {
                                with_active_or_new_workspace(cx, |_, window, cx| {
                                    window.dispatch_action(Box::new(zed_actions::OpenKeymap), cx);
                                });
                            });
                        },
                        cx,
                    ))
                    .child(link(
                        "about-log",
                        if cfg!(target_os = "macos") {
                            "Show Log in Finder"
                        } else if cfg!(target_os = "windows") {
                            "Show Log in Explorer"
                        } else {
                            "Show Log in Files"
                        },
                        |_, cx| cx.reveal_path(paths::log_file().as_path()),
                        cx,
                    ))
                    .child(link(
                        "about-configuration",
                        "Open Configuration Folder",
                        |_, cx| cx.reveal_path(paths::config_dir().as_path()),
                        cx,
                    )),
            )
            .child(div().mt(spec_rems(10.)).child(link(
                "about-licenses",
                LICENSE_LINE,
                |window, cx| {
                    window.remove_window();
                    cx.defer(|cx| cx.dispatch_action(&zed_actions::OpenLicenses));
                },
                cx,
            )))
            .child(
                div()
                    .text_size(spec_rems(11.))
                    .text_color(subtle)
                    .child(THIRD_PARTY_LINE),
            )
            .into_any_element()
    }
}

impl Render for AboutWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ui_font = theme_settings::setup_ui_font(window, cx);
        let close_is_focused = self.close_entry.focus_handle.contains_focused(window, cx);
        let copy_is_focused = self.copy_entry.focus_handle.contains_focused(window, cx);

        Navigable::new(
            v_flex()
                .id("about-window")
                .track_focus(&self.focus_handle)
                .on_action(cx.listener(|_, _: &menu::Cancel, window, _cx| {
                    window.remove_window();
                }))
                .size_full()
                .font(ui_font)
                .text_size(spec_rems(13.))
                .line_height(gpui::relative(1.55))
                .bg(cx.theme().colors().elevated_surface_background)
                .text_color(cx.theme().colors().text)
                .when(cfg!(target_os = "macos"), |this| this.pt(px(28.)))
                .justify_between()
                .child(
                    h_flex()
                        .items_start()
                        .gap(spec_rems(20.))
                        .px(spec_rems(24.))
                        .pt(spec_rems(12.))
                        .child(img(self.app_icon.clone()).size(spec_rems(64.)).flex_none())
                        .child(self.render_facts(cx)),
                )
                .child(
                    h_flex()
                        .justify_between()
                        .px(spec_rems(16.))
                        .py(spec_rems(12.))
                        .child(
                            div()
                                .track_focus(&self.copy_entry.focus_handle)
                                .on_action(cx.listener(|this, _: &menu::Confirm, _, cx| {
                                    this.copy_facts(cx);
                                }))
                                .child(
                                    IconButton::new(
                                        "about-copy",
                                        if self.copied {
                                            IconName::Check
                                        } else {
                                            IconName::Copy
                                        },
                                    )
                                    .toggle_state(copy_is_focused)
                                    .tooltip(Tooltip::text(if self.copied {
                                        "Copied"
                                    } else {
                                        "Copy Info"
                                    }))
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.copy_facts(cx);
                                        },
                                    )),
                                ),
                        )
                        .child(
                            div()
                                .track_focus(&self.close_entry.focus_handle)
                                .on_action(cx.listener(|_, _: &menu::Confirm, window, _cx| {
                                    window.remove_window();
                                }))
                                .child(
                                    Button::new("about-close", "Close")
                                        .style(ButtonStyle::Tinted(TintColor::Accent))
                                        .toggle_state(close_is_focused)
                                        .selected_style(ButtonStyle::Tinted(TintColor::Accent))
                                        .on_click(|_, window, _cx| {
                                            window.remove_window();
                                        }),
                                ),
                        ),
                )
                .into_any_element(),
        )
        .entry(self.close_entry.clone())
        .entry(self.copy_entry.clone())
    }
}

impl Focusable for AboutWindow {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.close_entry.focus_handle.clone()
    }
}

struct PendingAboutWindow;

impl gpui::Global for PendingAboutWindow {}

pub fn open_about_window(cx: &mut App) {
    // Don't open about window twice
    if let Some(existing) = cx
        .windows()
        .into_iter()
        .find_map(|window| window.downcast::<AboutWindow>())
    {
        existing
            .update(cx, |about_window, window, cx| {
                window.activate_window();
                about_window.close_entry.focus_handle.focus(window, cx);
            })
            .log_err();
        return;
    }
    if cx.has_global::<PendingAboutWindow>() {
        return;
    }
    cx.set_global(PendingAboutWindow);

    let ui_font_size = ThemeSettings::get_global(cx).ui_font_size(cx);
    let window_size = Size {
        width: spec_rems(520.).to_pixels(ui_font_size),
        height: spec_rems(340.).to_pixels(ui_font_size),
    };
    let display_id = cx.active_display().map(|display| display.id());

    let open_window = cx.open_window(
        WindowOptions {
            titlebar: Some(TitlebarOptions {
                title: Some(format!("About {}", ReleaseChannel::global(cx).display_name()).into()),
                appears_transparent: true,
                traffic_light_position: Some(point(px(12.), px(12.))),
            }),
            window_bounds: Some(WindowBounds::centered(display_id, window_size, cx)),
            display_id,
            is_resizable: false,
            is_minimizable: false,
            kind: WindowKind::Floating,
            app_id: Some(ReleaseChannel::global(cx).app_id().to_owned()),
            ..Default::default()
        },
        |window, cx| {
            let about_window = cx.new(AboutWindow::new);
            let focus_handle = about_window.read(cx).close_entry.focus_handle.clone();
            window.activate_window();
            focus_handle.focus(window, cx);
            about_window
        },
    );
    cx.spawn(async move |cx| {
        let result = open_window.await;
        cx.update(|cx| {
            cx.remove_global::<PendingAboutWindow>();
        });
        result.map(|_| ())
    })
    .detach_and_log_err(cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(build_id: Option<&'static str>, commit: Option<&str>) -> AboutFacts {
        AboutFacts {
            product: "One IDE",
            version: "1.2.3",
            build_id,
            profile: "release",
            commit: commit.map(str::to_string),
            platform: "macOS aarch64".to_string(),
            configuration_directory: "/config/oneide".to_string(),
        }
    }

    #[test]
    fn test_build_names_what_is_known() {
        assert_eq!(
            facts(Some("42"), Some("abcdef012345")).build(),
            "#42 (release)"
        );
        assert_eq!(
            facts(None, Some("abcdef012345")).build(),
            "abcdef0 (release)"
        );
        assert_eq!(facts(None, None).build(), "(release)");
    }

    #[test]
    fn test_copied_facts() {
        assert_eq!(
            facts(Some("42"), Some("abcdef012345")).copied_text(),
            "About One IDE\nVersion: 1.2.3\nBuild: #42 (release)\nPlatform: macOS aarch64\n\
             Commit: abcdef012345\nConfiguration: /config/oneide"
        );
        assert_eq!(
            facts(None, None).copied_text(),
            "About One IDE\nVersion: 1.2.3\nBuild: (release)\nPlatform: macOS aarch64\n\
             Configuration: /config/oneide"
        );
    }
}
