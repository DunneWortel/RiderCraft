//! The dialog for run configurations.

use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};

use super::*;
use crate::configuration::{Before, Profile};

actions!([EditConfigurations]);

const WIDTH: f32 = 860.;
const HEIGHT: f32 = 640.;
const SIDE: f32 = 230.;
const LABEL: f32 = 150.;

/// What there is to choose from for a project.
struct Choice {
    project: Project,
    profiles: Vec<Profile>,
    frameworks: Vec<String>,
}

/// The fields of the program that is run before the start.
type ToolField = fn(&mut Tool) -> &mut String;

pub struct ConfigurationEditor {
    pub drafts: Vec<Configuration>,
    /// The names that others know the drafts by. While one is typed, its draft
    /// may have a name that cannot be used.
    known: Vec<String>,
    /// Which of the steps before the start is a program that is edited.
    tool: Option<usize>,
    pub program: Entity<InputState>,
    pub tool_args: Entity<InputState>,
    pub tool_dir: Entity<InputState>,
    shown: usize,
    choices: Vec<Choice>,
    /// The automatic ones, which the first drafts stand for.
    fixed: Vec<Configuration>,
    pub name: Entity<InputState>,
    pub args: Entity<InputState>,
    pub dir: Entity<InputState>,
    pub env: Entity<TextareaState>,
    /// The line of the variables that is not one.
    wrong: Option<String>,
    workspace: WeakEntity<Workspace>,
    _typing: Vec<Subscription>,
}

impl ConfigurationEditor {
    fn new(workspace: &Workspace, window: &mut Window, cx: &mut Context<Self>, owner: WeakEntity<Workspace>) -> Self {
        let configurations = &workspace.configurations;
        let drafts = configurations.all().to_vec();
        let shown = (0..drafts.len()).find(|at| configurations.is_chosen(*at)).unwrap_or(0);
        let fixed = configurations.automatic().to_vec();
        let choices = workspace.scan.iter().flat_map(|scan| {
            scan.runnable.iter().zip(&scan.profiles).map(|(project, profiles)| {
                let at = scan.solution.projects.iter().position(|other| other.path == project.path);
                let needs = at.and_then(|at| scan.needs.get(at));
                Choice {
                    project: project.clone(),
                    profiles: profiles.clone(),
                    frameworks: needs.map(|needs| needs.frameworks.clone()).unwrap_or_default(),
                }
            })
        });
        let choices = choices.collect();
        let mut line = || cx.new(|cx| InputState::new(window, cx));
        let (name, args, dir) = (line(), line(), line());
        let (program, tool_args, tool_dir) = (line(), line(), line());
        program.update(cx, |input, cx| input.set_placeholder("A program, such as npm", window, cx));
        tool_dir.update(cx, |input, cx| input.set_placeholder("The solution's folder", window, cx));
        let typed_tool = |input: &Entity<InputState>, field: ToolField, cx: &mut Context<Self>| {
            cx.subscribe(input, move |this, input, event: &InputEvent, cx| {
                let text = input.read(cx).value().trim().to_string();
                if matches!(event, InputEvent::Change)
                    && let Some(tool) = this.edited_tool()
                {
                    *field(tool) = text;
                    cx.notify();
                }
            })
        };
        let tools = [
            typed_tool(&program, |tool| &mut tool.program, cx),
            typed_tool(&tool_args, |tool| &mut tool.args, cx),
            typed_tool(&tool_dir, |tool| &mut tool.dir, cx),
        ];
        let env = cx.new(|cx| TextareaState::new(window, cx));
        let mut typing = vec![
            cx.subscribe(&name, |this, input, event: &InputEvent, cx| {
                this.typed(event, input.read(cx).value().trim().to_string(), |draft| &mut draft.name, cx);
                this.follow_names();
            }),
            cx.subscribe(&args, |this, input, event: &InputEvent, cx| {
                this.typed(event, input.read(cx).value().trim().to_string(), |draft| &mut draft.args, cx)
            }),
            cx.subscribe(&dir, |this, input, event: &InputEvent, cx| {
                this.typed(event, input.read(cx).value().trim().to_string(), |draft| &mut draft.dir, cx)
            }),
            cx.subscribe(&env, |this, input, event: &InputEvent, cx| {
                if !matches!(event, InputEvent::Change) {
                    return;
                }
                let read = Configuration::parse_env(&input.read(cx).value());
                this.wrong = read.as_ref().err().cloned();
                if let (Ok(env), Some(draft)) = (read, this.drafts.get_mut(this.shown)) {
                    draft.env = env;
                }
                cx.notify();
            }),
        ];
        typing.extend(tools);
        let mut this = Self {
            known: drafts.iter().map(|draft| draft.name.clone()).collect(),
            drafts,
            tool: None,
            program,
            tool_args,
            tool_dir,
            shown,
            choices,
            fixed,
            name,
            args,
            dir,
            env,
            wrong: None,
            workspace: owner,
            _typing: typing,
        };
        this.show(shown, window, cx);
        this
    }

    fn typed(
        &mut self,
        event: &InputEvent,
        text: String,
        field: fn(&mut Configuration) -> &mut String,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::Change)
            && let Some(draft) = self.drafts.get_mut(self.shown)
        {
            *field(draft) = text;
            cx.notify();
        }
    }

    /// Has what names a draft follow it to its new name, once that is one.
    fn follow_names(&mut self) {
        for at in 0..self.drafts.len() {
            let (old, new) = (self.known[at].clone(), self.drafts[at].name.clone());
            let taken = |name: &String| *name == new;
            let others = self.drafts.iter().enumerate().any(|(other, draft)| other != at && taken(&draft.name));
            if old == new || new.is_empty() || others || self.known.iter().any(taken) {
                continue;
            }
            for draft in &mut self.drafts {
                draft.renamed(&old, &new);
            }
            self.known[at] = new;
        }
    }

    fn edited_tool(&mut self) -> Option<&mut Tool> {
        match self.drafts.get_mut(self.shown)?.before.get_mut(self.tool?)? {
            Before::Tool(tool) => Some(tool),
            _ => None,
        }
    }

    /// Opens the fields of a step that is a program.
    pub fn edit_tool(&mut self, at: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.tool = at;
        let tool = self.edited_tool().cloned();
        if tool.is_none() {
            self.tool = None;
        }
        let tool = tool.unwrap_or_default();
        self.program.update(cx, |input, cx| input.set_value(tool.program, window, cx));
        self.tool_args.update(cx, |input, cx| input.set_value(tool.args, window, cx));
        self.tool_dir.update(cx, |input, cx| input.set_value(tool.dir, window, cx));
        cx.notify();
    }

    pub fn add_step(&mut self, step: Before, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.drafts.get_mut(self.shown) else { return };
        let program = matches!(step, Before::Tool(_));
        draft.before.push(step);
        let last = draft.before.len() - 1;
        self.edit_tool(program.then_some(last), window, cx);
        if program {
            self.program.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    fn choice(&self, project: &Path) -> Option<&Choice> {
        self.choices.iter().find(|choice| choice.project.path == project)
    }

    /// The profile that is chosen, for what is left empty.
    pub fn profile(&self) -> Option<&Profile> {
        let draft = self.drafts.get(self.shown)?;
        let name = draft.profile.as_ref()?;
        self.choice(&draft.project)?.profiles.iter().find(|profile| profile.name == *name)
    }

    pub fn show(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        // What was not a variable is not kept.
        self.wrong = None;
        self.shown = at;
        let draft = self.drafts.get(at).cloned().unwrap_or_default();
        self.name.update(cx, |input, cx| input.set_value(draft.name.clone(), window, cx));
        self.args.update(cx, |input, cx| input.set_value(draft.args.clone(), window, cx));
        self.dir.update(cx, |input, cx| input.set_value(draft.dir.clone(), window, cx));
        self.env.update(cx, |input, cx| input.set_value(draft.env_text(), window, cx));
        self.edit_tool(None, window, cx);
        self.hint(window, cx);
        cx.notify();
    }

    /// Shows what holds where nothing is typed.
    fn hint(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let profile = self.profile().cloned().unwrap_or_default();
        let folder = self.drafts.get(self.shown).and_then(|draft| draft.project.parent());
        let dir = match profile.dir.as_str() {
            "" => folder.map(|dir| dir.display().to_string()).unwrap_or_default(),
            dir => dir.to_string(),
        };
        self.args.update(cx, |input, cx| input.set_placeholder(profile.args.clone(), window, cx));
        self.dir.update(cx, |input, cx| input.set_placeholder(dir, window, cx));
        self.env.update(cx, |input, cx| input.set_placeholder("NAME=value, one on each line", window, cx));
    }

    fn change(&mut self, window: &mut Window, cx: &mut Context<Self>, change: impl FnOnce(&mut Configuration)) {
        if let Some(draft) = self.drafts.get_mut(self.shown) {
            change(draft);
            self.hint(window, cx);
            cx.notify();
        }
    }

    /// Whether the one that shows belongs to the solution itself. Not asked by
    /// name, which others may have while it is typed.
    fn is_fixed(&self) -> bool {
        self.shown < self.fixed.len()
    }

    /// `name`, or that with a number if there is one already.
    fn free(&self, name: &str) -> String {
        let taken = |name: &str| self.drafts.iter().any(|one| one.name == name);
        let numbered = (1..).map(|number| format!("{name} ({number})"));
        std::iter::once(name.to_string()).chain(numbered).find(|name| !taken(name)).expect("endless")
    }

    pub fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.drafts.get(self.shown).filter(|draft| draft.parts.is_none());
        let project = shown.map(|draft| draft.project.clone());
        let project = project.or_else(|| self.choices.first().map(|choice| choice.project.path.clone()));
        let project = project.unwrap_or_default();
        self.append(Configuration { name: self.free("Unnamed"), project, ..Configuration::default() }, window, cx);
    }

    /// Adds one that starts others together.
    pub fn add_compound(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.free("Unnamed compound");
        let one = Configuration { name, before: Vec::new(), parts: Some(Vec::new()), ..Configuration::default() };
        self.append(one, window, cx);
    }

    fn append(&mut self, new: Configuration, window: &mut Window, cx: &mut Context<Self>) {
        self.known.push(new.name.clone());
        self.drafts.push(new);
        self.show(self.drafts.len() - 1, window, cx);
        self.name.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
    }

    pub fn copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.drafts.get(self.shown).cloned() else { return };
        let name = self.free(&draft.name);
        self.append(Configuration { name, ..draft }, window, cx);
    }

    /// Removes one that was made, or the changes to an automatic one.
    pub fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.fixed.get(self.shown) {
            Some(original) => self.drafts[self.shown] = original.clone(),
            None if self.shown < self.drafts.len() => {
                self.drafts.remove(self.shown);
                let gone = self.known.remove(self.shown);
                self.drafts.iter_mut().for_each(|draft| draft.forget(&gone));
            }
            None => return,
        }
        self.show(self.shown.min(self.drafts.len().saturating_sub(1)), window, cx);
    }

    /// Why this cannot be saved.
    pub fn problem(&self) -> Option<String> {
        if let Some(line) = &self.wrong {
            return Some(format!("\"{line}\" is not NAME=value"));
        }
        let mut names = HashSet::new();
        let name = self.drafts.iter().find_map(|draft| match draft.name.as_str() {
            "" => Some("A configuration has no name".to_string()),
            name if !names.insert(name) => Some(format!("Two configurations are named {name}")),
            _ => None,
        });
        let plan = |draft| {
            let parts = steps::parts(draft, &self.drafts)?;
            steps::plan(&parts, &self.drafts, Path::new(""))
        };
        name.or_else(|| self.drafts.iter().find_map(|draft| plan(draft).err()).map(|error| error.to_string()))
    }

    pub fn save(&self, cx: &mut App) -> bool {
        if self.problem().is_some() {
            return false;
        }
        let (drafts, shown) = (self.drafts.clone(), self.shown);
        self.workspace
            .update(cx, |this, cx| {
                this.configurations.set(drafts, shown);
                cx.notify();
            })
            .ok();
        true
    }

    fn pick_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Working directory".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else { return };
            this.update_in(cx, |this, window, cx| {
                let path = paths.first().map(|path| path.display().to_string()).unwrap_or_default();
                this.dir.update(cx, |input, cx| input.set_value(path.clone(), window, cx));
                this.change(window, cx, |draft| draft.dir = path);
            })
            .ok();
        })
        .detach();
    }

    fn render_list(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let draft = self.drafts.get(self.shown);
        let fixed = self.is_fixed();
        let changed = draft.is_some_and(|draft| !self.fixed.contains(draft));
        let hint = if fixed { "Undo the changes" } else { "Remove" };
        let bar = div()
            .flex()
            .gap(px(2.))
            .child(
                frame::tool("add", icons::ADD, 26., "Add", !self.choices.is_empty()).dropdown_menu({
                    let this = cx.entity();
                    move |menu, _, _| {
                        let (one, compound) = (this.clone(), this.clone());
                        menu.item(PopupMenuItem::new("Configuration").on_click(move |_, window, cx| {
                            one.update(cx, |this, cx| this.add(window, cx));
                        }))
                        .item(PopupMenuItem::new("Compound").on_click(move |_, window, cx| {
                            compound.update(cx, |this, cx| this.add_compound(window, cx));
                        }))
                    }
                }),
            )
            .child(
                frame::tool("remove", if fixed { icons::REVERT } else { icons::DELETE }, 26., hint, changed)
                    .on_click(cx.listener(|this, _, window, cx| this.remove(window, cx))),
            )
            .child(
                frame::tool("copy", icons::COPY, 26., "Copy", draft.is_some())
                    .on_click(cx.listener(|this, _, window, cx| this.copy(window, cx))),
            );
        let rows = self.drafts.iter().enumerate().map(|(at, draft)| {
            let own = !self.fixed.contains(draft);
            div()
                .id(("configuration", at))
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(6.))
                .h(px(26.))
                .rounded(px(5.))
                .cursor_pointer()
                .when(at == self.shown, |line| line.bg(look::SELECTED.rgb()))
                .child(if draft.parts.is_some() { icons::COMPOUND } else { icons::RUN_CONFIG })
                .child(div().min_w_0().truncate().when(own, |name| name.font_weight(FontWeight::SEMIBOLD)).child(draft.name.clone()))
                .on_click(cx.listener(move |this, _, window, cx| this.show(at, window, cx)))
        });
        let list = div().id("configurations").flex_1().min_h_0().flex().flex_col().overflow_y_scroll();
        div()
            .w(px(SIDE))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .gap(px(6.))
            .pr(px(8.))
            .border_r_1()
            .border_color(cx.theme().border)
            .child(bar)
            .child(list.children(rows.collect::<Vec<_>>()))
    }

    /// A button with a menu of what a field can be.
    fn pick<T: Clone + PartialEq + 'static>(
        &self,
        id: &'static str,
        now: &T,
        options: Vec<(String, T)>,
        cx: &mut Context<Self>,
        put: fn(&mut Configuration, T),
    ) -> impl IntoElement + use<T> {
        let label = options.iter().find(|(_, value)| value == now).map_or("(missing)".into(), |(label, _)| label.clone());
        let (this, now) = (cx.entity(), now.clone());
        Button::new(id).outline().small().label(label).dropdown_caret(true).dropdown_menu(move |menu, _, _| {
            options.iter().fold(menu, |menu, (label, value)| {
                let (this, value) = (this.clone(), value.clone());
                menu.item(PopupMenuItem::new(label.clone()).checked(value == now).on_click(move |_, window, cx| {
                    let value = value.clone();
                    this.update(cx, |this, cx| this.change(window, cx, |draft| put(draft, value)));
                }))
            })
        })
    }

    /// A list whose rows can be moved and taken out, with a menu to add some.
    /// `list` says which one it is.
    fn render_ordered<T: Clone + 'static>(
        &self,
        id: &'static str,
        rows: Vec<AnyElement>,
        more: Vec<(String, T)>,
        list: fn(&mut Configuration) -> Option<&mut Vec<T>>,
        add: fn(&mut Self, T, &mut Window, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let count = rows.len();
        let rows = rows.into_iter().enumerate().map(|(at, row)| {
            let act = |name: &'static str, icon, tip: &'static str, ready, change: fn(&mut Vec<T>, usize)| {
                frame::tool((name, at), icon, 20., tip, ready).on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    if let Some(list) = this.drafts.get_mut(this.shown).and_then(list) {
                        change(list, at);
                    }
                    this.edit_tool(None, window, cx);
                }))
            };
            div()
                .flex()
                .items_center()
                .gap(px(2.))
                .h(px(26.))
                .px(px(6.))
                .child(div().flex_1().min_w_0().child(row))
                .child(act("up", icons::UP, "Move up", at > 0, |list, at| list.swap(at - 1, at)))
                .child(act("down", icons::DOWN, "Move down", at + 1 < count, |list, at| list.swap(at, at + 1)))
                .child(act("take", icons::CLOSE, "Remove", true, |list, at| drop(list.remove(at))))
        });
        let this = cx.entity();
        let menu = Button::new(id).ghost().small().label("Add").dropdown_caret(true).disabled(more.is_empty());
        let menu = menu.dropdown_menu(move |menu, _, _| {
            more.iter().fold(menu, |menu, (label, value)| {
                let (this, value) = (this.clone(), value.clone());
                menu.item(PopupMenuItem::new(label.clone()).on_click(move |_, window, cx| {
                    this.update(cx, |this, cx| add(this, value.clone(), window, cx));
                }))
            })
        });
        div()
            .rounded(px(6.))
            .border_1()
            .border_color(cx.theme().border)
            .p(px(3.))
            .children(rows.collect::<Vec<_>>())
            .child(menu)
            .into_any_element()
    }

    /// The names of the others that are no compounds.
    fn others(&self) -> impl Iterator<Item = &String> {
        let others = self.drafts.iter().enumerate().filter(|(at, draft)| *at != self.shown && draft.parts.is_none());
        others.map(|(_, draft)| &draft.name).filter(|name| !name.is_empty())
    }

    /// What is done before the start, and the fields of a program among it.
    fn render_before(&self, draft: &Configuration, cx: &mut Context<Self>) -> AnyElement {
        let rows = draft.before.iter().enumerate().map(|(at, before)| {
            let (icon, text) = match before {
                Before::Project => (icons::BUILD_STEP, "Build the project".to_string()),
                Before::Solution => (icons::BUILD_STEP, "Build the solution".to_string()),
                Before::Configuration(name) => (icons::RUN_CONFIG, format!("Run {name} and wait for it")),
                Before::Tool(tool) => (icons::CONSOLE, match tool.program.as_str() {
                    "" => "Run a program".to_string(),
                    program => format!("{program} {}", tool.args),
                }),
            };
            let row = div().id(("step", at)).flex().items_center().gap(px(6.)).child(icon);
            let row = row.child(div().min_w_0().truncate().child(text));
            match before {
                Before::Tool(_) => {
                    let edit = move |this: &mut Self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>| {
                        let shown = this.tool == Some(at);
                        this.edit_tool((!shown).then_some(at), window, cx);
                    };
                    row.cursor_pointer().on_click(cx.listener(edit)).into_any_element()
                }
                _ => row.into_any_element(),
            }
        });
        let rows = rows.collect();
        let mut more = vec![
            ("Build the project".to_string(), Before::Project),
            ("Build the solution".to_string(), Before::Solution),
            ("Run a program…".to_string(), Before::Tool(Tool::default())),
        ];
        more.extend(self.others().map(|name| (format!("Run {name}"), Before::Configuration(name.clone()))));
        fn steps(draft: &mut Configuration) -> Option<&mut Vec<Before>> {
            Some(&mut draft.before)
        }
        let list = self.render_ordered("add-step", rows, more, steps, Self::add_step, cx);
        let field = |label: &'static str, input: &Entity<InputState>| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().w(px(80.)).flex_none().text_xs().child(label))
                .child(div().flex_1().min_w_0().child(Input::new(input).small()))
        };
        let fields = self.tool.map(|_| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(field("Program", &self.program))
                .child(field("Arguments", &self.tool_args))
                .child(field("Folder", &self.tool_dir))
        });
        div().flex().flex_col().gap_2().child(list).children(fields).into_any_element()
    }

    pub fn add_part(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.change(window, cx, |draft| draft.parts.get_or_insert_default().push(name));
    }

    fn render_compound(&self, parts: &[String], cx: &mut Context<Self>) -> AnyElement {
        let rows = parts.iter().map(|name| {
            let row = div().flex().items_center().gap(px(6.)).child(icons::RUN_CONFIG);
            row.child(div().min_w_0().truncate().child(name.clone())).into_any_element()
        });
        let rows = rows.collect();
        let more = self.others().filter(|name| !parts.contains(name)).map(|name| (name.clone(), name.clone())).collect();
        fn parts_of(draft: &mut Configuration) -> Option<&mut Vec<String>> {
            draft.parts.as_mut()
        }
        let list = self.render_ordered("add-part", rows, more, parts_of, Self::add_part, cx);
        let note = "All of these start together. What is to be done before any of them is done first. With Debug, the \
            first one is debugged and the others run.";
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_3()
            .child(labeled("Name").child(div().flex_1().min_w_0().child(Input::new(&self.name).small())))
            .child(labeled("Starts together").items_start().child(div().flex_1().min_w_0().child(list)))
            .child(div().pl(px(LABEL + 8.)).text_xs().text_color(cx.theme().muted_foreground).child(note))
            .into_any_element()
    }

    fn render_form(&self, draft: &Configuration, cx: &mut Context<Self>) -> AnyElement {
        if let Some(parts) = &draft.parts {
            return self.render_compound(parts, cx);
        }
        let quiet = cx.theme().muted_foreground;
        let wide = |child: AnyElement| div().flex_1().min_w_0().child(child);
        let projects = self.choices.iter().map(|choice| (choice.project.name.clone(), choice.project.path.clone()));
        let project = self.pick("project", &draft.project, projects.collect(), cx, |draft, project| {
            if draft.project != project {
                // Those of the other project mean nothing here.
                (draft.profile, draft.framework) = (None, None);
                draft.project = project;
            }
        });
        let choice = self.choice(&draft.project);
        let names = choice.map(|choice| &choice.profiles[..]).unwrap_or_default().iter().map(|one| one.name.clone());
        let profiles = std::iter::once(("None".to_string(), None)).chain(names.map(|name| (name.clone(), Some(name))));
        let profile = self.pick("profile", &draft.profile, profiles.collect(), cx, |draft, to| draft.profile = to);
        let names = choice.map(|choice| choice.frameworks.clone()).unwrap_or_default();
        let several = names.len() > 1 || draft.framework.is_some();
        let first = names.first().map_or("Default".to_string(), |name| format!("Default ({name})"));
        let names = std::iter::once((first, None)).chain(names.into_iter().map(|name| (name.clone(), Some(name))));
        let framework = self.pick("framework", &draft.framework, names.collect(), cx, |draft, to| draft.framework = to);
        let given = self.profile().map(|profile| {
            let names = profile.env.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>().join(", ");
            let text = format!("The profile sets {names}. What is set here goes first.");
            div().pl(px(LABEL + 8.)).text_xs().text_color(quiet).child(text)
        });
        let dir = div()
            .flex()
            .gap_1()
            .child(div().flex_1().min_w_0().child(Input::new(&self.dir).small()))
            .child(
                frame::tool("browse", icons::FOLDER, 26., "Choose a folder", true)
                    .on_click(cx.listener(|this, _, window, cx| this.pick_dir(window, cx))),
            );
        let before = self.render_before(draft, cx);
        div()
            .id("form")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3()
            .child(labeled("Name").child(wide(
                Input::new(&self.name).small().disabled(self.is_fixed()).into_any_element(),
            )))
            .child(labeled("Project").child(project))
            .child(labeled("Launch profile").child(profile))
            .when(several, |form| form.child(labeled("Target framework").child(framework)))
            .child(labeled("Program arguments").child(wide(Input::new(&self.args).small().into_any_element())))
            .child(labeled("Working directory").child(wide(dir.into_any_element())))
            .child(
                labeled("Environment variables")
                    .items_start()
                    .child(wide(div().h(px(120.)).child(Textarea::new(&self.env).h_full()).into_any_element())),
            )
            .children(given)
            .child(labeled("Before launch").items_start().child(wide(before)))
            .into_any_element()
    }
}

fn labeled(label: &'static str) -> Div {
    div().flex().items_center().gap_2().child(div().w(px(LABEL)).flex_none().child(label))
}

impl Render for ConfigurationEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let quiet = cx.theme().muted_foreground;
        let form = match self.drafts.get(self.shown).cloned() {
            Some(draft) => self.render_form(&draft, cx),
            None => div().flex_1().text_color(quiet).child("No project here can be run").into_any_element(),
        };
        let problem = self.problem();
        let ready = problem.is_none();
        let room = window.viewport_size().height - px(200.);
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .text_sm()
            .h(px(HEIGHT).min(room))
            .child(div().flex_1().min_h_0().flex().gap(px(16.)).child(self.render_list(cx)).child(form))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().min_w_0().truncate().text_color(cx.theme().danger).children(problem))
                    .child(Button::new("accept").primary().small().label("OK").disabled(!ready).on_click(cx.listener(
                        |this, _, window, cx| {
                            if this.save(cx) {
                                window.close_dialog(cx);
                            }
                        },
                    )))
                    .child(
                        Button::new("cancel")
                            .outline()
                            .small()
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
            )
    }
}

impl Workspace {
    pub(super) fn edit_configurations(&mut self, _: &EditConfigurations, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) || self.scan.is_none() {
            return;
        }
        let owner = cx.entity().downgrade();
        let editor = cx.new(|cx| ConfigurationEditor::new(self, window, cx, owner));
        self.editing_configurations = editor.downgrade();
        window.open_dialog(cx, move |dialog, window, _| {
            let accepted = editor.clone();
            let room = window.viewport_size().width - px(80.);
            dialog
                .title("Run/Debug Configurations")
                .w(px(WIDTH).min(room))
                .on_ok(move |_, _, cx| accepted.update(cx, |editor, cx| editor.save(cx)))
                .child(editor.clone())
        });
    }
}
