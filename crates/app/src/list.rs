//! The virtual list all resource pages use.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::prelude::*;
use gpui_kit::*;
use rens_core::kinds::Column;
use rens_core::model::{Brick, Cell, Issue, Meter, ObjectRef, Row};
use rens_core::table::{self, By, Change};
use rens_core::watch::{Errors, POLL, Update};

use crate::denied::Denied;
use crate::icons::Icons;
use crate::theme::{pal, tone};
use crate::ui::{self, px};

pub const ROW_HEIGHT: f32 = 33.;
const MIN_WIDTH: f32 = 40.;
/// A sort of so many rows takes about a millisecond. A longer one runs in the background, so that no frame waits for it.
const SORT_NOW: usize = 2000;
/// More changes than this are slower than a new sort.
const MANY_CHANGES: usize = 1000;

/// How the user arranged a list. The page stores it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub sort: Option<(String, bool)>,
    pub widths: BTreeMap<String, f32>,
    /// The columns whose visibility is not the default.
    pub toggled: Vec<String>,
}

pub enum ListEvent {
    Open(Arc<Row>),
    Close,
    Follow(ObjectRef),
    Namespace(Arc<str>),
    Layout,
    /// The user asks for the menu of a row, at this place of the window.
    Menu(Arc<Row>, Point<Pixels>),
    /// Make a new object of this kind.
    Add,
    /// Change the subjects of this role binding.
    EditBinding(Rc<serde_json::Value>),
    /// Delete the marked rows.
    Remove(Vec<Arc<Row>>),
}

type Fill = Arc<dyn Fn(&mut Row) + Send + Sync>;

/// The column whose edge is dragged.
struct Resize(usize);

/// A sort in the background. Until its end the screen keeps the old rows.
#[derive(Default)]
struct Sorting {
    /// What changed since its start. The result does not have it.
    changes: Vec<Change>,
    /// The order, the search or too many rows changed, so another sort must follow.
    again: bool,
    /// All rows changed, so the ones of the sort are not of use any more.
    is_old: bool,
    _task: Option<Task<()>>,
}

/// What a sort in the background makes.
pub struct Sorted {
    pub visible: Vec<Arc<Row>>,
    pub by: By,
    /// All rows, when the sort filled their cells too.
    pub filled: Option<HashMap<Arc<str>, Arc<Row>>>,
}

pub struct ListView {
    title: SharedString,
    columns: Arc<[Column]>,
    rows: HashMap<Arc<str>, Arc<Row>>,
    visible: Vec<Arc<Row>>,
    sorting: Option<Sorting>,
    filter: String,
    search: Entity<InputState>,
    /// Sits between the count and the search field.
    pub filters: Option<AnyView>,
    pub layout: Layout,
    /// Only the head and at most this many rows: no title, no search, no marks and no menus.
    pub compact: Option<usize>,
    /// For the lists that have a column with pictures.
    pub icons: Option<Entity<Icons>>,
    /// The rows have marks and a menu.
    pub acts: bool,
    /// The user can make a new object here. The text is the tip of the button.
    pub add: Option<SharedString>,
    selected: HashSet<Arc<str>>,
    open: Option<Arc<str>>,
    /// All namespaces have sent their rows.
    loaded: bool,
    /// The user may not watch the list.
    polled: bool,
    /// The id of a column that has nothing to show, such as numbers without metrics.
    pub missing: Option<&'static str>,
    /// See `set_fill`.
    fill: Option<Fill>,
    /// The rows do not have the cells of the newest `fill`.
    is_unfilled: bool,
    errors: Errors,
    error: Option<SharedString>,
    /// The role of the user does not allow the list. It shows while there are no rows.
    denied: Option<Entity<Denied>>,
    /// Left edges and widths of the head cells in the last frame.
    edges: Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    pub scroll: UniformListScrollHandle,
    _search: Subscription,
}

/// The work of a sort in the background.
pub fn sort(rows: Vec<Arc<Row>>, fill: Option<&(dyn Fn(&mut Row) + Send + Sync)>, filter: &str, by: By) -> Sorted {
    let Some(fill) = fill else { return Sorted { visible: table::arrange(&rows, filter, by), by, filled: None } };
    let filled = |row: Arc<Row>| {
        // The list still has the old row, so this is always a copy.
        let mut row = Row::clone(&row);
        fill(&mut row);
        (row.uid.clone(), Arc::new(row))
    };
    let rows: HashMap<_, _> = rows.into_iter().map(filled).collect();
    Sorted { visible: table::arrange(rows.values(), filter, by), by, filled: Some(rows) }
}

impl EventEmitter<ListEvent> for ListView {}

impl ListView {
    pub fn new(title: impl Into<SharedString>, columns: Arc<[Column]>, layout: Layout, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let title = title.into();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(format!("Search {title}...")).clean_on_escape());
        let _search = cx.subscribe(&search, |this, search, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.filter = search.read(cx).value().trim().to_lowercase();
                this.refresh(cx);
            }
        });
        Self {
            title,
            columns,
            rows: HashMap::new(),
            visible: Vec::new(),
            sorting: None,
            filter: String::new(),
            search,
            filters: None,
            layout,
            compact: None,
            icons: None,
            add: None,
            acts: true,
            selected: HashSet::new(),
            open: None,
            loaded: false,
            polled: false,
            missing: None,
            fill: None,
            is_unfilled: false,
            errors: Errors::default(),
            error: None,
            denied: None,
            edges: Rc::default(),
            scroll: UniformListScrollHandle::new(),
            _search,
        }
    }

    pub fn update_rows(&mut self, update: Update, cx: &mut Context<Self>) {
        self.errors.see(&update);
        self.error = self.errors.text().map(Into::into);
        // A small list has no place for the lock.
        let refusal = self.error.clone().filter(|_| self.compact.is_none() && self.errors.is_forbidden());
        match (refusal, &self.denied) {
            (Some(text), Some(denied)) => denied.update(cx, |denied, cx| denied.set_details(text, cx)),
            (Some(text), None) => self.denied = Some(cx.new(|_| Denied::new(Some(text)))),
            (None, _) => self.denied = None,
        }
        match update {
            Update::Reset(scope, rows) => {
                self.rows.retain(|_, row| scope.is_some() && row.namespace != scope);
                if let Some(sorting) = &mut self.sorting {
                    sorting.is_old = true;
                }
                self.loaded |= scope.is_none();
                for row in rows {
                    let row = self.filled(row);
                    self.rows.insert(row.uid.clone(), row);
                }
            }
            Update::Change(rows, deleted) => {
                let changes = self.change_rows(rows, deleted);
                self.selected.retain(|uid| self.rows.contains_key(uid));
                if let Some(sorting) = &mut self.sorting {
                    sorting.changes.extend(changes);
                    sorting.again |= sorting.changes.len() > MANY_CHANGES;
                    return cx.notify();
                }
                // A list has thousands of rows, and most changes are of a few of them.
                let by = self.sorted();
                if self.compact.is_none() && changes.len() <= MANY_CHANGES && table::change(&mut self.visible, changes, &self.filter, by) {
                    return cx.notify();
                }
            }
            Update::Complete => {
                self.loaded = true;
                return cx.notify();
            }
            Update::Polled => {
                self.polled = true;
                return cx.notify();
            }
            Update::Failed(..) => return cx.notify(),
        }
        self.selected.retain(|uid| self.rows.contains_key(uid));
        self.refresh(cx);
    }

    /// The rows, when all of them came. A later error does not make them wrong.
    pub fn loaded_rows(&self) -> Option<Vec<Arc<Row>>> {
        self.loaded.then(|| self.rows.values().cloned().collect())
    }

    fn filled(&self, mut row: Arc<Row>) -> Arc<Row> {
        if let Some(fill) = &self.fill {
            fill(Arc::make_mut(&mut row));
        }
        row
    }

    fn change_rows(&mut self, rows: Vec<Arc<Row>>, deleted: Vec<Arc<str>>) -> Vec<Change> {
        let mut changes: Vec<Change> = deleted.iter().filter_map(|uid| Some((Some(self.rows.remove(uid)?), None))).collect();
        for row in rows {
            let row = self.filled(row);
            changes.push((self.rows.insert(row.uid.clone(), row.clone()), Some(row)));
        }
        changes
    }

    /// Sets the cells that come from other objects than the one of the row. `fill` runs on each row, now and on each change.
    /// With many rows the screen changes later.
    pub fn set_fill(&mut self, fill: impl Fn(&mut Row) + Send + Sync + 'static, cx: &mut Context<Self>) {
        let fill: Fill = Arc::new(fill);
        self.fill = Some(fill.clone());
        cx.notify();
        if self.rows.len() > SORT_NOW || self.sorting.is_some() {
            self.is_unfilled = true;
            return self.refresh(cx);
        }
        let (column, _) = self.sorted();
        if table::fill(&mut self.rows, &mut self.visible, column, &*fill) {
            self.refresh(cx);
        }
    }

    pub fn set_placeholder(&mut self, text: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |search, cx| search.set_placeholder(text, window, cx));
    }

    /// The rows come from another place now. Those of `namespaces` stay. An empty list means the whole cluster.
    pub fn restart(&mut self, namespaces: Option<&[String]>, cx: &mut Context<Self>) {
        (self.loaded, self.polled, self.errors, self.error, self.denied) = (false, false, Errors::default(), None, None);
        let stays = |row: &Row| namespaces.is_some_and(|all| all.is_empty() || row.namespace.as_deref().is_some_and(|own| all.iter().any(|n| n == own)));
        let before = self.rows.len();
        self.rows.retain(|_, row| stays(row));
        if self.rows.len() != before {
            self.selected.retain(|uid| self.rows.contains_key(uid));
            self.refresh(cx);
        }
        cx.notify();
    }

    pub fn set_error(&mut self, error: Option<SharedString>, cx: &mut Context<Self>) {
        (self.loaded, self.error, self.denied) = (true, error, None);
        cx.notify();
    }

    pub fn set_denied(&mut self, denied: Entity<Denied>, cx: &mut Context<Self>) {
        (self.loaded, self.error, self.denied) = (true, None, Some(denied));
        cx.notify();
    }

    /// What shows in place of the rows.
    pub fn denied(&self) -> Option<&Entity<Denied>> {
        self.denied.as_ref().filter(|_| self.rows.is_empty())
    }

    pub fn set_open(&mut self, uid: Option<Arc<str>>, cx: &mut Context<Self>) {
        self.open = uid;
        cx.notify();
    }

    fn sorted(&self) -> By {
        let by = |(id, ascending): &(String, bool)| Some((self.columns.iter().position(|c| c.id == *id)?, *ascending));
        self.layout.sort.as_ref().and_then(by).unwrap_or_else(|| (self.columns.iter().position(|c| c.sortable).unwrap_or_default(), true))
    }

    /// Finds and sorts the rows again. With many rows the screen changes later, when the sort is done.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        // One sort at a time, so that fast typing does not fill all threads.
        if let Some(sorting) = &mut self.sorting {
            sorting.again = true;
            return;
        }
        let by = self.sorted();
        let fill = self.fill.clone().filter(|_| std::mem::take(&mut self.is_unfilled));
        if self.rows.len() <= SORT_NOW {
            if let Some(fill) = fill {
                table::fill(&mut self.rows, &mut self.visible, by.0, &*fill);
            }
            self.visible = table::arrange(self.rows.values(), &self.filter, by);
            self.visible.truncate(self.compact.unwrap_or(usize::MAX));
            return;
        }
        let (rows, filter) = (self.rows.values().cloned().collect::<Vec<_>>(), self.filter.clone());
        let task = cx.spawn(async move |this, cx| {
            let sorted = cx.background_spawn(async move { sort(rows, fill.as_deref(), &filter, by) }).await;
            // The list can be closed before the end of the sort.
            _ = this.update(cx, |this, cx| this.end_sort(sorted, cx));
        });
        self.sorting = Some(Sorting { _task: Some(task), ..Sorting::default() });
    }

    pub fn end_sort(&mut self, sorted: Sorted, cx: &mut Context<Self>) {
        let Some(mut sorting) = self.sorting.take() else { return };
        let Sorted { mut visible, by, filled } = sorted;
        let mut old_rows = None;
        match filled {
            Some(_) if sorting.is_old => self.is_unfilled = true,
            Some(mut rows) => {
                sorting.changes = table::replay(&mut rows, sorting.changes);
                old_rows = Some(std::mem::replace(&mut self.rows, rows));
            }
            None => {}
        }
        // With thousands of changes a new sort is faster.
        let is_right = !sorting.again && !sorting.is_old && table::change(&mut visible, sorting.changes, &self.filter, by);
        visible.truncate(self.compact.unwrap_or(usize::MAX));
        // A result that is not the last one is still newer than the rows on the screen.
        let old = std::mem::replace(&mut self.visible, visible);
        // They can be the last owners of thousands of rows.
        cx.background_spawn(async move { drop((old, old_rows)) }).detach();
        cx.notify();
        if !is_right {
            self.refresh(cx);
        }
    }

    /// How many rows are on the screen, and how many there are.
    pub fn counts(&self) -> (usize, usize) {
        (self.visible.len(), self.rows.len())
    }

    fn sort_by(&mut self, column: usize, cx: &mut Context<Self>) {
        let Some(id) = self.columns.get(column).filter(|c| c.sortable).map(|c| c.id.to_string()) else { return };
        let (current, ascending) = self.sorted();
        self.layout.sort = Some((id, current != column || !ascending));
        cx.emit(ListEvent::Layout);
        self.refresh(cx);
    }

    /// The name of the object cannot be hidden.
    fn is_shown(&self, ix: usize) -> bool {
        self.columns.get(ix).is_some_and(|c| c.id == "name" || self.missing.is_none_or(|id| c.id != id) && c.hidden == self.layout.toggled.iter().any(|id| *id == c.id))
    }

    fn toggle_column(&mut self, id: &str, cx: &mut Context<Self>) {
        let before = self.layout.toggled.len();
        self.layout.toggled.retain(|t| t != id);
        if self.layout.toggled.len() == before {
            self.layout.toggled.push(id.to_owned());
        }
        cx.emit(ListEvent::Layout);
        cx.notify();
    }

    fn resize(&mut self, column: usize, x: Pixels, cx: &mut Context<Self>) {
        let left = self.edges.borrow().get(&column).map(|b| b.left());
        if let (Some(left), Some(column)) = (left, self.columns.get(column)) {
            self.layout.widths.insert(column.id.to_string(), ui::unzoomed(x - left).max(MIN_WIDTH));
            cx.notify();
        }
    }

    fn toggle_all(&mut self, cx: &mut Context<Self>) {
        // Rows that the search hides keep their mark.
        if self.all_selected() {
            for row in &self.visible {
                self.selected.remove(&row.uid);
            }
        } else {
            self.selected.extend(self.visible.iter().map(|r| r.uid.clone()));
        }
        cx.notify();
    }

    fn has_marks(&self) -> bool {
        self.acts && self.compact.is_none()
    }

    /// The marked rows on the screen. The user must not delete a row that the search hides.
    fn marked(&self) -> impl Iterator<Item = &Arc<Row>> {
        self.visible.iter().filter(|r| self.selected.contains(&r.uid))
    }

    fn all_selected(&self) -> bool {
        !self.visible.is_empty() && self.visible.iter().all(|r| self.selected.contains(&r.uid))
    }

    fn cell_box(&self, column: &Column) -> Div {
        let cell = div().flex().items_center().min_w_0().overflow_hidden().p(px(8.)).when(column.right, |el| el.justify_end());
        match self.layout.widths.get(&*column.id) {
            Some(width) => cell.flex_none().w(px(*width)),
            None if column.grow == 0. => cell.flex_none().w(px(34.)),
            None => cell.flex_basis(px(0.)).flex_grow(column.grow).flex_shrink(1.),
        }
    }

    fn render_columns_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        Button::new("columns").ghost().compact().accessibility_label("Columns").child(ui::material("more_vert", ui::ICON_SMALL)).dropdown_menu_with_anchor(
            Anchor::TopRight,
            move |mut menu, _, cx| {
                let Some(list) = this.upgrade() else { return menu };
                let list = list.read(cx);
                for (ix, column) in list.columns.iter().enumerate().filter(|(_, c)| c.id != "name" && list.missing.is_none_or(|id| c.id != id)) {
                    let (this, id) = (this.clone(), column.id.to_string());
                    let title = if column.title.is_empty() { column.id.to_string() } else { column.title.to_string() };
                    menu = menu.item(PopupMenuItem::new(title).checked(list.is_shown(ix)).on_click(move |_, _, cx| {
                        // The list can be closed while its menu is open.
                        _ = this.update(cx, |list, cx| list.toggle_column(&id, cx));
                    }));
                }
                menu
            },
        )
    }

    fn render_head(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let color = p.table_header_color;
        let (blue, sorted) = (p.blue, self.sorted());
        div()
            .flex()
            .flex_none()
            .h(px(ROW_HEIGHT + 5.))
            .px(px(8.))
            .bg(p.table_header_background)
            .border_t_1()
            .border_b_1()
            .border_color(p.border_faint_color)
            .text_color(color)
            .when(self.has_marks(), |el| {
                el.child(
                    div()
                        .id("select-all")
                        .w(px(32.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_all(cx)))
                        .child(ui::checkbox(self.all_selected(), color)),
                )
            })
            .children(self.columns.iter().enumerate().filter(|(ix, _)| self.is_shown(*ix)).map(|(ix, column)| {
                let edges = self.edges.clone();
                self.cell_box(column)
                    .id(("head", ix))
                    .relative()
                    .when(column.sortable, |el| el.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| this.sort_by(ix, cx))))
                    .child(div().flex_1().truncate().child(SharedString::from(column.title.to_string())))
                    .when(column.sortable && sorted.0 == ix, |el| {
                        el.child(ui::material(if sorted.1 { "arrow_drop_up" } else { "arrow_drop_down" }, ui::ICON_SMALL))
                    })
                    .child(canvas(move |bounds, _, _| _ = edges.borrow_mut().insert(ix, bounds), |_, _, _, _| ()).absolute().inset_0())
                    .child(
                        div()
                            .id(("resize", ix))
                            .absolute()
                            .right_0()
                            .top_0()
                            .h_full()
                            .w(px(4.))
                            .cursor_col_resize()
                            .hover(move |s| s.bg(blue))
                            // A click on the edge must not sort.
                            .on_click(|_, _, cx| cx.stop_propagation())
                            .on_drag(Resize(ix), |_, _, _, cx| cx.new(|_| Empty)),
                    )
            }))
            .when(self.compact.is_none(), |el| el.child(div().flex_none().w(px(28.)).flex().items_center().justify_center().child(self.render_columns_menu(cx))))
    }

    fn render_row(&self, ix: usize, now: i64, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let row = self.visible.get(ix)?;
        let p = pal(cx);
        let open = self.open.as_ref() == Some(&row.uid);
        let checked = self.selected.contains(&row.uid);
        let (select_id, clicked, pressed, asked) = (row.uid.clone(), row.clone(), row.clone(), row.clone());
        let hover = p.table_bgc_selected;
        Some(
            div()
                .id(ElementId::Name(row.uid.to_string().into()))
                .relative()
                .flex()
                .h(px(ROW_HEIGHT))
                .w_full()
                .px(px(8.))
                .cursor_pointer()
                .text_color(if open { p.table_selected_row_color } else { p.text_color_primary })
                .when(ix.is_multiple_of(2), |el| el.bg(p.table_bgc_stripe))
                .when(open || checked, |el| el.bg(p.table_bgc_selected))
                .hover(move |s| s.bg(hover))
                .role(Role::Row)
                .aria_label(SharedString::from(row.name.clone()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let event = if this.open.as_ref() == Some(&clicked.uid) { ListEvent::Close } else { ListEvent::Open(clicked.clone()) };
                    cx.emit(event);
                }))
                .when(self.has_marks(), |el| {
                    el.on_mouse_down(MouseButton::Right, cx.listener(move |_, event: &MouseDownEvent, _, cx| cx.emit(ListEvent::Menu(pressed.clone(), event.position))))
                })
                .when(open, |el| el.child(div().absolute().left_0().top_0().w(px(4.)).h_full().bg(p.primary)))
                .when(self.has_marks(), |el| el.child(
                    div()
                        .id("select")
                        .w(px(32.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            if !this.selected.remove(&select_id) {
                                this.selected.insert(select_id.clone());
                            }
                            cx.notify();
                        }))
                        .child(ui::checkbox(checked, p.text_color_primary)),
                ))
                .children(
                    self.columns
                        .iter()
                        .zip(row.cells.iter())
                        .enumerate()
                        .filter(|(ix, _)| self.is_shown(*ix))
                        .map(|(ix, (column, cell))| {
                            let content = match (&*column.id, cell) {
                                ("icon", _) => self.icons.as_ref().map_or_else(|| Empty.into_any_element(), |icons| crate::charts::picture(&cell.plain(), ui::ICON_SMALL, icons, cx)),
                                ("repository", Cell::Text(name)) if ["stable", "incubator"].contains(&&**name) => {
                                    div().text_color(if &**name == "stable" { p.helm_stable_repo } else { p.helm_incubator_repo }).child(SharedString::from(name.clone())).into_any_element()
                                }
                                (id, Cell::Meter(meter)) => render_meter(id, meter, cx),
                                _ => render_cell(ix, cell, now, cx),
                            };
                            self.cell_box(column).child(content)
                        }),
                )
                .when(self.compact.is_none(), |el| el.child(
                    div().flex_none().w(px(28.)).flex().items_center().justify_center().children(self.acts.then(||
                        // No tooltip here, because it would cover the menu.
                        div()
                            .id("row-menu")
                            .role(Role::Button)
                            .aria_label("Actions")
                            .child(ui::material("more_vert", ui::ICON_SMALL))
                            .on_click(cx.listener(move |_, event: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                cx.emit(ListEvent::Menu(asked.clone(), event.position()));
                            }))
                            .test_support()
                    )),
                ))
                .test_support(),
        )
    }

    /// The round buttons over the list. The one that deletes is there while rows are marked.
    fn render_buttons(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let count = self.marked().count();
        let remove = (count > 0).then(|| {
            let tip = format!("Remove selected items ({count})");
            round_button("remove-selected", "remove", tip, pal(cx).color_error).on_click(cx.listener(|this, _, _, cx| cx.emit(ListEvent::Remove(this.marked().cloned().collect())))).test_support()
        });
        let add = self.add.clone().map(|tip| round_button("add-item", "add", tip, pal(cx).primary).on_click(cx.listener(|_, _, _, cx| cx.emit(ListEvent::Add))).test_support());
        (remove.is_some() || add.is_some()).then(|| div().absolute().right(px(24.)).bottom(px(24.)).flex().gap(px(8.)).children(remove).children(add))
    }

    fn render_info(&self) -> String {
        let (shown, all) = (self.visible.len(), self.rows.len());
        let count = match (self.filter.is_empty(), all) {
            (false, _) => format!("Filtered: {shown} / {all}"),
            (true, 1) => "1 item".into(),
            (true, _) => format!("{all} items"),
        };
        if self.polled { format!("{count}, updated every {} s", POLL.as_secs()) } else { count }
    }
}

pub fn round_button(id: &'static str, icon: &'static str, tip: impl Into<SharedString>, color: Hsla) -> Stateful<Div> {
    let tip = tip.into();
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .size(px(40.))
        .rounded_full()
        .bg(color)
        .text_color(white())
        .shadow_lg()
        .cursor_pointer()
        // The row under the button gets no click.
        .occlude()
        .role(Role::Button)
        .aria_label(tip.clone())
        .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
        .child(ui::material(icon, ui::ICON))
}

/// Seconds since the epoch.
pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).ok().and_then(|d| i64::try_from(d.as_secs()).ok()).unwrap_or_default()
}

pub fn render_cell<V: EventEmitter<ListEvent>>(ix: usize, cell: &Cell, now: i64, cx: &mut Context<V>) -> AnyElement {
    let p = pal(cx);
    match cell {
        Cell::Empty => Empty.into_any_element(),
        Cell::Meter(meter) => div().truncate().child(SharedString::from(meter.text.to_string())).into_any_element(),
        Cell::Text(text) | Cell::Number(_, text) => div().truncate().child(SharedString::from(text.clone())).into_any_element(),
        Cell::Namespace(name) => {
            let target = name.clone();
            link(ix, name, p.primary)
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.stop_propagation();
                    cx.emit(ListEvent::Namespace(target.clone()));
                }))
                .into_any_element()
        }
        Cell::Bool(value) => div()
            .text_color(if *value { p.color_success } else { p.color_error })
            .child(if *value { "True" } else { "False" })
            .into_any_element(),
        Cell::Age(created) => div().truncate().child(rens_core::format::age(now - created)).into_any_element(),
        Cell::Status(text, t) => {
            div().truncate().text_color(tone(*t, cx)).child(SharedString::from(text.clone())).into_any_element()
        }
        Cell::Link(text, target) => {
            let target = (**target).clone();
            link(ix, text, p.primary)
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.stop_propagation();
                    cx.emit(ListEvent::Follow(target.clone()));
                }))
                .into_any_element()
        }
        Cell::Tags(tags) => div()
            .flex()
            .gap(px(6.))
            .children(tags.iter().map(|(text, t)| div().text_color(tone(*t, cx)).child(SharedString::from(text.clone()))))
            .into_any_element(),
        Cell::Issue(issue) => render_issue(issue, now, cx),
        Cell::Count(items) => render_count(ix, items),
        Cell::Bricks(bricks) => div().flex().gap(px(7.)).children(bricks.iter().map(|b| brick(b, cx))).into_any_element(),
    }
}

/// The number of the items. Its tip has one item in a line.
fn render_count(ix: usize, items: &[Arc<str>]) -> AnyElement {
    let tip = SharedString::from(items.join("\n"));
    div()
        .id(("count", ix))
        // The tip comes over the whole cell, because one digit is hard to hit.
        .w_full()
        .child(SharedString::from(items.len().to_string()))
        .when(!tip.is_empty(), |el| el.tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).max_w(px(500.)).build(window, cx)))
        .test_support()
        .into_any_element()
}

/// A warning icon. Its tip says what is wrong.
fn render_issue(issue: &Issue, now: i64, cx: &App) -> AnyElement {
    let tip = SharedString::from(match &issue.event {
        Some((text, time)) if *time > 0 => format!("{text}\n{} ago", rens_core::format::age(now - time)),
        Some((text, _)) => text.to_string(),
        None => issue.own.to_string(),
    });
    div()
        .id("issue")
        .role(Role::Image)
        .aria_label(tip.clone())
        .text_color(pal(cx).color_warning)
        .child(ui::material("warning_amber", ui::ICON_SMALLEST))
        .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).max_w(px(500.)).build(window, cx))
        .test_support()
        .into_any_element()
}

/// A bar of what is in use, with what is asked for behind it, over the text.
pub fn render_meter(id: &str, meter: &Meter, cx: &App) -> AnyElement {
    let p = pal(cx);
    let color = match id {
        "cpu" => p.blue,
        "memory" => p.magenta,
        "disk" | "usage" => p.golden,
        _ => p.primary,
    };
    let part = |value: f64| relative((value / meter.max).clamp(0., 1.) as f32);
    let bar = (meter.max > 0. && (meter.used.is_some() || meter.asked.is_some_and(|a| a > 0.))).then(|| {
        div()
            .relative()
            .w_full()
            .h(px(5.))
            .rounded(px(2.))
            .bg(p.line_progress_background)
            .children(meter.asked.map(|v| div().absolute().h_full().rounded(px(2.)).bg(color.opacity(0.5)).w(part(v))))
            .child(div().absolute().h_full().rounded(px(2.)).bg(color).w(part(meter.used.unwrap_or_default())))
    });
    let text = if meter.text.is_empty() { "N/A".into() } else { SharedString::from(meter.text.to_string()) };
    let tip = SharedString::from(meter.tip.to_string());
    div()
        .id(SharedString::from(format!("meter-{id}")))
        .w_full()
        .flex()
        .flex_col()
        .items_end()
        .gap(px(4.))
        .children(bar)
        .child(div().text_size(px(12.)).line_height(px(12.)).whitespace_nowrap().child(text))
        .when(!tip.is_empty(), |el| el.tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)))
        .into_any_element()
}

pub fn brick(brick: &Brick, cx: &App) -> Div {
    let color = tone(brick.tone, cx);
    div().size(px(8.)).rounded(px(2.)).map(|el| if brick.filled { el.bg(color) } else { el.border_1().border_color(color) })
}

fn link(ix: usize, text: &Arc<str>, color: Hsla) -> Stateful<Div> {
    div().id(("link", ix)).truncate().underline().text_color(color).child(SharedString::from(text.clone()))
}

impl Render for ListView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = now();
        let p = pal(cx);
        let count = self.visible.len();
        let note = match &self.error {
            Some(error) => Some((error.clone(), p.color_error)),
            None if count == 0 && (!self.loaded || self.sorting.is_some()) => Some(("Loading ...".into(), p.text_color_secondary)),
            None if count == 0 => Some(("Item list is empty".into(), p.text_color_secondary)),
            None => None,
        };
        let denied = self.denied().cloned();
        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(p.content_color)
            .on_drag_move(cx.listener(|this, event: &DragMoveEvent<Resize>, _, cx| {
                let column = event.drag(cx).0;
                this.resize(column, event.event.position.x, cx);
            }))
            .on_drop(cx.listener(|_, _: &Resize, _, cx| cx.emit(ListEvent::Layout)))
            .when(self.compact.is_none(), |el| el.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(16.))
                    .p(px(16.))
                    .child(div().text_size(px(16.)).text_color(p.text_color_tertiary).child(self.title.clone()))
                    .child(div().flex_1().text_center().children(denied.is_none().then(|| self.render_info())))
                    .children(self.filters.clone())
                    .child(div().w(px(220.)).child(Input::new(&self.search).cleanable(true).suffix(ui::material("search", ui::ICON_SMALLEST)))),
            ))
            .map(|el| match denied {
                Some(denied) => el.child(div().flex_1().min_h_0().flex().items_center().child(denied)),
                None => el
                    .child(self.render_head(cx))
                    // An error does not hide the rows that are already here.
                    .children(note.map(|(text, color)| div().flex_none().p(px(16.)).text_center().text_color(color).child(text)))
                    .child(
                        uniform_list(
                            "rows",
                            count,
                            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                                range.filter_map(|ix| this.render_row(ix, now, cx)).collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(&self.scroll)
                        .flex_1()
                        .min_h_0(),
                    ),
            })
            .children(self.render_buttons(cx))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{Entity, TestAppContext};
    use rens_core::kinds::{KINDS, Kind};
    use rens_core::model::{Cell, Row};
    use rens_core::watch::Update;

    use super::{Layout, ListView, SORT_NOW};

    fn kind() -> &'static Arc<Kind> {
        KINDS.iter().find(|k| k.api.kind == "Namespace").unwrap()
    }

    fn row(uid: usize, name: &str) -> Arc<Row> {
        Arc::new(kind().row(&serde_json::json!({"metadata": {"name": name, "uid": format!("u{uid}")}})))
    }

    fn names(list: &Entity<ListView>, cx: &mut TestAppContext) -> Vec<String> {
        cx.update(|cx| list.read(cx).visible.iter().map(|r| r.name.to_string()).collect())
    }

    #[gpui_kit::test]
    fn a_column_without_numbers_is_not_shown(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let kind = KINDS.iter().find(|k| k.api.kind == "PersistentVolume").unwrap();
        let (list, _window) = crate::store::test_window(profile.path(), cx, |window, cx| ListView::new("Volumes", kind.columns.to_vec().into(), Layout::default(), window, cx));
        list.update(cx, |list, _| {
            let (usage, claim) = (kind.column("usage").unwrap(), kind.column("claim").unwrap());
            list.missing = Some("usage");
            assert_eq!((list.is_shown(usage), list.is_shown(claim)), (false, true));
            list.missing = None;
            assert!(list.is_shown(usage));
            // The user can hide it too.
            list.layout.toggled = vec!["usage".into()];
            assert!(!list.is_shown(usage));
        });
    }

    #[gpui_kit::test]
    fn volumes_are_sorted_by_claim(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let kind = KINDS.iter().find(|k| k.api.kind == "PersistentVolume").unwrap();
        let (list, _window) = crate::store::test_window(profile.path(), cx, |window, cx| ListView::new("Volumes", kind.columns.to_vec().into(), Layout::default(), window, cx));
        let volume = |name: &str, claim| Arc::new(kind.row(&serde_json::json!({"metadata": {"name": name, "uid": name}, "spec": {"claimRef": claim}})));
        let claim = |name: &str| serde_json::json!({"namespace": "a", "name": name});
        let rows = vec![volume("v1", claim("data-10")), volume("v2", claim("data-2")), volume("v3", serde_json::Value::Null), volume("v4", claim("cache"))];
        list.update(cx, |list, cx| {
            list.update_rows(Update::Reset(None, rows), cx);
            list.update_rows(Update::Complete, cx);
            list.sort_by(kind.column("claim").unwrap(), cx);
        });
        // A volume without a claim comes first.
        assert_eq!(names(&list, cx), ["v3", "v4", "v2", "v1"]);
        list.update(cx, |list, cx| list.sort_by(kind.column("claim").unwrap(), cx));
        assert_eq!(names(&list, cx), ["v1", "v2", "v4", "v3"]);
    }

    /// The changes during a sort in the background are not lost, and the search and the order of now win.
    #[gpui_kit::test]
    fn a_long_list_is_sorted_in_the_background(cx: &mut TestAppContext) {
        let count = SORT_NOW + 10;
        let profile = tempfile::tempdir().unwrap();
        let (list, _window) = crate::store::test_window(profile.path(), cx, |window, cx| ListView::new("Namespaces", kind().columns.to_vec().into(), Layout::default(), window, cx));
        let rows: Vec<_> = (0..count).map(|i| row(i, &format!("n{i}"))).collect();
        list.update(cx, |list, cx| {
            list.update_rows(Update::Reset(None, rows), cx);
            assert!(list.visible.is_empty() && list.sorting.is_some());
            list.update_rows(Update::Change(vec![row(0, "z"), row(count, "a")], vec!["u1".into()]), cx);
            list.update_rows(Update::Change(vec![row(0, "zz")], Vec::new()), cx);
            list.update_rows(Update::Complete, cx);
        });
        cx.run_until_parked();
        let shown = names(&list, cx);
        assert_eq!((shown.len(), &*shown[0], &*shown[1], &*shown[count - 1]), (count, "a", "n2", "zz"));

        // The user changes the order and the search while a sort runs.
        list.update(cx, |list, cx| {
            let name = list.columns.iter().position(|c| c.id == "name").unwrap();
            list.sort_by(name, cx);
            list.filter = "n10".into();
            list.refresh(cx);
            list.update_rows(Update::Change(vec![row(0, "n10x")], vec!["u10".into()]), cx);
            // The old rows stay on the screen until the end.
            assert_eq!(list.visible.len(), count);
        });
        cx.run_until_parked();
        let mut wanted: Vec<_> = (0..count).map(|i| format!("n{i}")).filter(|n| n.starts_with("n10") && n != "n10").chain(["n10x".into()]).collect();
        wanted.sort_by(|a, b| rens_core::model::natural(b, a));
        assert_eq!(names(&list, cx), wanted);

        // New values come in the background too, and a change in the meantime gets them at once.
        let all_have = |list: &ListView, value: i64| {
            let last = list.columns.len() - 1;
            list.rows.values().chain(&list.visible).all(|r| r.cells[last] == Cell::int(value))
        };
        list.update(cx, |list, cx| {
            let last = list.columns.len() - 1;
            list.set_fill(move |row| row.cells[last] = Cell::int(1), cx);
            assert!(!all_have(list, 1));
            list.update_rows(Update::Change(vec![row(0, "n10x")], vec!["u100".into()]), cx);
        });
        cx.run_until_parked();
        wanted.retain(|n| n != "n100");
        assert_eq!(names(&list, cx), wanted);
        list.update(cx, |list, cx| {
            assert!(all_have(list, 1) && !list.rows.contains_key("u100"));
            // Newer values and a new list during a fill.
            let last = list.columns.len() - 1;
            list.set_fill(move |row| row.cells[last] = Cell::int(2), cx);
            list.set_fill(move |row| row.cells[last] = Cell::int(3), cx);
            list.update_rows(Update::Reset(None, (0..count).map(|i| row(i, &format!("m{i}"))).collect()), cx);
            list.filter = "m5".into();
        });
        cx.run_until_parked();
        list.update(cx, |list, cx| {
            assert!(list.sorting.is_none() && all_have(list, 3) && list.rows.len() == count);
            assert!(list.visible.iter().all(|r| r.name.starts_with("m5")) && !list.visible.is_empty());
            // Few rows get the values at once.
            list.update_rows(Update::Reset(None, vec![row(0, "m5")]), cx);
            let last = list.columns.len() - 1;
            list.set_fill(move |row| row.cells[last] = Cell::int(4), cx);
            assert!(list.sorting.is_none() && all_have(list, 4));
        });
    }
}
