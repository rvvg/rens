//! Pages with input fields: a new cluster and the settings of a cluster.

use std::path::Path;

use gpui_kit::component::color_picker::{ColorPicker, ColorPickerEvent, ColorPickerState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{Disableable as _, WindowExt as _};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_kit::component::switch::Switch;
use gpui_kit::prelude::*;
use gpui_kit::*;
use rens_core::files;
use rens_core::kubeconfig::{self, Entry};
use rens_core::prometheus::Provider;
use rens_core::state::{ClusterPreferences, ClusterSettings, PrometheusProvider, PrometheusService};
use rens_core::theme::{ACCENTS, Color};

use crate::cluster::display_name;
use crate::preferences::hex;
use crate::overview::OpenSettings;
use crate::store::{settings_of, store};
use crate::theme::{hsla, pal};
use crate::ui::{self, px};

/// The page is finished and can be left.
pub struct Done;

pub struct AddCluster {
    editor: Entity<EditorState>,
    /// The contexts of the pasted text, or what is wrong with it.
    found: Result<Vec<String>, SharedString>,
    _change: Subscription,
}

impl EventEmitter<Done> for AddCluster {}

impl AddCluster {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| ui::yaml_editor(window, cx));
        let _change = cx.subscribe(&editor, |this, editor, event, cx| {
            if matches!(event, InputEvent::Change) {
                let text = editor.read(cx).value();
                this.found = if text.trim().is_empty() { Ok(Vec::new()) } else { kubeconfig::contexts(&text).map_err(|e| e.to_string().into()) };
                cx.notify();
            }
        });
        Self { editor, found: Ok(Vec::new()), _change }
    }

    fn add(&mut self, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).value();
        let folder = store(cx).read(cx).kubeconfig_folder();
        match kubeconfig::add_pasted(&text, &folder) {
            Ok(entries) => {
                store(cx).update(cx, |store, cx| store.add_clusters(entries, cx));
                cx.emit(Done);
            }
            Err(error) => {
                self.found = Err(error.to_string().into());
                cx.notify();
            }
        }
    }
}

pub fn page(title: impl Into<SharedString>, cx: &App) -> Div {
    let p = pal(cx);
    let title = div().text_size(px(20.)).text_color(p.text_color_accent).child(title.into());
    div().w_full().max_w(px(740.)).flex().flex_col().gap(px(16.)).child(title)
}

impl Render for AddCluster {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let (count, note, color) = match &self.found {
            Ok(names) if names.is_empty() => (0, SharedString::default(), p.text_color_secondary),
            Ok(names) => (names.len(), format!("Contexts: {}", names.join(", ")).into(), p.text_color_secondary),
            Err(error) => (0, error.clone(), p.color_error),
        };
        div().id("add-cluster").size_full().overflow_y_scroll().p(px(24.)).flex().justify_center().child(
            page("Add clusters", cx)
                .child("Paste a kubeconfig. Rens keeps it in a file of its own and does not change ~/.kube/config.")
                .child(div().h(px(420.)).border_1().border_color(p.border_color).child(Editor::new(&self.editor).h(relative(1.))))
                .child(div().text_color(color).child(note))
                .child(div().flex().child(
                    Button::new("add").primary().disabled(count == 0).label(if count > 1 { "Add clusters" } else { "Add cluster" }).on_click(cx.listener(|this, _, _, cx| this.add(cx))),
                )),
        )
    }
}

type Read = fn(&ClusterSettings) -> String;
type Write = fn(&mut ClusterSettings, String);

fn names(text: &str) -> Vec<String> {
    text.split([',', ' ', '\n']).filter(|n| !n.is_empty()).map(ToOwned::to_owned).collect()
}

type Field = (&'static str, &'static str, Read, Write);
/// Whether a field is shown for a provider.
type IsShown = fn(Option<Provider>) -> bool;

/// Title, help, then how the field reads and writes the settings.
const FIELDS: &[Field] = &[
    ("Name", "Empty: the name of the context.", |s| s.preferences.cluster_name.clone(), |s, v| s.preferences.cluster_name = v),
    (
        "Label",
        "Up to three letters for the icon. Empty: from the name.",
        |s| s.preferences.icon_short_name.clone().unwrap_or_default(),
        |s, v| s.preferences.icon_short_name = Some(v.chars().take(3).collect()).filter(|t: &String| !t.is_empty()),
    ),
    ("Path to kubectl binary", "The kubectl for this cluster. Empty: the one of the preferences. Open terminals keep the old one.", |s| s.preferences.kubectl_path.clone(), |s, v| s.preferences.kubectl_path = v),
    ("Path to helm binary", "The helm for this cluster. Empty: the one of the preferences.", |s| s.preferences.helm_path.clone(), |s, v| s.preferences.helm_path = v),
    ("HTTPS proxy", "For example http://proxy:3128. Empty: the proxy of the kubeconfig. It works after a reconnect.", |s| s.preferences.https_proxy.clone(), |s, v| s.preferences.https_proxy = v),
    ("Working Directory", "The folder where a terminal of this cluster starts. Empty: the home folder.", |s| s.preferences.terminal_cwd.clone(), |s, v| s.preferences.terminal_cwd = v),
    ("Default Namespace", "The namespace of kubectl and helm in the terminals. Empty: the one of the kubeconfig.", |s| s.preferences.default_namespace.clone(), |s, v| s.preferences.default_namespace = v),
    (
        "Accessible Namespaces",
        "Fill this in when you may not list the namespaces of the cluster. Separate the names with commas.",
        |s| s.accessible_namespaces.join(", "),
        |s, v| s.accessible_namespaces = names(&v),
    ),
    ("Node shell image for Linux", "The image of the pod for a shell on a node. Empty: docker.io/library/alpine.", |s| s.preferences.node_shell_image.clone(), |s, v| s.preferences.node_shell_image = v),
    (
        "Node shell image for Windows",
        "The same for a node with Windows. Empty: mcr.microsoft.com/powershell.",
        |s| s.preferences.node_shell_windows_image.clone(),
        |s, v| s.preferences.node_shell_windows_image = v,
    ),
    (
        "Image pull secret",
        "The name of a secret in the namespace kube-system, for a private registry. The pod of a node shell uses it.",
        |s| s.preferences.image_pull_secret.clone(),
        |s, v| s.preferences.image_pull_secret = v,
    ),
    ("Debug container image", "The image that the dialog Debug suggests. Empty: the one of the preferences.", |s| s.preferences.debug_container_image.clone(), |s, v| s.preferences.debug_container_image = v),
];

/// The parts of the page, and the number of fields in each one.
const PARTS: [(&str, usize); 6] = [("General", 2), ("Binaries", 2), ("Proxy", 1), ("Terminal", 2), ("Namespaces", 1), ("Node Shell", 4)];
/// The fields with a path on this computer.
const PATHS: [&str; 3] = ["Path to kubectl binary", "Path to helm binary", "Working Directory"];

fn service(settings: &ClusterSettings) -> PrometheusService {
    settings.preferences.prometheus.clone().unwrap_or_default()
}

fn change_service(settings: &mut ClusterSettings, change: impl FnOnce(&mut PrometheusService)) {
    let mut service = service(settings);
    change(&mut service);
    settings.preferences.prometheus = Some(service).filter(|s| *s != PrometheusService::default());
}

fn provider(settings: &ClusterSettings) -> Option<Provider> {
    settings.preferences.prometheus_provider.as_ref().and_then(|p| Provider::find(&p.kind))
}

const ADDRESS: &str = "Prometheus service address";
const TOKEN: &str = "Bearer token";

/// The fields of the metrics. The last value says for which provider the field is shown.
const METRICS: &[(Field, IsShown)] = &[
    (
        (
            ADDRESS,
            "<namespace>/<service>:<port>. Empty: Rens looks for the service.",
            |s| service(s).address(),
            // The page tells the user about a text that is not an address.
            |s, v| change_service(s, |p| _ = p.set_address(&v)),
        ),
        |p| p.is_some_and(Provider::has_address),
    ),
    (
        (
            "Custom path prefix",
            "The start of the path of each request, for example /prometheus.",
            |s| service(s).prefix,
            |s, v| change_service(s, |p| p.prefix = if v.is_empty() { v } else { format!("/{}", v.trim_start_matches('/')) }),
        ),
        |p| p.is_some_and(Provider::has_address),
    ),
    (
        (
            "Prometheus ingress/route",
            "The external URL of Prometheus. Rens then connects to it directly and not through the API server.",
            |s| service(s).direct_url,
            |s, v| change_service(s, |p| p.direct_url = v),
        ),
        |p| p == Some(Provider::OpenShift),
    ),
    (
        (
            TOKEN,
            "The token of a service account that can read the metrics. Rens sends it only to the ingress or route above, and keeps it in the keychain of the system.",
            |s| service(s).bearer_token.0,
            |s, v| change_service(s, |p| p.set_token(v)),
        ),
        |p| p == Some(Provider::OpenShift),
    ),
    (
        (
            "Filesystem mountpoints",
            "The file systems that count for the disk of a node, as a regular expression. Empty: /|/local.",
            |s| s.preferences.filesystem_mountpoints.clone(),
            |s, v| s.preferences.filesystem_mountpoints = v,
        ),
        |_| true,
    ),
];

/// The kinds with charts that the user can hide.
const CHARTS: [&str; 12] =
    ["Cluster", "Node", "Pod", "Deployment", "StatefulSet", "Container", "Ingress", "PersistentVolumeClaim", "ReplicaSet", "DaemonSet", "Job", "Namespace"];

/// The picture as the text that the settings keep.
fn image_of(path: &Path) -> Result<String, String> {
    let bytes = files::read(path, 1 << 20).map_err(|e| format!("The image cannot be used: {e}"))?;
    if crate::icons::small(&bytes, 128).is_none() {
        return Err("This is not a PNG, JPEG, GIF or WebP image.".into());
    }
    Ok(format!("data:image;base64,{}", rens_core::details::encode(bytes)))
}

/// The changes of the connection work after a reconnect.
pub struct ClusterForm {
    entry: Entry,
    /// In the order of `FIELDS` and then `METRICS`.
    inputs: Vec<(Entity<InputState>, &'static Field)>,
    /// The own colours of the icon and of the accent.
    pickers: [Entity<ColorPickerState>; 2],
    scroll: ScrollHandle,
    _changes: Vec<Subscription>,
}

impl ClusterForm {
    pub fn new(entry: Entry, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = store(cx).read(cx).settings(&entry.id);
        let fields = FIELDS.iter().chain(METRICS.iter().map(|(field, _)| field));
        let inputs: Vec<_> = fields.map(|field| (cx.new(|cx| InputState::new(window, cx).default_value(field.2(&settings)).masked(field.0 == TOKEN)), field)).collect();
        let watch = |(input, field): &(Entity<InputState>, &'static Field)| {
            let write = field.3;
            cx.subscribe(input, move |this: &mut Self, input, event, cx| {
                if matches!(event, InputEvent::Change) {
                    let value = input.read(cx).value().trim().to_owned();
                    this.change(cx, |settings| write(settings, value));
                }
            })
        };
        let mut _changes: Vec<_> = inputs.iter().map(watch).collect();
        let own = [settings.preferences.icon.clone().unwrap_or_default(), settings.preferences.accent_color.clone()];
        let pickers = own.map(|text| {
            cx.new(|cx| {
                let state = ColorPickerState::new(window, cx);
                if let Some(color) = ui::css_color(&text) { state.default_value(color) } else { state }
            })
        });
        for (ix, picker) in pickers.iter().enumerate() {
            _changes.push(cx.subscribe(picker, move |this: &mut Self, _, ColorPickerEvent::Change(color), cx| {
                let Some(color) = color.map(hex) else { return };
                this.change(cx, |s| if ix == 0 { s.preferences.icon = Some(color) } else { s.preferences.accent_color = color });
            }));
        }
        Self { entry, inputs, pickers, scroll: ScrollHandle::new(), _changes }
    }

    /// Scrolls to a part. The head of the page is before the parts, and the metrics are after them.
    pub fn show(&self, place: OpenSettings) {
        let part = match place {
            OpenSettings::Namespaces => PARTS.iter().position(|(title, _)| *title == "Namespaces"),
            OpenSettings::Metrics => Some(PARTS.len()),
        };
        if let Some(ix) = part {
            self.scroll.scroll_to_top_of_item(ix + 1);
        }
    }

    #[cfg(test)]
    pub fn top(&self) -> Pixels {
        self.scroll.offset().y
    }

    fn change(&self, cx: &mut Context<Self>, change: impl FnOnce(&mut ClusterSettings)) {
        store(cx).update(cx, |store, cx| {
            store.change(cx, |state| {
                let at = state.clusters.iter().position(|c| c.id == self.entry.id).unwrap_or_else(|| {
                    state.clusters.push(settings_of(&self.entry));
                    state.clusters.len() - 1
                });
                if let Some(settings) = state.clusters.get_mut(at) {
                    change(settings);
                }
            });
        });
        cx.notify();
    }

    fn render_field(&self, input: &Entity<InputState>, (title, help, ..): &Field, cx: &App) -> Div {
        let p = pal(cx);
        let is_bad = *title == ADDRESS && !PrometheusService::default().set_address(input.read(cx).value().trim());
        let text = input.read(cx).value();
        let is_lost = PATHS.contains(title) && !text.trim().is_empty() && !files::expand(text.trim()).exists();
        let (note, color) = if is_lost {
            ("This path is not on this computer.", p.color_error)
        } else if is_bad { ("This is not an address. Write <namespace>/<service>:<port>. Rens uses the last correct address.", p.color_error) } else { (*help, p.text_color_secondary) };
        let field = if *title == TOKEN { Input::new(input).mask_toggle() } else { Input::new(input) };
        div().flex().flex_col().gap(px(6.)).child(*title).child(field.aria_label(*title)).child(div().text_size(px(12.)).text_color(color).child(note))
    }

    fn render_colors(&self, settings: &ClusterSettings, cx: &mut Context<Self>) -> Div {
        let p = pal(cx);
        let this = cx.entity().downgrade();
        let settings = &settings.preferences;
        // The page can be closed only after the click ends.
        let set = |set: fn(&mut ClusterPreferences, String), value: String| {
            let this = this.clone();
            move |cx: &mut App| _ = this.update(cx, |this, cx| this.change(cx, |s| set(&mut s.preferences, value.clone())))
        };
        let icon = settings.icon.clone().unwrap_or_default();
        let set_icon: fn(&mut ClusterPreferences, String) = |p, v| p.icon = Some(v).filter(|v| !v.is_empty());
        let set_accent: fn(&mut ClusterPreferences, String) = |p, v| p.accent_color = v;
        let auto = ui::swatch("From the name of the cluster", "Icon color from the name".into(), ui::seeded_color(&display_name(&settings.cluster_name, &self.entry)), icon.is_empty(), set(set_icon, String::new()), cx);
        let icons: Vec<_> = ui::ICON_COLORS.iter().filter_map(|(name, value)| Some(ui::swatch(*name, format!("Icon color {name}"), ui::css_color(value)?, icon == *value, set(set_icon, (*value).into()), cx))).collect();
        let default = ui::swatch("The accent of the preferences", "Accent color of the preferences".into(), p.border_color, settings.accent_color.is_empty(), set(set_accent, String::new()), cx);
        let accents: Vec<_> = ACCENTS.iter().map(|(name, color)| {
            let value = hex(hsla(*color));
            ui::swatch(*name, format!("Accent color {name}"), hsla(*color), Color::parse(&settings.accent_color) == Some(*color), set(set_accent, value), cx)
        }).collect();
        let image = Button::new("icon-image").outline().compact().label("Image...").on_click(cx.listener(|this, _, window, cx| this.choose_image(window, cx)));
        let [icon_picker, accent_picker] = &self.pickers;
        let line = |id: &'static str| div().id(id).flex().items_center().gap(px(8.));
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child("Icon Color")
            .child(line("icon-colors").child(ui::avatar(&display_name(&settings.cluster_name, &self.entry), settings, 40.)).child(auto).children(icons).child(ColorPicker::new(icon_picker).accessibility_label("Another icon color")).child(image))
            .child("Accent Color")
            .child(line("accent-colors").child(default).children(accents).child(ColorPicker::new(accent_picker).accessibility_label("Another accent color")))
            .child(div().text_size(px(12.)).text_color(p.text_color_secondary).child("Rens has this accent while the cluster is open."))
    }

    fn choose_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let answer = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some("Choose".into()) });
        cx.spawn_in(window, async move |this, cx| {
            // Without a file, or without the page, nothing changes.
            let Ok(Ok(Some(paths))) = answer.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let icon = cx.background_spawn(async move { image_of(&path) }).await;
            _ = this.update_in(cx, |this, window, cx| match icon {
                Ok(icon) => this.change(cx, |s| s.preferences.icon = Some(icon)),
                Err(error) => window.push_notification(Notification::error(error), cx),
            });
        })
        .detach();
    }

    fn render_check(&self, settings: &ClusterSettings, cx: &mut Context<Self>) -> Div {
        let check = Switch::new("skip-check").checked(settings.preferences.skip_namespace_authorization_check).label("Skip namespace authorization check").on_click(cx.listener(|this, on: &bool, _, cx| {
            let on = *on;
            this.change(cx, |settings| settings.preferences.skip_namespace_authorization_check = on);
        }));
        let note = "The connection is then faster, but Rens can show kinds that you may not read. The settings of this part work without a reconnect.";
        div().flex().flex_col().gap(px(8.)).child("Performance").child(check).child(div().text_size(px(12.)).text_color(pal(cx).text_color_secondary).child(note))
    }

    /// A button with a menu. `set` gets the place of the chosen item.
    fn render_choice(&self, title: &'static str, items: Vec<SharedString>, chosen: usize, set: fn(&mut ClusterSettings, usize), cx: &Context<Self>) -> Div {
        let this = cx.entity().downgrade();
        let button = ui::choice(title, items, chosen, move |ix, _, cx| {
            // The page can be closed while the menu is open.
            _ = this.update(cx, |this, cx| this.change(cx, |settings| set(settings, ix)));
        });
        div().flex().flex_col().gap(px(6.)).child(title).child(div().flex().child(button))
    }

    fn render_metrics(&self, settings: &ClusterSettings, cx: &mut Context<Self>) -> Div {
        let p = pal(cx);
        let provider = provider(settings);
        let titles = ["Auto Detect Prometheus"].into_iter().chain(Provider::ALL.map(Provider::title)).map(Into::into).collect();
        let chosen = Provider::ALL.into_iter().position(|p| Some(p) == provider).map_or(0, |ix| ix + 1);
        let providers = self.render_choice("Prometheus", titles, chosen, |settings, ix| {
            let provider = ix.checked_sub(1).and_then(|ix| Provider::ALL.get(ix));
            settings.preferences.prometheus_provider = provider.map(|p| PrometheusProvider { kind: p.id().into() });
        }, cx);
        let is_get = settings.preferences.prometheus_request_method == "GET";
        let method = self.render_choice("Prometheus request method", vec!["POST".into(), "GET".into()], usize::from(is_get), |settings, ix| {
            settings.preferences.prometheus_request_method = if ix == 1 { "GET" } else { "POST" }.into();
        }, cx);
        let https = provider.is_some_and(Provider::has_address).then(|| {
            Switch::new("https").checked(service(settings).https).label("Use HTTPS for Prometheus requests").on_click(cx.listener(|this, on: &bool, _, cx| {
                let on = *on;
                this.change(cx, |settings| change_service(settings, |p| p.https = on));
            }))
        });
        let fields: Vec<_> =
            self.inputs.iter().skip(FIELDS.len()).zip(METRICS).filter(|(_, (_, is_shown))| is_shown(provider)).map(|((input, field), _)| self.render_field(input, field, cx)).collect();
        let hidden = &settings.preferences.hidden_metrics;
        let boxes = CHARTS.map(|kind| {
            div().w(px(220.)).child(Checkbox::new(kind).label(kind).checked(hidden.iter().any(|h| h == kind)).on_click(cx.listener(move |this, on: &bool, _, cx| {
                let on = *on;
                this.change(cx, |settings| {
                    let hidden = &mut settings.preferences.hidden_metrics;
                    hidden.retain(|h| h != kind);
                    if on {
                        hidden.push(kind.into());
                    }
                });
            })))
        });
        let set_all = |id: &'static str, title: &'static str, kinds: &'static [&'static str]| {
            Button::new(id).outline().label(title).on_click(cx.listener(move |this, _, _, cx| {
                this.change(cx, |settings| settings.preferences.hidden_metrics = kinds.iter().map(|k| (*k).into()).collect());
            }))
        };
        let buttons = div().flex().gap(px(8.)).child(set_all("hide-all", "Hide all metrics", &CHARTS)).child(set_all("hide-none", "Reset", &[]).disabled(hidden.is_empty()));
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(div().pt(px(16.)).text_size(px(16.)).text_color(p.text_color_accent).child("Metrics"))
            .child(providers)
            .children(https)
            .children(fields)
            .child(method)
            .child("Hide metrics from the UI")
            .child(div().flex().flex_wrap().gap(px(8.)).children(boxes))
            .child(buttons)
            .when(hidden.is_empty(), |el| el.child(div().text_color(p.text_color_secondary).child("All metrics are visible on the UI")))
    }
}

impl Render for ClusterForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let settings = store(cx).read(cx).settings(&self.entry.id);
        let metrics = self.render_metrics(&settings, cx);
        let mut fields = self.inputs.iter();
        let mut parts = Vec::new();
        for (title, count) in PARTS {
            let shown: Vec<_> = fields.by_ref().take(count).map(|(input, field)| self.render_field(input, field, cx)).collect();
            let part = div().flex().flex_col().gap(px(16.)).child(div().pt(px(16.)).text_size(px(16.)).text_color(p.text_color_accent).child(title)).children(shown);
            parts.push(match title {
                "General" => part.child(self.render_colors(&settings, cx)),
                "Namespaces" => part.child(self.render_check(&settings, cx)),
                _ => part,
            });
        }
        let head = page(format!("Settings: {}", self.entry.context), cx).child(div().text_color(p.text_color_secondary).child(format!("{} ({})", self.entry.path.display(), self.entry.server)));
        // Each part is a child of its own, so the page can scroll to it.
        let parts = [head].into_iter().chain(parts).chain([metrics.pb(px(24.))]).map(|part| part.flex_none().w_full().max_w(px(740.)).mx_auto());
        div().id("cluster-form").size_full().overflow_y_scroll().track_scroll(&self.scroll).p(px(24.)).flex().flex_col().gap(px(16.)).children(parts)
    }
}
