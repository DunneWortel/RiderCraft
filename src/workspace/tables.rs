//! The debug panel's lists of modules and tasks.

use std::{cmp::Ordering, collections::HashMap, rc::Rc};

use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _,
    button::Button,
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem},
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{
    Workspace,
    graph::outside,
    views::thread_name,
};
use crate::{
    debug::{Job, Module},
    icons, look, symbols,
};

/// By which column a list is sorted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Sort {
    pub by: usize,
    pub down: bool,
}

impl Sort {
    pub const fn new(by: usize) -> Self {
        Self { by, down: false }
    }

    /// The other way around if it is by this column already.
    fn turn(&mut self, by: usize) {
        *self = Self { by, down: self.by == by && !self.down };
    }

    fn order(self, order: Ordering) -> Ordering {
        if self.down { order.reverse() } else { order }
    }
}

/// The name and width of each column. Those with a negative one share what is left
/// in that proportion.
const MODULES: [(&str, f32); 6] = [
    ("Name", 142.),
    ("Path", -426.),
    ("Symbols", -562.),
    ("Load Order", 105.),
    ("Version", 78.),
    ("AppDomain", 190.),
];
const TASKS: [(&str, f32); 6] =
    [("Id", 50.), ("Status", 160.), ("Thread", 200.), ("Parent", 60.), ("Location", -1.), ("Initial Location", -1.)];

/// How high a row is.
const ROW: f32 = 31.;

fn version(text: &str) -> Vec<u64> {
    text.split('.').map(|part| part.parse().unwrap_or(0)).collect()
}

/// The modules to list, in order.
pub(super) fn sorted_modules(modules: &[Module], filter: &str, sort: Sort) -> Vec<usize> {
    let filter = filter.trim().to_lowercase();
    let mut shown: Vec<usize> =
        (0..modules.len()).filter(|i| modules[*i].assembly.to_lowercase().contains(&filter)).collect();
    let lower = |path: &std::path::Path| path.to_string_lossy().to_lowercase();
    shown.sort_by(|a, b| {
        let (a, b) = (&modules[*a], &modules[*b]);
        sort.order(match MODULES[sort.by].0 {
            "Name" => a.assembly.to_lowercase().cmp(&b.assembly.to_lowercase()),
            "Path" => lower(&a.path).cmp(&lower(&b.path)),
            "Symbols" => a.symbols.as_deref().map(lower).cmp(&b.symbols.as_deref().map(lower)),
            "Version" => version(&a.version).cmp(&version(&b.version)),
            "AppDomain" => a.domain.cmp(&b.domain),
            _ => a.order.cmp(&b.order),
        })
    });
    shown
}

/// Where a task is, or else why it is nowhere.
fn location(task: &Job) -> (String, bool) {
    match &*task.status {
        "Scheduled" => ("Scheduled and waiting to run".into(), false),
        "Created" => ("Not started".into(), false),
        "Promised" => ("Waiting to be completed".into(), false),
        _ => match task.frames.first() {
            Some(frame) => (frame.name.clone(), frame.path.is_none()),
            None => (task.name.clone(), task.path.is_none()),
        },
    }
}

fn first_location(task: &Job) -> (String, bool) {
    match task.frames.last() {
        Some(frame) => (frame.name.clone(), frame.path.is_none()),
        None => (task.name.clone(), task.path.is_none()),
    }
}

/// The index of each task's parent.
pub(super) fn parents(tasks: &[Job]) -> Vec<Option<usize>> {
    let index: HashMap<&str, usize> = tasks.iter().enumerate().map(|(i, task)| (&*task.address, i)).collect();
    tasks.iter().map(|task| index.get(task.parent.as_deref()?).copied()).collect()
}

pub(super) fn sorted_tasks(tasks: &[Job], sort: Sort) -> Vec<usize> {
    let parents = parents(tasks);
    let mut shown: Vec<usize> = (0..tasks.len()).collect();
    shown.sort_by(|i, j| {
        let (a, b) = (&tasks[*i], &tasks[*j]);
        sort.order(match TASKS[sort.by].0 {
            "Status" => a.status.cmp(&b.status),
            "Thread" => a.thread.cmp(&b.thread),
            "Parent" => parents[*i].cmp(&parents[*j]),
            "Location" => location(a).cmp(&location(b)),
            "Initial Location" => first_location(a).cmp(&first_location(b)),
            _ => i.cmp(j),
        })
    });
    shown
}

pub(super) fn status_icon(status: &str) -> icons::Glyph {
    match status {
        "Running" | "Blocked" => icons::RUN,
        "Awaiting" | "Waiting for children" => icons::WAITING,
        _ => icons::SCHEDULED,
    }
}

/// A cell of a column, which may have no width of its own.
fn column(width: f32) -> Div {
    let column = if width < 0. { div().flex_1().flex_grow(-width).min_w_0() } else { div().flex_none().w(px(width)) };
    column.overflow_hidden().h_full().px(px(8.)).border_r_1().border_color(look::FRAME.rgb())
}

/// A row of columns.
fn entry(height: f32) -> Div {
    div()
        .flex_none()
        .w_full()
        .h(px(height))
        .line_height(px(height - 1.))
        .flex()
        .whitespace_nowrap()
        .overflow_hidden()
        .border_b_1()
        .border_color(look::FRAME.rgb())
}

impl Workspace {
    /// Loads a module's symbols, from a symbol server if they are not here.
    pub(super) fn load_symbols(&mut self, id: i64, cx: &mut Context<Self>) {
        let Some(session) = &mut self.debugger.session else { return };
        let Some(client) = session.client.clone() else { return };
        let found = &mut session.found;
        let Some(module) = found.modules.iter().find(|module| module.id == id).cloned() else { return };
        if !found.loading.insert(id) {
            return;
        }
        self.set_status(format!("Loading symbols of {}…", module.assembly), cx);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let load = async {
                let error = match client.load_symbols(id, None).await {
                    Ok(()) => return Ok(()),
                    Err(error) => error,
                };
                let Some(server) = module.server.clone() else { return Err(error) };
                let find = cx.background_spawn(async move { symbols::find(&server, &symbols::folder()?) });
                client.load_symbols(id, Some(&find.await?)).await
            };
            let done = load.await;
            this.update(cx, |this, cx| {
                if let Some(session) = &mut this.debugger.session {
                    session.found.loading.remove(&id);
                }
                let text = match done {
                    Ok(()) => format!("Loaded the symbols of {}", module.assembly),
                    Err(error) => format!("No symbols for {}: {error:#}", module.assembly),
                };
                this.set_status(text, cx);
                this.load_view(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn render_modules(&self, modules: Rc<Vec<Module>>, cx: &Context<Self>) -> AnyElement {
        let sort = self.debugger.module_sort;
        let shown = sorted_modules(&modules, &self.debugger.module_filter.read(cx).value(), sort);
        let loading = self.debugger.session.as_ref().map(|session| session.found.loading.clone()).unwrap_or_default();
        let this = cx.entity();
        let list = uniform_list("modules", shown.len(), move |range, _, cx| {
            let row = |i: usize| {
                let (module, this) = (&modules[shown[i]], this.clone());
                let (id, has) = (module.id, module.symbols.is_some());
                let busy = loading.contains(&id);
                let symbols = match &module.symbols {
                    _ if busy => "Loading symbols…".into(),
                    Some(path) => path.display().to_string(),
                    None => "Symbols are not loaded yet".into(),
                };
                let texts = [
                    module.assembly.clone(),
                    module.path.display().to_string(),
                    symbols,
                    module.order.to_string(),
                    module.version.clone(),
                    module.domain.clone(),
                ];
                let cells = texts.into_iter().zip(MODULES).enumerate().map(|(i, (text, (_, width)))| {
                    column(width).when(i == 0, |cell| cell.pl(px(9.))).child(text)
                });
                entry(ROW)
                    .id(("module", id as usize))
                    .hover(|row| row.bg(cx.theme().list_hover))
                    .children(cells)
                    .context_menu(move |menu, _, _| {
                        let this = this.clone();
                        let label = if has { "Reload Symbols" } else { "Load Symbols" };
                        menu.item(PopupMenuItem::new(label).disabled(busy).on_click(move |_, _, cx| {
                            this.update(cx, |this, cx| this.load_symbols(id, cx))
                        }))
                    })
            };
            range.map(row).collect()
        });
        table(&MODULES, sort, |this| &mut this.debugger.module_sort, list, cx)
    }

    pub(super) fn render_tasks(&self, cx: &Context<Self>) -> AnyElement {
        let Some(session) = &self.debugger.session else { return div().into_any_element() };
        let (tasks, graph) = (session.found.tasks.clone(), self.debugger.task_graph);
        let this = cx.entity();
        let kinds = [("Table", icons::TABLE, false), ("Graph", icons::GRAPH, true)];
        let (label, icon, _) = kinds[graph as usize].clone();
        let choice = Button::new("tasks-as").outline().small().child(icon).label(label).dropdown_caret(true);
        let choice = choice.dropdown_menu(move |menu, _, _| {
            kinds.iter().fold(menu, |menu, (label, icon, choice)| {
                let (this, choice) = (this.clone(), *choice);
                let item = PopupMenuItem::new(*label).icon(Icon::empty().path(icon.path())).checked(choice == graph);
                menu.item(item.on_click(move |_, _, cx| {
                    this.update(cx, |this, cx| {
                        this.debugger.task_graph = choice;
                        cx.notify();
                    })
                }))
            })
        });
        let body = match graph {
            true => self.render_ways(&session.found.ways, &tasks, session.thread, cx),
            false => self.render_task_table(tasks, session.thread, session.threads.clone(), cx),
        };
        div()
            .relative()
            .size_full()
            .child(body)
            .child(div().absolute().right_3().map(|at| if graph { at.top_0() } else { at.top_8() }).child(choice))
            .into_any_element()
    }

    fn render_task_table(
        &self,
        tasks: Rc<Vec<Job>>,
        current: i64,
        threads: Vec<(i64, String)>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let this = cx.entity();
        let sort = self.debugger.task_sort;
        let (shown, parents) = (sorted_tasks(&tasks, sort), parents(&tasks));
        let list = uniform_list("tasks", shown.len(), move |range, _, cx| {
            let row = |row: usize| {
                let i = shown[row];
                let (task, this, tasks) = (&tasks[i], this.clone(), tasks.clone());
                let here = task.thread != 0 && task.thread == current;
                let icon = status_icon(&task.status);
                let thread = threads.iter().find(|(id, _)| *id == task.thread).map(|(id, name)| thread_name(*id, name));
                let place = |(text, external)| outside(column(-1.), external).child(text);
                let width = |i: usize| TASKS[i].1;
                entry(ROW)
                    .id(i)
                    .cursor_pointer()
                    .when(here, |row| row.bg(cx.theme().list_active))
                    .hover(|row| row.bg(cx.theme().list_hover))
                    .child(column(width(0)).pl(px(9.)).child((i + 1).to_string()))
                    .child(
                        column(width(1))
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(icon.into_element().size(px(14.)))
                            .child(task.status.clone()),
                    )
                    .child(column(width(2)).children(thread))
                    .child(column(width(3)).children(parents[i].map(|parent| (parent + 1).to_string())))
                    .child(place(location(task)))
                    .child(place(first_location(task)))
                    .on_click(move |_, window, cx| {
                        this.update(cx, |this, cx| this.look_at_task(&tasks[i], 0, window, cx))
                    })
            };
            range.map(row).collect()
        });
        table(&TASKS, sort, |this| &mut this.debugger.task_sort, list, cx)
    }

    /// Goes to one of a task's frames.
    pub(super) fn look_at_task(&mut self, task: &Job, frame: usize, window: &mut Window, cx: &mut Context<Self>) {
        match task.frames.get(frame) {
            Some(at) if task.thread != 0 => self.look_at_frame(task.thread, (frame, at.name.clone()), window, cx),
            None if task.thread != 0 => self.look_at_thread(task.thread, window, cx),
            Some(at) => self.open_frame(at, window, cx),
            None => {}
        }
    }
}

fn table(
    columns: &'static [(&'static str, f32)],
    sort: Sort,
    of: fn(&mut Workspace) -> &mut Sort,
    list: UniformList,
    cx: &Context<Workspace>,
) -> AnyElement {
    let head = columns.iter().enumerate().map(|(i, (name, width))| {
        let arrow = if sort.down { icons::CHEVRON_DOWN } else { icons::CHEVRON_UP };
        column(*width)
            .when(i == 0, |cell| cell.pl(px(9.)))
            .id(*name)
            .flex()
            .items_center()
            .gap(px(4.))
            .cursor_pointer()
            .hover(|cell| cell.bg(look::FRAME.rgb()))
            .child(div().min_w_0().truncate().child(*name))
            .when(sort.by == i, |cell| cell.child(arrow))
            .on_click(cx.listener(move |this, _, _, cx| {
                of(this).turn(i);
                cx.notify();
            }))
    });
    div()
        .size_full()
        .flex()
        .flex_col()
        .text_sm()
        .child(
            entry(25.).children(head),
        )
        .child(list.flex_1().min_h_0().w_full())
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{Sort, sorted_modules};
    use crate::debug::Module;

    #[test]
    fn modules_are_sorted_by_any_column() {
        let module = |order, name: &str, version: &str| Module {
            order,
            assembly: name.into(),
            version: version.into(),
            ..Module::default()
        };
        let modules = [module(1, "b", "10.0.0.0"), module(2, "A", "9.0.0.0"), module(3, "c", "10.0.0.0")];
        let mut sort = Sort::new(3);
        assert_eq!(sorted_modules(&modules, "", sort), [0, 1, 2]);
        sort.turn(3);
        assert_eq!(sorted_modules(&modules, "", sort), [2, 1, 0]);
        sort.turn(0);
        assert_eq!(sorted_modules(&modules, "", sort), [1, 0, 2]);
        assert_eq!(sorted_modules(&modules, " B", sort), [0]);
        assert_eq!(sorted_modules(&modules, "", Sort::new(4)), [1, 0, 2]);
    }
}
