//! The panel under the lists with terminals, logs and editors in tabs.

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::menu::{ContextMenuExt, DropdownMenu, PopupMenuItem};
use gpui_kit::prelude::*;
use gpui_kit::*;
use rens_core::connection::Kubeconfig;
use rens_core::cli::Cli;
use rens_core::cluster::Cluster;
use rens_core::{files, json::Json as _, menu};
use serde_json::Value;
use rens_core::http::set_proxy;
use rens_core::kubeconfig::Entry;
use rens_core::shell_env::{Env, shell_path};
use rens_core::state::{ClusterSettings, Preferences};

use crate::edit::{EditView, TabEvent, Unsaved};
use crate::forwards::Forwards;
use crate::logs::{LogView, Renamed};
use crate::store::store;
use crate::terminal::{Exited, Keep, Program, Terminal};
use crate::theme::pal;
use crate::ui::{self, px};

const HEIGHT: f32 = 300.;

/// The program of a tab when it is ready to start.
pub type Start = Task<Result<(Program, Keep), String>>;

/// The cluster of a dock.
#[derive(Clone)]
pub struct Link {
    pub cluster: Arc<Cluster>,
    pub entry: Entry,
}

type IsChanged = Box<dyn Fn(&App) -> bool>;

enum Body {
    Waiting(SharedString),
    Failed(SharedString),
    Terminal(Entity<Terminal>),
    View(AnyView, FocusHandle),
}

struct Tab {
    id: u64,
    /// A second request for the same key shows the open tab.
    key: Option<String>,
    title: SharedString,
    icon: &'static str,
    body: Body,
    /// What the ended program of a terminal leaves.
    note: Option<SharedString>,
    /// Whether the user would lose text. `None` for a tab without an editor.
    is_changed: Option<IsChanged>,
    _start: Task<()>,
    _events: Option<Subscription>,
}

pub struct Dock {
    /// `None` for terminals without a cluster.
    pub link: Option<Link>,
    pub forwards: Forwards,
    /// The tools, and what they were made of.
    cli: Option<(Arc<Kubeconfig>, ClusterSettings, Preferences, Arc<Cli>)>,
    tabs: Vec<Tab>,
    active: u64,
    next: u64,
    open: bool,
    full: bool,
    height: f32,
    /// The window was drawn with this tab, so its content has the focus.
    focused: u64,
    /// The menu of a tab was opened.
    tab_menu: bool,
    focus: FocusHandle,
    /// Asks what the user may remove. Another click starts it again.
    pub _removal: Task<()>,
}

pub fn drain_title(node: &str) -> String {
    format!("Drain: {node}")
}

struct ResizeDock;

/// The user wants to see a release of Helm.
pub struct ShowRelease {
    pub namespace: String,
    pub name: String,
}

impl EventEmitter<ShowRelease> for Dock {}

actions!(dock, [Minimize, CloseTab, NextTab, PreviousTab]);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("shift-escape", Minimize, Some("Dock")),
        KeyBinding::new(secondary!("w"), CloseTab, Some("Dock")),
        KeyBinding::new("ctrl-.", NextTab, Some("Dock")),
        KeyBinding::new("ctrl-,", PreviousTab, Some("Dock")),
    ]);
    // In a terminal Ctrl+W deletes a word.
    if cfg!(not(target_os = "macos")) {
        cx.bind_keys([KeyBinding::new("ctrl-shift-w", CloseTab, Some("Terminal"))]);
    }
}

#[derive(Clone, Copy)]
enum Close {
    One,
    All,
    Others,
    Left,
    Right,
}

impl Close {
    /// Whether the tab at `ix` closes when the user clicked the one at `at`.
    fn has(self, ix: usize, at: usize) -> bool {
        match self {
            Self::One => ix == at,
            Self::All => true,
            Self::Others => ix != at,
            Self::Left => ix < at,
            Self::Right => ix > at,
        }
    }
}

impl Tab {
    fn has_changes(&self, cx: &App) -> bool {
        self.is_changed.as_ref().is_some_and(|is_changed| is_changed(cx))
    }
}

impl Dock {
    pub fn new(link: Option<Link>, cx: &mut Context<Self>) -> Self {
        let height = link.as_ref().map(|l| store(cx).read(cx).view(&l.entry.id).dock_height).unwrap_or_default();
        let standalone = link.is_none();
        Self {
            link,
            forwards: Forwards::default(),
            tab_menu: false,
            cli: None,
            tabs: Vec::new(),
            active: 0,
            next: 1,
            open: standalone,
            full: standalone,
            height: if height < 100. { HEIGHT } else { height },
            focused: 0,
            focus: cx.focus_handle(),
            _removal: Task::ready(()),
        }
    }

    /// The cluster, and the namespace for an object without one.
    pub fn place(&self, cx: &App) -> Option<(Arc<Cluster>, String)> {
        let Link { entry, cluster } = self.link.as_ref()?;
        let own = store(cx).read(cx).settings(&entry.id).preferences.default_namespace;
        let own = own.trim();
        Some((cluster.clone(), if own.is_empty() { cluster.connection.namespace.clone() } else { own.to_owned() }))
    }

    /// The command line tools of the cluster. The first call writes their kubeconfig.
    pub fn cli(&self, cx: &mut Context<Self>) -> Task<Result<Arc<Cli>, String>> {
        let Some(Link { entry, cluster }) = self.link.clone() else { return Task::ready(Err("This terminal has no cluster.".into())) };
        let store = store(cx).read(cx);
        let (settings, preferences, env) = (store.settings(&entry.id), store.state.preferences.clone(), store.env());
        let (version, config) = (Some(cluster.version.clone()), cluster.connection.kubeconfig());
        // Another kubeconfig, path or proxy needs new tools. The old ones stay for the programs that use them.
        if let Some((.., cli)) = self.cli.as_ref().filter(|(c, s, p, _)| Arc::ptr_eq(c, &config) && *s == settings && *p == preferences) {
            return Task::ready(Ok(cli.clone()));
        }
        let loaded = crate::store::programs(version, settings.preferences.kubectl_path.clone(), cx);
        cx.spawn(async move |this, cx| {
            let loaded = loaded.await?;
            let env = env.await.map_err(|e| e.to_string())?;
            let made = cx.background_spawn(async move {
                let made = Cli::new(&config, &entry.path, &entry.context, &settings, &preferences, &env, &loaded);
                made.map(|cli| (config, settings, preferences, Arc::new(cli)))
            });
            let made = made.await.map_err(|e| e.to_string())?;
            let cli = made.3.clone();
            // Without the dock nobody needs to keep it.
            _ = this.update(cx, |this, _| this.cli = Some(made));
            Ok(cli)
        })
    }

    fn save_height(&self, cx: &mut Context<Self>) {
        if let Some(link) = &self.link {
            store(cx).update(cx, |store, cx| store.change_view(&link.entry.id, cx, |view| view.dock_height = self.height));
        }
    }

    fn add(&mut self, key: Option<String>, title: String, icon: &'static str, body: Body, cx: &mut Context<Self>) -> u64 {
        let id = self.next;
        self.next += 1;
        (self.active, self.open) = (id, true);
        cx.notify();
        self.tabs.push(Tab { id, key, title: title.into(), icon, body, note: None, is_changed: None, _start: Task::ready(()), _events: None });
        id
    }

    /// Shows the tab with this key, if it is open.
    pub fn show(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let Some(id) = self.tabs.iter().find(|t| t.key.as_deref() == Some(key)).map(|t| t.id) else { return false };
        (self.active, self.open) = (id, true);
        cx.notify();
        true
    }

    /// Opens a tab for a program. `stay` keeps the tab after a success too, so the user can read the output.
    fn drain(&self, node: &str) -> Option<u64> {
        let title = drain_title(node);
        self.tabs.iter().find(|t| t.title == title && t.note.is_none()).map(|t| t.id)
    }

    /// Whether the role of the user does not allow a change of this object.
    pub fn is_read_only(&self, object: &Value) -> bool {
        self.link.as_ref().is_some_and(|link| link.cluster.is_denied(&menu::Action::Edit, object))
    }

    /// The menu of an object. A node that is draining here gets another item.
    pub fn items(&self, object: &Value) -> Vec<menu::Item> {
        let mut items = menu::items(object);
        if object.str("/kind") == "Node" && self.drain(object.str("/metadata/name")).is_some() {
            let drain = items.iter_mut().filter(|i| i.action == menu::Action::Drain);
            drain.for_each(|i| (i.icon, i.title, i.action) = ("stop", "Stop draining", menu::Action::StopDrain));
        }
        if let Some(link) = &self.link {
            link.cluster.deny(&mut items, object);
        }
        items
    }

    pub fn stop_drain(&mut self, node: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.drain(node) {
            self.close(id, Close::One, window, cx);
        }
    }

    pub fn open_terminal(&mut self, title: String, note: &'static str, stay: bool, start: Start, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.add(None, title, "terminal", Body::Waiting(note.into()), cx);
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = start.await;
            // A closed tab drops this task, and the program does not start.
            _ = this.update_in(cx, |this, window, cx| {
                let opened = result.and_then(|(program, keep)| Terminal::open(program, keep, cx).map_err(|e| format!("The terminal cannot start: {e}")));
                let events = opened.as_ref().ok().map(|terminal| {
                    cx.subscribe_in(terminal, window, move |this, _, Exited(error), window, cx| match error {
                        None if !stay => this.close(id, Close::One, window, cx),
                        error => {
                            if let Some(tab) = this.tabs.iter_mut().find(|t| t.id == id) {
                                tab.note = Some(error.as_ref().map_or("The program finished.".into(), |e| format!("The program ended: {e}").into()));
                                cx.notify();
                            }
                        }
                    })
                });
                if let Some(tab) = this.tabs.iter_mut().find(|t| t.id == id) {
                    tab.body = match opened {
                        Ok(terminal) => Body::Terminal(terminal),
                        Err(error) => Body::Failed(error.into()),
                    };
                    tab._events = events;
                    // The content takes the focus in the next frame.
                    this.focused = 0;
                    cx.notify();
                }
            });
        });
        if let Some(tab) = self.tabs.last_mut() {
            tab._start = task;
        }
    }

    /// The shell of the user, for the cluster of this dock or without one.
    pub fn open_shell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        store(cx).update(cx, |store, cx| store.retry_env(cx));
        let store = store(cx).read(cx);
        let (own, env, proxy) = (store.state.preferences.shell.clone(), store.env(), store.state.preferences.https_proxy.clone());
        let folder = self.link.as_ref().map(|l| store.settings(&l.entry.id).preferences.terminal_cwd).unwrap_or_default();
        let start = if self.link.is_some() {
            let cli = self.cli(cx);
            cx.spawn(async move |_, cx| {
                let cli = cli.await?;
                cx.background_spawn(async move {
                    let path = shell_path(&own);
                    let (args, env) = cli.shell(&path).map_err(|e| e.to_string())?;
                    let folder = folder_of(&folder, &env);
                    Ok((Program { path, args, env, folder }, Keep { _files: Some(Box::new(cli)), hang_up: None }))
                })
                .await
            })
        } else {
            cx.spawn(async move |_, _| {
                let mut env = Env::clone(&*env.await.map_err(|e| e.to_string())?);
                set_proxy(&mut env, &proxy, None);
                let args = if cfg!(windows) { vec![] } else { vec!["-l".into()] };
                Ok((Program { path: shell_path(&own), args, folder: folder_of("", &env), env }, Keep::default()))
            })
        };
        let title = if self.link.is_some() { "Terminal".into() } else { format!("Terminal {}", self.next) };
        self.open_terminal(title, "Starting the shell ...", false, start, window, cx);
    }

    /// The page of the terminals always has one.
    pub fn want_shell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focused = 0;
        if self.tabs.is_empty() {
            self.open_shell(window, cx);
        }
    }

    /// Adds a tab with an editor of another module. The view closes it with a `TabEvent`.
    pub fn open_view<V: Render + Focusable + Unsaved + EventEmitter<TabEvent>>(&mut self, key: Option<String>, title: String, icon: &'static str, view: Entity<V>, window: &mut Window, cx: &mut Context<Self>) {
        let body = Body::View(view.clone().into(), view.focus_handle(cx));
        let id = self.add(key, title, icon, body, cx);
        let events = cx.subscribe_in(&view, window, move |this, _, event, window, cx| match event {
            TabEvent::Saved => this.close(id, Close::One, window, cx),
            TabEvent::Cancelled => this.ask_close(id, Close::One, window, cx),
        });
        if let Some(tab) = self.tabs.last_mut() {
            // The tab keeps the view, so it is there as long as this.
            tab.is_changed = Some(Box::new(move |cx| view.read(cx).is_changed(cx)));
            tab._events = Some(events);
        }
    }

    pub fn open_logs(&mut self, title: String, view: Entity<LogView>, cx: &mut Context<Self>) {
        let body = Body::View(view.clone().into(), view.focus_handle(cx));
        let id = self.add(None, title, "subject", body, cx);
        let events = cx.subscribe(&view, move |this, _, Renamed(title), cx| {
            if let Some(tab) = this.tabs.iter_mut().find(|t| t.id == id) {
                tab.title = title.clone();
                cx.notify();
            }
        });
        if let Some(tab) = self.tabs.last_mut() {
            tab._events = Some(events);
        }
    }

    /// The titles of the tabs with text that is not saved.
    pub fn unsaved(&self, cx: &App) -> Vec<String> {
        self.tabs.iter().filter(|t| t.has_changes(cx)).map(|t| t.title.to_string()).collect()
    }

    /// Closes tabs because the user wants it. Text that is not saved needs a question first.
    fn ask_close(&mut self, id: u64, which: Close, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.tabs.iter().position(|t| t.id == id) else { return };
        let lost: Vec<_> = self.tabs.iter().enumerate().filter(|(ix, tab)| which.has(*ix, at) && tab.has_changes(cx)).map(|(_, tab)| tab.title.to_string()).collect();
        if lost.is_empty() {
            return self.close(id, which, window, cx);
        }
        let this = cx.entity().downgrade();
        // The cluster can be disconnected while the dialog is open.
        ui::ask_discard(format!("The text is not saved: {}", lost.join(", ")), window, cx, move |window, cx| _ = this.update(cx, |this, cx| this.close(id, which, window, cx)));
    }

    fn close(&mut self, id: u64, which: Close, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.tabs.iter().position(|t| t.id == id) else { return };
        let active = self.tabs.iter().position(|t| t.id == self.active).unwrap_or(at);
        let mut ix = 0;
        // A terminal stops its program when the tab drops it.
        self.tabs.retain(|_| {
            ix += 1;
            !which.has(ix - 1, at)
        });
        if !self.tabs.iter().any(|t| t.id == self.active) {
            // The tab that takes the place of the closed one, or the last one.
            let next = if matches!(which, Close::One) { self.tabs.get(active).or(self.tabs.last()) } else { self.tabs.iter().find(|t| t.id == id) };
            self.active = next.map_or(0, |t| t.id);
        }
        if self.tabs.is_empty() {
            self.full = self.link.is_none();
            self.open = self.link.is_none();
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let count = self.tabs.len();
        let Some(at) = self.tabs.iter().position(|t| t.id == self.active) else { return };
        let to = if forward { (at + 1) % count } else { (at + count - 1) % count };
        self.active = self.tabs.get(to).map_or(0, |t| t.id);
        cx.notify();
    }

    fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open = !self.open;
        if self.open {
            self.focused = 0;
        } else {
            self.full = false;
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    pub fn is_full(&self) -> bool {
        self.open && self.full
    }

    /// Ends all programs, because the app quits.
    pub fn stop(&mut self) {
        self.tabs.clear();
        self.cli = None;
        self.forwards = Forwards::default();
    }

    fn render_tab(&self, tab: &Tab, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let p = pal(cx);
        let (id, active, only) = (tab.id, self.open && tab.id == self.active, self.tabs.len() < 2);
        let at = self.tabs.iter().position(|t| t.id == id).unwrap_or_default();
        let last = at + 1 == self.tabs.len();
        let (hover, accent) = (p.dock_tab_active_background, p.text_color_accent);
        let this = cx.entity().downgrade();
        let tip = tab.title.clone();
        div()
            .id(("dock-tab", id))
            .flex()
            .flex_1()
            .items_center()
            .gap(px(8.))
            .h(px(32.))
            .min_w(px(120.))
            .max_w(px(320.))
            .px(px(8.))
            .cursor_pointer()
            .border_r_1()
            .border_color(p.dock_tab_border_color)
            .when(active, |el| el.bg(p.dock_tab_active_background).text_color(accent))
            .hover(move |s| s.bg(hover).text_color(accent))
            .role(Role::Tab)
            .aria_label(tab.title.clone())
            // The tooltip would cover the menu, so it waits until the mouse comes back.
            .when(!self.tab_menu, |el| el.tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(|this, _, _, cx| {
                this.tab_menu = true;
                cx.notify();
            }))
            .on_hover(cx.listener(|this, over, _, cx| {
                if *over && this.tab_menu {
                    this.tab_menu = false;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                (this.active, this.open, this.focused) = (id, true, 0);
                cx.notify();
            }))
            .on_mouse_down(MouseButton::Middle, cx.listener(move |this, _, window, cx| this.ask_close(id, Close::One, window, cx)))
            .relative()
            .when(active, |el| el.child(div().absolute().left_0().bottom_0().w_full().h(px(1.)).bg(p.primary)))
            .child(ui::glyph(tab.icon, ui::ICON_SMALLEST))
            .child(div().flex_1().min_w_0().truncate().child(tab.title.clone()))
            .child(
                ui::icon_button(("close-dock-tab", id), "close", "Close tab", ui::ICON_SMALLEST, cx)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.ask_close(id, Close::One, window, cx);
                    }))
                    .test_support(),
            )
            .test_support()
            .context_menu(move |mut menu, _, _| {
                let entries = [
                    ("Close", Close::One, false),
                    ("Close all tabs", Close::All, only),
                    ("Close other tabs", Close::Others, only),
                    ("Close tabs to the left", Close::Left, at == 0),
                    ("Close tabs to the right", Close::Right, last),
                ];
                for (title, which, disabled) in entries {
                    let this = this.clone();
                    menu = menu.item(PopupMenuItem::new(title).disabled(disabled).on_click(move |_, window, cx| {
                        // The cluster can be disconnected while the menu is open.
                        _ = this.update(cx, |dock, cx| dock.ask_close(id, which, window, cx));
                    }));
                }
                menu
            })
    }

    fn render_add(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.link.is_none() {
            let button = ui::icon_button("new-terminal", "add", "New terminal", ui::ICON_SMALL, cx);
            return button.on_click(cx.listener(|this, _, window, cx| this.open_shell(window, cx))).test_support().into_any_element();
        }
        let this = cx.entity().downgrade();
        Button::new("new-tab")
            .ghost()
            .compact()
            .accessibility_label("New tab")
            .child(ui::material("add", ui::ICON_SMALL))
            .dropdown_menu(move |menu, _, _| {
                let (shell, create) = (this.clone(), this.clone());
                menu.item(ui::menu_item("terminal", "Terminal session").on_click(move |_, window, cx| _ = shell.update(cx, |dock, cx| dock.open_shell(window, cx))))
                    .item(ui::menu_item("create", "Create resource").on_click(move |_, window, cx| _ = create.update(cx, |dock, cx| dock.create(window, cx))))
            })
            .into_any_element()
    }

    /// Opens a tab for new objects.
    pub fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dock = cx.entity().downgrade();
        let view = cx.new(|cx| EditView::create(dock, window, cx));
        self.open_view(None, "Create resource".into(), "edit", view, window, cx);
    }
}

/// A folder that does not exist would stop the program.
fn folder_of(own: &str, env: &Env) -> PathBuf {
    let folder = Some(files::expand(own.trim())).filter(|f| !own.trim().is_empty() && f.is_dir());
    folder.or_else(|| env.get("HOME").map(PathBuf::from)).filter(|f| f.is_dir()).unwrap_or_else(files::home)
}

impl Render for Dock {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let tab = self.tabs.iter().find(|t| t.id == self.active).filter(|_| self.open);
        if let Some(tab) = tab
            && self.focused != tab.id
        {
            self.focused = tab.id;
            match &tab.body {
                Body::Terminal(terminal) => window.focus(&terminal.focus_handle(cx), cx),
                Body::View(_, focus) => window.focus(focus, cx),
                Body::Waiting(_) | Body::Failed(_) => window.focus(&self.focus, cx),
            }
        }
        let note = |text: SharedString, color: Hsla| div().size_full().p(px(16.)).text_color(color).child(text).into_any_element();
        let content = tab.map(|tab| {
            let body = match &tab.body {
                Body::Waiting(text) => note(text.clone(), p.text_color_secondary),
                Body::Failed(text) => note(text.clone(), p.color_error),
                Body::Terminal(terminal) => terminal.clone().into_any_element(),
                Body::View(view, _) => view.clone().into_any_element(),
            };
            let end = tab.note.clone().map(|n| div().flex_none().px(px(16.)).py(px(4.)).text_color(p.text_color_secondary).child(n));
            div().flex().flex_col().flex_1().min_h_0().bg(p.dock_info_background).child(div().flex_1().min_h_0().child(body)).children(end)
        });
        let (open, full, any) = (self.open, self.full, !self.tabs.is_empty());
        let blue = p.blue;
        let toolbar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .h(px(32.))
            .when(self.link.is_some() && any, |el| {
                let (size, size_tip) = if full { ("fullscreen_exit", "Exit full size mode") } else { ("fullscreen", "Fit to window") };
                let (arrow, arrow_tip) = if open { ("keyboard_arrow_down", "Minimize") } else { ("keyboard_arrow_up", "Open") };
                el.child(
                    ui::icon_button("dock-size", size, size_tip, ui::ICON_SMALL, cx)
                        .on_click(cx.listener(|this, _, _, cx| {
                            (this.full, this.open) = (!this.full, true);
                            cx.notify();
                        }))
                        .test_support(),
                )
                .child(ui::icon_button("dock-toggle", arrow, arrow_tip, ui::ICON_SMALL, cx).on_click(cx.listener(|this, _, window, cx| this.toggle(window, cx))).test_support())
            });
        let tabs: Vec<_> = self.tabs.iter().map(|tab| self.render_tab(tab, cx)).collect();
        div()
            .key_context("Dock")
            .track_focus(&self.focus)
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .when(open && any, |el| if full { el.h_full() } else { el.h(px(self.height)).max_h(relative(0.85)) })
            .bg(p.dock_head_background)
            .on_action(cx.listener(|this, _: &Minimize, window, cx| {
                if this.link.is_some() && this.open {
                    this.toggle(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| this.ask_close(this.active, Close::One, window, cx)))
            .on_action(cx.listener(|this, _: &NextTab, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &PreviousTab, _, cx| this.step(false, cx)))
            .on_drag_move(cx.listener(|this, event: &DragMoveEvent<ResizeDock>, _, cx| {
                this.height = ui::unzoomed(event.bounds.bottom() - event.event.position.y).max(100.);
                cx.notify();
            }))
            .on_drop(cx.listener(|this, _: &ResizeDock, _, cx| this.save_height(cx)))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .px(px(16.))
                    .gap(px(8.))
                    .border_t_1()
                    .border_color(p.border_color)
                    .child(div().flex().min_w_0().overflow_hidden().children(tabs))
                    .child(self.render_add(cx))
                    .child(div().flex_1())
                    .child(toolbar),
            )
            .children(content)
            .when(open && any && !full, |el| {
                el.child(
                    div()
                        .id("dock-edge")
                        .absolute()
                        .top_0()
                        .left_0()
                        .w_full()
                        .h(px(4.))
                        .cursor_row_resize()
                        .hover(move |s| s.bg(blue))
                        .on_drag(ResizeDock, |_, _, _, cx| cx.new(|_| Empty)),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AppContext, TestAppContext, test::TestWindowExt};
    use super::Dock;

    #[gpui_kit::test]
    fn a_tab_with_new_text_asks_before_it_closes(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let (dock, window) = crate::store::test_window(profile.path(), cx, |_, cx| Dock::new(None, cx));
        let mut step = |act: &mut dyn FnMut(&mut gpui_kit::Window, &mut gpui_kit::App)| {
            cx.update_window(window.into(), |_, window, cx| {
                window.render_frame(cx);
                act(window, cx);
            }).unwrap();
            cx.run_until_parked();
            cx.update(|cx| dock.read(cx).tabs.len())
        };
        // Nothing is lost here, so there is no question.
        step(&mut |window, cx| dock.update(cx, |dock, cx| dock.create(window, cx)));
        assert_eq!(step(&mut |window, cx| window.click("edit-cancel", cx)), 0);

        step(&mut |window, cx| dock.update(cx, |dock, cx| dock.create(window, cx)));
        step(&mut |_, _| ());
        step(&mut |window, cx| window.input("kind: Pod", cx));
        assert_eq!(step(&mut |window, cx| window.click("edit-cancel", cx)), 1);
        assert_eq!(step(&mut |window, cx| window.click("cancel", cx)), 1);
        // The button of the tab asks the same.
        assert_eq!(step(&mut |window, cx| dock.update(cx, |dock, cx| dock.ask_close(dock.active, super::Close::All, window, cx))), 1);
        assert_eq!(step(&mut |window, cx| window.click("ok", cx)), 0);
    }
    #[gpui_kit::test]
    fn enter_does_not_confirm_a_dangerous_action(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let (dock, window) = crate::store::test_window(profile.path(), cx, |_, cx| Dock::new(None, cx));
        let done = std::rc::Rc::new(std::cell::Cell::new(0));
        for (ok, count) in [("Restart", 0), ("Apply", 0), ("Resume", 1)] {
            let told = done.clone();
            cx.update_window(window.into(), |_, window, cx| {
                window.render_frame(cx);
                dock.update(cx, |dock, cx| dock.confirm("Sure?".into(), ok, window, cx, move |_, _, _| told.set(told.get() + 1)));
                window.render_frame(cx);
            }).unwrap();
            // A dialog takes no answer before its first frame is done.
            cx.run_until_parked();
            cx.update_window(window.into(), |_, window, cx| {
                window.render_frame(cx);
                window.press("enter", cx);
            }).unwrap();
            cx.run_until_parked();
            assert_eq!(done.get(), count, "{ok}");
        }
    }
}
