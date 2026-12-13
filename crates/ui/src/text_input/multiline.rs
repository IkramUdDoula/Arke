//! The visual layout for the shared text input's multiline mode. The parent still owns editing,
//! selection, undo, clipboard access, and text input from the platform.

use gpui::{
    ContentMask, Element as GpuiElement, InspectorElementId, KeyDownEvent, ScrollEvent, TextAlign,
    WrappedLine,
};

use super::{
    App, Bounds, Context, DispatchPhase, ElementId, ElementInputHandler, Entity, GlobalElementId,
    LayoutId, MouseButton, MouseMoveEvent, Pixels, Point, Range, SharedString, Style, TextInput,
    TextRun, UnderlineStyle, Window, caret_width, fill, point, px, relative, size, theme,
};

#[derive(Default)]
pub(super) struct State {
    layout: Option<Layout>,
    scroll: Pixels,
    last_selection: Range<usize>,
    selection_reversed: bool,
}

struct Paragraph {
    start: usize,
    top: Pixels,
    line: WrappedLine,
}

pub(super) struct Layout {
    text: SharedString,
    bounds: Bounds<Pixels>,
    line_height: Pixels,
    height: Pixels,
    scroll: Pixels,
    paragraphs: Vec<Paragraph>,
}

impl Layout {
    fn limit(&self) -> Pixels {
        (self.height - self.bounds.size.height).max(Pixels::ZERO)
    }

    fn caret(&self, offset: usize) -> Point<Pixels> {
        let paragraph = self
            .paragraphs
            .partition_point(|p| p.start <= offset)
            .saturating_sub(1);
        let Some(paragraph) = self.paragraphs.get(paragraph) else {
            return Point::default();
        };
        let within = offset
            .saturating_sub(paragraph.start)
            .min(paragraph.line.len());
        let position = paragraph
            .line
            .position_for_index(within, self.line_height)
            .unwrap_or_default();
        point(position.x, paragraph.top + position.y)
    }

    pub(super) fn caret_bounds(&self, offset: usize) -> Bounds<Pixels> {
        let position = self.caret(offset);
        Bounds::new(
            point(
                self.bounds.left() + position.x,
                self.bounds.top() + position.y - self.scroll,
            ),
            size(caret_width(), self.line_height),
        )
    }

    pub(super) fn index_at(&self, position: Point<Pixels>) -> usize {
        let y = position.y - self.bounds.top() + self.scroll;
        if y < Pixels::ZERO {
            return 0;
        }
        if y >= self.height {
            return self.text.len();
        }
        let row = self
            .paragraphs
            .partition_point(|p| p.top <= y)
            .saturating_sub(1);
        let Some(paragraph) = self.paragraphs.get(row) else {
            return 0;
        };
        let offset = match paragraph.line.closest_index_for_position(
            point(position.x - self.bounds.left(), y - paragraph.top),
            self.line_height,
        ) {
            Ok(offset) | Err(offset) => offset,
        };
        self.text.floor_char_boundary(paragraph.start + offset)
    }
}

impl TextInput {
    pub(super) fn multiline_layout(&self) -> Option<&Layout> {
        let layout = self.multiline.as_ref()?.layout.as_ref()?;
        (layout.text == self.content).then_some(layout)
    }

    pub(super) fn move_vertically(
        &mut self,
        down: bool,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.multiline.is_none() {
            cx.propagate();
            return;
        }
        let Some(layout) = self.multiline_layout() else {
            return;
        };
        let caret = layout.caret_bounds(self.cursor_offset()).center();
        let step = if down {
            layout.line_height
        } else {
            -layout.line_height
        };
        let at = layout.index_at(point(caret.x, caret.y + step));
        if extend {
            self.select_to(at, window, cx);
        } else {
            self.move_to(at, window, cx);
        }
    }

    pub(super) fn multiline_keys(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.menu.is_some()
            || !event.keystroke.modifiers.shift
            || event.keystroke.modifiers.control
            || event.keystroke.modifiers.alt
            || event.keystroke.modifiers.platform
        {
            return;
        }
        match event.keystroke.key.as_str() {
            "up" => self.move_vertically(false, true, window, cx),
            "down" => self.move_vertically(true, true, window, cx),
            "enter" => self.confirm(&super::Confirm, window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    pub(super) fn scroll_multiline(
        &mut self,
        event: &ScrollEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = &mut self.multiline else {
            return;
        };
        let Some(layout) = &mut state.layout else {
            return;
        };
        let delta = event.delta.pixel_delta(layout.line_height).y;
        let scroll = (state.scroll - delta).clamp(Pixels::ZERO, layout.limit());
        if state.scroll != scroll {
            state.scroll = scroll;
            cx.stop_propagation();
            cx.notify();
        }
    }
}

pub(super) fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Segment the decorations before wrapping so both IME underlines and selection follow each
/// actual glyph across line breaks.
fn runs(text: &str, input: &TextInput, window: &Window) -> Vec<TextRun> {
    let style = window.text_style();
    let placeholder = input.content.is_empty();
    let color = if placeholder {
        theme::placeholder().into()
    } else {
        style.color
    };
    let selection = &input.selected_range;
    let mut cuts = vec![0, text.len(), selection.start, selection.end];
    if let Some(marked) = &input.marked_range {
        cuts.extend([marked.start, marked.end]);
    }
    cuts.sort_unstable();
    cuts.dedup();
    cuts.windows(2)
        .map(|part| {
            let start = part[0];
            let underline = input
                .marked_range
                .as_ref()
                .is_some_and(|marked| marked.contains(&start));
            TextRun {
                len: part[1] - start,
                font: style.font(),
                color,
                background_color: selection
                    .contains(&start)
                    .then(|| theme::text_selection().into()),
                underline: underline.then(|| UnderlineStyle {
                    color: Some(color),
                    thickness: px(1.),
                    wavy: false,
                }),
                strikethrough: None,
            }
        })
        .collect()
}

pub(super) struct Element {
    pub(super) input: Entity<TextInput>,
}

impl GpuiElement for Element {
    type RequestLayoutState = ();
    type PrepaintState = Option<Layout>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let input = self.input.read(cx);
        let state = input.multiline.as_ref()?;
        let content = input.content.clone();
        let text = if content.is_empty() {
            input.placeholder.clone()
        } else {
            content.clone()
        };
        let font_size = window.text_style().font_size.to_pixels(window.rem_size());
        let line_height = window.line_height();
        let runs = runs(&text, input, window);
        let width = (bounds.size.width - caret_width()).max(caret_width());
        let lines = window
            .text_system()
            .shape_text(text, font_size, &runs, Some(width), None)
            .ok()?;
        let mut start = 0;
        let mut top = Pixels::ZERO;
        let paragraphs = lines
            .into_iter()
            .map(|line| {
                let paragraph = Paragraph { start, top, line };
                start += paragraph.line.len() + 1;
                top += paragraph.line.size(line_height).height;
                paragraph
            })
            .collect();
        let mut layout = Layout {
            text: content,
            bounds,
            line_height,
            height: top,
            scroll: state.scroll,
            paragraphs,
        };
        if state
            .layout
            .as_ref()
            .is_none_or(|old| old.text != layout.text)
            || state.last_selection != input.selected_range
            || state.selection_reversed != input.selection_reversed
        {
            let caret = layout.caret(input.cursor_offset()).y;
            layout.scroll = layout
                .scroll
                .max(caret + line_height - bounds.size.height)
                .min(caret);
        }
        layout.scroll = layout.scroll.clamp(Pixels::ZERO, layout.limit());
        Some(layout)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(layout) = prepaint.take() else {
            return;
        };
        let input = self.input.read(cx);
        let focus = input.focus_handle.clone();
        let caret = (focus.is_focused(window) && input.selected_range.is_empty())
            .then(|| layout.caret_bounds(input.cursor_offset()));
        let dragging = input.is_selecting;
        window.handle_input(
            &focus,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );
        if dragging {
            let input = self.input.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture
                    && event.pressed_button == Some(MouseButton::Left)
                {
                    input.update(cx, |input, cx| input.on_mouse_move(event, window, cx));
                }
            });
        }
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for paragraph in &layout.paragraphs {
                let y = bounds.top() + paragraph.top - layout.scroll;
                if y >= bounds.bottom() {
                    break;
                }
                if y + paragraph.line.size(layout.line_height).height <= bounds.top() {
                    continue;
                }
                let origin = point(bounds.left(), y);
                let _ = paragraph.line.paint_background(
                    origin,
                    layout.line_height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
                let _ = paragraph.line.paint(
                    origin,
                    layout.line_height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }
            if let Some(caret) = caret {
                window.paint_quad(fill(caret, theme::signal()));
            }
        });
        self.input.update(cx, |input, _| {
            if let Some(state) = &mut input.multiline {
                state.scroll = layout.scroll;
                state.last_selection = input.selected_range.clone();
                state.selection_reversed = input.selection_reversed;
                state.layout = Some(layout);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn multiline_paste_keeps_paragraphs() {
        assert_eq!(super::normalize("a\r\n\r\nb\rc\n"), "a\n\nb\nc\n");
    }
}
