//! The page of the settings for NuGet: its package sources and its caches.
//! What is changed here is written at once, as other programs read it too.

use gpui_kit::component::{
    checkbox::Checkbox,
    input::{Input, InputState},
};

use super::*;
use crate::sources::{self, Cache, Login, Places, Scope, Source, bytes};

const LABEL: f32 = 90.;

pub(super) struct SourceEditor {
    places: Places,
    pub sources: Vec<Source>,
    /// The files that cannot be read.
    wrong: Vec<String>,
    /// The one that is edited; without one, a new one is typed.
    pub shown: Option<String>,
    pub name: Entity<InputState>,
    pub url: Entity<InputState>,
    pub user: Entity<InputState>,
    pub password: Entity<InputState>,
    /// Where a new one goes.
    pub scope: Scope,
    said: Option<SharedString>,
    pub caches: Vec<Cache>,
    /// The caches are counted or cleared.
    pub counting: bool,
    workspace: WeakEntity<Workspace>,
}

fn whose(scope: Scope) -> &'static str {
    match scope {
        Scope::Solution => "Solution",
        Scope::User => "User",
        Scope::Machine => "Computer",
    }
}

impl SourceEditor {
    pub fn new(workspace: WeakEntity<Workspace>, dir: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut line = |hint: &'static str| cx.new(|cx| InputState::new(window, cx).placeholder(hint));
        let (name, url, user) = (line("Such as nuget.org"), line("A URL or a folder"), line("Empty if none is needed"));
        let password = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder("Or %NAME% of a variable"));
        let places = Places::real(dir);
        let scope = if places.solution.is_some() { Scope::Solution } else { Scope::User };
        let (sources, wrong) = sources::read(&places);
        Self {
            places,
            sources,
            wrong,
            shown: None,
            name,
            url,
            user,
            password,
            scope,
            said: None,
            caches: Vec::new(),
            counting: false,
            workspace,
        }
    }

    pub fn finds(&self, query: &str) -> bool {
        self.sources.iter().any(|one| one.name.to_lowercase().contains(query) || one.url.to_lowercase().contains(query))
    }

    #[cfg(test)]
    pub fn said(&self) -> &str {
        self.said.as_deref().unwrap_or_default()
    }

    fn source(&self) -> Option<&Source> {
        self.sources.iter().find(|one| Some(&one.name) == self.shown.as_ref())
    }

    /// Puts a source in the fields, or empties them for a new one.
    pub fn show(&mut self, name: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.shown = name;
        let (name, url, user) = match self.source() {
            Some(one) => (one.name.clone(), one.url.clone(), one.user.clone().unwrap_or_default()),
            None => Default::default(),
        };
        for (input, text) in [(&self.name, name), (&self.url, url), (&self.user, user), (&self.password, String::new())] {
            input.update(cx, |input, cx| input.set_value(text, window, cx));
        }
        cx.notify();
    }

    /// Reads the files again after a change, or says why there was none.
    fn changed(&mut self, result: Result<()>, cx: &mut Context<Self>) -> bool {
        self.said = result.as_ref().err().map(|error| format!("Not changed: {error:#}").into());
        (self.sources, self.wrong) = sources::read(&self.places);
        self.workspace.update(cx, |this, cx| this.sources_changed(cx)).ok();
        cx.notify();
        result.is_ok()
    }

    pub fn turn(&mut self, name: &str, on: bool, cx: &mut Context<Self>) {
        let Some(source) = self.sources.iter().find(|one| one.name == name) else { return };
        let result = sources::turn(&self.places, source, on);
        self.changed(result, cx);
    }

    /// Writes what is typed.
    pub fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = |input: &Entity<InputState>| input.read(cx).value().to_string();
        let (name, url) = (text(&self.name).trim().to_string(), text(&self.url));
        let (user, password) = (text(&self.user).trim().to_string(), text(&self.password));
        let old = self.source();
        let had = old.and_then(|one| one.user.clone()).unwrap_or_default();
        // The same user without a password keeps the one there is.
        let login = (!password.is_empty() || !user.is_empty() && user != had).then(|| Login { user: user.clone(), password });
        let result = match old {
            Some(old) => sources::edit(&self.places, old, &name, &url, login.as_ref()).and_then(|()| {
                match user.is_empty() && !had.is_empty() {
                    true => sources::forget_login(&self.places, &name),
                    false => Ok(()),
                }
            }),
            None => sources::add(&self.places, self.scope, &name, &url, login.as_ref()),
        };
        if self.changed(result, cx) {
            self.show(Some(name), window, cx);
        }
    }

    pub fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.source() else { return };
        let result = sources::remove(&self.places, source);
        if self.changed(result, cx) {
            self.show(None, window, cx);
        }
    }

    /// Asks in the workspace, and goes on here.
    fn ask(
        &self,
        [title, question, yes]: [&'static str; 3],
        about: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let (this, question) = (cx.entity(), format!("{about}\n{question}"));
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.confirm(PromptLevel::Warning, title, &question, yes, window, cx, move |_, window, cx| {
                    // Not from within the workspace, which it changes.
                    window.defer(cx, move |window, cx| this.update(cx, |this, cx| then(this, window, cx)));
                });
            })
            .ok();
    }

    pub fn ask_remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.source() else { return };
        let about = format!("Remove {} from {}?", source.name, source.file.display());
        let words = ["Remove Package Source", "Its login is removed with it.", "Remove"];
        self.ask(words, about, window, cx, Self::remove);
    }

    /// Counts the caches, after clearing some of them.
    pub fn count(&mut self, clear: Vec<Cache>, cx: &mut Context<Self>) {
        if self.counting {
            return;
        }
        self.counting = true;
        cx.notify();
        let work = cx.background_spawn(async move {
            let cleared: Result<()> = clear.iter().try_for_each(Cache::clear);
            (cleared, sources::caches())
        });
        cx.spawn(async move |this, cx| {
            let (cleared, caches) = work.await;
            this.update(cx, |this, cx| {
                this.counting = false;
                let failed = cleared.err().map(|error| format!("Not everything was cleared: {error:#}"));
                let uncounted = caches.as_ref().err().map(|error| format!("The caches were not found: {error:#}"));
                this.said = failed.or(uncounted).map(Into::into);
                if let Ok(caches) = caches {
                    this.caches = caches;
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn ask_clear(&mut self, caches: Vec<Cache>, window: &mut Window, cx: &mut Context<Self>) {
        let all: u64 = caches.iter().filter_map(|one| one.size).sum();
        let folders: Vec<_> = caches.iter().map(|one| one.path.display().to_string()).collect();
        let about = format!("Delete {} in these folders?\n{}", bytes(all), folders.join("\n"));
        let words = ["Clear NuGet Caches", "All solutions share them. What is needed is downloaded again.", "Clear"];
        self.ask(words, about, window, cx, move |this, _, cx| this.count(caches, cx));
    }

    fn render_source(&self, at: usize, one: &Source, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let quiet = cx.theme().muted_foreground;
        let (name, turned) = (one.name.clone(), one.name.clone());
        let login = one.user.as_ref().map(|user| {
            let bare = one.bare.then(|| div().flex_none().child(icons::WARNING));
            div().flex().flex_none().gap(px(4.)).text_color(quiet).children(bare).child(user.clone())
        });
        div()
            .id(("source", at))
            .debug_selector(|| format!("source-{at}"))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .px(px(8.))
            .py(px(4.))
            .rounded(px(5.))
            .cursor_pointer()
            .when(self.shown.as_ref() == Some(&one.name), |row| row.bg(look::SELECTED.rgb()))
            .child(
                Checkbox::new(("source-on", at))
                    .checked(one.on)
                    .on_click(cx.listener(move |this, on: &bool, _, cx| this.turn(&turned, *on, cx))),
            )
            .child(div().flex_none().child(one.name.clone()))
            .child(div().flex_1().min_w_0().truncate().text_color(quiet).child(one.url.clone()))
            .children(login)
            .child(div().flex_none().text_color(quiet).child(whose(one.scope)))
            .on_click(cx.listener(move |this, _, window, cx| this.show(Some(name.clone()), window, cx)))
    }

    /// The fields of the source that is chosen, or of a new one.
    fn render_fields(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let quiet = cx.theme().muted_foreground;
        let source = self.source();
        let (new, fixed) = (source.is_none(), source.is_some_and(|one| one.scope == Scope::Machine));
        let line = |label: &'static str| {
            let label = div().w(px(LABEL)).flex_none().child(label);
            div().flex().items_center().gap(px(10.)).child(label)
        };
        let field = |label, input: &Entity<InputState>| {
            line(label).child(div().flex_1().child(Input::new(input).small().disabled(fixed)))
        };
        let this = cx.entity();
        let place = match source {
            Some(one) => div().min_w_0().truncate().text_color(quiet).child(one.file.display().to_string()).into_any_element(),
            None => {
                let scopes: Vec<_> = [Scope::Solution, Scope::User]
                    .into_iter()
                    .filter_map(|scope| Some((scope, self.places.file(scope).ok()?.display().to_string())))
                    .collect();
                let now = self.scope;
                let label = scopes.iter().find(|(scope, _)| *scope == now).map(|(_, file)| file.clone());
                let pick = Button::new("source-file").outline().small().label(label.unwrap_or_default());
                pick.dropdown_caret(true)
                    .dropdown_menu(move |menu, _, _| {
                        scopes.iter().fold(menu, |menu, (scope, file)| {
                            let (this, scope) = (this.clone(), *scope);
                            let item = PopupMenuItem::new(format!("{}: {file}", whose(scope))).checked(scope == now);
                            menu.item(item.on_click(move |_, _, cx| {
                                this.update(cx, |this, cx| {
                                    this.scope = scope;
                                    cx.notify();
                                })
                            }))
                        })
                    })
                    .into_any_element()
            }
        };
        let bare = source.is_some_and(|one| one.bare).then(|| {
            let said = "The file holds this password for all to read. Type it again to have it locked up.";
            div().flex().gap(px(6.)).child(icons::WARNING).child(said)
        });
        let button = |id, label| Button::new(id).outline().small().label(label);
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(6.))
            .child(field("Name:", &self.name))
            .child(field("Source:", &self.url))
            .child(field("User name:", &self.user))
            .child(field("Password:", &self.password))
            .children(bare)
            .child(line("File:").child(place))
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(
                        button("save-source", if new { "Add" } else { "Apply" })
                            .disabled(fixed)
                            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                    )
                    .when(!new, |row| {
                        let remove = button("remove-source", "Remove…").disabled(fixed);
                        let other = button("new-source", "New Source");
                        row.child(remove.on_click(cx.listener(|this, _, window, cx| this.ask_remove(window, cx))))
                            .child(other.on_click(cx.listener(|this, _, window, cx| this.show(None, window, cx))))
                    }),
            )
    }

    fn render_caches(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let quiet = cx.theme().muted_foreground;
        let button = |id: ElementId, label| Button::new(id).outline().xsmall().label(label).disabled(self.counting);
        let rows = self.caches.iter().enumerate().map(|(at, one)| {
            let cache = one.clone();
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(div().flex_none().child(one.title().to_string()))
                .child(div().flex_1().min_w_0().truncate().text_color(quiet).child(one.path.display().to_string()))
                .child(div().flex_none().debug_selector(|| format!("cache-{at}")).child(one.size.map(bytes).unwrap_or_default()))
                .child(button(("clear-cache", at).into(), "Clear…").disabled(self.counting || one.size == Some(0)).on_click(
                    cx.listener(move |this, _, window, cx| this.ask_clear(vec![cache.clone()], window, cx)),
                ))
        });
        let rows: Vec<_> = rows.collect();
        let label = match (self.counting, rows.is_empty()) {
            (true, _) => "Counting…",
            (_, true) => "Show Sizes",
            _ => "Count Again",
        };
        let all = (!rows.is_empty()).then(|| {
            button("clear-caches".into(), "Clear All…")
                .on_click(cx.listener(|this, _, window, cx| this.ask_clear(this.caches.clone(), window, cx)))
        });
        let head = div().flex().items_center().gap(px(8.)).child(div().flex_1().font_weight(FontWeight::SEMIBOLD).child("Caches"));
        let count = button("count-caches".into(), label).on_click(cx.listener(|this, _, _, cx| this.count(Vec::new(), cx)));
        div().flex().flex_col().flex_none().gap(px(4.)).child(head.child(count).children(all)).children(rows)
    }
}

impl Render for SourceEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let quiet = cx.theme().muted_foreground;
        let rows: Vec<_> = self.sources.iter().enumerate().map(|(at, one)| self.render_source(at, one, cx)).collect();
        let none = rows.is_empty().then(|| div().p(px(8.)).text_color(quiet).child("There are no package sources."));
        let wrong = self.wrong.iter().map(|text| {
            let icon = div().flex_none().child(icons::WARNING);
            div().flex().flex_none().gap(px(8.)).px(px(8.)).child(icon).child(div().min_w_0().child(text.clone()))
        });
        let wrong: Vec<_> = wrong.collect();
        div()
            .id("nuget")
            .size_full()
            .flex()
            .flex_col()
            .gap(px(10.))
            .overflow_y_scroll()
            .child(
                div()
                    .id("sources")
                    .flex()
                    .flex_col()
                    .flex_none()
                    .max_h(px(170.))
                    .p(px(4.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .overflow_y_scroll()
                    .children(rows)
                    .children(wrong)
                    .children(none),
            )
            .child(self.render_fields(cx))
            .children(self.said.clone().map(|said| div().flex_none().child(said)))
            .child(self.render_caches(cx))
            .child(div().flex_none().text_xs().text_color(quiet).child("Changes here are written at once, also without OK."))
    }
}

impl Workspace {
    /// Another source may have other packages.
    fn sources_changed(&mut self, cx: &mut Context<Self>) {
        self.packages.stale = true;
        if self.panel == Some(Panel::Packages) {
            self.read_packages(cx);
        }
    }
}
