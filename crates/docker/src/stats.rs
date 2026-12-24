use crate::client::{DockerClient, stats_args};
use crate::model::{DockerContainerStatsSample, parse_cli_stats_sample};
use crate::process::{LineSplitter, StreamEvent};
use gpui::{Hsla, PathBuilder, Task, canvas, point};
use std::collections::VecDeque;
use std::time::Instant;
use ui::prelude::*;

/// Docker reports about one sample per second.
const MAX_SAMPLES: usize = 120;
const CHART_HEIGHT: f32 = 72.;

/// Follows the resource usage of a container. Dropping it ends the docker process.
pub(crate) struct StatsView {
    pub samples: VecDeque<DockerContainerStatsSample>,
    message: Option<SharedString>,
    _follow: Task<()>,
}

impl StatsView {
    pub fn new(client: DockerClient, container: &str, cx: &mut Context<Self>) -> Self {
        let stream = client.stream(stats_args(container));
        let follow = cx.spawn(async move |this, cx| {
            let started = Instant::now();
            let mut splitter = LineSplitter::default();
            let mut stream = match stream.await {
                Ok(stream) => stream,
                Err(error) => {
                    this.update(cx, |this, cx| this.end(error.to_string(), cx))
                        .ok();
                    return;
                }
            };
            while let Some(event) = stream.next().await {
                let is_open = match event {
                    StreamEvent::Stdout(bytes) => {
                        let timestamp = started.elapsed().as_millis() as u64;
                        let samples: Vec<_> = splitter
                            .push(&bytes)
                            .iter()
                            .filter_map(|line| parse_cli_stats_sample(line, timestamp))
                            .collect();
                        this.update(cx, |this, cx| this.add(samples, cx)).is_ok()
                    }
                    StreamEvent::Stderr(_) => true,
                    StreamEvent::Exited { stderr_tail, .. } => {
                        let message = stderr_tail
                            .last()
                            .cloned()
                            .unwrap_or_else(|| "Docker stopped reporting statistics.".to_owned());
                        this.update(cx, |this, cx| this.end(message, cx)).is_ok()
                    }
                };
                if !is_open {
                    return;
                }
            }
        });
        Self {
            samples: VecDeque::new(),
            message: None,
            _follow: follow,
        }
    }

    fn end(&mut self, message: String, cx: &mut Context<Self>) {
        self.message = Some(message.into());
        cx.notify();
    }

    fn add(&mut self, samples: Vec<DockerContainerStatsSample>, cx: &mut Context<Self>) {
        if samples.is_empty() {
            return;
        }
        self.samples.extend(samples);
        while self.samples.len() > MAX_SAMPLES {
            self.samples.pop_front();
        }
        cx.notify();
    }
}

pub(crate) fn format_bytes(bytes: f64) -> String {
    let mut value = bytes;
    let mut unit = "B";
    for next in ["KiB", "MiB", "GiB", "TiB"] {
        if value < 1024. {
            break;
        }
        value /= 1024.;
        unit = next;
    }
    if unit == "B" {
        format!("{value:.0} {unit}")
    } else {
        format!("{value:.1} {unit}")
    }
}

/// Bytes per second between samples, from docker's running totals.
fn rates(
    samples: &VecDeque<DockerContainerStatsSample>,
    total: impl Fn(&DockerContainerStatsSample) -> u64,
) -> Vec<f64> {
    samples
        .iter()
        .zip(samples.iter().skip(1))
        .map(|(previous, next)| {
            let seconds = next.timestamp_ms.saturating_sub(previous.timestamp_ms) as f64 / 1000.;
            if seconds > 0. {
                total(next).saturating_sub(total(previous)) as f64 / seconds
            } else {
                0.
            }
        })
        .collect()
}

fn chart(
    title: &'static str,
    value: String,
    lines: Vec<(Vec<f64>, Hsla)>,
    minimum_top: f64,
    cx: &App,
) -> impl IntoElement {
    let top = lines
        .iter()
        .flat_map(|(values, _)| values.iter().copied())
        .fold(minimum_top, f64::max);
    let border = cx.theme().colors().border;
    v_flex()
        .flex_1()
        .min_w(px(220.))
        .gap_1()
        .child(
            h_flex()
                .justify_between()
                .child(Label::new(title).size(LabelSize::Small))
                .child(Label::new(value).size(LabelSize::Small).color(Color::Muted)),
        )
        .child(
            div()
                .h(px(CHART_HEIGHT))
                .w_full()
                .border_1()
                .border_color(border)
                .child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            let step = bounds.size.width / (MAX_SAMPLES - 1) as f32;
                            for (values, color) in lines {
                                if values.len() < 2 {
                                    continue;
                                }
                                let mut builder = PathBuilder::stroke(px(1.5));
                                let first = MAX_SAMPLES.saturating_sub(values.len());
                                for (index, value) in values.iter().enumerate() {
                                    let share = (value / top).clamp(0., 1.) as f32;
                                    let position = point(
                                        bounds.left() + step * (first + index) as f32,
                                        bounds.bottom() - bounds.size.height * share,
                                    );
                                    if index == 0 {
                                        builder.move_to(position);
                                    } else {
                                        builder.line_to(position);
                                    }
                                }
                                if let Ok(path) = builder.build() {
                                    window.paint_path(path, color);
                                }
                            }
                        },
                    )
                    .size_full(),
                ),
        )
}

impl Render for StatsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(last) = self.samples.back() else {
            let message = self
                .message
                .clone()
                .unwrap_or_else(|| "Waiting for the first sample…".into());
            return v_flex()
                .p_3()
                .child(Label::new(message).color(Color::Muted))
                .into_any_element();
        };
        let first_color = cx.theme().status().info;
        let second_color = cx.theme().status().warning;
        let values = |value: fn(&DockerContainerStatsSample) -> f64| {
            self.samples.iter().map(value).collect::<Vec<_>>()
        };
        let received = rates(&self.samples, |sample| sample.net_rx_bytes);
        let sent = rates(&self.samples, |sample| sample.net_tx_bytes);
        let read = rates(&self.samples, |sample| sample.disk_read_bytes);
        let written = rates(&self.samples, |sample| sample.disk_write_bytes);
        let pair = |first: &str, first_rates: &[f64], second: &str, second_rates: &[f64]| {
            let last = |rates: &[f64]| format_bytes(rates.last().copied().unwrap_or_default());
            format!(
                "{first} {}/s · {second} {}/s",
                last(first_rates),
                last(second_rates)
            )
        };
        let network = pair("in", &received, "out", &sent);
        let disk = pair("read", &read, "write", &written);
        v_flex()
            .id("docker-stats")
            .size_full()
            .overflow_y_scroll()
            .p_3()
            .gap_3()
            .children(
                self.message
                    .clone()
                    .map(|message| Label::new(message).color(Color::Warning)),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_4()
                    .child(chart(
                        "CPU",
                        format!("{:.1}%", last.cpu_percent),
                        vec![(values(|sample| sample.cpu_percent), first_color)],
                        100.,
                        cx,
                    ))
                    .child(chart(
                        "Memory",
                        format!(
                            "{} of {}",
                            format_bytes(last.mem_used_bytes as f64),
                            format_bytes(last.mem_limit_bytes as f64)
                        ),
                        vec![(values(|sample| sample.mem_percent), first_color)],
                        100.,
                        cx,
                    ))
                    .child(chart(
                        "Network",
                        network,
                        vec![(received, first_color), (sent, second_color)],
                        1024.,
                        cx,
                    ))
                    .child(chart(
                        "Disk",
                        disk,
                        vec![(read, first_color), (written, second_color)],
                        1024.,
                        cx,
                    )),
            )
            .child(
                Label::new(format!("{} processes", last.pids))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_sizes() {
        assert_eq!(format_bytes(0.), "0 B");
        assert_eq!(format_bytes(1536.), "1.5 KiB");
        assert_eq!(format_bytes(3. * 1024. * 1024. * 1024.), "3.0 GiB");
    }

    #[test]
    fn rates_come_from_totals() {
        let sample = |timestamp_ms, net_rx_bytes| DockerContainerStatsSample {
            timestamp_ms,
            net_rx_bytes,
            ..Default::default()
        };
        // A restarted container counts from zero again.
        let samples = VecDeque::from([
            sample(0, 0),
            sample(2000, 4096),
            sample(3000, 4096),
            sample(4000, 10),
        ]);
        assert_eq!(
            rates(&samples, |sample| sample.net_rx_bytes),
            [2048., 0., 0.]
        );
    }
}
