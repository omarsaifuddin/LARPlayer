use super::*;

#[derive(Clone, Default)]
pub(super) struct ShelfScroll {
    handle: gpui::ScrollHandle,
    slide: Rc<Cell<Option<(Pixels, Pixels, Instant)>>>,
}

// Include one neighbour on either side. Clamp a stale offset when a feed
// shrinks or a resize exposes more of the row before GPUI updates the handle.
pub(super) fn buffered_range(offset: f32, viewport: f32, stride: f32, count: usize) -> Range<usize> {
    let start = offset.clamp(0., (stride * count as f32 - viewport).max(0.));
    let first = (start / stride).floor() as usize;
    let end = ((start + viewport) / stride).ceil() as usize;
    first.saturating_sub(1)..count.min(end.saturating_add(1))
}

impl ShelfScroll {
    pub(super) fn columns(&self, width: f32, stride: f32, count: usize) -> Range<usize> {
        buffered_range(-f32::from(self.handle.offset().x), width, stride, count)
    }

    fn shift(&self, delta: Pixels, precise: bool) -> bool {
        let current = self.handle.offset().x;
        let goal = self.slide.get().map_or(current, |(_, goal, _)| goal);
        let base = if precise { current } else { goal };
        let target = (base + delta).clamp(-self.handle.max_offset().x, px(0.));
        if precise {
            self.slide.set(None);
            if current == target { return false; }
            self.handle.set_offset(point(target, px(0.)));
        } else if target != goal {
            self.slide.set(Some((current, target, Instant::now())));
        } else {
            return false;
        }
        true
    }

    fn page(&self, direction: f32) -> bool {
        self.shift(self.handle.bounds().size.width * direction, false)
    }

    /// Advance the glide and report whether another frame is needed.
    pub(super) fn animate(&self, now: Instant) -> bool {
        if let Some((from, to, start)) = self.slide.get() {
            let t = (now.duration_since(start).as_secs_f32() / 0.18).min(1.);
            let x = to + (from - to) * (1. - t).powi(3);
            self.handle.set_offset(point(x, px(0.)));
            if t < 1. {
                return true;
            }
            self.slide.set(None);
        }
        false
    }

    // Clip and drive the tracked offset directly so GPUI never converts vertical
    // wheel events into horizontal movement. Leave those events for the page.
    pub(super) fn row<T: 'static>(
        &self,
        ix: usize,
        title: String,
        [back, on]: [AnyElement; 2],
        content: Div,
        cx: &mut Context<T>,
    ) -> Div {
        let scroll = self.clone();
        let id: gpui::ElementId = ("shelf", ix).into();
        let arrow = |which: &'static str, face: AnyElement, direction: f32| {
            let scroll = scroll.clone();
            div()
                .id((id.clone(), which))
                .flex_none()
                .cursor_pointer()
                .child(face)
                .on_click(cx.listener(move |_, _, _, cx| {
                    if scroll.page(direction) { cx.notify(); }
                }))
        };
        let heading = div()
            .flex()
            .items_center()
            .gap_1()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .text_lg()
                    .font_weight(weight(FontWeight::SEMIBOLD, true))
                    .child(title),
            )
            .child(arrow("back", back, 1.))
            .child(arrow("on", on, -1.));
        let row = content
            .id(("shelf-row", ix))
            .overflow_hidden()
            .track_scroll(&scroll.handle);
        let mut result = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_2()
            .child(heading)
            .child(row);
        for (button, direction) in [
            (gpui::NavigationDirection::Back, 1.),
            (gpui::NavigationDirection::Forward, -1.),
        ] {
            let scroll = scroll.clone();
            result = result.on_mouse_down(
                MouseButton::Navigate(button),
                cx.listener(move |_, _, _, cx| {
                    if scroll.page(direction) { cx.notify(); }
                    cx.stop_propagation();
                }),
            );
        }
        result.on_scroll(cx.listener(move |_, event: &ScrollEvent, window, cx| {
            let delta = event.delta.pixel_delta(window.line_height(), window.viewport_size());
            if delta.x.abs() > delta.y.abs() {
                if scroll.shift(delta.x, event.delta.precise()) { cx.notify(); }
                cx.stop_propagation();
            }
        }))
    }
}

#[test]
fn shelf_ranges_buffer_both_edges_and_clamp_after_resize() {
    assert_eq!(buffered_range(-320., 700., 280., 15), 0..4);
    assert_eq!(buffered_range(560., 700., 280., 15), 1..6);
    assert_eq!(buffered_range(3000., 900., 180., 20), 14..20);
    assert_eq!(buffered_range(3000., 900., 180., 2), 0..2);
    assert_eq!(buffered_range(3000., 900., 180., 0), 0..0);
}

#[cfg(all(test, feature = "ui-tests"))]
#[test]
fn ui_shelf_routes_wheel_and_navigation() {
    struct Page(ShelfScroll, gpui::ScrollHandle);
    impl Render for Page {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let content = div().flex().child(div().flex_none().w(px(900.)).h(px(60.)));
            div()
                .id("page")
                .w(px(300.))
                .h(px(150.))
                .overflow_y_scroll()
                .restrict_scroll_to_axis()
                .track_scroll(&self.1)
                .child(self.0.row(
                    0,
                    "Shelf".into(),
                    [(); 2].map(|_| div().size(px(28.)).into_any_element()),
                    content,
                    cx,
                ))
                .child(div().h(px(600.)))
        }
    }
    let mut app = gpui::TestAppContext::single();
    let shelf = ShelfScroll::default();
    let page = gpui::ScrollHandle::new();
    let (_, cx) = app.add_window_view(|_, _| Page(shelf.clone(), page.clone()));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let position = shelf.handle.bounds().center();
    let bounds = shelf.handle.bounds();
    cx.simulate_click(
        point(bounds.right() - px(14.), bounds.top() - px(20.)),
        Default::default(),
    );
    let (from, to, start) = shelf.slide.get().unwrap();
    assert_eq!((from, to), (px(0.), px(-300.)));
    for ms in [90, 180] {
        assert_eq!(shelf.animate(start + Duration::from_millis(ms)), ms < 180);
        if ms == 90 {
            assert!(to < shelf.handle.offset().x && shelf.handle.offset().x < from);
        }
    }
    assert_eq!(shelf.handle.offset().x, to);
    assert!(shelf.slide.get().is_none());
    shelf.shift(px(300.), true);
    let wheel = |x, y| ScrollEvent {
        position,
        delta: ScrollDelta::Lines(point(x, y)),
        ..Default::default()
    };
    cx.simulate_event(wheel(0., -1.));
    assert!(page.offset().y < px(0.));
    assert!(shelf.slide.get().is_none());
    assert_eq!(shelf.handle.offset().x, px(0.));
    let y = page.offset().y;
    cx.simulate_event(wheel(-1., 0.));
    assert_eq!(page.offset().y, y);
    let goal = shelf.slide.get().unwrap().1;
    assert!(goal < px(0.));
    cx.simulate_mouse_down(
        position,
        MouseButton::Navigate(gpui::NavigationDirection::Forward),
        Default::default(),
    );
    assert_eq!(shelf.slide.get().unwrap().1, goal - px(300.));
}
