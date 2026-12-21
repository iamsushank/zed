use gpui::{AnyElement, Hsla, PathBuilder, Pixels, canvas, point, px};
use ui::prelude::*;

/// A single smooth bezier band connecting a vertical range in the left pane to a vertical range
/// in the right pane, matching OpenIDEA's `diffBands.css` / IntelliJ's `DiffDividerDrawUtil`.
#[derive(Clone, Debug)]
pub struct ConnectorBand {
    pub left_top: f32,
    pub left_bottom: f32,
    pub right_top: f32,
    pub right_bottom: f32,
    pub color: Hsla,
}

impl ConnectorBand {
    pub fn new(
        left_top: f32,
        left_bottom: f32,
        right_top: f32,
        right_bottom: f32,
        color: Hsla,
    ) -> Self {
        Self {
            left_top,
            left_bottom,
            right_top,
            right_bottom,
            color,
        }
    }
}

/// Paints a vertical strip of bezier connector bands between two adjacent editor panes.
pub fn render_connector_bands(
    width: Pixels,
    bands: Vec<ConnectorBand>,
    border_color: Hsla,
    background: Hsla,
) -> AnyElement {
    div()
        .relative()
        .flex_none()
        .w(width)
        .h_full()
        .bg(background)
        .border_l_1()
        .border_r_1()
        .border_color(border_color)
        .overflow_hidden()
        .child(
            canvas(
                move |_bounds, _window, _cx| (),
                move |bounds, (), window, _cx| {
                    let origin = bounds.origin;
                    let w = f32::from(bounds.size.width);
                    let h = f32::from(bounds.size.height);
                    let ctrl = w * 0.45;

                    for band in &bands {
                        // Skip bands completely outside the visible viewport.
                        let min_y = band.left_top.min(band.right_top);
                        let max_y = band.left_bottom.max(band.right_bottom);
                        if max_y < -4.0 || min_y > h + 4.0 {
                            continue;
                        }

                        let lt = band.left_top;
                        let lb = band.left_bottom;
                        let rt = band.right_top;
                        let rb = band.right_bottom;

                        let is_left_line = (lb - lt).abs() < 1.5;
                        let is_right_line = (rb - rt).abs() < 1.5;

                        if is_left_line && is_right_line {
                            let mut builder = PathBuilder::stroke(px(1.5));
                            builder.move_to(point(origin.x, origin.y + px(lt)));
                            builder.cubic_bezier_to(
                                point(origin.x + px(w), origin.y + px(rt)),
                                point(origin.x + px(ctrl), origin.y + px(lt)),
                                point(origin.x + px(w - ctrl), origin.y + px(rt)),
                            );
                            if let Ok(path) = builder.build() {
                                window.paint_path(path, band.color);
                            }
                            continue;
                        }

                        let mut builder = PathBuilder::fill();
                        builder.move_to(point(origin.x, origin.y + px(lt)));
                        builder.cubic_bezier_to(
                            point(origin.x + px(w), origin.y + px(rt)),
                            point(origin.x + px(ctrl), origin.y + px(lt)),
                            point(origin.x + px(w - ctrl), origin.y + px(rt)),
                        );
                        builder.line_to(point(origin.x + px(w), origin.y + px(rb)));
                        builder.cubic_bezier_to(
                            point(origin.x, origin.y + px(lb)),
                            point(origin.x + px(w - ctrl), origin.y + px(rb)),
                            point(origin.x + px(ctrl), origin.y + px(lb)),
                        );
                        builder.close();
                        if let Ok(path) = builder.build() {
                            window.paint_path(path, band.color.opacity(0.35));
                        }

                        // Crisp top and bottom edge strokes so thin bands stay readable.
                        for (y0, y1) in [(lt, rt), (lb, rb)] {
                            let mut edge = PathBuilder::stroke(px(1.0));
                            edge.move_to(point(origin.x, origin.y + px(y0)));
                            edge.cubic_bezier_to(
                                point(origin.x + px(w), origin.y + px(y1)),
                                point(origin.x + px(ctrl), origin.y + px(y0)),
                                point(origin.x + px(w - ctrl), origin.y + px(y1)),
                            );
                            if let Ok(path) = edge.build() {
                                window.paint_path(path, band.color.opacity(0.85));
                            }
                        }
                    }
                },
            )
            .size_full(),
        )
        .into_any_element()
}
