//! Sending the requests of `.http` files, and showing what comes back.

use std::collections::VecDeque;

use gpui_kit::component::input::EditorState;
use anyhow::Context as _;
use jiff::ZonedDateTime;

use super::*;
use crate::{
    database,
    http::{self, Answer, Request, Values},
};

actions!([ExecuteHere, RunAllRequests, ShowHttp]);

/// How many answers are kept.
const KEPT: usize = 100;
const ROW: f32 = 26.;

/// A request that was sent.
pub(super) struct Past {
    title: SharedString,
    method: SharedString,
    url: SharedString,
    at: ZonedDateTime,
    /// Or why there is no answer.
    pub answer: Result<Answer, SharedString>,
    /// Where it was sent from.
    from: (PathBuf, String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum View {
    #[default]
    Body,
    Headers,
    /// As it came.
    Raw,
}

pub(super) struct Http {
    agent: ureq::Agent,
    /// The chosen environment.
    pub environment: Option<String>,
    /// The last one first.
    pub history: VecDeque<Rc<Past>>,
    shown: usize,
    view: View,
    pub text: Entity<EditorState>,
    /// What is waited for.
    pub sending: Option<SharedString>,
    scroll: UniformListScrollHandle,
    _send: gpui_kit::Task<()>,
}

impl Http {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let text = cx.new(|cx| EditorState::new(window, cx).language("text").line_number(true).searchable(true));
        Self {
            agent: http::agent(),
            environment: None,
            history: VecDeque::new(),
            shown: 0,
            view: View::Body,
            text,
            sending: None,
            scroll: UniformListScrollHandle::new(),
            _send: gpui_kit::Task::ready(()),
        }
    }

    /// Forgets what belongs to the solution that was open, also its cookies.
    pub fn clear(&mut self) {
        self.agent = http::agent();
        (self.environment, self.shown, self.sending) = (None, 0, None);
        self.history.clear();
        self._send = gpui_kit::Task::ready(());
    }
}

/// Writes an answer where its request says, and tells where that was.
fn write_out(answer: &Answer, request: &Request, values: &Values, folder: &Path) -> Result<Option<PathBuf>> {
    let Some((path, over)) = &request.output else { return Ok(None) };
    let path = values.fill(path).map_err(|name| anyhow::anyhow!("{{{{{name}}}}} has no value"))?;
    let path = folder.join(path);
    std::fs::create_dir_all(path.parent().unwrap_or(folder))?;
    let (stem, end) = (path.file_stem().unwrap_or_default().to_string_lossy(), path.extension());
    let end = end.map(|end| format!(".{}", end.to_string_lossy())).unwrap_or_default();
    // Without `!` nothing is written over.
    let others = (1..).map(|count| path.with_file_name(format!("{stem}-{count}{end}")));
    let free = |place: &PathBuf| *over || !place.exists();
    let place = std::iter::once(path.clone()).chain(others).find(free).unwrap_or(path);
    std::fs::write(&place, &answer.body)?;
    Ok(Some(place))
}

impl Workspace {
    pub(super) fn show_http(&mut self, _: &ShowHttp, _: &mut Window, cx: &mut Context<Self>) {
        self.show_panel(Panel::Http, cx);
    }

    /// Runs the request that the cursor is in.
    pub(super) fn execute_here(&mut self, _: &ExecuteHere, window: &mut Window, cx: &mut Context<Self>) {
        if self.documents.get(self.active).is_some_and(|document| database::is_file(&document.path)) {
            return self.execute_sql(window, cx);
        }
        let Some(document) = self.documents.get(self.active).filter(|document| http::is_file(&document.path)) else {
            // The keys may mean something else there.
            return cx.propagate();
        };
        let row = document.editor.read(cx).cursor_position().line as usize;
        let file = http::read(&document.editor.read(cx).value());
        let Some(request) = file.requests.iter().find(|request| request.rows.contains(&row)) else {
            return self.set_status("There is no request here", cx);
        };
        self.run_requests(vec![request.row], window, cx);
    }

    pub(super) fn run_all_requests(&mut self, _: &RunAllRequests, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.documents.get(self.active).filter(|document| http::is_file(&document.path)) else {
            return self.set_status("Open a file with requests first", cx);
        };
        let file = http::read(&document.editor.read(cx).value());
        self.run_requests(file.requests.iter().map(|request| request.row).collect(), window, cx);
    }

    /// Where files for all requests may be: the solution's folder, or the file's own.
    fn http_root(&self, folder: &Path) -> PathBuf {
        let solution = self.scan.as_ref().and_then(|scan| scan.solution.path.parent());
        solution.filter(|root| folder.starts_with(root)).unwrap_or(folder).to_path_buf()
    }

    /// Sends the requests of the active file that start at `rows`, one after another.
    pub(super) fn run_requests(&mut self, rows: Vec<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.documents.get(self.active) else { return };
        if self.http.sending.is_some() {
            return self.set_status("Another request is being sent", cx);
        }
        let path = document.path.clone();
        let file = http::read(&document.editor.read(cx).value());
        let folder = path.parent().unwrap_or(Path::new("")).to_path_buf();
        let root = self.http_root(&folder);
        let requests: Vec<Request> = file.requests.into_iter().filter(|request| rows.contains(&request.row)).collect();
        let Some(first) = requests.first() else { return };
        self.http.sending = Some(first.title().into());
        self.show_panel(Panel::Http, cx);
        let (agent, chosen, own) = (self.http.agent.clone(), self.http.environment.clone(), file.variables);
        self.http._send = cx.spawn_in(window, async move |this, cx| {
            for request in requests {
                let Ok(answers) = this.update(cx, |this, cx| {
                    this.http.sending = Some(request.title().into());
                    cx.notify();
                    this.named_answers(&path)
                }) else {
                    return;
                };
                let title: SharedString = request.title().into();
                let method: SharedString = request.method.clone().into();
                let name = request.name.clone().unwrap_or_default();
                let mut url = SharedString::from(request.target.clone());
                let (agent, chosen, own, folder, root) = (agent.clone(), chosen.clone(), own.clone(), folder.clone(), root.clone());
                let scripts = request.scripts;
                let (sent, answer) = cx
                    .background_spawn(async move {
                        let mut sent = None;
                        let run = || {
                            let environment = match &chosen {
                                None => Vec::new(),
                                Some(chosen) => {
                                    let all = http::environments(&folder, &root)?;
                                    let found = all.into_iter().find(|(name, _)| name == chosen);
                                    found.with_context(|| format!("there is no environment {chosen}"))?.1
                                }
                            };
                            let values = Values { own, environment, answers };
                            let out = http::prepare(&request, &values, &folder)?;
                            sent = Some(out.url.clone());
                            let answer = http::send(&agent, &out)?;
                            let place = write_out(&answer, &request, &values, &folder)?;
                            anyhow::Ok((answer, place))
                        };
                        let answer = run();
                        (sent, answer)
                    })
                    .await;
                url = sent.map_or(url, SharedString::from);
                let done = this.update_in(cx, |this, window, cx| {
                    let place = answer.as_ref().ok().and_then(|(_, place)| place.clone());
                    let answer = answer.map(|(answer, _)| answer).map_err(|error| format!("{error:#}").into());
                    let mut status = match &answer {
                        Ok(answer) => format!("{title}: {}", answer.title()),
                        Err(error) => format!("{title}: {error}"),
                    };
                    if let Some(place) = place {
                        status.push_str(&format!(", written to {}", place.display()));
                    }
                    if scripts {
                        status.push_str("; its scripts were not run");
                    }
                    this.set_status(status, cx);
                    let past = Past { title, method, url, at: ZonedDateTime::now(), answer, from: (path.clone(), name) };
                    this.http.history.push_front(Rc::new(past));
                    this.http.history.truncate(KEPT);
                    this.show_answer(0, window, cx);
                });
                if done.is_err() {
                    return;
                }
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.http.sending = None;
                this.refresh(window, cx);
                cx.notify();
            });
        });
    }

    /// The last answers to a file's requests, by their names.
    fn named_answers(&self, path: &Path) -> HashMap<String, Answer> {
        let mut found = HashMap::new();
        for past in self.http.history.iter().rev().filter(|past| past.from.0 == path && !past.from.1.is_empty()) {
            if let Ok(answer) = &past.answer {
                found.insert(past.from.1.clone(), answer.clone());
            }
        }
        found
    }

    fn stop_request(&mut self, cx: &mut Context<Self>) {
        // The connection ends by itself; its answer is not wanted any more.
        self.http._send = gpui_kit::Task::ready(());
        if let Some(title) = self.http.sending.take() {
            self.set_status(format!("{title}: stopped waiting"), cx);
        }
        cx.notify();
    }

    fn show_answer(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.http.shown = index;
        let Some(past) = self.http.history.get(index) else { return };
        let (text, language) = match (&past.answer, self.http.view) {
            (Err(error), _) => (error.to_string(), "text"),
            (Ok(answer), View::Body) => (http::formatted(answer), http::language(answer)),
            (Ok(answer), View::Raw) => (String::from_utf8_lossy(&answer.body).replace("\r\n", "\n"), "text"),
            (Ok(answer), View::Headers) => {
                let lines = answer.headers.iter().map(|(name, value)| format!("{name}: {value}"));
                let first = format!("{} {}", answer.version, answer.title());
                (std::iter::once(first).chain(lines).collect::<Vec<_>>().join("\n"), "text")
            }
        };
        self.http.text.update(cx, |editor, cx| {
            editor.set_highlighter(language, cx);
            editor.set_value(text, window, cx);
        });
        cx.notify();
    }

    fn render_environments(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.entity();
        let chosen = self.http.environment.clone();
        let folder = self.documents.get(self.active).filter(|document| http::is_file(&document.path));
        let folder = folder.and_then(|document| Some(document.path.parent()?.to_path_buf()));
        let folder = folder.or_else(|| Some(self.scan.as_ref()?.solution.path.parent()?.to_path_buf()));
        let root = folder.as_ref().map(|folder| self.http_root(folder));
        let label = chosen.clone().unwrap_or("No Environment".into());
        Button::new("http-environment").outline().small().label(label).dropdown_caret(true).dropdown_menu(
            move |menu, _, _| {
                let found = folder.iter().zip(&root).map(|(folder, root)| http::environments(folder, root));
                let (names, wrong) = match found.last() {
                    Some(Ok(all)) => (all.into_iter().map(|(name, _)| name).collect(), None),
                    Some(Err(error)) => (Vec::new(), Some(format!("{error:#}"))),
                    None => (Vec::new(), None),
                };
                let all = std::iter::once(None).chain(names.into_iter().map(Some));
                let menu = all.fold(menu.scrollable(true).max_h(px(420.)), |menu, name| {
                    let (this, on) = (this.clone(), name == chosen);
                    let label = name.clone().unwrap_or("No Environment".into());
                    menu.item(PopupMenuItem::new(label).checked(on).on_click(move |_, _, cx| {
                        this.update(cx, |this, cx| {
                            this.http.environment = name.clone();
                            cx.notify();
                        })
                    }))
                });
                match wrong {
                    Some(wrong) => menu.item(PopupMenuItem::new(wrong).disabled(true)),
                    None => menu,
                }
            },
        )
    }

    fn render_past(&self, i: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let quiet = cx.theme().muted_foreground;
        let past = self.http.history[i].clone();
        let (code, shade) = match &past.answer {
            Ok(answer) if answer.status >= 400 => (answer.status.to_string(), look::ERROR),
            Ok(answer) => (answer.status.to_string(), look::RUNS),
            Err(_) => ("—".to_string(), look::ERROR),
        };
        div()
            .id(("http-past", i))
            .debug_selector(|| format!("http-past-{i}"))
            .w_full()
            .h(px(ROW))
            .px(px(10.))
            .flex()
            .items_center()
            .gap(px(8.))
            .whitespace_nowrap()
            .cursor_pointer()
            .map(|row| match i == self.http.shown {
                true => row.bg(look::TAB.rgb()),
                false => row.hover(|row| row.bg(cx.theme().list_hover)),
            })
            .child(div().flex_none().w(px(28.)).text_color(shade.rgb()).child(code))
            .child(div().flex_1().min_w_0().truncate().child(past.title.clone()))
            .child(div().flex_none().text_color(quiet).child(past.at.strftime("%H:%M:%S").to_string()))
            .on_click(cx.listener(move |this, _, window, cx| this.show_answer(i, window, cx)))
    }

    pub(super) fn render_http(&self, cx: &mut Context<Self>) -> AnyElement {
        let quiet = cx.theme().muted_foreground;
        let bar = div().flex_none().h(px(34.)).px(px(8.)).flex().items_center().gap(px(8.));
        let sending = self.http.sending.clone();
        let left = div().flex_none().w(px(300.)).h_full().flex().flex_col().border_r_1().border_color(look::FRAME.rgb());
        let list = uniform_list(
            "http-history",
            self.http.history.len(),
            cx.processor(|this, range: Range<usize>, _, cx| range.map(|i| this.render_past(i, cx)).collect::<Vec<_>>()),
        );
        let left = left
            .child(
                bar.child(self.render_environments(cx))
                    .child(div().flex_1())
                    .child(
                        button("http-stop", icons::STOP, "Stop Waiting")
                            .disabled(sending.is_none())
                            .on_click(cx.listener(|this, _, _, cx| this.stop_request(cx))),
                    )
                    .child(button("http-clear", icons::DELETE, "Clear History").on_click(cx.listener(|this, _, window, cx| {
                        this.http.history.clear();
                        this.http.text.update(cx, |editor, cx| editor.set_value("", window, cx));
                        cx.notify();
                    }))),
            )
            .children(sending.map(|title| {
                div().h(px(ROW)).px(px(10.)).text_color(quiet).truncate().child(format!("Sending {title}…"))
            }))
            .child(list.track_scroll(&self.http.scroll).flex_1().min_h_0());
        let page = div().size_full().flex().text_sm().child(left);
        let Some(past) = self.http.history.get(self.http.shown) else {
            let hint = div().flex_1().h_full().flex().items_center().justify_center().text_color(quiet);
            return page.child(hint.child("Run a request in a .http file to see its answer")).into_any_element();
        };
        let tab = |id: &'static str, label: &'static str, view: View| {
            chosen_tab(self.http.view == view).id(id).px(px(8.)).cursor_pointer().child(label).on_click(cx.listener(
                move |this, _, window, cx| {
                    this.http.view = view;
                    this.show_answer(this.http.shown, window, cx);
                },
            ))
        };
        let told = match &past.answer {
            Ok(answer) => {
                let shade = if answer.status >= 400 { look::ERROR } else { look::RUNS };
                let detail = format!("{} ms, {}", answer.time.as_millis(), http::size(answer.body.len()));
                div()
                    .flex()
                    .gap(px(10.))
                    .child(div().text_color(shade.rgb()).font_weight(FontWeight::SEMIBOLD).child(answer.title()))
                    .child(div().text_color(quiet).child(detail))
            }
            Err(_) => div().text_color(look::ERROR.rgb()).child("No answer"),
        };
        let place = past.from.0.clone();
        let line = div()
            .flex_none()
            .h(px(34.))
            .px(px(10.))
            .flex()
            .items_center()
            .gap(px(8.))
            .whitespace_nowrap()
            .child(told.flex_none())
            .child(
                div().id("http-from").flex_1().min_w_0().truncate().text_color(quiet).cursor_pointer().child(format!(
                    "{} {}",
                    past.method, past.url
                )).on_click(cx.listener(move |this, _, window, cx| this.open_file(&place, None, window, cx))),
            )
            .when(past.answer.is_ok(), |line| {
                line.child(tab("http-body", "Body", View::Body))
                    .child(tab("http-raw", "Raw", View::Raw))
                    .child(tab("http-headers", "Headers", View::Headers))
            });
        let text = Editor::new(&self.http.text).xsmall().h_full().bordered(false).readonly(true);
        page.child(
            div().flex_1().min_w_0().h_full().flex().flex_col().child(line).child(div().flex_1().min_h_0().child(text)),
        )
        .into_any_element()
    }
}
