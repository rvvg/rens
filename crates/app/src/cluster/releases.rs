//! The lists of Helm charts and releases.

use super::*;

struct OpenRepositories;

/// Sits in the head of the list of charts.
struct RepositoriesButton;

impl EventEmitter<OpenRepositories> for RepositoriesButton {}

impl Render for RepositoriesButton {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        Button::new("repositories").outline().label("Repositories").on_click(cx.listener(|_, _, _, cx| cx.emit(OpenRepositories)))
    }
}

impl ClusterPane {
    pub(super) fn open_releases(&mut self, cluster: &Arc<Cluster>, window: &mut Window, cx: &mut Context<Self>) {
        let (layout, filter) = (self.layout(helm::TABLE, cx), self.namespaces.clone());
        let list = cx.new(|cx| {
            let mut list = ListView::new("Releases", helm::columns(), layout, window, cx);
            list.filters = Some(filter.into());
            list
        });
        self.show_list(list.clone(), helm::TABLE.into(), Rows::Releases, window, cx);
        self.follow_releases(cluster, &list, window, cx);
    }

    /// Fills the open list from the namespaces where the role allows it now.
    pub(super) fn follow_releases(&mut self, cluster: &Arc<Cluster>, list: &Entity<ListView>, window: &mut Window, cx: &mut Context<Self>) {
        self.place = self.place(cx);
        let storage = cluster.helm_storage();
        let other = if storage == "Secret" { "ConfigMap" } else { "Secret" };
        // A release can have a megabyte.
        let kinds: Vec<_> = [storage, other].into_iter().filter_map(|name| {
            let kind = cluster.kind("", name)?.clone();
            let query = Query { labels: RELEASE_LABELS.into(), page: 25, ..self.query(cluster, &kind, cx)? };
            Some((name, kind, query))
        }).collect();
        let hidden = (!kinds.iter().any(|(name, ..)| *name == storage)).then(|| format!("You may not list {storage}s here. Helm keeps its releases there."));
        if kinds.is_empty() && let Some(api) = cluster.served("", storage) {
            let denied = self.refusal(cluster, api, cx);
            self._watch = Task::ready(());
            return list.update(cx, |list, cx| list.set_denied(denied, cx));
        }
        let lists: Vec<_> = kinds.into_iter().map(|(name, kind, query)| (name, cluster.follow(kind, query, move |object| Release::read(name, object)))).collect();
        self._watch = cx.spawn_in(window, async move |this, cx| {
            // The first list has the usual place of releases, so the screen waits for it.
            let mut lists: Vec<_> = lists.into_iter().map(|(_, list)| (list, Items::default(), false)).collect();
            loop {
                let next = lists.iter_mut().enumerate().map(|(ix, (list, ..))| Box::pin(async move { (ix, list.next().await) }));
                let ((ix, update), ..) = futures::future::select_all(next).await;
                let Some((_, items, loaded)) = lists.get_mut(ix) else { return };
                // Each list keeps its errors.
                _ = items.apply(update);
                *loaded = true;
                if !lists.first().is_some_and(|l| l.2) {
                    continue;
                }
                let all = latest(lists.iter().flat_map(|(_, items, _)| items.iter()));
                // An empty list of the other kind does not mean that there are no releases.
                let errors: Vec<_> = lists.iter().filter_map(|(_, items, _)| items.error()).collect();
                let error = Some(errors.join("\n")).filter(|e| !e.is_empty()).or_else(|| hidden.clone().filter(|_| all.is_empty()));
                if this.update_in(cx, |this, window, cx| this.show_releases(all, error, window, cx)).is_err() {
                    return;
                }
            }
        });
    }

    pub(super) fn show_releases(&mut self, all: Vec<Arc<Release>>, error: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(list) = &self.list else { return };
        let rows: Vec<_> = all.iter().map(|r| helm::row(r)).collect();
        self.releases = rows.iter().map(|r| r.uid.clone()).zip(all).collect();
        list.update(cx, |list, cx| {
            list.update_rows(Update::Reset(None, rows), cx);
            list.set_error(error.map(Into::into), cx);
        });
        if let Some(drawer) = self.drawer.as_ref().and_then(|d| d.release.clone()) {
            let release = self.releases.get(&*helm::uid(drawer.read(cx).release())).cloned();
            drawer.update(cx, |drawer, cx| drawer.set_release(release, window, cx));
        }
        self.show_wanted(window, cx);
    }

    /// Opens the release that another part of the app asked for.
    pub(super) fn show_wanted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.wanted.as_deref().and_then(|uid| self.releases.get(uid)).map(|r| helm::row(r)) else { return };
        self.wanted = None;
        if let Some(list) = self.list.clone() {
            self.on_list_event(helm::TABLE, &Rows::Releases, &list, &ListEvent::Open(row), window, cx);
        }
    }

    pub(super) fn open_charts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let layout = self.layout(charts::TABLE, cx);
        let button = cx.new(|_| RepositoriesButton);
        let asked = cx.subscribe_in(&button, window, |_, _, OpenRepositories, window, cx| {
            let view = repositories::shared(window, cx);
            view.update(cx, |view, cx| view.open(window, cx));
            window.open_dialog(cx, move |dialog, _, _| dialog.title("Helm Repositories").width(px(640.)).child(view.clone()));
        });
        let shared = repositories::shared(window, cx);
        let changed = cx.subscribe_in(&shared, window, |this, _, repositories::Changed, window, cx| this.load_charts(window, cx));
        let list = cx.new(|cx| {
            let mut list = ListView::new("Charts", charts::columns(), layout, window, cx);
            list.acts = false;
            let icons = cx.new(|cx| Icons::new(48, cx));
            cx.observe(&icons, |_, _, cx| cx.notify()).detach();
            list.icons = Some(icons);
            list.filters = Some(button.into());
            list.set_placeholder("Search Helm Charts...", window, cx);
            list
        });
        self.show_list(list, charts::TABLE.into(), Rows::Charts, window, cx);
        self._list_events.extend([asked, changed]);
        self.load_charts(window, cx);
    }

    /// Shows the charts of the files on this computer. Once in a run of the app the files are loaded again.
    pub(super) fn load_charts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        static UPDATED: AtomicBool = AtomicBool::new(false);
        let Some(dock) = self.dock.clone() else { return };
        self._watch = cx.spawn_in(window, async move |this, cx| {
            let updates = !UPDATED.swap(true, Ordering::Relaxed);
            for update in [false, true].into_iter().take(1 + usize::from(updates)) {
                let work = dock.update(cx, |dock, cx| {
                    dock.with_helm(
                        move |helm| async move {
                            // An old file is better than none, so the problem is only a note.
                            let problem = if update { helm.update().await.err() } else { None };
                            let (charts, mut problems) = helm.charts().await?;
                            problems.extend(problem.map(|e| e.to_string()));
                            Ok((charts, problems))
                        },
                        cx,
                    )
                });
                let result = work.await;
                if update && !result.as_ref().is_ok_and(|(_, problems)| problems.is_empty()) {
                    UPDATED.store(false, Ordering::Relaxed);
                }
                // The page can be closed before the answer comes.
                let shown = this.update_in(cx, |this, window, cx| this.show_charts(result, window, cx));
                if shown.is_err() {
                    return;
                }
            }
        });
    }

    pub(super) fn show_charts(&mut self, result: Result<(Vec<Chart>, Vec<String>), String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(list) = &self.list else { return };
        match result {
            Ok((all, problems)) => {
                let rows = all.iter().map(charts::row).collect();
                self.charts = charts::by_uid(all);
                list.update(cx, |list, cx| list.update_rows(Update::Reset(None, rows), cx));
                if !problems.is_empty() {
                    window.push_notification(Notification::warning(problems.join("\n")), cx);
                }
            }
            Err(error) => list.update(cx, |list, cx| list.set_error(Some(error.into()), cx)),
        }
    }
}
