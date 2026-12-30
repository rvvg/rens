//! The settings of the app. Each change works at once.

use std::path::{Path, PathBuf};

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants};
use gpui_kit::component::color_picker::{ColorPicker, ColorPickerEvent, ColorPickerState};
use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState, NumberInput};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::select::{Select, SelectEvent};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, WindowExt as _};
use gpui_kit::prelude::*;
use gpui_kit::*;
use rens_core::actions::ask;
use rens_core::format::{set_zone, zones};
use rens_core::state::{Preferences, ZOOM_STEPS};
use rens_core::theme::{ACCENTS, Color, LIMIT, Theme, ThemeSource, Variant};
use rens_core::{files, http};

use crate::charts::{Choice, Choices, choices, fill};
use crate::forms::Done;
use crate::repositories::{self, Repositories};
use crate::store::store;
use crate::theme::{self, ActiveTheme, hsla, pal};
use crate::ui::{self, px};

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    App,
    Personalization,
    Proxy,
    Kubernetes,
    Editor,
    Terminal,
}

const TABS: [(Tab, &str); 6] = [
    (Tab::App, "App"),
    (Tab::Personalization, "Personalization"),
    (Tab::Proxy, "Proxy"),
    (Tab::Kubernetes, "Kubernetes"),
    (Tab::Editor, "Editor"),
    (Tab::Terminal, "Terminal"),
];

/// A line of text in the settings.
struct Field {
    title: &'static str,
    placeholder: &'static str,
    help: &'static str,
    read: fn(&Preferences) -> String,
    /// `false` when the text cannot be used. The setting then keeps its value.
    write: fn(&mut Preferences, &str) -> bool,
}

fn number<T: std::str::FromStr + PartialOrd>(text: &str, from: T, to: T) -> Option<T> {
    text.parse().ok().filter(|n| *n >= from && *n <= to)
}

fn set<T>(target: &mut T, value: Option<T>) -> bool {
    let is_good = value.is_some();
    if let Some(value) = value {
        *target = value;
    }
    is_good
}

pub fn is_url(text: &str, schemes: &[&str]) -> bool {
    text.is_empty() || schemes.iter().any(|s| text.strip_prefix(s).is_some_and(|rest| !rest.is_empty()))
}

/// An empty path means the default. A path that is not there is refused.
fn path(target: &mut String, text: &str) -> bool {
    set(target, (text.is_empty() || files::expand(text).exists()).then(|| text.to_owned()))
}

const PROXY: usize = 0;
const MIRROR: usize = 1;
const FOLDER: usize = 2;
const KUBECTL: usize = 3;
const HELM: usize = 4;
const PODS: usize = 5;
const TAB_SIZE: usize = 6;
const EDITOR_SIZE: usize = 7;
const SHELL: usize = 8;
const TERMINAL_SIZE: usize = 9;
const DEBUG_IMAGE: usize = 10;

const FIELDS: [Field; 11] = [
    Field {
        title: "HTTP Proxy",
        placeholder: "Type proxy url (example: http://proxy.acme.org:8080)",
        help: "The proxy for downloads and for the charts of Helm: an http://, https:// or socks5:// address. Terminals without a cluster get it as HTTPS_PROXY. Each cluster has a proxy setting of its own.",
        read: |p| p.https_proxy.clone(),
        write: |p, v| set(&mut p.https_proxy, is_url(v, &["http://", "https://", "socks5://"]).then(|| v.into())),
    },
    Field {
        title: "Custom mirror URL",
        placeholder: "https://artifacts.example.com/kubernetes/kubectl",
        help: "",
        read: |p| p.download_custom_mirror.clone(),
        write: |p, v| set(&mut p.download_custom_mirror, is_url(v, &["http://", "https://"]).then(|| v.into())),
    },
    Field { title: "Directory for binaries", placeholder: "The folder of Rens", help: "", read: |p| p.download_binaries_path.clone(), write: |p, v| path(&mut p.download_binaries_path, v) },
    Field { title: "Path to kubectl binary", placeholder: "kubectl from the PATH of the login shell", help: "", read: |p| p.kubectl_binaries_path.clone(), write: |p, v| path(&mut p.kubectl_binaries_path, v) },
    Field { title: "Path to helm binary", placeholder: "helm from the PATH of the login shell", help: "", read: |p| p.helm_binaries_path.clone(), write: |p, v| path(&mut p.helm_binaries_path, v) },
    Field {
        title: "Pods in a combined logs tab",
        placeholder: "20",
        help: "The logs of a workload show at most this many of its pods, the first ones by name. From 1 to 100. More pods need more memory and more connections.",
        read: |p| p.log_viewer_preferences.max_combined_logs_pods.to_string(),
        write: |p, v| set(&mut p.log_viewer_preferences.max_combined_logs_pods, number(v, 1, 100)),
    },
    Field { title: "Tab size", placeholder: "2", help: "From 1 to 16.", read: |p| p.editor_configuration.tab_size.to_string(), write: |p, v| set(&mut p.editor_configuration.tab_size, number(v, 1, 16)) },
    Field { title: "Font size", placeholder: "12", help: "From 10 to 50.", read: |p| p.editor_configuration.font_size.to_string(), write: |p, v| set(&mut p.editor_configuration.font_size, number(v, 10., 50.)) },
    Field {
        title: "Terminal Shell Path",
        placeholder: "The login shell",
        help: "The full path of a shell. New terminals use it. The environment of the clusters comes from it after a restart of Rens.",
        read: |p| p.shell.clone(),
        write: |p, v| set(&mut p.shell, (v.is_empty() || Path::new(v).is_file()).then(|| v.into())),
    },
    Field { title: "Font size", placeholder: "12", help: "From 10 to 50.", read: |p| p.terminal_config.font_size.to_string(), write: |p, v| set(&mut p.terminal_config.font_size, number(v, 10., 50.)) },
    Field {
        title: "Debug container image",
        placeholder: "ghcr.io/ibtisam-iq/debugbox",
        help: "The image that the dialog Debug suggests. Empty: the dialog offers the versions lite, balanced and power of debugbox. Each cluster has a setting of its own, which comes first.",
        read: |p| p.debug_container_image.clone(),
        write: |p, v| set(&mut p.debug_container_image, Some(v.into())),
    },
];

fn is_font_size(ix: usize) -> bool {
    matches!(ix, EDITOR_SIZE | TERMINAL_SIZE)
}

const COMPUTER_ZONE: &str = "The time zone of this computer";
/// Stands for an empty name in the settings.
const OWN_FONT: &str = "RobotoMono Nerd Font (the font of Rens)";
/// The settings with the name of a font, in the order of `PreferencesPage::fonts`.
const FONTS: [fn(&mut Preferences) -> &mut String; 2] = [|p| &mut p.editor_configuration.font_family, |p| &mut p.terminal_config.font_family];

const SAMPLE: &str = "\
# 0O 1lI {}[]() => !=
apiVersion: apps/v1
kind: Deployment
metadata:
  name: web
spec:
  replicas: 3
  paused: false
  template:
    spec:
      containers:
        - name: web
          image: \"nginx:1.29\"";

pub struct PreferencesPage {
    tab: Tab,
    /// In the order of `FIELDS`. The flag says that the text cannot be used.
    fields: Vec<(Entity<InputState>, bool)>,
    zones: Entity<Choices>,
    /// The fonts of the editor and of the terminal.
    fonts: [Entity<Choices>; 2],
    /// Reads the installed fonts after the first look at a tab that needs them.
    reads_fonts: Option<Task<()>>,
    sample: Entity<EditorState>,
    zoom: Entity<SliderState>,
    /// The own accents of the dark and the light variant.
    accents: [Entity<ColorPickerState>; 2],
    repositories: Entity<Repositories>,
    scroll: ScrollHandle,
    _events: Vec<Subscription>,
}

impl EventEmitter<Done> for PreferencesPage {}

fn preferences(cx: &App) -> &Preferences {
    &store(cx).read(cx).state.preferences
}

fn change(cx: &mut App, change: impl FnOnce(&mut Preferences)) {
    store(cx).update(cx, |store, cx| store.change(cx, |state| change(&mut state.preferences)));
}

fn accent(p: &mut Preferences, variant: Variant) -> &mut String {
    if variant == Variant::Dark { &mut p.accent_color_dark } else { &mut p.accent_color_light }
}

pub fn hex(color: Hsla) -> String {
    let c = Rgba::from(color);
    let [r, g, b] = [c.r, c.g, c.b].map(|part| (part * 255.).round() as u8);
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn zoom_place(percent: u32) -> f32 {
    ZOOM_STEPS.iter().position(|z| *z == percent).unwrap_or_default() as f32
}

impl PreferencesPage {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let now = preferences(cx).clone();
        let mut _events = Vec::new();
        let mut fields = Vec::new();
        for (ix, field) in FIELDS.iter().enumerate() {
            let input = cx.new(|cx| {
                let input = InputState::new(window, cx).placeholder(field.placeholder).default_value((field.read)(&now));
                if is_font_size(ix) { input.min(10.).max(50.) } else { input }
            });
            _events.push(cx.subscribe(&input, move |this: &mut Self, input, event, cx| {
                if matches!(event, InputEvent::Change) {
                    let (value, mut is_good) = (input.read(cx).value().trim().to_owned(), true);
                    change(cx, |p| is_good = (field.write)(p, &value));
                    if let Some(field) = this.fields.get_mut(ix) {
                        field.1 = !is_good;
                    }
                    cx.notify();
                }
            }));
            fields.push((input, false));
        }
        let zone_list = choices(window, cx);
        let names = std::iter::once(COMPUTER_ZONE.to_owned()).chain(zones()).collect::<Vec<_>>();
        let chosen = names.iter().position(|n| *n == now.locale_timezone).unwrap_or_default();
        fill(&zone_list, names.into_iter().map(|n| Choice { title: n.into(), ..Choice::default() }).collect(), Some(chosen), window, cx);
        _events.push(cx.subscribe(&zone_list, |_, _, SelectEvent::Confirm(name), cx| {
            let name = name.as_ref().filter(|n| **n != COMPUTER_ZONE).map(ToString::to_string).unwrap_or_default();
            set_zone(&name);
            change(cx, |p| p.locale_timezone = name);
        }));
        let fonts = FONTS.map(|family| {
            let list = choices(window, cx);
            _events.push(cx.subscribe(&list, move |_, _, SelectEvent::Confirm(name), cx| {
                if let Some(name) = name {
                    let name = if *name == OWN_FONT { String::new() } else { name.to_string() };
                    change(cx, |p| *family(p) = name);
                }
            }));
            list
        });
        // With a bounce the end of the text would keep the wheel, and the page would not move.
        let sample = cx.new(|cx| ui::yaml_editor(window, cx).default_value(SAMPLE).scroll_bounce(false));
        let zoom = cx.new(|_| SliderState::new().min(0.).max((ZOOM_STEPS.len() - 1) as f32).step(1.).default_value(zoom_place(now.zoom())));
        _events.push(cx.subscribe(&zoom, |_, _, event, cx| {
            // The page would move under the pointer during a drag, so only the end of it counts.
            if let SliderEvent::Release(value) = event
                && let Some(percent) = ZOOM_STEPS.get(value.start().round() as usize)
            {
                change(cx, |p| p.zoom = *percent);
            }
            cx.notify();
        }));
        let accents = [Variant::Dark, Variant::Light].map(|variant| {
            let own = Color::parse(accent(&mut now.clone(), variant));
            let picker = cx.new(|cx| {
                let state = ColorPickerState::new(window, cx);
                if let Some(color) = own { state.default_value(hsla(color)) } else { state }
            });
            _events.push(cx.subscribe(&picker, move |_, _, ColorPickerEvent::Change(color), cx| {
                if let Some(color) = *color {
                    change(cx, |p| *accent(p, variant) = hex(color));
                }
            }));
            picker
        });
        _events.push(cx.observe_in(&store(cx), window, |this, store, window, cx| {
            // The menu can change the zoom too.
            let place = zoom_place(store.read(cx).state.preferences.zoom());
            this.zoom.update(cx, |zoom, cx| {
                if zoom.value().start() != place {
                    zoom.set_value(place, window, cx);
                }
            });
            cx.notify();
        }));
        let repositories = repositories::shared(window, cx);
        let this = Self { tab: Tab::App, fields, zones: zone_list, fonts, reads_fonts: None, sample, zoom, accents, repositories, scroll: ScrollHandle::new(), _events };
        this.fill_fonts(&[], window, cx);
        this
    }

    fn fill_fonts(&self, names: &[String], window: &mut Window, cx: &mut Context<Self>) {
        for (list, family) in self.fonts.iter().zip(FONTS) {
            let current = theme::mono(family(&mut preferences(cx).clone()), cx);
            let (names, chosen) = font_choices(names, &current);
            fill(list, names.into_iter().map(|n| Choice { title: n.into(), ..Choice::default() }).collect(), Some(chosen), window, cx);
        }
    }

    fn show(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        self.tab = tab;
        self.scroll.set_offset(Point::default());
        if tab == Tab::Kubernetes {
            self.repositories.update(cx, |view, cx| view.open(window, cx));
        }
        if matches!(tab, Tab::Editor | Tab::Terminal) && self.reads_fonts.is_none() {
            let names = theme::mono_fonts(cx);
            self.reads_fonts = Some(cx.spawn_in(window, async move |this, cx| {
                let names = names.await;
                // Without the page nobody chooses a font.
                _ = this.update_in(cx, |this, window, cx| this.fill_fonts(&names, window, cx));
            }));
        }
        cx.notify();
    }

    fn field(&self, ix: usize, disabled: bool, cx: &App) -> Div {
        let p = pal(cx);
        let (Some((input, is_bad)), Some(field)) = (self.fields.get(ix), FIELDS.get(ix)) else { return div() };
        let note = if *is_bad {
            Some((if field.help.is_empty() { "This cannot be used, so the last correct value stays." } else { field.help }, p.color_error))
        } else {
            Some((field.help, p.text_color_secondary)).filter(|(help, _)| !help.is_empty())
        };
        let input = if is_font_size(ix) {
            div().w(px(130.)).flex().child(NumberInput::new(input).disabled(disabled).accessibility_label(field.title)).into_any_element()
        } else {
            Input::new(input).disabled(disabled).aria_label(field.title).into_any_element()
        };
        section(field.title, cx).child(input).children(note.map(|(text, color)| div().text_size(px(12.)).text_color(color).child(text)))
    }

    fn font(&self, ix: usize, cx: &App) -> Div {
        let list = self.fonts.get(ix).map(|list| Select::new(list).id(("font", ix)).accessibility_label("Font family").menu_max_h(px(320.)));
        section("Font family", cx).children(list).child(div().text_size(px(12.)).text_color(pal(cx).text_color_secondary).child("The fonts of this computer with characters of one width."))
    }

    fn render_app(&self, cx: &mut Context<Self>) -> Div {
        let now = preferences(cx).clone();
        let reset = Button::new("reset-menu").primary().label("Reset").disabled(now.cluster_page_menu_order.is_empty()).on_click(|_, window, cx| {
            change(cx, |p| p.cluster_page_menu_order.clear());
            window.push_notification(Notification::success("The sidebar menu has its original order again."), cx);
        });
        let zones = Select::new(&self.zones).id("time-zone").accessibility_label("Locale Timezone").menu_max_h(px(320.));
        page("Application", cx)
            .child(section("Auto-Hide Hotbar", cx).child(switch("hide-hotbar", "Automatically hide Hotbar", now.hotbar_auto_hide, |p, on| p.hotbar_auto_hide = on)))
            .when(cfg!(target_os = "macos"), |el| el.child(section("Menu-bar Settings", cx).child(switch("tray", "Show Rens in the menu bar", now.show_tray_icon, |p, on| p.show_tray_icon = on))))
            .child(section("Sidebar menu order", cx).child(div().flex().items_center().justify_between().child("Reset sidebar menu order to the original settings").child(reset)))
            .child(section("Start-up", cx).child(Switch::new("login").checked(now.open_at_login).label("Automatically start Rens on login").on_click(|on, window, cx| {
                match rens_core::login::set(*on) {
                    Ok(()) => change(cx, |p| p.open_at_login = *on),
                    Err(error) => window.push_notification(Notification::error(error.to_string()), cx),
                }
            })))
            .child(section("Updates", cx).child(switch("updates", "Tell me about new versions of Rens", now.check_for_updates, |p, on| p.check_for_updates = on)))
            .child(section("Locale Timezone", cx).child(zones))
    }

    fn render_personalization(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = pal(cx);
        let now = preferences(cx).clone();
        let themes = store(cx).read(cx).themes();
        let Some(theme) = themes.find(&now.theme) else { return div() };
        let variants = theme.variants();
        let only = variants.first().copied().filter(|_| variants.len() == 1);
        let buttons = [("system", "System", None), ("dark", "Dark", Some(Variant::Dark)), ("light", "Light", Some(Variant::Light))].map(|(id, title, variant)| {
            let is_chosen = if only.is_some() { variant == only } else { now.theme_variant == id };
            let button = Button::new(id).label(title).disabled(only.is_some()).on_click(move |_, _, cx| change(cx, |p| p.theme_variant = id.into()));
            if is_chosen { button.primary() } else { button.outline() }
        });
        let note = only.map_or_else(|| "System follows the light or dark mode of the operating system.".to_owned(), |v| format!("{} has only a {} variant.", theme.display_name, name_of(v).to_lowercase()));
        let small = |text: String| div().text_size(px(12.)).text_color(p.text_color_secondary).child(text);
        let cards: Vec<_> = themes.all.iter().map(|(t, file)| self.render_theme(t, file.clone(), t.name == theme.name, cx)).collect();
        let broken = (!themes.invalid.is_empty()).then(|| {
            section("Files not applied", cx).children(themes.invalid.iter().map(|(file, error)| div().child(div().font_weight(FontWeight::BOLD).child(file.clone())).child(div().text_color(p.color_error).child(error.clone()))))
        });
        let style = |id: &'static str, title: &'static str, picture: AnyElement| {
            let is_chosen = (now.overview_style == "cards") == (id == "cards");
            div()
                .id(id)
                .flex()
                .flex_col()
                .gap(px(8.))
                .p(px(12.))
                .w(px(210.))
                .rounded(px(3.))
                .border_1()
                .border_color(if is_chosen { p.primary } else { p.border_color })
                .cursor_pointer()
                .role(Role::RadioButton)
                .aria_label(title)
                .child(div().h(px(110.)).flex().items_center().justify_center().overflow_hidden().child(picture))
                .child(div().text_center().text_color(p.text_color_accent).child(title))
                .on_click(move |_, _, cx| change(cx, |p| p.overview_style = id.into()))
                .test_support()
        };
        let ring = crate::chart::rings(vec![vec![(12., p.color_ok), (2., p.color_warning), (1., p.color_error)]], 90.).into_any_element();
        let bar = |part: f32, color: Hsla| div().h_full().w(relative(part)).bg(color);
        let card = div()
            .w(px(170.))
            .p(px(10.))
            .rounded(px(3.))
            .bg(p.main_background)
            .child(div().text_color(p.text_color_accent).child("Pods"))
            .child(div().text_size(px(26.)).text_color(p.text_color_accent).child("15"))
            .child(div().flex().h(px(6.)).rounded_full().overflow_hidden().child(bar(0.8, p.color_ok)).child(bar(0.13, p.color_warning)).child(bar(0.07, p.color_error)));
        let percent = ZOOM_STEPS.get(self.zoom.read(cx).value().start().round() as usize).copied().unwrap_or(100);
        let zoom = div()
            .flex()
            .items_center()
            .gap(px(16.))
            .child(div().flex_1().child(Slider::new(&self.zoom).accessibility_label("Zoom")))
            .child(div().w(px(48.)).child(format!("{percent}%")))
            .child(Button::new("reset-zoom").outline().label("Reset").disabled(percent == 100).on_click(|_, _, cx| change(cx, |p| p.zoom = 100)));
        let accents = [Variant::Dark, Variant::Light].into_iter().zip(&self.accents).map(|(variant, picker)| self.render_accent(theme, variant, picker, cx)).collect::<Vec<_>>();
        _ = window;
        page("Personalization", cx)
            .child(section("Variant", cx).child(div().flex().gap(px(8.)).children(buttons)).child(small(note)))
            .child(
                section("Theme", cx)
                    .child(div().flex().flex_wrap().gap(px(16.)).children(cards))
                    .child(div().flex().child(Button::new("import-theme").primary().label("Import theme...").on_click(import_dialog))),
            )
            .children(broken)
            .child(section("Accent color", cx).children(accents))
            .child(
                section("Overview style", cx)
                    .child(div().flex().gap(px(16.)).child(style("charts", "Charts", ring)).child(style("cards", "Cards", card.into_any_element())))
                    .child(small("How the overviews of the cluster and the workloads show their numbers: as rings or as cards.".into())),
            )
            .child(section("Zoom", cx).child(zoom).child(small("Works for all windows. Zoom In, Zoom Out and Actual Size of the View menu change it too.".into())))
    }

    fn render_theme(&self, theme: &ThemeSource, file: Option<PathBuf>, is_chosen: bool, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let pictures = theme.variants().into_iter().filter_map(|v| theme.resolve(v, None).ok()).map(|t| preview(&t)).collect::<Vec<_>>();
        let (name, title, about) = (theme.name.clone(), SharedString::from(theme.display_name.clone()), theme.about());
        let id = |what: &str| SharedString::from(format!("{what}-{name}"));
        let own = name.clone();
        let select = div()
            .id(id("theme"))
            .flex()
            .flex_col()
            .gap(px(6.))
            .cursor_pointer()
            .role(Role::Button)
            .aria_label(title.clone())
            .on_click(move |_, _, cx| change(cx, |p| p.theme.clone_from(&own)))
            .child(div().h(px(84.)).flex().rounded(px(3.)).overflow_hidden().children(pictures))
            .child(div().text_color(p.text_color_accent).child(title.clone()))
            .child(div().min_h(px(52.)).text_size(px(11.5)).line_height(px(17.)).text_color(p.text_color_secondary).child(about))
            .test_support();
        let export = {
            let (name, file) = (name.clone(), file.clone());
            Button::new(id("export")).ghost().compact().label("Export").on_click(move |_, window, cx| export(name.clone(), file.clone(), window, cx))
        };
        let remove = file.map(|file| {
            let (name, title) = (name.clone(), title.clone());
            Button::new(id("remove")).ghost().compact().label("Remove").on_click(move |_, window, cx| remove_dialog(name.clone(), title.clone(), file.clone(), window, cx))
        });
        div()
            .w(px(220.))
            .p(px(10.))
            .rounded(px(3.))
            .border_1()
            .border_color(if is_chosen { p.primary } else { p.border_color })
            .child(select)
            .child(div().flex().gap(px(4.)).child(export).children(remove))
            .into_any_element()
    }

    fn render_accent(&self, theme: &ThemeSource, variant: Variant, picker: &Entity<ColorPickerState>, cx: &mut Context<Self>) -> Div {
        let p = pal(cx);
        let chosen = Color::parse(accent(&mut preferences(cx).clone(), variant));
        let of_theme = theme.resolve(variant, None).map(|t| hsla(t.colors.primary)).unwrap_or(p.primary);
        let swatch = |title: SharedString, color: Hsla, is_chosen: bool, value: String| {
            let label = format!("{title}, {}", name_of(variant).to_lowercase());
            ui::swatch(title, label, color, is_chosen, move |cx| change(cx, |p| accent(p, variant).clone_from(&value)), cx)
        };
        let known = ACCENTS.iter().map(|(name, color)| swatch((*name).into(), hsla(*color), chosen == Some(*color), hex(hsla(*color))));
        div()
            .id(name_of(variant))
            .flex()
            .items_center()
            .gap(px(8.))
            .child(div().w(px(50.)).child(name_of(variant)))
            .child(swatch(format!("The accent of the theme {}", theme.display_name).into(), of_theme, chosen.is_none(), String::new()))
            .children(known)
            .child(ColorPicker::new(picker).accessibility_label("Another color"))
            .map(|el| div().child(el))
    }

    fn render_kubernetes(&self, cx: &mut Context<Self>) -> Div {
        let p = pal(cx);
        let now = preferences(cx).clone();
        let loads = now.download_kubectl_binaries;
        let is_custom = now.download_mirror == "custom";
        let mirror = ui::choice("Download mirror", vec!["Default (Google)".into(), "Custom".into()], usize::from(is_custom), |ix, _, cx| change(cx, |p| p.download_mirror = if ix == 1 { "custom" } else { "default" }.into()));
        let synced: Vec<_> = now
            .sync_kubeconfig_entries
            .iter()
            .enumerate()
            .map(|(ix, entry)| {
                let full = files::expand(&entry.file_path);
                let icon = if full.is_dir() { "folder" } else if full.is_file() { "description" } else { "help_outline" };
                let remove = ui::icon_button(("remove-sync", ix), "delete", "Remove", ui::ICON_SMALL, cx).aria_label(SharedString::from(format!("Remove {}", entry.file_path)));
                let path = entry.file_path.clone();
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(12.))
                    .py(px(8.))
                    .rounded(px(3.))
                    .bg(p.main_background)
                    .child(ui::material(icon, ui::ICON_SMALL))
                    .child(div().flex_1().min_w_0().truncate().child(entry.file_path.clone()))
                    .child(remove.on_click(move |_, _, cx| change(cx, |p| p.sync_kubeconfig_entries.retain(|e| e.file_path != path))).test_support())
            })
            .collect();
        let removed: Vec<_> = store(cx)
            .read(cx)
            .state
            .removed_clusters
            .iter()
            .enumerate()
            .map(|(ix, cluster)| {
                let id = cluster.id.clone();
                let restore = Button::new(("restore-cluster", ix)).outline().compact().label("Restore").accessibility_label(format!("Restore {}", cluster.context_name));
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(12.))
                    .py(px(8.))
                    .rounded(px(3.))
                    .bg(p.main_background)
                    .child(div().flex_none().child(cluster.context_name.clone()))
                    .child(div().flex_1().min_w_0().truncate().text_color(p.text_color_secondary).child(cluster.kube_config_path.display().to_string()))
                    .child(restore.on_click(move |_, _, cx| store(cx).update(cx, |store, cx| store.restore_cluster(&id, cx))))
            })
            .collect();
        let sync = Button::new("sync").primary().label("Sync Files and Folders").on_click(|_, window, cx| crate::shell::sync_files(window, cx));
        let title = |text: &'static str| div().pt(px(8.)).text_size(px(18.)).text_color(p.text_color_accent).child(text);
        page("Kubernetes", cx)
            .child(section("Kubectl binary download", cx).child(switch("download-kubectl", "Download kubectl binaries matching the Kubernetes cluster version", loads, |p, on| p.download_kubectl_binaries = on)))
            .when(loads, |el| {
                el.child(section("Download mirror", cx).child(div().flex().child(mirror))).when(is_custom, |el| el.child(self.field(MIRROR, false, cx))).child(self.field(FOLDER, false, cx))
            })
            .child(self.field(KUBECTL, loads, cx))
            .child(title("Kubeconfig Syncs"))
            .child(div().flex().child(sync))
            .child(section("Synced Items", cx).children(synced).when(now.sync_kubeconfig_entries.is_empty(), |el| el.child(div().text_color(p.text_color_secondary).child("No files and folders have been synced yet"))))
            .child(switch("kubeconfig-env", "Sync the files of the variable KUBECONFIG", now.sync_kubeconfig_env, |p, on| p.sync_kubeconfig_env = on))
            .when(!removed.is_empty(), |el| el.child(section("Clusters deleted from the catalog", cx).children(removed)))
            .child(title("Helm"))
            .child(self.field(HELM, false, cx))
            .child(
                section("Server-side apply", cx)
                    .child(switch("server-side", "Use server-side apply for Helm chart operations", now.helm_server_side, |p, on| p.helm_server_side = on))
                    .child(div().text_size(px(12.)).text_color(p.text_color_secondary).child("Helm 4 only. \"Force conflicts\" always uses it.")),
            )
            .child(section("Helm Charts", cx).child(self.repositories.clone()))
            .child(title("Debug"))
            .child(self.field(DEBUG_IMAGE, false, cx))
            .child(title("Logs"))
            .child(self.field(PODS, false, cx))
    }

    fn render_terminal(&self, cx: &mut Context<Self>) -> Div {
        let now = preferences(cx).clone();
        let themes = store(cx).read(cx).themes();
        let mut titles = vec![SharedString::from("Match the theme of Rens")];
        let mut values = vec![(String::new(), Variant::Dark)];
        for (theme, _) in &themes.all {
            let variants = theme.variants();
            for variant in &variants {
                titles.push(if variants.len() > 1 { format!("{} ({})", theme.display_name, name_of(*variant)) } else { theme.display_name.clone() }.into());
                values.push((theme.name.clone(), *variant));
            }
        }
        let variant = if now.terminal_theme_variant == "light" { Variant::Light } else { Variant::Dark };
        let at = |same_variant: bool| values.iter().position(|(name, v)| *name == now.terminal_theme && (!same_variant || *v == variant));
        let chosen = at(true).or_else(|| at(false)).unwrap_or_default();
        let theme = ui::choice("Terminal theme", titles, chosen, move |ix, _, cx| {
            if let Some((name, variant)) = values.get(ix).cloned() {
                change(cx, |p| (p.terminal_theme, p.terminal_theme_variant) = (name, name_of(variant).to_lowercase()));
            }
        });
        page("Terminal", cx)
            .child(self.field(SHELL, false, cx))
            .child(section("Terminal copy & paste", cx).child(switch("copy-on-select", "Copy on select and paste on right-click", now.terminal_copy_on_select, |p, on| p.terminal_copy_on_select = on)))
            .child(section("Terminal theme", cx).child(div().flex().child(theme)))
            .child(self.field(TERMINAL_SIZE, false, cx))
            .child(self.font(1, cx))
            .child(section("Preview", cx).child(crate::terminal::sample(cx).rounded(px(3.))))
    }
}

/// The rows of a font selector and the chosen one. The current font has a row also when it is not in the list.
fn font_choices(names: &[String], current: &str) -> (Vec<String>, usize) {
    let mut names = names.to_vec();
    if current != theme::MONO && !names.iter().any(|n| n == current) {
        names.push(current.to_owned());
    }
    names.sort_by_key(|n| n.to_lowercase());
    names.insert(0, OWN_FONT.to_owned());
    let chosen = names.iter().position(|n| n == current).unwrap_or_default();
    (names, chosen)
}

fn name_of(variant: Variant) -> &'static str {
    if variant == Variant::Dark { "Dark" } else { "Light" }
}

fn page(title: &'static str, cx: &App) -> Div {
    div().w_full().max_w(px(740.)).flex().flex_col().gap(px(24.)).pb(px(32.)).child(div().text_size(px(20.)).text_color(pal(cx).text_color_accent).child(title))
}

fn section(title: &'static str, cx: &App) -> Div {
    div().flex().flex_col().gap(px(8.)).child(div().text_color(pal(cx).text_color_accent).child(title))
}

fn switch(id: &'static str, label: &'static str, on: bool, set: fn(&mut Preferences, bool)) -> Switch {
    Switch::new(id).checked(on).label(label).on_click(move |on, _, cx| change(cx, |p| set(p, *on)))
}

/// A small window in the colours of the theme.
fn preview(theme: &Theme) -> Div {
    let c = theme.colors.clone().map(hsla);
    let line = |width: f32, color: Hsla| div().h(px(4.)).w(relative(width)).rounded_full().bg(color);
    div()
        .flex_1()
        .h_full()
        .flex()
        .bg(c.main_background)
        .child(div().w(relative(0.3)).h_full().bg(c.sidebar_background).p(px(5.)).flex().flex_col().gap(px(5.)).child(line(0.9, c.primary)).child(line(0.8, c.text_color_secondary)).child(line(0.7, c.text_color_secondary)))
        .child(div().flex_1().p(px(6.)).child(div().size_full().rounded(px(2.)).bg(c.content_color).p(px(6.)).flex().flex_col().gap(px(6.)).child(line(0.6, c.text_color_accent)).child(line(0.9, c.text_color_primary)).child(line(0.7, c.color_success)).child(line(0.8, c.text_color_primary))))
}

/// Where the import of a theme looks.
enum Origin {
    Address(String),
    File(PathBuf),
}

fn import_dialog(_: &ClickEvent, window: &mut Window, cx: &mut App) {
    let input = cx.new(|cx| InputState::new(window, cx).placeholder("URL of a theme file (.yaml, .yml, .json)"));
    input.update(cx, |input, cx| input.focus(window, cx));
    window.open_alert_dialog(cx, move |dialog, _, _| {
        let (address, field) = (input.clone(), Input::new(&input).aria_label("URL of a theme file"));
        let browse = Button::new("browse").outline().label("Choose a file...").on_click(|_, window, cx| {
            window.close_dialog(cx);
            let answer = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some("Import".into()) });
            window
                .spawn(cx, async move |cx| {
                    // Without a file, or without the window, nothing changes.
                    if let Ok(Ok(Some(paths))) = answer.await
                        && let Some(path) = paths.into_iter().next()
                    {
                        _ = cx.update(|window, cx| import(Origin::File(path), window, cx));
                    }
                })
                .detach();
        });
        dialog
            .title("Import a theme")
            .width(px(480.))
            .child(div().flex().flex_col().gap(px(12.)).child(field).child(div().flex().child(browse)))
            .button_props(DialogButtonProps::default().ok_text("Import").show_cancel(true))
            .on_ok(move |_, window, cx| {
                let text = address.read(cx).value().trim().to_owned();
                if text.is_empty() || !is_url(&text, &["https://", "http://"]) {
                    window.push_notification(Notification::error("Enter an https: or http: URL"), cx);
                    return false;
                }
                import(Origin::Address(text), window, cx);
                true
            })
    });
}

fn import(from: Origin, window: &mut Window, cx: &mut App) {
    let net = store(cx).read(cx).net(cx);
    window
        .spawn(cx, async move |cx| {
            let loaded = async {
                let text = match from {
                    Origin::File(path) => cx.background_spawn(async move { files::read_text(&path, LIMIT as u64) }).await.map_err(|e| e.to_string())?,
                    Origin::Address(url) => {
                        let net = net.await?;
                        let bytes = ask(async move { http::get(&url, &net, LIMIT, std::time::Duration::from_secs(30)).await }).await.map_err(|e| e.to_string())?;
                        String::from_utf8(bytes).map_err(|_| "the file is not a text".to_owned())?
                    }
                };
                let theme = ThemeSource::checked(&text).map_err(|e| e.to_string())?;
                Ok::<_, String>((theme, text))
            }
            .await;
            // Without the window nobody can answer or read the message.
            _ = cx.update(|window, cx| match loaded {
                Ok((theme, text)) => keep(theme, text, window, cx),
                Err(error) => window.push_notification(Notification::error(format!("The theme cannot be imported: {error}")), cx),
            });
        })
        .detach();
}

/// Writes a theme into the folder of Rens, after a question when one with this name is there.
fn keep(theme: ThemeSource, text: String, window: &mut Window, cx: &mut App) {
    let themes = store(cx).read(cx).themes();
    let old = themes.all.iter().find(|(t, _)| t.name == theme.name);
    let unknown = theme.unknown().join(", ");
    let write = move |window: &mut Window, cx: &mut App| {
        let done = store(cx).update(cx, |store, cx| store.write_theme(&theme.name, &text, cx));
        window.push_notification(
            match done {
                Ok(()) if unknown.is_empty() => Notification::success(format!("Imported the theme {}.", theme.display_name)),
                Ok(()) => Notification::warning(format!("Imported the theme {}. Rens does not know these colors of it: {unknown}.", theme.display_name)),
                Err(error) => Notification::error(format!("The theme cannot be saved: {error}")),
            },
            cx,
        );
    };
    match old {
        None => write(window, cx),
        Some((old, None)) => window.push_notification(Notification::error(format!("The name {} belongs to a theme of Rens. Change metadata.name in the file.", old.name)), cx),
        Some((old, Some(_))) => {
            let (title, write) = (format!("Replace the theme {}?", old.display_name), std::rc::Rc::new(write));
            window.open_alert_dialog(cx, move |dialog, _, _| {
                let write = write.clone();
                dialog.title(title.clone()).button_props(DialogButtonProps::default().ok_text("Replace").ok_variant(ButtonVariant::Danger).show_cancel(true)).on_ok(move |_, window, cx| {
                    write(window, cx);
                    true
                })
            });
        }
    }
}

fn export(name: String, file: Option<PathBuf>, window: &mut Window, cx: &mut App) {
    let answer = cx.prompt_for_new_path(&files::home(), Some(&format!("{name}.theme.yaml")));
    window
        .spawn(cx, async move |cx| {
            let Ok(Ok(Some(path))) = answer.await else { return };
            let target = path.clone();
            let done = cx
                .background_spawn(async move {
                    let text = match file {
                        Some(file) => files::read_text(&file, LIMIT as u64)?,
                        None => rens_core::theme::built_in(&name).unwrap_or_default().to_owned(),
                    };
                    Ok::<_, rens_core::Error>(std::fs::write(&target, text)?)
                })
                .await;
            // Without the window nobody can read the message.
            _ = cx.update(|window, cx| {
                window.push_notification(
                    match done {
                        Ok(()) => Notification::success(format!("Exported the theme to {}", path.display())),
                        Err(error) => Notification::error(format!("The theme cannot be exported: {error}")),
                    },
                    cx,
                );
            });
        })
        .detach();
}

fn remove_dialog(name: String, title: SharedString, file: PathBuf, window: &mut Window, cx: &mut App) {
    window.open_alert_dialog(cx, move |dialog, _, _| {
        let (name, file) = (name.clone(), file.clone());
        dialog
            .title(format!("Remove the theme {title}?"))
            .description("Its file is deleted from the folder of Rens.")
            .button_props(DialogButtonProps::default().ok_text("Remove").ok_variant(ButtonVariant::Danger).show_cancel(true))
            .on_ok(move |_, window, cx| {
                match std::fs::remove_file(&file) {
                    Ok(()) => store(cx).update(cx, |store, cx| {
                        store.read_themes();
                        store.change(cx, |state| {
                            let p = &mut state.preferences;
                            for chosen in [&mut p.theme, &mut p.terminal_theme] {
                                if *chosen == name {
                                    chosen.clear();
                                }
                            }
                        });
                    }),
                    Err(error) => window.push_notification(Notification::error(format!("The theme cannot be removed: {error}")), cx),
                }
                true
            })
    });
}

impl Render for PreferencesPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let content = match self.tab {
            Tab::App => self.render_app(cx),
            Tab::Personalization => self.render_personalization(window, cx),
            Tab::Proxy => page("Proxy", cx).child(self.field(PROXY, false, cx)).child(
                section("Certificate Trust", cx)
                    .child(switch("trust-all", "Allow untrusted Certificate Authorities", preferences(cx).allow_untrusted_cas, |p, on| p.allow_untrusted_cas = on))
                    .child(div().text_size(px(12.)).text_color(p.text_color_secondary).child("Rens then accepts any certificate for its own downloads. Some company proxies need it. It does not change the connections to clusters and the ones of Helm.")),
            ),
            Tab::Kubernetes => self.render_kubernetes(cx),
            Tab::Editor => {
                let numbers = preferences(cx).editor_configuration.line_numbers != "off";
                let lines = ui::choice("Line numbers", vec!["On".into(), "Off".into()], usize::from(!numbers), |ix, _, cx| change(cx, |p| p.editor_configuration.line_numbers = if ix == 1 { "off" } else { "on" }.into()));
                page("Editor", cx).child(section("Line numbers", cx).child(div().flex().child(lines))).children([TAB_SIZE, EDITOR_SIZE].map(|ix| self.field(ix, false, cx))).child(self.font(0, cx)).child(
                    section("Preview", cx)
                        .child(div().h(px(280.)).rounded(px(3.)).overflow_hidden().bg(cx.global::<ActiveTheme>().editor_background).child(Editor::new(&self.sample).appearance(false).readonly(true).h(relative(1.)))),
                )
            }
            Tab::Terminal => self.render_terminal(cx),
        };
        let tabs = TABS.map(|(tab, title)| {
            let is_open = tab == self.tab;
            div()
                .id(title)
                .px(px(12.))
                .py(px(6.))
                .rounded(px(3.))
                .cursor_pointer()
                .role(Role::Tab)
                .aria_label(title)
                .text_color(if is_open { p.sidebar_active_color } else { p.text_color_primary })
                .when(is_open, |el| el.bg(p.blue))
                .on_click(cx.listener(move |this, _, window, cx| this.show(tab, window, cx)))
                .child(title)
                .test_support()
        });
        let menu = div().flex_none().w(px(220.)).h_full().bg(p.sidebar_background).p(px(16.)).flex().flex_col().gap(px(4.)).child(div().px(px(12.)).pb(px(8.)).text_size(px(12.)).text_color(p.text_color_secondary).child("PREFERENCES")).children(tabs);
        let close = div()
            .absolute()
            .top(px(20.))
            .right(px(24.))
            .flex()
            .flex_col()
            .items_center()
            .child(ui::icon_button("close-preferences", "close", "Close", ui::ICON, cx).on_click(cx.listener(|_, _, _, cx| cx.emit(Done))).test_support())
            .child(div().text_size(px(11.)).text_color(p.text_color_dimmed).child("ESC"));
        div()
            .relative()
            .size_full()
            .flex()
            .child(menu)
            .child(div().id("preferences").flex_1().min_w_0().h_full().overflow_y_scroll().track_scroll(&self.scroll).p(px(24.)).pr(px(80.)).child(content.mx_auto()))
            .child(close)
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AppContext as _, TestAppContext};
    use gpui_kit::component::select::SelectEvent;
    use gpui_kit::test::TestWindowExt as _;
    use rens_core::state::Preferences;

    use rens_core::theme::{ACCENTS, Color};

    use super::{EDITOR_SIZE, FIELDS, FOLDER, OWN_FONT, PODS, PROXY, PreferencesPage, Tab, font_choices, hex, hsla};

    #[test]
    fn an_accent_keeps_its_color() {
        assert!(ACCENTS.iter().all(|(_, color)| Color::parse(&hex(hsla(*color))) == Some(*color)));
    }

    #[test]
    fn the_current_font_is_always_a_choice() {
        let names = ["Menlo", "iosevka"].map(String::from);
        let rows = |current: &str| font_choices(&names, current);
        assert_eq!(rows(crate::theme::MONO), (vec![OWN_FONT.into(), "iosevka".into(), "Menlo".into()], 0));
        assert_eq!(rows("Menlo"), (vec![OWN_FONT.into(), "iosevka".into(), "Menlo".into()], 2));
        assert_eq!(rows("Arial"), (vec![OWN_FONT.into(), "Arial".into(), "iosevka".into(), "Menlo".into()], 1));
    }

    #[gpui_kit::test]
    fn a_button_changes_the_size_of_its_own_font(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (page, window) = crate::store::test_window(dir.path(), cx, PreferencesPage::new);
        for (tab, button, sizes) in [(Tab::Editor, "increment", (13., 12.)), (Tab::Terminal, "decrement", (13., 11.))] {
            cx.update_window(window.into(), |_, window, cx| {
                page.update(cx, |page, cx| page.show(tab, window, cx));
                window.render_frame(cx);
                window.click(button, cx);
            })
            .unwrap();
            cx.run_until_parked();
            assert_eq!(cx.update(|cx| (super::preferences(cx).editor_configuration.font_size, super::preferences(cx).terminal_config.font_size)), sizes);
        }
    }

    #[gpui_kit::test]
    fn a_chosen_font_is_saved(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (page, window) = crate::store::test_window(dir.path(), cx, PreferencesPage::new);
        let family = |cx: &mut TestAppContext| cx.update(|cx| super::preferences(cx).terminal_config.font_family.clone());
        for size in [10., 50.] {
            cx.update(|cx| super::change(cx, |p| (p.terminal_config.font_size, p.editor_configuration.font_size) = (size, size)));
            for tab in [Tab::Editor, Tab::Terminal] {
                cx.update_window(window.into(), |_, window, cx| {
                    page.update(cx, |page, cx| page.show(tab, window, cx));
                    window.render_frame(cx);
                })
                .unwrap();
                cx.run_until_parked();
            }
        }
        assert_eq!(family(cx), "");
        for (name, saved) in [("Menlo", "Menlo"), (OWN_FONT, "")] {
            let list = page.read_with(cx, |page, _| page.fonts[1].clone());
            list.update(cx, |_, cx| cx.emit(SelectEvent::Confirm(Some(name.into()))));
            cx.run_until_parked();
            assert_eq!(family(cx), saved);
        }
    }

    #[test]
    fn a_wrong_text_changes_nothing() {
        let mut p = Preferences::default();
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        for (ix, good, bad) in [(PROXY, "socks5://x:1", "x:1"), (PODS, "100", "101"), (EDITOR_SIZE, "14.5", "NaN"), (FOLDER, dir.path().to_str().unwrap(), missing.to_str().unwrap())] {
            let field = &FIELDS[ix];
            assert!((field.write)(&mut p, good), "{good}");
            assert!(!(field.write)(&mut p, bad), "{bad}");
            assert_eq!((field.read)(&p), good);
        }
    }
}
