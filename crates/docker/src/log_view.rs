use crate::client::{DockerClient, logs_args};
use crate::process::StreamEvent;
use gpui::{Entity, Task, WeakEntity};
use project::Project;
use settings::Settings as _;
use terminal::{TerminalBuilder, terminal_settings::TerminalSettings};
use terminal_view::TerminalView;
use ui::prelude::*;
use workspace::Workspace;

const LOG_TAIL: usize = 1000;

/// Follows the log of a container. Dropping it ends the docker process.
pub(crate) struct LogView {
    #[cfg(test)]
    pub terminal: Entity<terminal::Terminal>,
    view: Entity<TerminalView>,
    _follow: Task<()>,
}

impl LogView {
    pub fn new(
        client: DockerClient,
        container: &str,
        timestamps: bool,
        workspace: WeakEntity<Workspace>,
        project: &Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings = TerminalSettings::get_global(cx).clone();
        let builder = TerminalBuilder::new_display_only(
            settings.cursor_shape,
            settings.alternate_scroll,
            settings.max_scroll_history_lines,
            cx.entity_id().as_u64(),
            cx.background_executor(),
            project.read(cx).path_style(cx),
        );
        let terminal = cx.new(|cx| builder.subscribe(cx));
        let view = cx.new(|cx| {
            TerminalView::new(
                terminal.clone(),
                workspace,
                None,
                project.downgrade(),
                window,
                cx,
            )
            .as_secondary_view()
            .with_read_only(true)
        });
        let stream = client.stream(logs_args(container, LOG_TAIL, true, timestamps));
        let follow = cx.spawn({
            let terminal = terminal.downgrade();
            async move |_, cx| {
                let mut write = |bytes: &[u8]| {
                    terminal
                        .update(cx, |terminal, cx| terminal.write_output(bytes, cx))
                        .is_ok()
                };
                let mut stream = match stream.await {
                    Ok(stream) => stream,
                    Err(error) => {
                        write(error.to_string().as_bytes());
                        return;
                    }
                };
                while let Some(event) = stream.next().await {
                    let is_open = match event {
                        // A container's standard error arrives as the one of docker.
                        StreamEvent::Stdout(bytes) | StreamEvent::Stderr(bytes) => write(&bytes),
                        StreamEvent::Exited { .. } => write(b"\n[The log has ended.]\n"),
                    };
                    if !is_open {
                        return;
                    }
                }
            }
        });
        Self {
            #[cfg(test)]
            terminal,
            view,
            _follow: follow,
        }
    }
}

impl Render for LogView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.view.clone())
    }
}
