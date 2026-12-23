//! Questions, which are asked inside the window and look the same on every system.

use crate::{icons, look};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::*;
use gpui_kit::*;

actions!([NextAnswer, PreviousAnswer]);

struct Question {
    /// If something can be lost.
    warns: bool,
    title: String,
    question: Option<String>,
    answers: Vec<PromptButton>,
    /// The answer that Enter gives.
    at: usize,
    focus: FocusHandle,
}

/// Asks questions inside the window from now on.
pub fn ask_inside(cx: &mut App) {
    cx.set_prompt_builder(|level, title, question, answers, handle, window, cx| {
        let view = cx.new(|cx| Question {
            warns: level != PromptLevel::Info,
            title: title.to_string(),
            question: question.map(str::to_string),
            answers: answers.to_vec(),
            at: 0,
            focus: cx.focus_handle(),
        });
        handle.with_view(view, window, cx)
    });
}

impl Question {
    /// Goes to another answer, past the last one to the first.
    fn step(&mut self, by: usize, cx: &mut Context<Self>) {
        self.at = (self.at + by) % self.answers.len();
        cx.notify();
    }

    /// What closing the question means.
    fn dismiss(&mut self, cx: &mut Context<Self>) {
        let cancel = self.answers.iter().position(PromptButton::is_cancel);
        cx.emit(PromptResponse(cancel.unwrap_or(self.answers.len().saturating_sub(1))));
    }

    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        // Nothing that is typed is for what is behind.
        cx.stop_propagation();
        let count = self.answers.len();
        match event.keystroke.key.as_str() {
            "escape" => self.dismiss(cx),
            // One that is held down was meant for something else.
            "enter" | "space" if !event.is_held => cx.emit(PromptResponse(self.at)),
            "left" => self.at = self.at.saturating_sub(1),
            "right" => self.at = (self.at + 1).min(count - 1),
            _ => return,
        }
        cx.notify();
    }
}

impl EventEmitter<PromptResponse> for Question {}

impl Focusable for Question {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Question {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let answers = self.answers.iter().enumerate().map(|(at, answer)| {
            // The first is what is suggested; the ring is around the one that Enter gives.
            let button = match at {
                0 => div().bg(look::FOCUS.rgb()).text_color(white()).font_weight(FontWeight::SEMIBOLD),
                _ => div().border_1().border_color(look::LINE.rgb()),
            };
            let button = button
                .id(at)
                .h(px(28.))
                .min_w(px(72.))
                .px(px(18.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .whitespace_nowrap()
                .child(answer.label().clone())
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(PromptResponse(at))));
            let ring = if at == self.at { look::FOCUS.rgb().into() } else { transparent_black() };
            div().p(px(1.)).border_2().border_color(ring).rounded(px(7.)).child(button)
        });
        let question = self.question.clone().map(|question| {
            let question = div().w_full().child(question);
            div().id("question").w_full().max_h(px(320.)).overflow_y_scroll().child(question)
        });
        let icon = if self.warns { icons::CAUTION } else { icons::QUESTION };
        let close = div()
            .id("close")
            .absolute()
            .top(px(4.))
            .right(px(4.))
            .size(px(18.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .hover(|close| close.bg(look::SELECTED.rgb()))
            .child(icons::CLOSE_WINDOW.tinted(look::STATUS.rgb()))
            .on_click(cx.listener(|this, _, _, cx| this.dismiss(cx)));
        let text = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(5.))
            .child(div().w_full().font_weight(FontWeight::SEMIBOLD).child(self.title.clone()))
            .children(question);
        let long = self.question.as_ref().is_some_and(|question| question.lines().any(|line| line.len() > 44));
        let window = div()
            .relative()
            .w(px(if long || self.answers.len() > 2 { 470. } else { 370. }))
            .max_w_full()
            .pt(px(19.))
            .pb(px(17.))
            .flex()
            .flex_col()
            .gap(px(22.))
            .bg(look::POPUP.rgb())
            .text_color(theme.popover_foreground)
            .text_sm()
            .border_1()
            .border_color(look::EDGE.rgb())
            .rounded(px(8.))
            .shadow_lg()
            // Its own clicks do nothing beside the buttons.
            .occlude()
            .child(div().pl(px(21.)).pr(px(28.)).flex().gap(px(14.)).child(div().pt(px(2.)).child(icon)).child(text))
            .child(div().px(px(16.)).flex().flex_wrap().justify_end().gap(px(12.)).children(answers))
            .child(close);
        div()
            .size_full()
            .p_4()
            .flex()
            .items_center()
            .justify_center()
            .font_family(theme.font_family.clone())
            // Clicks beside it are not for what is behind.
            .occlude()
            .track_focus(&self.focus)
            .key_context("Question")
            .on_action(cx.listener(|this, _: &NextAnswer, _, cx| this.step(1, cx)))
            .on_action(cx.listener(|this, _: &PreviousAnswer, _, cx| this.step(this.answers.len() - 1, cx)))
            .on_key_down(cx.listener(Self::key))
            .child(window)
    }
}
