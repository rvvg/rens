//! All pages of a cluster by name: for the command palette and for the favorites of the user.

use super::*;

/// The page of the favorites. It can also be opened when there is none.
pub const PAGE: &str = "favorites";

/// The favorite that the user drags.
struct Dragged(usize);

/// A page of the sidebar.
struct Named<'a> {
    page: String,
    group: Option<&'a str>,
    title: &'a str,
    api: Option<&'a ApiResource>,
}

impl Named<'_> {
    /// Freelens saves this title with a favorite.
    fn long(&self) -> String {
        self.group.map_or_else(|| self.title.to_owned(), |group| format!("{group} - {}", self.title))
    }
}

fn pages(cluster: &Cluster) -> Vec<Named<'_>> {
    let kind = |k: &'_ Arc<Kind>| key(&k.api.group, &k.api.kind);
    let of = |menu: Menu| cluster.all_kinds().iter().filter(move |k| k.menu == menu);
    let mut out = Vec::new();
    if cluster.served("", "Node").is_some() {
        out.push(Named { page: CLUSTER.into(), group: None, title: "Cluster", api: None });
    }
    out.extend(of(Menu::Top).map(|k| Named { page: kind(k), group: None, title: &k.title, api: Some(&k.api) }));
    for (menu, _, group, _) in GROUPS {
        out.extend(own_pages(cluster, menu).map(|(page, title)| Named { page: (*page).into(), group: Some(group), title, api: None }));
        out.extend(of(menu).map(|k| Named { page: kind(k), group: Some(group), title: &k.title, api: Some(&k.api) }));
    }
    out.extend(cluster.all_custom().iter().map(|c| Named { page: key(&c.api.group, &c.api.kind), group: Some("Custom Resources"), title: &c.api.kind, api: Some(&c.api) }));
    out
}

/// Finds the page of a favorite. An entry from Freelens has an id of its own, so its title finds the page.
fn find<'a, 'b>(pages: &'a [Named<'b>], favorite: &Favorite) -> Option<&'a Named<'b>> {
    let short = |p: &&Named| p.title == favorite.title && p.title != "Overview";
    pages.iter().find(|p| p.page == favorite.id).or_else(|| pages.iter().find(|p| p.long() == favorite.title)).or_else(|| pages.iter().find(short))
}

impl ClusterPane {
    /// The pages of the sidebar for the command palette.
    pub fn commands(&self) -> Vec<Command> {
        let Status::Ready(cluster) = &self.status else { return Vec::new() };
        let command = |named: Named| {
            let (id, page) = (self.entry.id.clone(), named.page);
            let mut titles: Vec<_> = named.group.into_iter().collect();
            if let (Some("Custom Resources"), Some(api)) = (named.group, named.api) {
                titles.push(&api.group);
            }
            titles.push(named.title);
            let aliases = named.api.map(|api| [api.plural.clone(), format!("{}.{}", api.plural, api.group)].into_iter().chain(short_name(&api.kind).map(Into::into)).collect());
            Command { aliases: aliases.unwrap_or_default(), ..Command::new(titles.join(": "), move |shell, window, cx| shell.open_cluster_page(&id, page.clone(), window, cx)) }
        };
        pages(cluster).into_iter().map(command).collect()
    }

    /// The favorites in their order, each with its page when this cluster has it.
    pub(super) fn favorites(&self, cluster: &Cluster, cx: &App) -> Vec<(Favorite, Option<Child>)> {
        let state = &store(cx).read(cx).state.favorites;
        let (mut items, is_short, pages) = (state.items.clone(), state.use_short_names, pages(cluster));
        items.sort_by_key(|f| f.order);
        let with_page = |f: Favorite| {
            let child = find(&pages, &f).map(|p| Child::page(p.page.clone(), if is_short { p.title.to_owned() } else { p.long() }));
            (f, child)
        };
        items.into_iter().map(with_page).collect()
    }

    pub fn toggle_favorite(&self, page: &str, cx: &mut Context<Self>) {
        let Status::Ready(cluster) = &self.status else { return };
        let pages = pages(cluster);
        let title = pages.iter().find(|p| p.page == page).map(Named::long).unwrap_or_default();
        store(cx).update(cx, |store, cx| {
            store.change(cx, |state| {
                let items = &mut state.favorites.items;
                let before = items.len();
                items.retain(|f| find(&pages, f).is_none_or(|p| p.page != page));
                if items.len() == before {
                    let order = items.iter().map(|f| f.order).max().unwrap_or(10).saturating_add(10);
                    items.push(Favorite { id: page.to_owned(), kind: "static".into(), title, order });
                }
            });
        });
        cx.notify();
    }

    pub fn render_favorites(&self, cluster: &Cluster, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let all = self.favorites(cluster, cx);
        let count = all.len();
        let is_short = store(cx).read(cx).state.favorites.use_short_names;
        let cards: Vec<_> = all.into_iter().enumerate().map(|(ix, (favorite, child))| self.render_card(ix, favorite, child, cx)).collect();
        let short = ui::check("short-names", "Use short names", is_short, cx)
            .on_click(|_, _, cx| store(cx).update(cx, |store, cx| store.change(cx, |state| state.favorites.use_short_names = !state.favorites.use_short_names)))
            .test_support();
        let body = if count == 0 {
            div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(16.))
                .child(div().text_size(px(16.)).child("No favorites yet"))
                .child(div().text_color(p.text_color_secondary).child("Point at an item of the sidebar and click its star. The item then has a place here."))
        } else {
            let counted = div().text_size(px(12.)).font_weight(FontWeight::BOLD).text_color(p.text_color_secondary).child(if count == 1 { "1 item".to_owned() } else { format!("{count} items") });
            div().flex().flex_col().gap(px(8.)).child(div().flex().items_center().justify_between().mb(px(4.)).child(counted).child(short)).children(cards)
        };
        let title = div().text_center().pb(px(14.)).text_size(px(18.)).text_color(p.text_color_primary).child("Favorites");
        div().id("favorites").flex_1().min_h_0().overflow_y_scroll().p(px(16.)).child(div().mx_auto().w(relative(0.8)).min_h_full().p(px(16.)).flex().flex_col().bg(p.content_color).child(title).child(body)).into_any_element()
    }

    fn render_card(&self, ix: usize, favorite: Favorite, child: Option<Child>, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let (hover, over) = (p.layout_background, p.primary);
        let title = child.as_ref().map_or_else(|| favorite.title.clone().into(), |c| c.title.clone());
        let (page, name, id) = (child.map(|c| c.id), title.clone(), favorite.id);
        let is_missing = page.is_none();
        div()
            .id(("favorite", ix))
            .flex()
            .items_center()
            .gap(px(12.))
            .px(px(16.))
            .py(px(12.))
            .border_1()
            .border_color(p.border_color)
            .rounded(px(3.))
            .bg(p.main_background)
            .cursor_pointer()
            .role(Role::Button)
            .aria_label(title.clone())
            .hover(move |s| s.bg(hover))
            .when(is_missing, |el| el.opacity(0.6))
            .on_drag(Dragged(ix), move |_, _, _, cx| cx.new(|_| DragName(name.clone())))
            .drag_over::<Dragged>(move |s, _, _, _| s.border_color(over))
            .on_drop(move |from: &Dragged, _, cx| store(cx).update(cx, |store, cx| store.change(cx, |state| state.favorites.move_item(from.0, ix))))
            .on_click(cx.listener(move |this, _, window, cx| {
                if let Some(page) = &page {
                    this.navigate(page.clone(), window, cx);
                }
            }))
            .child(ui::material("drag_indicator", ui::ICON).opacity(0.4))
            .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::BOLD).child(title))
            .when(is_missing, |el| el.child(div().text_size(px(12.)).italic().text_color(p.text_color_secondary).child("Not available in this cluster")))
            .child(ui::icon_button("remove", "close", "Remove from favorites", ui::ICON, cx).on_click(move |_, _, cx| {
                cx.stop_propagation();
                store(cx).update(cx, |store, cx| store.change(cx, |state| state.favorites.items.retain(|f| f.id != id)));
            }))
            .test_support()
            .into_any_element()
    }
}
