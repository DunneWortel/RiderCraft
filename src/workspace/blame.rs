//! Who last changed each line, beside the code.

use gpui_kit::component::{menu::ContextMenuExt as _, tooltip::Tooltip};

use super::{compare::Source, history, *};
use crate::git::Blame;

actions!([Annotate]);

/// How long typing pauses before git is asked again.
pub(super) const DELAY: Duration = Duration::from_secs(1);
const WIDTH: f32 = 168.;
const SIZE: f32 = 11.5;

impl Workspace {
    /// Shows who changed the lines of the active file, or no longer.
    pub(super) fn annotate(&mut self, _: &Annotate, _: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.documents.get(self.active) else { return };
        let path = document.path.clone();
        let on = document.page.blame.borrow().is_none();
        if on && !self.vcs.repo.as_ref().is_some_and(|repo| path.starts_with(&repo.root)) {
            return self.set_status("This file is not under version control", cx);
        }
        for index in self.all_at(&path) {
            self.documents[index].page.blame.replace(on.then(Vec::new));
            self.read_blame(index, Duration::ZERO, cx);
        }
        cx.notify();
    }

    /// Asks again who changed the lines of a file, once typing pauses, if that is shown.
    pub(super) fn read_blame(&mut self, index: usize, delay: Duration, cx: &mut Context<Self>) {
        let (Some(document), Some(repo)) = (self.documents.get_mut(index), self.vcs.repo.clone()) else { return };
        if document.page.blame.borrow().is_none() {
            return;
        }
        let (editor, page) = (document.editor.downgrade(), document.page.clone());
        let (path, format) = (document.path.clone(), document.format);
        document._blame = cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let Ok(text) = editor.read_with(cx, |editor, _| editor.text().clone()) else { return };
            let work = async move { repo.blame(&path, document::encode(&text.to_string(), format).as_bytes()) };
            let lines = cx.background_executor().spawn(work).await;
            this.update(cx, |this, cx| {
                match lines {
                    // It may have been turned off meanwhile.
                    Ok(lines) => {
                        if let Some(blame) = &mut *page.blame.borrow_mut() {
                            *blame = lines.into_iter().enumerate().collect();
                        }
                    }
                    Err(error) => {
                        page.blame.replace(None);
                        this.set_status(format!("No annotations: {error:#}"), cx);
                    }
                }
                cx.notify();
            })
            .ok();
        });
    }

    /// The commit beside a row of the active file.
    fn blamed(&self, at: Point<Pixels>, cx: &App) -> Option<Arc<Blame>> {
        let document = self.documents.get(self.active)?;
        let editor = document.editor.read(cx);
        let row = editor.visible_row_range()?.find(|row| {
            editor.row_bounds(*row).is_some_and(|bounds| bounds.top() <= at.y && at.y < bounds.bottom())
        })?;
        let blame = document.page.blame.borrow();
        blame.as_ref()?.iter().find(|(line, _)| *line == row).map(|(_, blame)| blame.clone())
    }

    /// Shows what a commit did to the active file.
    fn compare_blamed(&mut self, blame: Arc<Blame>, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(document), Some(repo)) = (self.documents.get(self.active), self.vcs.repo.clone()) else { return };
        let path = document.path.clone();
        let read = cx.background_spawn(async move {
            let commit = repo.log(Some(&blame.id), 1)?.pop().ok_or_else(|| anyhow::anyhow!("The commit is gone"))?;
            let changes = repo.changes(&commit)?;
            // It may have had another name then.
            let found = changes.iter().find(|change| change.path == path);
            let found = found.or_else(|| changes.iter().find(|change| change.path.file_name() == path.file_name()));
            anyhow::Ok(found.or(changes.first()).cloned().map(|change| (commit, change)))
        });
        cx.spawn_in(window, async move |this, cx| {
            let read = read.await;
            this.update_in(cx, |this, window, cx| match read {
                Ok(Some((commit, change))) => this.show_change(Source::Then(commit, change), window, cx),
                Ok(None) => {}
                Err(error) => this.set_status(format!("{error:#}"), cx),
            })
            .ok();
        })
        .detach();
    }

    /// The column left of the editor. It needs the editor's layout, and so comes after it.
    pub(super) fn render_blame(
        &self,
        index: usize,
        document: &Document,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        document.page.blame.borrow().as_ref()?;
        let (editor, page) = (document.editor.clone(), document.page.clone());
        let (font, color) = (font(cx.theme().font_family.clone()), cx.theme().muted_foreground);
        let this = cx.entity();
        let paint = move |area: Bounds<Pixels>, (), window: &mut Window, cx: &mut App| {
            let state = editor.read(cx);
            let (blame, Some(rows)) = (page.blame.borrow(), state.visible_row_range()) else { return };
            let mut labels = Vec::new();
            for (row, line) in blame.iter().flatten().filter(|(row, line)| rows.contains(row) && !line.is_new()) {
                let Some(bounds) = state.row_bounds(*row) else { continue };
                let run = |text: &str| TextRun {
                    len: text.len(),
                    font: font.clone(),
                    color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let day = history::day(line.time);
                let (day_run, name_run) = (run(&day), run(&line.author));
                let shape = |text: String, run| window.text_system().shape_line(text.into(), px(SIZE), &[run], None);
                labels.push((bounds, shape(day, day_run), shape(line.author.clone(), name_run)));
            }
            drop(blame);
            window.with_content_mask(Some(ContentMask { bounds: area }), |window| {
                for (bounds, day, name) in labels {
                    let height = bounds.size.height;
                    for (label, left) in [(day, 8.), (name, 80.)] {
                        let at = point(area.left() + px(left), bounds.top());
                        label.paint(at, height, TextAlign::Left, None, window, cx).ok();
                    }
                }
            });
        };
        let (asked, menu_of) = (this.downgrade(), this);
        let column = div()
            .id(("blame", index))
            .flex_none()
            .w(px(WIDTH))
            .h_full()
            .border_r_1()
            .border_color(look::GUIDE.rgb())
            .child(canvas(|_, _, _| (), paint).size_full())
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, click: &MouseDownEvent, window, cx| {
                this.turn_to(index);
                let Some(blame) = this.blamed(click.position, cx).filter(|blame| !blame.is_new()) else { return };
                match click.click_count {
                    2 => this.compare_blamed(blame, window, cx),
                    _ => this.show_in_log(blame.id.clone(), window, cx),
                }
            }))
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, click: &MouseDownEvent, _, cx| {
                this.turn_to(index);
                this.asked = this.blamed(click.position, cx).filter(|blame| !blame.is_new());
            }))
            .tooltip(move |window, cx| {
                let blame = asked.update(cx, |this, cx| this.blamed(window.mouse_position(), cx)).ok().flatten();
                let text = match blame {
                    Some(blame) if blame.is_new() => "Not committed yet".to_string(),
                    Some(blame) => {
                        let id = compare::short(&blame.id);
                        format!("{id} {}, {}\n{}", blame.author, history::when(blame.time), blame.subject)
                    }
                    None => "Who changed each line".into(),
                };
                Tooltip::new(text).build(window, cx)
            })
            .context_menu(move |menu, _, _| {
                let item = |label: &'static str, act: fn(&mut Self, Arc<Blame>, &mut Window, &mut Context<Self>)| {
                    let this = menu_of.clone();
                    PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        this.update(cx, |this, cx| {
                            if let Some(blame) = this.asked.take() {
                                act(this, blame, window, cx);
                            }
                        })
                    })
                };
                menu.item(item("Show Diff", |this, blame, w, cx| this.compare_blamed(blame, w, cx)))
                    .item(item("Select in Git Log", |this, blame, w, cx| this.show_in_log(blame.id.clone(), w, cx)))
                    .item(item("Copy Revision Number", |_, blame, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(blame.id.clone()));
                    }))
                    .separator()
                    .menu("Close Annotations", Box::new(Annotate))
            });
        Some(column)
    }
}
