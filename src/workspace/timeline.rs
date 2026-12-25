//! The strip above the profiler's result: how busy each thread was over
//! time. A stretch of it that is chosen limits what is listed below. Also
//! keeps a result in a file, and opens one.

use std::{cell::Cell, ops::Range, path::PathBuf, rc::Rc};

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{Workspace, profiler::millis};
use crate::{
    look,
    profiler::Trace,
    timeline::{Mark, Timeline},
};

actions!([SaveProfile, OpenProfile]);

const LANE: f32 = 18.;
const NAMES: f32 = 150.;
/// How many threads there is room for at once.
const LANES: usize = 6;

#[derive(Default)]
pub(super) struct Strip {
    pub time: Rc<Timeline>,
    pub names: Rc<Vec<SharedString>>,
    /// What the list is limited to.
    pub chosen: Option<Range<u64>>,
    /// Where the mouse went down, and where it is.
    drag: Option<(u64, u64)>,
    over: Option<u64>,
    /// Where the strip was drawn.
    place: Rc<Cell<Bounds<Pixels>>>,
}

impl Strip {
    /// The time under the mouse.
    fn at(&self, x: Pixels) -> u64 {
        let place = self.place.get();
        let part = f32::from(x - place.left()) / f32::from(place.size.width).max(1.);
        (part.clamp(0., 1.) as f64 * self.time.end as f64) as u64
    }

    fn stretch(&self) -> Option<Range<u64>> {
        match self.drag {
            Some((from, to)) if from != to => Some(from.min(to)..from.max(to)),
            _ => self.chosen.clone(),
        }
    }

    /// The time of some pixels.
    fn reach(&self, pixels: f32) -> u64 {
        (self.time.end as f64 * pixels as f64 / f32::from(self.place.get().size.width).max(1.) as f64) as u64
    }

    /// What there is under the mouse, and in what is chosen.
    fn text(&self) -> String {
        let mut text = match self.stretch() {
            Some(stretch) => {
                let (collections, exceptions) = self.time.count(&stretch);
                let (from, to) = (millis(stretch.start), millis(stretch.end));
                format!("{from} to {to} ms: {collections} collections, {exceptions} exceptions")
            }
            None => {
                let (collections, exceptions) = self.time.count(&(0..u64::MAX));
                format!("{collections} collections, {exceptions} exceptions. Drag to choose a stretch of time")
            }
        };
        if let Some(over) = self.over {
            text += &format!("    {} ms", millis(over));
            if let Some(mark) = self.time.near(over, self.reach(3.)) {
                text += &format!("  {}", mark.text());
            }
        }
        text
    }
}

impl Workspace {
    fn strip_down(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let at = self.profiler.strip.at(event.position.x);
        self.profiler.strip.drag = Some((at, at));
        cx.notify();
    }

    fn strip_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let strip = &mut self.profiler.strip;
        let at = strip.at(event.position.x);
        strip.over = Some(at);
        if let Some((_, to)) = strip.drag.as_mut().filter(|_| event.dragging()) {
            *to = at;
        }
        cx.notify();
    }

    fn strip_up(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        let strip = &mut self.profiler.strip;
        let Some((from, _)) = strip.drag.take() else { return };
        let to = strip.at(event.position.x);
        // A click without a drag takes the whole time again.
        let wide = from.abs_diff(to) > strip.reach(3.);
        self.choose_time(wide.then(|| from.min(to)..from.max(to)), cx);
    }

    /// Limits what is listed to a stretch of time.
    pub(super) fn choose_time(&mut self, chosen: Option<Range<u64>>, cx: &mut Context<Self>) {
        if self.profiler.strip.chosen != chosen {
            self.profiler.strip.chosen = chosen;
            self.profiler.add_up();
        }
        cx.notify();
    }

    pub(super) fn render_timeline(&self, cx: &Context<Self>) -> AnyElement {
        let quiet = cx.theme().muted_foreground;
        let strip = &self.profiler.strip;
        let shown = strip.time.lanes.len().clamp(1, LANES);
        let (time, place, stretch) = (strip.time.clone(), strip.place.clone(), strip.stretch());
        let paint = move |bounds: Bounds<Pixels>, _: (), window: &mut Window, _: &mut App| {
            draw(&time, stretch.as_ref(), bounds, window)
        };
        let picture = canvas(move |bounds, _, _| place.set(bounds), paint).size_full();
        let names = strip.names.iter().map(|name| div().h(px(LANE)).truncate().child(name.clone()));
        let height = px(LANE * strip.time.lanes.len().max(1) as f32);
        div()
            .flex_none()
            .flex()
            .flex_col()
            .px_3()
            .pb_2()
            .text_sm()
            .child(
                div()
                    .id("profile-lanes")
                    .max_h(px(LANE * shown as f32))
                    .overflow_y_scroll()
                    .child(
                        div()
                            .flex()
                            .h(height)
                            .child(div().flex_none().w(px(NAMES)).text_color(quiet).children(names))
                            .child(
                                div()
                                    .id("profile-strip")
                                    .debug_selector(|| "profile-strip".into())
                                    .flex_1()
                                    .h_full()
                                    .cursor(CursorStyle::IBeam)
                                    .child(picture)
                                    .on_mouse_down(MouseButton::Left, cx.listener(Self::strip_down))
                                    .on_mouse_move(cx.listener(Self::strip_move))
                                    .on_mouse_up(MouseButton::Left, cx.listener(Self::strip_up))
                                    .on_mouse_up_out(MouseButton::Left, cx.listener(Self::strip_up))
                                    .on_hover(cx.listener(|this, over: &bool, _, cx| {
                                        if !over {
                                            this.profiler.strip.over = None;
                                            cx.notify();
                                        }
                                    })),
                            ),
                    ),
            )
            .child(div().pl(px(NAMES)).truncate().text_color(quiet).child(strip.text()))
            .into_any_element()
    }

    /// Writes the result to a file that `dotnet-trace`, Visual Studio and
    /// PerfView read too.
    pub(super) fn save_profile(&mut self, _: &SaveProfile, _: &mut Window, cx: &mut Context<Self>) {
        if self.profiler.trace.raw.is_empty() {
            return self.set_status("There is no profile to save", cx);
        }
        let folder = self.scan.as_ref().map(|scan| scan.solution.dir().to_path_buf());
        let folder = folder.or_else(dirs::document_dir).unwrap_or_default();
        let name = format!("{}.nettrace", self.profiler.name.trim_end_matches(".exe").trim_end_matches(".nettrace"));
        let asked = cx.prompt_for_new_path(&folder, Some(&name));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = asked.await else { return };
            this.update(cx, |this, cx| match std::fs::write(&path, &this.profiler.trace.raw) {
                Ok(()) => this.set_status(format!("{} was written", path.display()), cx),
                Err(error) => this.failed("The profile was not written", &error.into(), cx),
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn open_profile(&mut self, _: &OpenProfile, _: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open profile".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            this.update(cx, |this, cx| this.read_profile(path, cx)).ok();
        })
        .detach();
    }

    pub(super) fn read_profile(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let name: SharedString = path.file_name().unwrap_or_default().to_string_lossy().into_owned().into();
        self.set_status(format!("Opening {name}…"), cx);
        let read = cx.background_spawn(async move { Trace::open(&path) });
        cx.spawn(async move |this, cx| {
            let read = read.await;
            this.update(cx, |this, cx| match read {
                Ok(trace) => {
                    this.show_profile(name.clone(), trace, cx);
                    this.set_status(format!("{name} was opened"), cx);
                }
                Err(error) => this.failed(&format!("{name} was not opened"), &error, cx),
            })
            .ok();
        })
        .detach();
    }
}

fn draw(time: &Timeline, stretch: Option<&Range<u64>>, bounds: Bounds<Pixels>, window: &mut Window) {
    let (width, height) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    let x = |at: u64| at as f32 / time.end.max(1) as f32 * width;
    let mut put = |left: f32, top: f32, wide: f32, high: f32, color: Hsla| {
        let origin = bounds.origin + point(px(left), px(top));
        window.paint_quad(fill(Bounds::new(origin, size(px(wide), px(high))), color));
    };
    if let Some(stretch) = stretch {
        put(x(stretch.start), 0., x(stretch.end) - x(stretch.start), height, look::EDGE.rgb().into());
    }
    let faint = |shade: look::Shade| Hsla::from(shade.rgb()).opacity(0.35);
    for mark in time.marks.iter().filter(|mark| mark.collects()) {
        put(x(mark.start), 0., (x(mark.end) - x(mark.start)).max(1.), height, faint(look::CHOSEN));
    }
    let busy: Hsla = look::HEAT.rgb().into();
    for (at, lane) in time.lanes.iter().enumerate() {
        let floor = (at + 1) as f32 * LANE - 1.;
        put(0., floor, width, 1., look::LINE.rgb().into());
        let wide = width / lane.parts.len() as f32;
        for (part, share) in lane.parts.iter().enumerate().filter(|(_, share)| **share > 0.) {
            let high = (share * (LANE - 4.)).max(1.);
            put(part as f32 * wide, floor - high, wide, high, busy);
        }
    }
    for mark in time.marks.iter().filter(|mark: &&Mark| !mark.collects()) {
        // In the lane of its thread, or over all if that has none.
        let lane = time.lanes.iter().position(|lane| lane.thread == mark.thread);
        let (top, high) = lane.map_or((0., height), |lane| (lane as f32 * LANE, LANE - 1.));
        put(x(mark.start), top, 1.5, high, look::ERROR.rgb().into());
    }
}
