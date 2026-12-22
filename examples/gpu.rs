//! Opens one window, prints the adapter gpui renders on, and quits.
use gpui_kit::*;

struct Probe;
impl Render for Probe {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let specs = window.gpu_specs();
        div()
            .size_full()
            .bg(rgb(0x14213d))
            .text_color(rgb(0xfca311))
            .p_8()
            .text_2xl()
            .child(format!("{specs:?}"))
    }
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    gpui_kit::application().run(|cx| {
        gpui_kit::init(cx);
        gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            println!("gpu: {:?}", window.gpu_specs());
            cx.new(|_| Probe)
        })
        .detach_and_log_err(cx);
        let hold = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(3);
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(hold))
                .await;
            cx.update(|cx| cx.quit());
        })
        .detach();
    });
}
