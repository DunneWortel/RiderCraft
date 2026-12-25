//! Asks how a project is to be published, and does it in a terminal.

use std::ffi::OsStr;

use gpui_kit::component::{checkbox::Checkbox, input::{Input, InputState}, menu::PopupMenu};

use super::*;
use crate::publish::{self, Profile, RUNTIMES, Target};

actions!([PublishProject]);

/// What is chosen and typed.
#[derive(Clone)]
struct Form {
    project: PathBuf,
    /// All but what has a field.
    profile: Rc<RefCell<Profile>>,
    /// The name it has on disk, if it is there.
    saved: Rc<RefCell<Option<String>>>,
    name: Entity<InputState>,
    folder: Entity<InputState>,
    image: Entity<InputState>,
    tag: Entity<InputState>,
    wrong: Rc<RefCell<Option<SharedString>>>,
}

impl Form {
    fn show(&self, profile: Profile, saved: bool, window: &mut Window, cx: &mut App) {
        for (input, text) in [
            (&self.name, &profile.name),
            (&self.folder, &profile.folder),
            (&self.image, &profile.image),
            (&self.tag, &profile.tag),
        ] {
            input.update(cx, |input, cx| input.set_value(text.clone(), window, cx));
        }
        self.saved.replace(saved.then(|| profile.name.clone()));
        self.profile.replace(profile);
        self.wrong.take();
        window.refresh();
    }

    /// Writes the profile down. What is wrong is shown in the dialog.
    fn save(&self, window: &mut Window, cx: &App) -> Option<Profile> {
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_string();
        let mut profile = self.profile.borrow().clone();
        profile.name = text(&self.name);
        profile.folder = text(&self.folder);
        profile.image = text(&self.image);
        profile.tag = text(&self.tag);
        let known = self.saved.borrow().as_ref() == Some(&profile.name);
        match profile.save(&self.project, known) {
            Ok(_) => Some(profile),
            Err(error) => {
                self.wrong.replace(Some(format!("{error:#}").into()));
                window.refresh();
                None
            }
        }
    }
}

/// A button that offers some values and tells which was taken.
fn choice(
    id: &'static str,
    chosen: String,
    offers: Vec<String>,
    form: &Form,
    take: impl Fn(&mut Profile, String) + Clone + 'static,
) -> AnyElement {
    // Nothing chosen has a name too.
    let label = |text: &str| if text.is_empty() { "Any (portable)".to_string() } else { text.to_string() };
    let form = form.clone();
    Button::new(id)
        .outline()
        .small()
        .label(label(&chosen))
        .dropdown_caret(true)
        .dropdown_menu(move |menu: PopupMenu, _, _| {
            offers.iter().fold(menu, |menu, offer| {
                let (form, take, value) = (form.clone(), take.clone(), offer.clone());
                menu.item(PopupMenuItem::new(label(offer)).checked(*offer == chosen).on_click(move |_, window, _| {
                    let mut profile = form.profile.borrow_mut();
                    take(&mut profile, value.clone());
                    profile.settle();
                    window.refresh();
                }))
            })
        })
        .into_any_element()
}

impl Workspace {
    /// For the project that is started, or the only one.
    pub(super) fn publish_project(&mut self, _: &PublishProject, window: &mut Window, cx: &mut Context<Self>) {
        let first = || self.scan.as_ref()?.solution.projects.first().map(|project| project.path.clone());
        match self.configurations.chosen().map(|one| one.project.clone()).or_else(first) {
            Some(project) => self.ask_publish(project, window, cx),
            None => self.set_status("Open a solution first", cx),
        }
    }

    pub(super) fn ask_publish(&mut self, project: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if unreal::is_project(&project) {
            return self.set_status("Unreal projects are packaged by the editor: Platforms, Package Project", cx);
        }
        let (profiles, others) = publish::read(&project);
        let mut frameworks = self
            .scan
            .as_ref()
            .and_then(|scan| {
                let at = scan.solution.projects.iter().position(|one| one.path == project)?;
                scan.needs.get(at).map(|needs| needs.frameworks.clone())
            })
            .unwrap_or_default();
        if frameworks.len() < 2 {
            frameworks.clear(); // There is nothing to choose.
        }
        let mut input = || cx.new(|cx| InputState::new(window, cx));
        let form = Form {
            profile: Rc::new(RefCell::new(Profile::new(Target::Folder, &project))),
            saved: Rc::default(),
            name: input(),
            folder: input(),
            image: input(),
            tag: input(),
            wrong: Rc::default(),
            project,
        };
        let fresh = {
            let (project, framework) = (form.project.clone(), frameworks.first().cloned());
            move |target| Profile { framework: framework.clone(), ..Profile::new(target, &project) }
        };
        let first = profiles.first().cloned();
        let saved = first.is_some();
        form.show(first.unwrap_or_else(|| fresh(Target::Folder)), saved, window, cx);

        let title = format!("Publish {}", form.project.file_stem().unwrap_or_default().to_string_lossy());
        let this = cx.entity().downgrade();
        let opening = Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            if opening.replace(false) {
                form.name.update(cx, |input, cx| input.focus(window, cx));
            }
            let quiet = cx.theme().muted_foreground;
            let labeled = |label: &'static str, input: AnyElement| {
                let label = div().w(px(100.)).flex_none().text_color(quiet).child(label);
                div().flex().items_center().gap_2().child(label).child(div().flex_1().min_w_0().flex().child(input))
            };
            let field = |label, input: &Entity<InputState>| labeled(label, Input::new(input).into_any_element());
            let profile = form.profile.borrow().clone();

            let picker = {
                let (form, profiles, others, fresh) = (form.clone(), profiles.clone(), others.clone(), fresh.clone());
                let label = form.saved.borrow().clone().unwrap_or_else(|| "New profile".into());
                Button::new("publish-profile").outline().small().label(label).dropdown_caret(true).dropdown_menu(
                    move |menu: PopupMenu, _, _| {
                        let offer = |label: String, profile: Profile, saved: bool| {
                            let form = form.clone();
                            PopupMenuItem::new(label)
                                .on_click(move |_, window, cx| form.show(profile.clone(), saved, window, cx))
                        };
                        let menu = profiles.iter().fold(menu, |menu, one| menu.item(offer(one.name.clone(), one.clone(), true)));
                        let menu = others.iter().fold(menu, |menu, name| {
                            menu.item(PopupMenuItem::new(format!("{name} (goes elsewhere, not supported)")).disabled(true))
                        });
                        menu.separator()
                            .item(offer("New: to a folder".into(), fresh(Target::Folder), false))
                            .item(offer("New: to a container image".into(), fresh(Target::Container), false))
                    },
                )
            };
            let mut configurations = vec!["Release".to_string(), "Debug".to_string()];
            if !configurations.contains(&profile.configuration) {
                configurations.push(profile.configuration.clone());
            }
            let mut runtimes: Vec<String> = RUNTIMES.map(String::from).to_vec();
            if !runtimes.contains(&profile.runtime) {
                runtimes.push(profile.runtime.clone());
            }
            let configuration = choice("publish-configuration", profile.configuration.clone(), configurations, &form, |to, text| {
                to.configuration = text
            });
            let runtime = choice("publish-runtime", profile.runtime.clone(), runtimes, &form, |to, text| to.runtime = text);
            let framework = (!frameworks.is_empty()).then(|| {
                let chosen = profile.framework.clone().unwrap_or_default();
                choice("publish-framework", chosen, frameworks.clone(), &form, |to, text| to.framework = Some(text))
            });
            let known = !profile.runtime.is_empty();
            let check = |id: &'static str, label: &'static str, on: bool, ready: bool, set: fn(&mut Profile, bool)| {
                let form = form.clone();
                Checkbox::new(id).label(label).checked(on).disabled(!ready).on_click(move |on: &bool, window, _| {
                    let mut profile = form.profile.borrow_mut();
                    set(&mut profile, *on);
                    profile.settle();
                    window.refresh();
                })
            };
            let to_folder = profile.target == Target::Folder;
            let checks = div()
                .flex()
                .flex_col()
                .gap_2()
                .child(check("publish-self-contained", "Bring .NET along (self-contained)", profile.self_contained, known, |to, on| {
                    to.self_contained = on
                }))
                .children(to_folder.then(|| {
                    check("publish-single-file", "As a single file", profile.single_file, known, |to, on| to.single_file = on)
                }))
                .child(check("publish-ready-to-run", "Compile ahead, to start faster (ReadyToRun)", profile.ready_to_run, known, |to, on| {
                    to.ready_to_run = on
                }))
                .child(check("publish-trimmed", "Leave out code that is not used (trimming)", profile.trimmed, profile.self_contained, |to, on| {
                    to.trimmed = on
                }));

            let go = {
                let (form, this) = (form.clone(), this.clone());
                move |window: &mut Window, cx: &mut App| {
                    let Some(profile) = form.save(window, cx) else { return false };
                    this.update(cx, |this, cx| this.publish(&form.project, &profile, window, cx)).ok();
                    true
                }
            };
            let save = {
                let form = form.clone();
                Button::new("publish-save").outline().debug_selector(|| "publish-save".into()).label("Save").on_click(move |_, window, cx| {
                    if form.save(window, cx).is_some() {
                        window.close_dialog(cx);
                    }
                })
            };
            let accept = Button::new("accept").primary().label("Publish").on_click({
                let go = go.clone();
                move |_, window, cx| {
                    if go(window, cx) {
                        window.close_dialog(cx);
                    }
                }
            });
            let body = div().flex().flex_col().gap_3().text_sm();
            let body = body.child(labeled("Profile", picker.into_any_element())).child(field("Name", &form.name));
            let body = match to_folder {
                true => body.child(field("Folder", &form.folder)),
                false => body.child(field("Image", &form.image)).child(field("Tag", &form.tag)),
            };
            dialog.title(title.clone()).w(px(520.)).on_ok(move |_, window, cx| go(window, cx)).child(
                body.child(labeled("Configuration", configuration))
                    .children(framework.map(|framework| labeled("Framework", framework)))
                    .child(labeled("Runtime", runtime))
                    .child(labeled("", checks.into_any_element()))
                    .children(form.wrong.borrow().clone().map(|wrong| div().text_color(look::ERROR.rgb()).child(wrong)))
                    .child(div().flex().gap_2().justify_end().child(save).child(accept)),
            )
        });
    }

    fn publish(&mut self, project: &Path, profile: &Profile, window: &mut Window, cx: &mut Context<Self>) {
        if !self.save_dirty(window, cx) {
            return;
        }
        let name = format!("publish {}", project.file_stem().unwrap_or_default().to_string_lossy());
        self.run_in_terminal(&name, OsStr::new("dotnet"), &profile.args(project), project.parent(), true, window, cx);
    }
}
