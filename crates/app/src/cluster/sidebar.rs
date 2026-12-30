//! The sidebar with the pages of a cluster, and the tabs over the list.

use super::*;

/// The item of the sidebar that the user drags.
struct DragItem(&'static str);

/// The name of the thing that the user drags, next to the pointer.
pub(super) struct DragName(pub(super) SharedString);

impl Render for DragName {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        div().px(px(8.)).py(px(4.)).rounded(px(3.)).bg(p.primary).text_color(white()).child(self.0.clone())
    }
}

/// The groups of the sidebar: the kinds, the id of Freelens, the title and the icon.
pub(super) const GROUPS: [(Menu, &str, &str, &str); 8] = [
    (Menu::Workloads, "sidebar-item-workloads", "Workloads", "workloads"),
    (Menu::Config, "sidebar-item-config", "Config", "list"),
    (Menu::Network, "sidebar-item-network", "Network", "device_hub"),
    (Menu::Gateway, "sidebar-item-gateway-api", "Gateway API", "router"),
    (Menu::Storage, "sidebar-item-storage", "Storage", "storage"),
    (Menu::Helm, "sidebar-item-helm", "Helm", "helm"),
    (Menu::Access, "sidebar-item-user-management", "Access Control", "security"),
    (Menu::Custom, "sidebar-item-custom-resources", "Custom Resources", "extension"),
];

/// The items of the sidebar with the order that Freelens gives them.
const ORDER: [(&str, i64); 13] = [
    (FAVORITES, 0),
    ("sidebar-item-cluster-overview", 10),
    ("sidebar-item-nodes", 20),
    ("sidebar-item-workloads", 30),
    ("sidebar-item-config", 40),
    ("sidebar-item-network", 50),
    ("sidebar-item-gateway-api", 55),
    ("sidebar-item-storage", 60),
    ("sidebar-item-namespaces", 70),
    ("sidebar-item-events", 80),
    ("sidebar-item-helm", 90),
    ("sidebar-item-user-management", 100),
    ("sidebar-item-custom-resources", 110),
];

/// A line under a group of the sidebar.
pub(super) struct Child {
    /// The page it opens, or the id of the group that it opens and closes.
    pub(super) id: String,
    pub(super) title: SharedString,
    is_group: bool,
    deep: bool,
}

impl Child {
    pub(super) fn page(id: String, title: impl Into<SharedString>) -> Self {
        Self { id, title: title.into(), is_group: false, deep: false }
    }
}

/// What the role of the user means for a page.
#[derive(Debug, PartialEq)]
pub(super) enum Gate {
    Open,
    /// Rens cannot tell yet.
    Wait,
    /// The role does not allow this kind, which the page needs.
    Refused(ApiResource),
    /// The cluster does not have what the page shows.
    Missing,
}

pub(super) fn gate(cluster: &Cluster, page: &str) -> Gate {
    // One of these kinds is enough for the page. The first one gives the error.
    let needs: Vec<_> = match page {
        CHARTS | favorites::PAGE => return Gate::Open,
        CLUSTER => cluster.served("", "Node").into_iter().collect(),
        FORWARDS => cluster.served("", "Pod").into_iter().collect(),
        RELEASES => [cluster.helm_storage(), "Secret"].into_iter().filter_map(|kind| cluster.served("", kind)).collect(),
        WORKLOADS => cluster.served("", "Pod").into_iter().chain(cluster.all_kinds().iter().filter(|kind| kind.menu == Menu::Workloads).map(|kind| &kind.api)).collect(),
        page => page.split_once('/').and_then(|(group, kind)| cluster.served(group, kind)).into_iter().collect(),
    };
    match needs.first() {
        None => Gate::Missing,
        Some(_) if needs.iter().any(|api| cluster.may_list(api)) => Gate::Open,
        Some(first) if needs.iter().all(|api| cluster.is_refused(api)) => Gate::Refused((*first).clone()),
        Some(_) => Gate::Wait,
    }
}

/// The pages of a group that show no kind of the API. A page whose kinds the cluster does not have is not there.
pub(super) fn own_pages(cluster: &Cluster, menu: Menu) -> impl Iterator<Item = (&'static str, &'static str)> {
    let pages: &[(&str, &str)] = match menu {
        Menu::Workloads => &[(WORKLOADS, "Overview")],
        Menu::Network => &[(FORWARDS, FORWARDS_TITLE)],
        Menu::Helm => &[(CHARTS, "Charts"), (RELEASES, "Releases")],
        _ => &[],
    };
    pages.iter().copied().filter(|(page, _)| gate(cluster, page) != Gate::Missing)
}

impl ClusterPane {
    pub(super) fn toggle_group(&mut self, id: &str, cx: &mut Context<Self>) {
        let open = !self.expanded.get(id).copied().unwrap_or_default();
        self.expanded.insert(id.to_owned(), open);
        let expanded = self.expanded.clone();
        store(cx).update(cx, |store, cx| store.change_view(&self.entry.id, cx, |view| view.expanded = expanded));
        cx.notify();
    }

    pub(super) fn render_sidebar(&self, cluster: &Cluster, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let settings = store(cx).read(cx).settings(&self.entry.id).preferences;
        let name = display_name(&settings.cluster_name, &self.entry);
        let of = |menu: Menu| -> Vec<Child> {
            let kinds = cluster.all_kinds().iter().filter(|k| k.menu == menu);
            kinds.map(|k| Child::page(key(&k.api.group, &k.api.kind), k.title.to_string())).collect()
        };
        let (blue, primary) = (p.blue, p.primary);
        let mut items: Vec<(&'static str, SharedString, AnyElement)> = Vec::new();
        let favorites = self.favorites(cluster, cx);
        let starred: Vec<_> = favorites.iter().filter_map(|(_, child)| Some(child.as_ref()?.id.clone())).collect();
        let favorites = [Child::page(favorites::PAGE.into(), "Overview")].into_iter().chain(favorites.into_iter().filter_map(|(_, child)| child)).collect();
        {
            let icon = ui::material("star", ui::ICON_SMALL).into_any_element();
            items.push((FAVORITES, "Favorites".into(), self.render_item(FAVORITES.into(), icon, "Favorites".into(), favorites, &starred, cx)));
        }
        if cluster.served("", "Node").is_some() {
            let icon = ui::svg_icon("kube", ui::ICON_SMALL).text_color(if self.page == CLUSTER { p.sidebar_active_color } else { p.text_color_secondary });
            items.push(("sidebar-item-cluster-overview", "Cluster".into(), self.render_item(CLUSTER.into(), icon.into_any_element(), "Cluster".into(), Vec::new(), &starred, cx)));
        }
        for Child { id: page, title, .. } in of(Menu::Top) {
            let (id, icon) = match &*title {
                "Nodes" => ("sidebar-item-nodes", ui::svg_icon("nodes", ui::ICON_SMALL).text_color(if page == self.page { p.sidebar_active_color } else { p.text_color_secondary }).into_any_element()),
                "Namespaces" => ("sidebar-item-namespaces", ui::material("layers", ui::ICON_SMALL).into_any_element()),
                _ => ("sidebar-item-events", ui::material("access_time", ui::ICON_SMALL).into_any_element()),
            };
            items.push((id, title.clone(), self.render_item(page, icon, title, Vec::new(), &starred, cx)));
        }
        for (menu, id, title, icon) in GROUPS {
            let mut children = of(menu);
            let own = own_pages(cluster, menu).map(|(page, title)| Child::page(page.into(), title));
            match menu {
                Menu::Workloads => drop(children.splice(0..0, own)),
                _ => children.extend(own),
            }
            if menu == Menu::Custom {
                let mut last = "";
                for custom in cluster.all_custom() {
                    let group = custom.api.group.as_str();
                    let id = format!("group:{group}");
                    let page = key(group, &custom.api.kind);
                    // A closed group that has the open page would hide where the user is.
                    let open = self.expanded.get(&id).copied().unwrap_or_else(|| self.page.starts_with(&format!("{group}/")));
                    if group != last {
                        children.push(Child { id, title: group.to_owned().into(), is_group: true, deep: false });
                        last = group;
                    }
                    if open || page == self.page {
                        children.push(Child { deep: true, ..Child::page(page, custom.api.kind.clone()) });
                    }
                }
            }
            if children.is_empty() {
                continue;
            }
            let icon = if matches!(menu, Menu::Workloads | Menu::Helm) {
                ui::svg_icon(icon, ui::ICON_SMALL).text_color(if children.iter().any(|c| c.id == self.page) { p.sidebar_active_color } else { p.text_color_secondary }).into_any_element()
            } else {
                ui::material(icon, ui::ICON_SMALL).into_any_element()
            };
            items.push((id, title.into(), self.render_item(id.into(), icon, title.into(), children, &starred, cx)));
        }
        let order = store(cx).read(cx).state.preferences.menu_order(&ORDER);
        items.sort_by_key(|(id, ..)| order.iter().position(|o| o == id));
        let items = items.into_iter().map(|(id, title, element)| {
            div()
                .id(SharedString::from(format!("move:{id}")))
                .border_t_1()
                .border_color(transparent_black())
                .on_drag(DragItem(id), move |_, _, _, cx| cx.new(|_| DragName(title.clone())))
                .drag_over::<DragItem>(move |s, _, _, _| s.border_color(primary))
                .on_drop(move |from: &DragItem, _, cx| store(cx).update(cx, |store, cx| store.change(cx, |state| state.preferences.move_menu(&ORDER, from.0, id))))
                .child(element)
        });
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(self.sidebar_width))
            .h_full()
            .bg(p.sidebar_background)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(12.))
                    .p(px(9.6))
                    .child(ui::avatar(&name, &settings, 40.))
                    .child(div().flex_1().truncate().font_weight(FontWeight::BOLD).text_color(p.text_color_accent).child(name)),
            )
            .child(
                div()
                    .id("sidebar-search")
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .mx(px(9.6))
                    .mb(px(8.))
                    .px(px(8.))
                    .py(px(4.))
                    .border_1()
                    .border_color(p.half_gray)
                    .rounded(px(3.))
                    .text_color(p.text_color_secondary)
                    .cursor_pointer()
                    .hover(move |s| s.border_color(primary))
                    .role(Role::Button)
                    .aria_label("Search")
                    .tooltip(|window, cx| Tooltip::new("Open the command palette").build(window, cx))
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenPalette), cx))
                    .child(ui::material("search", ui::ICON_SMALL))
                    .child(div().flex_1().truncate().child("Search"))
                    .child(div().text_size(px(12.)).text_color(p.text_color_tertiary).child(if cfg!(target_os = "macos") { "⇧⌘P" } else { "Ctrl+Shift+P" }))
                    .test_support(),
            )
            .child(div().id("menu").flex_1().min_h_0().overflow_y_scroll().pb(px(24.)).children(items))
            .child(
                div()
                    .id("sidebar-edge")
                    .absolute()
                    .right_0()
                    .top_0()
                    .h_full()
                    .w(px(4.))
                    .cursor_col_resize()
                    .hover(move |s| s.bg(blue))
                    .on_drag(ResizeSidebar, |_, _, _, cx| cx.new(|_| Empty)),
            )
            .border_color(primary)
    }

    /// The kinds of the open group, above the list. A page without a group has no tabs.
    pub(super) fn render_tabs(&self, cluster: &Cluster, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let page_of = |k: &Arc<Kind>| key(&k.api.group, &k.api.kind);
        let own = [Menu::Workloads, Menu::Network, Menu::Helm].into_iter().find(|menu| own_pages(cluster, *menu).any(|(page, _)| page == self.page));
        let menu = own.or_else(|| cluster.all_kinds().iter().find(|k| page_of(k) == self.page).map(|k| k.menu))?;
        if matches!(menu, Menu::Top | Menu::Custom) {
            return None;
        }
        let p = pal(cx);
        let (active, line) = (p.layout_tabs_active_color, p.primary);
        let kinds = cluster.all_kinds().iter().filter(|k| k.menu == menu).map(|kind| (page_of(kind), SharedString::from(kind.title.to_string())));
        let mut pages: Vec<(String, SharedString)> = own_pages(cluster, menu).map(|(page, title)| (page.into(), title.into())).collect();
        if menu == Menu::Workloads { pages.extend(kinds) } else { drop(pages.splice(0..0, kinds)) }
        let tabs: Vec<_> = pages
            .into_iter()
            .map(|(page, title)| {
                let current = page == self.page;
                div()
                    .id(SharedString::from(format!("tab:{page}")))
                    .flex_none()
                    .px(px(16.))
                    .py(px(5.))
                    .border_b_3()
                    .border_color(if current { line } else { transparent_black() })
                    .cursor_pointer()
                    .role(Role::Tab)
                    .aria_label(title.clone())
                    .when(current, |el| el.text_color(active))
                    .hover(move |s| s.text_color(active).border_color(line))
                    .on_click(cx.listener(move |this, _, window, cx| this.navigate(page.clone(), window, cx)))
                    .child(title)
                    .test_support()
            })
            .collect();
        Some(div().id("tabs").flex().flex_none().h(px(34.)).overflow_x_scroll().bg(p.layout_tabs_background).children(tabs))
    }

    pub(super) fn render_item(
        &self,
        id: String,
        icon: AnyElement,
        title: SharedString,
        children: Vec<Child>,
        starred: &[String],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = pal(cx);
        let is_favorites = id == FAVORITES;
        // An item without lines under it is a page.
        let page = children.is_empty().then(|| id.clone());
        // A page has two places when it is a favorite, or a custom resource with a list of its own. The one in its own group is the active one.
        let elsewhere = id == "sidebar-item-custom-resources" && rens_core::kinds::KINDS.iter().any(|k| k.menu != Menu::Custom && key(&k.api.group, &k.api.kind) == self.page);
        let active = page.as_ref() == Some(&self.page) || is_favorites == (self.page == favorites::PAGE) && !elsewhere && children.iter().any(|c| c.id == self.page);
        let open = self.expanded.get(&id).copied().unwrap_or_default();
        let (primary, bright) = (p.primary, p.sidebar_active_color);
        let has_children = !children.is_empty();
        let target = page;
        let head = div()
            .id(SharedString::from(id.clone()))
            .flex()
            .items_center()
            .gap(px(8.))
            .pl(px(10.))
            .pr(px(8.))
            .py(px(6.))
            .cursor_pointer()
            .role(Role::Button)
            .aria_label(title.clone())
            .when(active, |el| el.bg(primary).text_color(bright))
            .hover(move |s| s.bg(primary).text_color(bright))
            .on_click(cx.listener(move |this, _, window, cx| match &target {
                Some(page) => this.navigate(page.clone(), window, cx),
                None => this.toggle_group(&id, cx),
            }))
            .child(icon)
            .child(div().flex_1().truncate().child(title))
            .when(has_children, |el| el.child(ui::material(if open { "keyboard_arrow_up" } else { "keyboard_arrow_down" }, ui::ICON_SMALL)))
            .test_support();
        let list = (open && has_children).then(|| {
            let lines: Vec<_> = children.into_iter().map(|child| self.render_child(child, is_favorites, starred, cx)).collect();
            div().border_l_4().border_color(if active { primary } else { transparent_black() }).children(lines)
        });
        div().text_color(p.text_color_secondary).child(head).children(list).into_any_element()
    }

    pub(super) fn render_child(&self, child: Child, in_favorites: bool, starred: &[String], cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let bright = p.sidebar_submenu_active_color;
        let Child { id, title, is_group, deep } = child;
        let (target, own) = (id.clone(), id.clone());
        let is_favorite = starred.contains(&id);
        let place = if in_favorites { format!("favorite:{id}") } else { id.clone() };
        div()
            .id(SharedString::from(place.clone()))
            .group(SharedString::from(place.clone()))
            .flex()
            .items_center()
            .pl(px(if deep { 37. } else { 25. }))
            .pr(px(8.))
            .py(px(4.))
            .cursor_pointer()
            .role(Role::Button)
            .aria_label(title.clone())
            .when(id == self.page, |el| el.text_color(bright))
            .hover(move |s| s.text_color(bright))
            .on_click(cx.listener(move |this, _, window, cx| {
                if is_group { this.toggle_group(&target, cx) } else { this.navigate(target.clone(), window, cx) }
            }))
            .child(div().flex_1().min_w_0().child(title))
            .when(!is_group && id != favorites::PAGE, |el| {
                let tip = if is_favorite { "Remove from Favorites" } else { "Add to Favorites" };
                el.child(
                    ui::icon_button("star", if is_favorite { "star" } else { "star_border" }, tip, ui::ICON_SMALLEST, cx)
                        .invisible()
                        .group_hover(SharedString::from(place), |s| s.visible())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_favorite(&own, cx);
                        }))
                        .test_support(),
                )
            })
            .test_support()
            .into_any_element()
    }
}
