//! Questions, for systems without a window of their own for them, as Linux.

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
};
use gpui_kit::prelude::*;
use gpui_kit::*;

actions!([NextAnswer, PreviousAnswer]);

struct Question {
    question: String,
    detail: Option<String>,
    answers: Vec<PromptButton>,
    /// The answer that Enter gives.
    at: usize,
    focus: FocusHandle,
}

/// Asks questions inside the window from now on.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub fn ask_inside(cx: &mut App) {
    cx.set_prompt_builder(|_, question, detail, answers, handle, window, cx| {
        let view = cx.new(|cx| Question {
            question: question.to_string(),
            detail: detail.map(str::to_string),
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

    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        // Nothing that is typed is for what is behind.
        cx.stop_propagation();
        let count = self.answers.len();
        match event.keystroke.key.as_str() {
            "escape" => {
                let cancel = self.answers.iter().position(PromptButton::is_cancel);
                cx.emit(PromptResponse(cancel.unwrap_or(count.saturating_sub(1))));
            }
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
        let answers = self.answers.iter().enumerate().map(|(at, answer)| {
            let button = Button::new(at).small().tab_stop(false).label(answer.label().clone());
            let button = if at == self.at { button.primary() } else { button.outline() };
            button.on_click(cx.listener(move |_, _, _, cx| cx.emit(PromptResponse(at))))
        });
        let theme = cx.theme();
        let detail = self.detail.clone().map(|detail| {
            let detail = div().w_full().text_color(theme.muted_foreground).child(detail);
            div().id("detail").w_full().max_h(px(320.)).overflow_y_scroll().child(detail)
        });
        let window = div()
            .w(px(460.))
            .max_w_full()
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .text_sm()
            .border_1()
            .border_color(theme.border)
            .rounded(theme.radius_lg)
            .shadow_lg()
            .child(div().w_full().font_weight(FontWeight::SEMIBOLD).child(self.question.clone()))
            .children(detail)
            .child(div().pt_1().flex().flex_wrap().justify_end().gap_2().children(answers));
        div()
            .size_full()
            .p_4()
            .flex()
            .items_center()
            .justify_center()
            .font_family(theme.font_family.clone())
            .bg(theme.overlay)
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
