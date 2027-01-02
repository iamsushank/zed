pub mod session_panel;

pub use session_panel::{NotificationsPanel, ToggleFocus};
pub mod status_toast;

pub fn init(cx: &mut gpui::App) {
    cx.observe_new(|workspace: &mut workspace::Workspace, _, _| {
        session_panel::register(workspace);
    })
    .detach();
}
