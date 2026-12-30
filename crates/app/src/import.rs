//! The page of the first start: what Rens takes from kubeconfigs and other apps. Later it only adds.

use std::path::{Path, PathBuf};

use gpui_kit::component::{Disableable as _, WindowExt as _, button::{Button, ButtonVariants}, dialog::DialogButtonProps};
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
    /// The kubeconfigs in folders that macOS protects. Rens reads them only after the user chose them.
    guarded: Vec<PathBuf>,
}

/// Reads the files and changes nothing.
fn look(own: &Path, env: Option<&Env>) -> Vec<Found> {
    let count = |state: &State, env| scan(&sources(state, own, env), &[]).0.len();
    // It is here also without a cluster, because the user can get a kubeconfig later.
    let kubeconfig = Found { title: KUBECONFIG, clusters: count(&State::default(), env), app: None, notes: Vec::new(), guarded: Vec::new() };
    let apps = APPS.into_iter().filter_map(|title| {
        let (state, notes, guarded) = State::of_app(&app_folder(title))?;
        Some(Found { title, clusters: count(&state, None), app: Some(state), notes, guarded })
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

    fn import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen: Vec<_> = std::mem::take(&mut self.found).into_iter().filter(|f| !self.unwanted.contains(&f.title)).collect();
        let kubeconfig = chosen.iter().any(|f| f.title == KUBECONFIG);
        let notes: Vec<_> = chosen.iter().flat_map(|f| f.notes.iter().map(|note| format!("{}: {note}", f.title))).collect();
        let mut guarded: Vec<_> = chosen.iter().flat_map(|f| f.guarded.clone()).collect();
        self.finish(kubeconfig, chosen.into_iter().filter_map(|f| f.app).collect(), cx);
        let followed = store(cx).read(cx).state.preferences.paths();
        guarded.retain(|path| !followed.contains(path));
        guarded.sort();
        guarded.dedup();
        if !guarded.is_empty() {
            guarded_dialog(&guarded, window, cx);
        }
        if !notes.is_empty() {
            store(cx).update(cx, |_, cx| cx.emit(Notice(format!("Rens could not import all. {}", notes.join(". ")), true)));
        }
    }

    fn finish(&self, kubeconfig: bool, apps: Vec<State>, cx: &mut Context<Self>) {
        store(cx).update(cx, |store, cx| store.import(kubeconfig, apps, cx));
        cx.emit(Done);
    }
}

/// Says how to add the kubeconfigs that Rens may not read by itself.
fn guarded_dialog(paths: &[PathBuf], window: &mut Window, cx: &mut App) {
    let title = if paths.len() == 1 { "Add 1 more kubeconfig".to_owned() } else { format!("Add {} more kubeconfigs", paths.len()) };
    let paths: Vec<_> = paths.iter().map(|path| SharedString::from(path.display().to_string())).collect();
    window.open_alert_dialog(cx, move |dialog, _, cx| {
        let p = pal(cx);
        let files = div().id("guarded-files").max_h(px(200.)).overflow_y_scroll().p(px(12.)).rounded(px(3.)).bg(p.main_background).text_color(p.text_color_accent);
        dialog
            .centered()
            .width(px(640.))
            .title(div().text_size(px(22.)).child(title.clone()))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .text_size(px(16.))
                    .child("macOS protects the folders Desktop, Documents and Downloads. Rens reads a kubeconfig there only after you choose it.")
                    .child("1. Click Choose Files or Folders.")
                    .child("2. Select these kubeconfigs:")
                    .child(files.children(paths.iter().map(|path| div().child(path.clone()))))
                    .child("3. Click Sync. The clusters then appear in the catalog.")
                    .child(div().text_size(px(14.)).text_color(p.text_color_secondary).child("For another folder, or to do this later: Preferences > Kubernetes > Sync Files and Folders.")),
            )
            .button_props(DialogButtonProps::default().ok_text("Choose Files or Folders").cancel_text("Later").show_cancel(true))
            .on_ok(|_, window, cx| {
                crate::shell::sync_files(window, cx);
                true
            })
    });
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
    let guarded = match found.guarded.len() {
        0 => String::new(),
        1 => " After the import, Rens shows how to add 1 more kubeconfig.".to_owned(),
        n => format!(" After the import, Rens shows how to add {n} more kubeconfigs."),
    };
    format!("{clusters}{more}. {settings} Rens follows the same kubeconfigs as {title}.{guarded}")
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
                        .child(Button::new("import-chosen").primary().disabled(!can_import).label("Import").on_click(cx.listener(|this, _, window, cx| this.import(window, cx))))
                        .when(self.is_first, |el| el.child(Button::new("start-empty").outline().label(empty).on_click(cx.listener(|this, _, _, cx| this.finish(false, Vec::new(), cx)))))
                        .child(sync),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, TestAppContext};
    use gpui_kit::component::WindowExt as _;
    use rens_core::state::State;

    use super::{Found, ImportPage, KUBECONFIG, look};

    #[gpui_kit::test]
    fn the_import_says_how_to_add_the_guarded_files(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let (page, window) = crate::store::test_window(profile.path(), cx, |_, cx| ImportPage::new(cx));
        cx.run_until_parked();
        let mut import = |followed: &[std::path::PathBuf]| {
            cx.update_window(window.into(), |_, window, cx| {
                crate::store::store(cx).update(cx, |store, _| store.state.preferences.sync(followed));
                page.update(cx, |page, cx| {
                    page.unwanted.clear();
                    let guarded = vec!["/guarded/a".into(), "/guarded/b".into()];
                    page.show(vec![Found { title: "Freelens", clusters: 0, app: Some(State::default()), notes: Vec::new(), guarded }], false, cx);
                });
                window.render_frame(cx);
                window.click("import-chosen", cx);
                let is_open = window.has_active_dialog(cx);
                window.close_all_dialogs(cx);
                is_open
            }).unwrap()
        };
        assert!(import(&["/guarded/a".into()]));
        // The user chose all of them on the page before the import.
        assert!(!import(&["/guarded/b".into()]));
    }

    #[test]
    fn the_usual_kubeconfigs_are_always_offered() {
        let own = tempfile::tempdir().unwrap();
        assert_eq!(look(own.path(), None).iter().filter(|found| found.title == KUBECONFIG && found.app.is_none()).count(), 1);
    }
}
