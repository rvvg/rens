//! The catalog: the pages of the app, the clusters and the web links.

use std::time::Instant;

use gpui_kit::component::input::Input;
use rens_core::cluster::RUNTIME;
use rens_core::state::WebLink;

use super::*;
use crate::drawer::{frame, item, title_bar};
use crate::list::ListEvent;
use crate::preferences::is_url;

/// Freelens uses the same ids in its hotbars.
const GENERAL: [(&str, &str, &str, Page); 3] =
    [("catalog-entity", "Catalog", "view_list", Page::Catalog), ("terminal-page-entity", "Terminal", "terminal", Page::Terminal), ("welcome-page-entity", "Welcome Page", "home", Page::Welcome)];

const LINK_CHECK: Duration = Duration::from_secs(3600);

#[derive(Clone, Copy, PartialEq)]
enum Category {
    General,
    Clusters,
    Links,
}

impl Category {
    const ALL: [Self; 3] = [Self::General, Self::Clusters, Self::Links];

    fn title(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Clusters => "Clusters",
            Self::Links => "Web Links",
        }
    }

    fn kind(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Clusters => "KubernetesCluster",
            Self::Links => "WebLink",
        }
    }
}

#[derive(Default)]
pub struct Catalog {
    /// Nothing shows all.
    category: Option<Category>,
    /// The column and if it goes down.
    sort: (Column, bool),
    details: Option<String>,
    scroll: ScrollHandle,
    /// If the server of a web link answers, and when this was asked.
    links: HashMap<String, (bool, Instant)>,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Column {
    #[default]
    Name,
    Kind,
    Source,
    Labels,
    Status,
    Distro,
    Version,
}

impl Column {
    fn title(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Kind => "Kind",
            Self::Source => "Source",
            Self::Labels => "Labels",
            Self::Status => "Status",
            Self::Distro => "Distro",
            Self::Version => "Version",
        }
    }
}

/// One line of the catalog.
#[derive(Clone)]
struct Thing {
    id: String,
    name: String,
    category: Category,
    labels: Vec<String>,
    status: &'static str,
    is_good: bool,
    version: String,
    distro: &'static str,
}

impl Thing {
    fn cell(&self, column: Column) -> String {
        match column {
            Column::Name => self.name.clone(),
            Column::Kind => self.category.kind().into(),
            Column::Source => if self.category == Category::General { "app" } else { "local" }.into(),
            Column::Labels => self.labels.join(" "),
            Column::Status => self.status.into(),
            Column::Distro => self.distro.into(),
            Column::Version => self.version.clone(),
        }
    }
}

/// The page of the app with this id, its name and its icon.
pub fn general(id: &str) -> Option<(Page, &'static str, &'static str)> {
    GENERAL.into_iter().find(|(own, ..)| *own == id).map(|(_, name, icon, page)| (page, name, icon))
}

pub fn web_link(id: &str, cx: &App) -> Option<WebLink> {
    store(cx).read(cx).state.web_links.iter().find(|l| l.id == id).cloned()
}

fn face(thing: &Thing, size: f32, cx: &App) -> Div {
    if let Some((_, _, icon)) = general(&thing.id) {
        return div().flex_none().size(px(size)).rounded(px(size / 7.)).bg(pal(cx).primary).text_color(white()).flex().items_center().justify_center().child(ui::material(icon, size * 0.6));
    }
    ui::avatar(&thing.name, &store(cx).read(cx).settings(&thing.id).preferences, size)
}

impl Shell {
    fn things(&self, cx: &App) -> Vec<Thing> {
        let store = store(cx).read(cx);
        let home = rens_core::files::home().display().to_string();
        let thing = |id: &str, name: String, category| Thing { id: id.into(), name, category, labels: Vec::new(), status: "active", is_good: false, version: String::new(), distro: "" };
        let general = GENERAL.iter().map(|(id, name, ..)| thing(id, (*name).into(), Category::General));
        let clusters = store.entries.iter().map(|entry| {
            let settings = store.settings(&entry.id);
            let about = self.clusters.get(&entry.id).and_then(|c| c.read(cx).about());
            let mut labels: Vec<_> = settings.labels.iter().map(|(k, v)| format!("{k}={v}")).collect();
            labels.push(format!("file={}", entry.path.display().to_string().replacen(&home, "~", 1)));
            let (status, is_good) = if about.is_some() { ("connected", true) } else { ("disconnected", false) };
            let (version, distro) = about.unwrap_or_default();
            Thing { labels, status, is_good, version, distro, ..thing(&entry.id, display_name(&settings.preferences.cluster_name, entry), Category::Clusters) }
        });
        let links = store.state.web_links.iter().map(|link| {
            let is_good = self.catalog.links.get(&link.id).is_none_or(|(good, _)| *good);
            Thing { status: if is_good { "available" } else { "unavailable" }, is_good, ..thing(&link.id, link.name.clone(), Category::Links) }
        });
        general.chain(clusters).chain(links).collect()
    }

    /// Asks the servers of the web links once in an hour, as Freelens does.
    pub fn check_links(&mut self, cx: &mut Context<Self>) {
        let all = &store(cx).read(cx).state.web_links;
        let is_due = |l: &&WebLink| self.catalog.links.get(&l.id).is_none_or(|(_, at)| at.elapsed() > LINK_CHECK);
        let due: Vec<_> = all.iter().filter(is_due).cloned().collect();
        for link in due {
            let good = self.catalog.links.get(&link.id).is_none_or(|(good, _)| *good);
            self.catalog.links.insert(link.id.clone(), (good, Instant::now()));
            let net = store(cx).read(cx).net(cx);
            cx.spawn(async move |this, cx| {
                let Ok(net) = net.await else { return };
                let Ok(good) = RUNTIME.spawn(async move { rens_core::http::answers(&link.url, &net).await }).await else { return };
                // The window can be closed before the answer comes.
                _ = this.update(cx, |this, cx| {
                    this.catalog.links.insert(link.id, (good, Instant::now()));
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// Opens the page, the cluster or the web link with this id.
    pub fn open_thing(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((page, ..)) = general(id) {
            self.go(page, window, cx);
        } else if let Some(link) = web_link(id, cx) {
            // A file of an import can name another scheme.
            if is_url(&link.url, &["http://", "https://"]) {
                cx.open_url(&link.url);
            }
        } else if store(cx).read(cx).entry(id).is_some() {
            self.go(Page::Cluster(id.to_owned()), window, cx);
        }
    }

    pub fn show_details(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        self.catalog.details = id;
        cx.notify();
    }

    pub fn delete_link(&self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(link) = web_link(id, cx) else { return };
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let id = link.id.clone();
            dialog.title(format!("Remove the web link \"{}\" from Rens?", link.name)).button_props(DialogButtonProps::default().ok_text("Remove").ok_variant(ButtonVariant::Danger).show_cancel(true)).on_ok(move |_, _, cx| {
                store(cx).update(cx, |store, cx| store.change(cx, |state| state.web_links.retain(|l| l.id != id)));
                true
            })
        });
    }

    fn add_link(window: &mut Window, cx: &mut Context<Self>) {
        let url = cx.new(|cx| InputState::new(window, cx).placeholder("https://example.com"));
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Name (optional)"));
        url.update(cx, |url, cx| url.focus(window, cx));
        window.open_alert_dialog(cx, move |dialog, _, cx| {
            let (link, title) = (url.clone(), name.clone());
            let text = url.read(cx).value();
            let is_wrong = !is_url(text.trim(), &["http://", "https://"]);
            let wrong = is_wrong.then(|| div().text_color(pal(cx).color_error).child("The address must start with http:// or https://."));
            let fields = div().flex().flex_col().gap(px(8.)).child(Input::new(&url)).children(wrong).child(Input::new(&name));
            dialog.title("Add web link").width(px(420.)).child(fields).button_props(DialogButtonProps::default().ok_text("Add").show_cancel(true)).on_ok(move |_, _, cx| {
                let url = link.read(cx).value().trim().to_owned();
                if url.is_empty() || !is_url(&url, &["http://", "https://"]) {
                    return false;
                }
                let name = Some(title.read(cx).value().trim().to_owned()).filter(|n| !n.is_empty()).unwrap_or_else(|| url.clone());
                store(cx).update(cx, |store, cx| {
                    store.change(cx, |state| {
                        // The first number that is free.
                        if let Some(id) = (1..).map(|n| format!("rens-link-{n}")).find(|id| !state.web_links.iter().any(|l| l.id == *id)) {
                            state.web_links.push(WebLink { id, name, url });
                        }
                    });
                });
                true
            })
        });
    }

    fn render_categories(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let p = pal(cx);
        let line = |category: Option<Category>, title: &'static str| {
            let icon = match category {
                None => None,
                Some(Category::General) => Some(ui::material("settings", ui::ICON_SMALL).into_any_element()),
                Some(Category::Clusters) => Some(ui::svg_icon("kube", ui::ICON_SMALL).text_color(p.text_color_tertiary).into_any_element()),
                Some(Category::Links) => Some(ui::material("public", ui::ICON_SMALL).into_any_element()),
            };
            let (chosen, hover) = (self.catalog.category == category, p.sidebar_item_hover_background);
            div()
                .id(title)
                .flex()
                .items_center()
                .gap(px(8.))
                .min_h(px(26.))
                .px(px(12.))
                .cursor_pointer()
                .role(Role::Tab)
                .aria_label(title)
                .text_color(p.text_color_tertiary)
                .map(|el| if chosen { el.bg(p.blue).text_color(white()) } else { el.hover(move |s| s.bg(hover)) })
                .on_click(cx.listener(move |this, _, _, cx| {
                    (this.catalog.category, this.catalog.details) = (category, None);
                    cx.notify();
                }))
                .children(icon)
                .child(title)
                .test_support()
        };
        let head = |text: &'static str| div().px(px(12.)).font_weight(FontWeight::BOLD).text_color(p.text_color_accent).child(text);
        let categories: Vec<_> = Category::ALL.map(|c| line(Some(c), c.title())).into();
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(200.))
            .h_full()
            .bg(p.sidebar_background)
            .child(head("Catalog").text_size(px(16.)).py(px(8.)))
            .child(line(None, "Browse"))
            .child(div().h(px(1.)).my(px(8.)).bg(p.border_faint_color))
            .child(head("CATEGORIES").text_size(px(12.)).py(px(4.)))
            .children(categories)
    }

    pub fn render_catalog(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let category = self.catalog.category;
        let needle = self.search.read(cx).value().trim().to_lowercase();
        let state = &store(cx).read(cx).state;
        let hotbar = state.hotbars.iter().find(|h| h.id == state.active_hotbar_id);
        let pinned: Vec<_> = hotbar.iter().flat_map(|h| h.items.iter().flatten()).map(|i| i.entity.uid.clone()).collect();
        let columns = match category {
            None => vec![Column::Name, Column::Kind, Column::Source, Column::Labels, Column::Status],
            Some(Category::Clusters) => vec![Column::Name, Column::Source, Column::Labels, Column::Distro, Column::Version, Column::Status],
            _ => vec![Column::Name, Column::Source, Column::Labels, Column::Status],
        };
        let all = self.things(cx);
        let details = self.catalog.details.as_ref().and_then(|id| all.iter().find(|t| t.id == *id).cloned());
        let mut shown: Vec<_> = all.into_iter().filter(|t| category.is_none_or(|c| c == t.category) && columns.iter().any(|c| t.cell(*c).to_lowercase().contains(&needle))).collect();
        let (by, down) = self.catalog.sort;
        shown.sort_by(|a, b| {
            let order = rens_core::model::natural(&a.cell(by), &b.cell(by)).then_with(|| rens_core::model::natural(&a.name, &b.name));
            if down { order.reverse() } else { order }
        });
        let wide = |column: Column| match column {
            Column::Name | Column::Labels => div().flex_1().min_w_0(),
            Column::Kind => div().flex_none().w(px(150.)),
            _ => div().flex_none().w(px(100.)),
        };
        let head = columns.iter().map(|&column| {
            let arrow = (by == column).then(|| ui::material(if down { "arrow_drop_down" } else { "arrow_drop_up" }, ui::ICON_SMALL));
            wide(column)
                .id(column.title())
                .flex()
                .items_center()
                .cursor_pointer()
                .role(Role::ColumnHeader)
                .aria_label(column.title())
                .on_click(cx.listener(move |this, _, _, cx| {
                    let (by, down) = this.catalog.sort;
                    this.catalog.sort = (column, by == column && !down);
                    cx.notify();
                }))
                .child(column.title())
                .children(arrow)
                .test_support()
        });
        let head = div().flex().flex_none().gap(px(12.)).px(px(16.)).py(px(8.)).bg(p.table_header_background).text_color(p.table_header_color).children(head.collect::<Vec<_>>());
        let count = shown.len();
        let rows: Vec<_> = shown.into_iter().map(|thing| self.render_thing(&thing, &columns, wide, pinned.contains(&thing.id), cx)).collect();
        let known = store(cx).read(cx);
        let notes: Vec<_> = known.shell_note.iter().chain(&known.token_note).chain(&known.notes).enumerate().map(|(i, n)| div().id(format!("note-{i}")).flex_none().px(px(16.)).pb(px(8.)).text_color(p.color_error).child(n.clone()).test_support()).collect();
        let details = details.map(|thing| div().absolute().top_0().right_0().h_full().w(px(725.)).max_w(relative(0.95)).child(self.render_details(&thing, cx)));
        let list = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(p.content_color)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(16.))
                    .p(px(16.))
                    .child(div().text_size(px(16.)).text_color(p.text_color_tertiary).child(category.map_or("Browse All", Category::title)))
                    .child(div().flex_1().text_center().child(if count == 1 { "1 item".to_owned() } else { format!("{count} items") }))
                    .child(div().w(px(220.)).child(Input::new(&self.search).cleanable(true).suffix(ui::material("search", ui::ICON_SMALLEST)))),
            )
            .children(notes)
            .child(head)
            .child(div().id("things").flex_1().min_h_0().overflow_y_scroll().children(rows));
        div()
            .relative()
            .size_full()
            .flex()
            .bg(p.main_background)
            .child(self.render_categories(cx))
            .child(div().id("catalog").relative().flex_1().min_w_0().h_full().p(px(16.)).on_click(cx.listener(|this, _, _, cx| this.show_details(None, cx))).child(list).children(Self::render_add(category, cx)))
            .children(details)
    }

    fn render_thing(&self, thing: &Thing, columns: &[Column], wide: impl Fn(Column) -> Div, is_pinned: bool, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let hover = p.table_bgc_selected;
        let (id, pin, group) = (thing.id.clone(), thing.id.clone(), SharedString::from(format!("row:{}", thing.id)));
        let cells = columns.iter().map(|&column| {
            let cell = wide(column);
            match column {
                Column::Name => cell.flex().items_center().gap(px(8.)).child(face(thing, 24., cx)).child(div().truncate().child(thing.name.clone())).child(
                    ui::icon_button("pin", "push_pin", if is_pinned { "Remove from Hotbar" } else { "Add to Hotbar" }, ui::ICON_SMALLEST, cx)
                        .invisible()
                        .group_hover(group.clone(), |s| s.visible())
                        .when(is_pinned, |el| el.text_color(p.primary))
                        .on_click(cx.listener({
                            let pin = pin.clone();
                            move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_pin(&pin, cx);
                            }
                        })),
                ),
                Column::Labels => cell.flex().gap(px(6.)).overflow_hidden().children(thing.labels.iter().map(|l| div().flex_none().px(px(6.)).rounded(px(3.)).bg(p.border_faint_color).child(l.clone()))),
                Column::Status => cell.text_color(if thing.is_good { p.color_success } else { p.half_gray }).child(thing.status),
                _ => cell.truncate().child(thing.cell(column)),
            }
        });
        let row = div()
            .id(SharedString::from(thing.id.clone()))
            .group(group.clone())
            .flex()
            .items_center()
            .gap(px(12.))
            .h(px(36.))
            .px(px(16.))
            .cursor_pointer()
            .role(Role::Button)
            .aria_label(SharedString::from(thing.name.clone()))
            .hover(move |s| s.bg(hover))
            .on_click(cx.listener(move |this, _, window, cx| this.open_thing(&id, window, cx)))
            .children(cells.collect::<Vec<_>>())
            .test_support();
        div().child(row).context_menu(self.thing_menu(&thing.id, cx)).into_any_element()
    }

    /// The round button at the corner.
    fn render_add(category: Option<Category>, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let category = category.filter(|c| *c != Category::General)?;
        let this = cx.entity().downgrade();
        let button = Button::new("add").primary().size(px(56.)).rounded(px(28.)).accessibility_label("Add").child(ui::material("add", 24.));
        let menu = button.dropdown_menu_with_anchor(Anchor::BottomRight, move |menu, _, _| {
            let item = |icon: &'static str, title: &'static str, act: fn(&mut Self, &mut Window, &mut Context<Self>)| {
                let this = this.clone();
                ui::menu_item(icon, title).on_click(move |_, window, cx| _ = this.update(cx, |shell, cx| act(shell, window, cx)))
            };
            if category == Category::Links {
                return menu.item(item("public", "Add web link", |_, window, cx| Self::add_link(window, cx)));
            }
            menu.item(item("text_snippet", "Add from kubeconfig", |shell, window, cx| shell.go(Page::AddCluster, window, cx)))
                .item(item("note_add", "Sync kubeconfig(s)", |_, window, cx| sync_files(window, cx)))
        });
        Some(div().absolute().right(px(40.)).bottom(px(30.)).child(menu))
    }

    fn render_details(&self, thing: &Thing, cx: &mut Context<Self>) -> Div {
        let id = thing.id.clone();
        let picture = div()
            .id("open-thing")
            .flex_none()
            .cursor_pointer()
            .role(Role::Button)
            .aria_label("Click to open")
            .on_click(cx.listener(move |this, _, window, cx| this.open_thing(&id, window, cx)))
            .child(face(thing, 128., cx))
            .child(div().mt(px(8.)).text_center().text_size(px(12.)).opacity(0.5).child("CLICK TO OPEN"))
            .test_support();
        let lines = [Column::Name, Column::Kind, Column::Source, Column::Status, Column::Labels].map(|column| item(column.title(), thing.cell(column), cx));
        let mut content = vec![div().flex().gap(px(24.)).child(picture).child(div().flex_1().min_w_0().children(lines)).into_any_element()];
        let or_unknown = |text: &str| if text.is_empty() { "unknown".to_owned() } else { text.to_owned() };
        match thing.category {
            Category::General => {}
            Category::Clusters => {
                content.push(title_bar("Kubernetes Information", cx).into_any_element());
                content.push(item("Distribution", or_unknown(thing.distro), cx).into_any_element());
                content.push(item("Kubernetes Version", or_unknown(&thing.version), cx).into_any_element());
            }
            Category::Links => {
                content.push(title_bar("More Information", cx).into_any_element());
                content.push(item("URL", web_link(&thing.id, cx).map(|l| l.url).unwrap_or_default(), cx).into_any_element());
            }
        }
        frame::<Self>(format!("{}: {}", thing.category.kind(), thing.name), Vec::new(), None, &self.catalog.scroll, content, cx)
    }
}

impl EventEmitter<ListEvent> for Shell {}
