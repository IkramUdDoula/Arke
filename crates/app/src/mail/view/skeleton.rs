//! Quiet loading placeholders for message lists and message bodies.
use std::time::Duration;

use gpui::{AnimationExt, AnyElement, Div, IntoElement, Styled, div, prelude::*, px, relative};

use crate::theme;

const PULSE: Duration = Duration::from_millis(1400);

/// Rows match the mailbox list's avatar, star control, text columns, height and divider.
pub(super) fn list(stacked: bool) -> AnyElement {
    let rows = (0..7).map(|ix| list_row(stacked, ix));
    pulse(
        div()
            .id("mail-list-skeleton")
            .debug_selector(|| "mail-list-skeleton".to_owned())
            .w_full()
            .flex()
            .flex_col()
            .children(rows),
        "mail-list-skeleton-pulse",
    )
}

/// A body-shaped placeholder below the real subject and sender header.
pub(super) fn reader() -> AnyElement {
    let line = |width: f32| {
        div()
            .h(theme::scaled_px(10.))
            .w(relative(width))
            .rounded(theme::r_4())
            .bg(theme::wash_strong())
    };
    let paragraphs = [
        [0.96, 1., 0.72, 0.],
        [0.88, 0.93, 0.58, 0.],
        [0.99, 0.76, 0., 0.],
    ];
    let body = div()
        .id("mail-reader-skeleton")
        .debug_selector(|| "mail-reader-skeleton".to_owned())
        .w_full()
        .flex()
        .flex_col()
        .gap(theme::s_20())
        .pt(theme::s_20())
        .children(paragraphs.into_iter().map(|paragraph| {
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(theme::s_8())
                .children(paragraph.into_iter().filter(|width| *width > 0.).map(line))
        }));
    pulse(body, "mail-reader-skeleton-pulse")
}

/// A two-pixel busy indicator laid over the toolbar's bottom padding, so it takes no room.
pub(super) fn toolbar_progress(active: bool) -> Option<AnyElement> {
    active.then(|| {
        pulse(
            div()
                .absolute()
                .left_0()
                .bottom_0()
                .h(px(2.))
                .w(relative(0.32))
                .rounded(theme::R_FULL)
                .bg(theme::signal()),
            "mail-toolbar-progress-pulse",
        )
    })
}

fn list_row(stacked: bool, ix: usize) -> Div {
    let timestamp = div()
        .w(theme::scaled_px(42.))
        .h(theme::scaled_px(8.))
        .flex_none()
        .rounded(theme::r_4())
        .bg(theme::wash_strong());
    let person = div()
        .h(theme::scaled_px(10.))
        .rounded(theme::r_4())
        .bg(theme::wash_strong());
    let topic = div()
        .h(theme::scaled_px(9.))
        .rounded(theme::r_4())
        .bg(theme::wash_strong());
    let text = if stacked {
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(theme::s_4())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .child(person.flex_1().max_w(relative(0.58)))
                    .child(timestamp),
            )
            .child(topic.w(relative(if ix % 3 == 0 { 0.62 } else { 0.84 })))
    } else {
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap(theme::s_12())
            .child(
                person
                    .w(relative(0.22))
                    .max_w(theme::scaled_px(304.))
                    .flex_none(),
            )
            .child(topic.flex_1())
            .child(
                div()
                    .w(theme::scaled_px(106.))
                    .flex_none()
                    .flex()
                    .justify_end()
                    .child(timestamp),
            )
    };
    div()
        .w_full()
        .h(theme::scaled_px(if stacked { 64. } else { 52. }))
        .flex()
        .items_center()
        .gap(theme::s_8())
        .px(theme::s_12())
        .border_b_1()
        .border_color(theme::line())
        .child(
            div()
                .size(theme::s_6())
                .flex_none()
                .rounded(theme::R_FULL)
                .bg(theme::wash_strong()),
        )
        .child(
            div()
                .size(theme::s_32())
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .size(theme::icon_sm())
                        .rounded(theme::r_4())
                        .bg(theme::wash_strong()),
                ),
        )
        .child(
            div()
                .size(theme::s_32())
                .flex_none()
                .rounded(theme::R_FULL)
                .bg(theme::wash()),
        )
        .child(text)
}

fn pulse<E>(element: E, id: &'static str) -> AnyElement
where
    E: Styled + IntoElement + 'static,
{
    if !crate::motion::enabled() {
        return element.into_any_element();
    }
    element
        .with_animation(id, gpui::Animation::new(PULSE).repeat(), |element, t| {
            let wave = (1. - (t * std::f32::consts::TAU).cos()) / 2.;
            element.opacity(0.68 + 0.18 * wave)
        })
        .into_any_element()
}
