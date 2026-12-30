//! The active Freelens theme as GPUI colours, and its projection onto GPUI Kit components.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::{Theme as KitTheme, ThemeMode};
use gpui_kit::*;
use rens_core::model::Tone;
use rens_core::state::Preferences;
use rens_core::theme::{Color, Palette, TerminalPalette, Theme, Variant};

use crate::store::store;
use crate::ui::{self, px};

/// The font of the editors and of the terminal, if the settings name no other one.
pub const MONO: &str = "RobotoMono Nerd Font";

/// The installed font for a name from the settings. Freelens has short names, such as `RobotoMono`.
/// GPUI takes a font with characters of different widths when it does not know the name.
pub fn mono(name: &str, cx: &App) -> SharedString {
    let system = cx.text_system();
    let missing = system.resolve_font(&font("rens: no such font"));
    let names = [name.to_owned(), format!("{name} Nerd Font"), format!("{name} Mono")];
    let found = names.into_iter().find(|n| !name.is_empty() && system.resolve_font(&font(n.clone())) != missing);
    found.map_or_else(|| MONO.into(), Into::into)
}

/// The names of the installed font families with characters of one width, without the one of Rens.
pub fn mono_fonts(cx: &App) -> Task<Vec<String>> {
    let system = cx.text_system().clone();
    #[cfg(target_os = "macos")]
    let flagged = flagged();
    cx.background_spawn(async move {
        let missing = system.resolve_font(&font("rens: no such font"));
        let is_mono = |name: &str| {
            let id = system.resolve_font(&font(name.to_owned()));
            let width = |c| system.advance(id, px(100.), c).map(|size| f32::from(size.width));
            id != missing && matches!((width('i'), width('W'), width('0')), (Ok(i), Ok(w), Ok(zero)) if zero > 0. && (i - w).abs() < 0.5 && (i - zero).abs() < 0.5)
        };
        let mut names = system.all_font_names();
        names.retain(|name| name != MONO && !name.starts_with('.'));
        // GPUI keeps each font that it measures in memory, and macOS has hundreds. So macOS names the fonts, and only the ones that it can miss are measured.
        // shortcut: macOS does not mark each such font, and one with an unusual name is not in the list. Measure all fonts when somebody misses one.
        #[cfg(target_os = "macos")]
        names.retain(|name| flagged.contains(name) || ["mono", "code", "nerd", "fixed", "term", "consol"].iter().any(|part| name.to_lowercase().contains(part)) && is_mono(name));
        #[cfg(not(target_os = "macos"))]
        names.retain(|name| is_mono(name));
        names
    })
}

/// The families that macOS knows as fonts with characters of one width.
#[cfg(target_os = "macos")]
fn flagged() -> std::collections::HashSet<String> {
    use objc2_app_kit::{NSFont, NSFontManager, NSFontTraitMask};
    let Some(main) = objc2::MainThreadMarker::new() else { return Default::default() };
    let fonts = NSFontManager::sharedFontManager(main).availableFontNamesWithTraits(NSFontTraitMask::FixedPitchFontMask);
    fonts.into_iter().flatten().filter_map(|name| Some(NSFont::fontWithName_size(&name, 12.)?.familyName()?.to_string())).collect()
}

pub struct ActiveTheme {
    colors: Rc<Palette<Hsla>>,
    pub terminal: TerminalPalette<Hsla>,
    pub editor_background: Hsla,
}

impl Global for ActiveTheme {}

pub fn hsla(color: Color) -> Hsla {
    rgba(color.0).into()
}

/// The palette of the active theme.
pub fn pal(cx: &App) -> Rc<Palette<Hsla>> {
    cx.global::<ActiveTheme>().colors.clone()
}

pub fn tone(tone: Tone, cx: &App) -> Hsla {
    let p = pal(cx);
    match tone {
        Tone::Plain => p.text_color_primary,
        Tone::Ok => p.color_ok,
        Tone::Success => p.color_success,
        Tone::Info => p.color_info,
        Tone::Warning => p.color_warning,
        Tone::Error => p.color_error,
        Tone::SoftError => p.color_soft_error,
        Tone::Vague => p.color_vague,
        Tone::Terminated => p.color_terminated,
        Tone::Hex(rgb) => rgba(rgb << 8 | 0xff).into(),
    }
}

/// Applies the theme of the preferences. A name that is not known gives the default theme.
/// `accent` belongs to the open cluster. It is empty when the one of the preferences counts.
pub fn load(preferences: &Preferences, accent: &str, cx: &mut App) -> rens_core::Result<()> {
    let dark = match preferences.theme_variant.as_str() {
        "dark" => true,
        "light" => false,
        _ => matches!(cx.window_appearance(), WindowAppearance::Dark | WindowAppearance::VibrantDark),
    };
    ui::set_zoom(preferences.zoom());
    let themes = store(cx).read(cx).themes();
    let Some(source) = themes.find(&preferences.theme) else { return Ok(()) };
    let mut variant = if dark { Variant::Dark } else { Variant::Light };
    if let [only] = source.variants()[..] {
        variant = only;
    }
    let own = if variant == Variant::Dark { &preferences.accent_color_dark } else { &preferences.accent_color_light };
    let mut theme = source.resolve(variant, Color::parse(accent).or_else(|| Color::parse(own)))?;
    if let Some((other, _)) = themes.all.iter().find(|(t, _)| t.name == preferences.terminal_theme) {
        let variant = if preferences.terminal_theme_variant == "light" { Variant::Light } else { Variant::Dark };
        theme.terminal = other.resolve(variant, None)?.terminal;
    }
    apply(theme, preferences, cx);
    Ok(())
}

fn apply(theme: Theme, preferences: &Preferences, cx: &mut App) {
    let editor = preferences.editor_configuration.clone();
    let mode = if theme.variant == Variant::Dark { ThemeMode::Dark } else { ThemeMode::Light };
    KitTheme::change(mode, None, cx);
    let (editor_bg, editor_fg) = (hsla(theme.editor_background), hsla(theme.editor_foreground));
    let p = theme.colors.map(hsla);
    let family = mono(&editor.font_family, cx);
    KitTheme::update(cx, |kit| {
        kit.font_family = "Roboto".into();
        kit.mono_font_family = family;
        kit.font_size = px(14.);
        kit.mono_font_size = px(editor.font_size.clamp(6., 60.));
        kit.radius = px(3.);
        kit.radius_lg = px(3.);
        let c = &mut kit.colors;
        c.background = p.content_color;
        c.foreground = p.text_color_primary;
        c.border = p.border_faint_color;
        c.input = p.input_control_border;
        c.primary = p.button_primary_background;
        c.primary_hover = p.button_primary_background.opacity(0.9);
        c.primary_active = p.button_primary_background.opacity(0.8);
        c.primary_foreground = p.text_color_on_primary;
        c.button_primary = c.primary;
        c.button_primary_hover = c.primary_hover;
        c.button_primary_active = c.primary_active;
        c.button_primary_foreground = c.primary_foreground;
        c.accent = p.menu_active_background;
        c.accent_foreground = p.text_color_on_primary;
        c.muted = p.layout_background;
        c.muted_foreground = p.text_color_dimmed;
        c.popover = p.content_color;
        c.popover_foreground = p.text_color_primary;
        c.link = p.primary;
        c.link_hover = p.text_color_accent;
        c.ring = p.primary;
        c.caret = p.text_color_accent;
        c.danger = p.color_error;
        c.success = p.color_success;
        c.warning = p.color_warning;
        c.info = p.color_info;
        c.scrollbar_thumb = p.scroll_bar_color;
        c.scrollbar_thumb_hover = p.scroll_bar_color;
        c.selection = p.primary.opacity(0.35);
        c.tab_bar = p.layout_tabs_background;
        c.slider_bar = p.primary;
        c.slider_thumb = p.text_color_accent;
        c.switch_thumb = white();
        let style = &mut Arc::make_mut(&mut kit.highlight_theme).style;
        style.editor_background = Some(editor_bg);
        style.editor_foreground = Some(editor_fg);
    });
    cx.set_global(ActiveTheme { colors: Rc::new(p), terminal: theme.terminal.map(hsla), editor_background: editor_bg });
}
