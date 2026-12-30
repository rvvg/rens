//! The page of the first start: what Rens takes from kubeconfigs and other apps. Later it only adds.

use std::path::{Path, PathBuf};

use gpui_kit::component::{Disableable as _, button::{Button, ButtonVariants}};
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::prelude::*;
use gpui_kit::*;
use rens_core::shell_env::Env;
use rens_core::state::{State, app_folder};

use crate::forms::{Done, page};
use crate::store::{APPS, Notice, scan, sources, store};
use crate::theme::pal;
use crate::ui::{self, px};

const KUBECONFIG: &str = "Kubeconfig";

/// A place that has something to import.
struct Found {
    title: &'static str,
    clusters: usize,
    /// The state of another app. The usual kubeconfigs have none.
    app: Option<State>,
    /// The parts that Rens could not read.
    notes: Vec<String>,
}

/// Reads the files and changes nothing.
fn look(own: &Path, env: Option<&Env>) -> Vec<Found> {
    let count = |state: &State, env| scan(&sources(state, own, env), &[]).0.len();
    // It is here also without a cluster, because the user can get a kubeconfig later.
    let kubeconfig = Found { title: KUBECONFIG, clusters: count(&State::default(), env), app: None, notes: Vec::new() };
    let apps = APPS.into_iter().filter_map(|title| {
        let (state, notes) = State::of_app(&app_folder(title))?;
        Some(Found { title, clusters: count(&state, None), app: Some(state), notes })
    });
    [kubeconfig].into_iter().chain(apps).collect()
}

pub struct ImportPage {
    /// Nobody answered this page before.
    is_first: bool,
    found: Vec<Found>,
    /// The titles that the user does not want.
    unwanted: Vec<&'static str>,
    is_looking: bool,
    _subscription: Subscription,
}

impl EventEmitter<Done> for ImportPage {}

impl ImportPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let store = store(cx);
        let (is_first, own, env) = store.read_with(cx, |store, _| (store.state.first_start, store.kubeconfig_folder(), store.env()));
        cx.spawn(async move |this, cx| {
            // The login shell can need seconds, and only `KUBECONFIG` comes from it.
            let folder = own.clone();
            let found = cx.background_spawn(async move { look(&folder, None) }).await;
            _ = this.update(cx, |this, cx| this.show(found, true, cx));
            let env = env.await.ok();
            let found = cx.background_spawn(async move { look(&own, env.as_deref()) }).await;
            _ = this.update(cx, |this, cx| this.show(found, false, cx));
        })
        .detach();
        // An import that only adds starts with nothing, because the user wants one thing then.
        let unwanted = if is_first { Vec::new() } else { APPS.into_iter().chain([KUBECONFIG]).collect() };
        Self { is_first, found: Vec::new(), unwanted, is_looking: true, _subscription: cx.observe(&store, |_, _, cx| cx.notify()) }
    }

    fn show(&mut self, found: Vec<Found>, is_looking: bool, cx: &mut Context<Self>) {
        (self.found, self.is_looking) = (found, is_looking);
        cx.notify();
    }

    fn import(&mut self, cx: &mut Context<Self>) {
        let chosen: Vec<_> = std::mem::take(&mut self.found).into_iter().filter(|f| !self.unwanted.contains(&f.title)).collect();
        let kubeconfig = chosen.iter().any(|f| f.title == KUBECONFIG);
        let notes: Vec<_> = chosen.iter().flat_map(|f| f.notes.iter().map(|note| format!("{}: {note}", f.title))).collect();
        self.finish(kubeconfig, chosen.into_iter().filter_map(|f| f.app).collect(), cx);
        if !notes.is_empty() {
            store(cx).update(cx, |_, cx| cx.emit(Notice(format!("Rens could not import all. {}", notes.join(". ")), true)));
        }
    }

    fn finish(&self, kubeconfig: bool, apps: Vec<State>, cx: &mut Context<Self>) {
        store(cx).update(cx, |store, cx| store.import(kubeconfig, apps, cx));
        cx.emit(Done);
    }
}

/// `settings` is the app whose settings Rens takes, if it takes any.
fn text_of(found: &Found, settings: Option<&str>) -> String {
    let clusters = format!("{} cluster{}", found.clusters, if found.clusters == 1 { "" } else { "s" });
    if found.app.is_none() {
        return format!("{clusters} in ~/.kube and in the files of KUBECONFIG. Rens follows these files.");
    }
    let title = found.title;
    let settings = match settings {
        Some(app) if app == title => "The settings too.".to_owned(),
        Some(app) => format!("The settings come from {app}."),
        None => "Your settings of Rens stay.".to_owned(),
    };
    let more = if title == "Freelens" { ", the hotbars and the favorites" } else { " and the hotbars" };
    format!("{clusters}{more}. {settings} Rens follows the same kubeconfigs as {title}.")
}

impl Render for ImportPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let wanted = |found: &&Found| !self.unwanted.contains(&found.title);
        // The same rule as in `State::import`: the first app counts.
        let settings = self.found.iter().filter(wanted).find(|f| f.app.is_some()).map(|f| f.title);
        let rows: Vec<_> = self
            .found
            .iter()
            .map(|found| {
                let title = found.title;
                let on = wanted(&found);
                // Without a tick the row says what a tick brings.
                let settings = settings.or(Some(title)).filter(|_| self.is_first);
                let toggle = cx.listener(move |this, _, _, cx| {
                    if on { this.unwanted.push(title) } else { this.unwanted.retain(|t| *t != title) }
                    cx.notify();
                });
                div()
                    .p(px(12.))
                    .rounded(px(3.))
                    .bg(p.content_color)
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(ui::check(title, title, on, cx).on_click(toggle).test_support())
                    .child(div().pl(px(22.)).text_size(px(12.)).text_color(p.text_color_secondary).child(text_of(found, settings)))
                    // Here the user can still choose the files that Rens does not read.
                    .children(found.notes.iter().map(|note| div().pl(px(22.)).text_size(px(12.)).text_color(p.text_color_secondary).child(note.clone())))
            })
            .collect();
        let can_import = self.found.iter().any(|f| wanted(&f));
        // A file that the user chose on this page is in the catalog already.
        let paths: Vec<PathBuf> = if self.is_first { store(cx).read(cx).state.preferences.paths() } else { Vec::new() };
        let empty = if paths.is_empty() { "Start Empty" } else { "Continue without Import" };
        let sync = Button::new("choose-files").outline().label("Choose Files or Folders").on_click(|_, window, cx| crate::shell::sync_files(window, cx));
        div().id("import").size_full().overflow_y_scroll().p(px(24.)).flex().justify_center().child(
            page(if self.is_first { "Welcome to Rens!" } else { "Import" }, cx)
                .child("Choose what Rens imports. It only reads the files of other apps and does not change them.")
                .children(rows)
                .when(self.is_looking, |el| el.child(div().flex().items_center().gap(px(8.)).text_color(p.text_color_secondary).child(ui::spinner(cx)).child("Looking for clusters...")))
                .children(paths.iter().map(|path| div().text_color(p.text_color_secondary).child(format!("Rens follows {}", path.display()))))
                .child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .child(Button::new("import-chosen").primary().disabled(!can_import).label("Import").on_click(cx.listener(|this, _, _, cx| this.import(cx))))
                        .when(self.is_first, |el| el.child(Button::new("start-empty").outline().label(empty).on_click(cx.listener(|this, _, _, cx| this.finish(false, Vec::new(), cx)))))
                        .child(sync),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{KUBECONFIG, look};

    #[test]
    fn the_usual_kubeconfigs_are_always_offered() {
        let own = tempfile::tempdir().unwrap();
        assert_eq!(look(own.path(), None).iter().filter(|found| found.title == KUBECONFIG && found.app.is_none()).count(), 1);
    }
}
