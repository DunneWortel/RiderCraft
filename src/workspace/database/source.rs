//! Asks where a database is.

use gpui_kit::component::checkbox::Checkbox;

use super::*;
use crate::database::Secure;

/// What is typed about a source.
#[derive(Clone)]
struct Form {
    /// What has no field of its own, and the choices.
    source: Rc<RefCell<Source>>,
    name: Entity<InputState>,
    file: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    database: Entity<InputState>,
    user: Entity<InputState>,
    password: Entity<InputState>,
    /// What a try to connect gave, and whether it went well.
    tried: Rc<RefCell<Option<(SharedString, bool)>>>,
}

impl Form {
    /// The source as it is typed, and its password if there is one.
    fn read(&self, cx: &App) -> Result<(Source, Option<String>)> {
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_string();
        let mut source = self.source.borrow().clone();
        source.name = text(&self.name);
        if source.kind == Kind::Sqlite {
            source.file = PathBuf::from(text(&self.file));
            anyhow::ensure!(source.file.is_absolute(), "The file needs its whole path");
        } else {
            source.host = text(&self.host);
            anyhow::ensure!(!source.host.is_empty(), "The host is missing");
            source.port = text(&self.port).parse().map_err(|_| anyhow::anyhow!("The port is not a number"))?;
            source.database = text(&self.database);
            source.user = text(&self.user);
        }
        let password = self.password.read(cx).value().to_string();
        Ok((source, Some(password).filter(|password| !password.is_empty())))
    }
}

impl Workspace {
    /// Asks for a new source, or changes one that is there.
    pub(in crate::workspace) fn edit_source(&mut self, source: Source, window: &mut Window, cx: &mut Context<Self>) {
        let fresh = self.databases.source(&source.id).is_none();
        let mut input = |text: String, hint: &'static str| {
            cx.new(|cx| InputState::new(window, cx).default_value(text).placeholder(hint))
        };
        let title = Source { name: String::new(), ..source.clone() };
        let port = if source.port == 0 { String::new() } else { source.port.to_string() };
        let form = Form {
            name: input(source.name.clone(), "Named after the database"),
            file: input(source.file.display().to_string(), "A file that is there"),
            host: input(source.host.clone(), "localhost"),
            port: input(port, ""),
            database: input(source.database.clone(), ""),
            user: input(source.user.clone(), ""),
            password: input(String::new(), if fresh { "Asked for when it is empty" } else { "Empty leaves it as it is" }),
            source: Rc::new(RefCell::new(source)),
            tried: Rc::default(),
        };
        form.password.update(cx, |input, cx| input.set_masked(true, window, cx));
        let (this, kind) = (cx.entity().downgrade(), title.kind);
        window.open_dialog(cx, move |dialog, _, cx| {
            let labeled = |label: &'static str, input: AnyElement| {
                let label = div().w(px(90.)).flex_none().text_color(cx.theme().muted_foreground).child(label);
                div().flex().items_center().gap_2().child(label).child(div().flex_1().min_w_0().child(input))
            };
            let field = |label, input: &Entity<InputState>| labeled(label, Input::new(input).into_any_element());
            let source = form.source.borrow().clone();
            let body = div().flex().flex_col().gap_3().text_sm().child(field("Name", &form.name));
            let body = match kind {
                Kind::Sqlite => {
                    let file = form.file.clone();
                    let choose = Button::new("source-file").outline().label("Choose…").on_click(move |_, window, cx| {
                        let asked = cx.prompt_for_paths(PathPromptOptions {
                            files: true,
                            directories: false,
                            multiple: false,
                            prompt: None,
                        });
                        let file = file.clone();
                        window
                            .spawn(cx, async move |cx| {
                                let Ok(Ok(Some(paths))) = asked.await else { return };
                                let path = paths[0].display().to_string();
                                file.update_in(cx, |input, window, cx| input.set_value(path, window, cx)).ok();
                            })
                            .detach();
                    });
                    let input = div().flex().gap_2().child(div().flex_1().child(Input::new(&form.file))).child(choose);
                    body.child(labeled("File", input.into_any_element()))
                }
                _ => {
                    let check = |id: &'static str, label: &'static str, on: bool, set: fn(&mut Source, bool)| {
                        let source = form.source.clone();
                        Checkbox::new(id).label(label).checked(on).on_click(move |on: &bool, window, _| {
                            set(&mut source.borrow_mut(), *on);
                            window.refresh();
                        })
                    };
                    let picked = form.source.clone();
                    let secure = Button::new("source-secure").outline().small().label(source.secure.label());
                    let secure = secure.dropdown_caret(true).dropdown_menu(move |menu: PopupMenu, _, _| {
                        Secure::ALL.into_iter().fold(menu, |menu, one| {
                            let picked = picked.clone();
                            let item = PopupMenuItem::new(one.label()).checked(one == picked.borrow().secure);
                            menu.item(item.on_click(move |_, window, _| {
                                picked.borrow_mut().secure = one;
                                window.refresh();
                            }))
                        })
                    });
                    body.child(field("Host", &form.host))
                        .child(field("Port", &form.port))
                        .child(field("Database", &form.database))
                        .children((kind == Kind::SqlServer && cfg!(windows)).then(|| {
                            labeled("", check("source-windows", "Sign in as the Windows user", source.windows, |source, on| {
                                source.windows = on
                            }).into_any_element())
                        }))
                        .children((!source.windows).then(|| field("User", &form.user)))
                        .children((!source.windows).then(|| field("Password", &form.password)))
                        .children((!source.windows && database::remembers()).then(|| {
                            let label = "Keep the password in Windows Credential Manager";
                            let remember = check("source-remember", label, source.remember, |source, on| source.remember = on);
                            labeled("", remember.into_any_element())
                        }))
                        .child(labeled("Connection", secure.into_any_element()))
                }
            };
            let tried = form.tried.borrow().clone().map(|(text, well)| {
                let shade = if well { look::RUNS } else { look::ERROR };
                div().text_color(shade.rgb()).child(text)
            });
            let test = {
                let form = form.clone();
                Button::new("source-test").outline().label("Test Connection").on_click(move |_, window, cx| {
                    try_source(&form, window, cx)
                })
            };
            let accept = {
                let (form, this) = (form.clone(), this.clone());
                move |window: &mut Window, cx: &mut App| match form.read(cx) {
                    Ok((source, password)) => {
                        this.update(cx, |this, cx| this.keep_source(source, password, window, cx)).ok();
                        true
                    }
                    Err(error) => {
                        form.tried.replace(Some((error.to_string().into(), false)));
                        window.refresh();
                        false
                    }
                }
            };
            let save = Button::new("accept").primary().label(if fresh { "Add" } else { "Save" }).on_click({
                let accept = accept.clone();
                move |_, window, cx| {
                    if accept(window, cx) {
                        window.close_dialog(cx);
                    }
                }
            });
            dialog
                .title(format!("{} Data Source", kind.label()))
                .w(px(520.))
                .on_ok(move |_, window, cx| accept(window, cx))
                .child(
                    body.children(tried)
                        .child(div().flex().gap_2().child(test).child(div().flex_1()).child(save)),
                )
        });
    }

    fn keep_source(&mut self, source: Source, password: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let id = source.id.clone();
        let old = self.databases.sources.iter_mut().find(|old| old.id == id);
        // One that the user no longer wants to be kept is not kept.
        let password = match password {
            None if !source.remember && old.as_ref().is_some_and(|old| old.remember) => database::password(&id),
            password => password,
        };
        if let Some(password) = password {
            database::forget(&id);
            if let Err(error) = database::keep(&id, &password, source.remember) {
                self.failed("The password was not kept", &error, cx);
            }
        }
        match self.databases.sources.iter_mut().find(|old| old.id == id) {
            Some(old) => *old = source,
            None => self.databases.sources.push(source),
        }
        self.databases.leave(&id);
        self.databases.save();
        self.databases.chosen = id.clone();
        self.show_panel(Panel::Database, cx);
        // With a dialog of its own, after this one is gone.
        let this = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            this.update(cx, |this, cx| this.read_source(&id, window, cx)).ok();
        });
    }

    pub(in crate::workspace) fn remove_source(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.databases.source(id).cloned() else { return };
        let title = format!("Remove {}?", source.title());
        let question = "The database itself stays as it is, and so do its consoles.";
        self.confirm(PromptLevel::Warning, &title, question, "Remove", window, cx, move |this, _, cx| {
            database::forget(&source.id);
            this.databases.leave(&source.id);
            this.databases.sources.retain(|other| other.id != source.id);
            this.databases.grids.retain(|grid| grid.source != source.id);
            this.databases.shown = 0;
            this.databases.known.borrow_mut().uses.retain(|_, used| *used != source.id);
            this.databases.save();
            cx.notify();
        });
    }
}

/// Connects once with what is typed, and says how it went.
fn try_source(form: &Form, window: &mut Window, cx: &mut App) {
    let (source, password) = match form.read(cx) {
        Ok(read) => read,
        Err(error) => {
            form.tried.replace(Some((error.to_string().into(), false)));
            return window.refresh();
        }
    };
    form.tried.replace(Some(("Connecting…".into(), true)));
    window.refresh();
    let tried = form.tried.clone();
    let done = cx.background_spawn(async move {
        let password = password.or_else(|| database::password(&source.id));
        database::connect(&source, password.as_deref()).map(drop)
    });
    window
        .spawn(cx, async move |cx| {
            let told = match done.await {
                Ok(()) => ("It works".into(), true),
                Err(error) => (format!("{error:#}").into(), false),
            };
            tried.replace(Some(told));
            cx.update(|window, _| window.refresh()).ok();
        })
        .detach();
}
