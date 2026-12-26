pub use dolina_gpui::running_feedback::{running_label, running_line, running_mark};

#[cfg(all(test, feature = "ui-test"))]
mod tests {
    use super::running_mark;
    use gpui_kit::{
        Context, IntoElement, ParentElement as _, Render, Styled as _, TestAppContext, Window, div,
        px, size,
    };

    const EDGES: [f32; 8] = [8., 9., 10., 11., 12., 13., 14., 16.];

    struct Marks;

    impl Render for Marks {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .flex()
                .items_center()
                .children(EDGES.map(running_mark))
        }
    }

    #[gpui_kit::test]
    fn running_marks_keep_their_rings_when_motion_is_off(cx: &mut TestAppContext) {
        for reduced in [true, false] {
            cx.update(|cx| cx.set_reduce_motion(reduced));
            let window = cx.open_window(size(px(100.), px(24.)), |_, _| Marks);
            cx.run_until_parked();
            window
                .update(cx, |_, window, cx| {
                    // GPUI can split a rounded border into multiple masked strips.
                    let mut rings = window.painted_quads();
                    rings.dedup_by_key(|quad| quad.bounds);
                    assert_eq!(rings.len(), EDGES.len());
                    for (ring, edge) in rings.iter().zip(EDGES) {
                        let width = edge * window.scale_factor();
                        assert_eq!(ring.bounds.size.width.0, width);
                        assert_eq!(ring.bounds.size.height.0, width);
                        assert_eq!(ring.corner_radii.top_left.0, width / 2.);
                        assert_eq!(
                            ring.border_widths.top.0,
                            (1.6 * window.scale_factor()).round()
                        );
                        assert!(ring.background.is_transparent());
                    }
                    assert_eq!(window.simulate_next_frame(cx) == 0, reduced);
                })
                .unwrap();
        }
    }
}
