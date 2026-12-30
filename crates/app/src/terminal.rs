//! A terminal in a tab: a program in a pseudo-terminal, drawn as a grid of cells.

use std::any::Any;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::{Range, RangeInclusive};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use alacritty_terminal::Term;
use alacritty_terminal::event::{Event as TermEvent, EventListener, VoidListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point as CellPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::{Flags, Hyperlink};
use alacritty_terminal::term::{Config, Osc52, TermMode};
use alacritty_terminal::tty::{self, Options, Shell};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Processor, Rgb};
use futures::StreamExt;
use futures::channel::mpsc;
use gpui_kit::component::input::{Copy, Paste};
use gpui_kit::*;
use rens_core::shell_env::Env;
use rens_core::theme::TerminalPalette;

use crate::store::store;
use crate::theme::{self, ActiveTheme};
use crate::ui::px;

/// Freelens has 50,000 lines. Here a line needs up to 24 bytes for each column, so that would be 240 MB for a wide terminal.
const HISTORY: usize = 10_000;
const PADDING: f32 = 8.;
/// How many frames in a row can show the old cells.
const MISSES: u8 = 3;
/// How often the text moves by one line while a selection is held above or below it.
const SCROLL: Duration = Duration::from_millis(40);
/// A line without an end, such as a minified file, is searched for a link only this far.
const LINK_LINES: i32 = 20;

/// What runs in the terminal.
pub struct Program {
    pub path: String,
    pub args: Vec<String>,
    pub env: Env,
    pub folder: std::path::PathBuf,
}

/// Ends what runs in the cluster. Gets the process id if a shell in a container told it in its title.
pub type HangUp = Box<dyn FnOnce(Option<u32>) + Send>;

/// What belongs to a program and ends with it.
#[derive(Default)]
pub struct Keep {
    /// Such as its kubeconfig.
    pub _files: Option<Box<dyn Any + Send>>,
    pub hang_up: Option<HangUp>,
}

/// The program ended, with the text of its status when that is not a success.
pub struct Exited(pub Option<String>);

pub struct Terminal {
    term: Arc<FairMutex<Term<Proxy>>>,
    sender: EventLoopSender,
    focus: FocusHandle,
    size: Rc<Cell<Grid>>,
    screen: Rc<RefCell<Screen>>,
    selecting: bool,
    /// Scrolls while the pointer is above or below the text with a selection.
    scroller: Option<Task<()>>,
    /// The program knows that this button is down, so it must learn that it is up.
    pressed: Option<MouseButton>,
    /// The last cell that the program knows.
    reported: Option<CellPoint>,
    pointer: Point<Pixels>,
    /// The link under the pointer while the key that opens it is down.
    link: Option<Link>,
    /// What an input method has not finished yet.
    marked: String,
    focused: bool,
    /// Comes with the first frame, because it needs the window.
    focus_events: Vec<Subscription>,
    /// The part of a line that the wheel has moved so far.
    wheel: f32,
    ended: bool,
    keep: Keep,
    pid: Option<u32>,
    _events: Task<()>,
}

impl EventEmitter<Exited> for Terminal {}

#[derive(Clone, Debug, PartialEq)]
struct Link {
    url: String,
    cells: RangeInclusive<CellPoint>,
}

/// The place and the size of the grid on the screen.
#[derive(Clone, Copy, Default, PartialEq)]
struct Grid {
    origin: Point<Pixels>,
    cell: Size<Pixels>,
    columns: usize,
    lines: usize,
}

impl Dimensions for Grid {
    fn total_lines(&self) -> usize {
        self.lines
    }

    fn screen_lines(&self) -> usize {
        self.lines
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

impl Grid {
    fn window(&self) -> WindowSize {
        WindowSize {
            num_lines: self.lines as u16,
            num_cols: self.columns as u16,
            cell_width: f32::from(self.cell.width) as u16,
            cell_height: f32::from(self.cell.height) as u16,
        }
    }

    /// The cell under a point of the window, and the half of it.
    fn at(&self, position: Point<Pixels>, offset: usize) -> (CellPoint, Side) {
        let x = ((position.x - self.origin.x) / self.cell.width).max(0.);
        let y = ((position.y - self.origin.y) / self.cell.height).max(0.);
        let column = (x as usize).min(self.columns.saturating_sub(1));
        let line = (y as usize).min(self.lines.saturating_sub(1));
        let side = if x - column as f32 > 0.5 { Side::Right } else { Side::Left };
        (CellPoint::new(Line(line as i32 - offset as i32), Column(column)), side)
    }
}

/// Takes the events of the emulator to the thread that draws.
#[derive(Clone)]
struct Proxy {
    events: mpsc::UnboundedSender<TermEvent>,
    /// A wake-up is on its way. More of them say nothing new.
    awake: Arc<AtomicBool>,
}

impl EventListener for Proxy {
    fn send_event(&self, event: TermEvent) {
        if matches!(event, TermEvent::Wakeup) && self.awake.swap(true, Ordering::AcqRel) {
            return;
        }
        // The tab can be closed before the program ends.
        _ = self.events.unbounded_send(event);
    }
}

impl Terminal {
    pub fn open(program: Program, keep: Keep, cx: &mut App) -> std::io::Result<Entity<Self>> {
        let mut env: HashMap<_, _> = program.env.into_iter().collect();
        env.insert("TERM".into(), "xterm-256color".into());
        env.insert("COLORTERM".into(), "truecolor".into());
        env.insert("TERM_PROGRAM".into(), "rens".into());
        env.entry("LANG".into()).or_insert_with(|| "en_US.UTF-8".into());
        let options = Options {
            shell: Some(Shell::new(program.path, program.args)),
            working_directory: Some(program.folder),
            drain_on_exit: true,
            env,
            #[cfg(windows)]
            escape_args: true,
        };
        // The first frame sets the real size.
        let size = Grid { cell: size(px(8.), px(16.)), columns: 80, lines: 24, ..Default::default() };
        let (events, mut received) = mpsc::unbounded();
        let awake = Arc::new(AtomicBool::new(false));
        let proxy = Proxy { events, awake: awake.clone() };
        // A program in a container must not write to the clipboard of this computer.
        let config = Config { scrolling_history: HISTORY, osc52: Osc52::Disabled, ..Default::default() };
        let term = Arc::new(FairMutex::new(Term::new(config, &size, proxy.clone())));
        let pty = tty::new(&options, size.window(), 0)?;
        let event_loop = EventLoop::new(term.clone(), proxy, pty, true, false)?;
        let sender = event_loop.channel();
        event_loop.spawn();
        Ok(cx.new(|cx| {
            let _events = cx.spawn(async move |this: WeakEntity<Self>, cx| {
                while let Some(event) = received.next().await {
                    if matches!(event, TermEvent::Wakeup) {
                        awake.store(false, Ordering::Release);
                    }
                    if this.update(cx, |this, cx| this.on_event(event, cx)).is_err() {
                        return;
                    }
                }
            });
            Self {
                term,
                sender,
                focus: cx.focus_handle(),
                size: Rc::new(Cell::new(size)),
                screen: Rc::default(),
                selecting: false,
                scroller: None,
                pressed: None,
                reported: None,
                pointer: Point::default(),
                link: None,
                marked: String::new(),
                focused: false,
                focus_events: Vec::new(),
                wheel: 0.,
                ended: false,
                keep,
                pid: None,
                _events,
            }
        }))
    }

    fn on_event(&mut self, event: TermEvent, cx: &mut Context<Self>) {
        match event {
            TermEvent::Wakeup | TermEvent::MouseCursorDirty | TermEvent::CursorBlinkingChange => cx.notify(),
            TermEvent::PtyWrite(text) => self.send(text.into_bytes()),
            TermEvent::ColorRequest(index, reply) => {
                let color = indexed(index, &cx.global::<ActiveTheme>().terminal);
                let rgb = color.to_rgb();
                let byte = |x: f32| (x * 255.).round() as u8;
                self.send(reply(Rgb { r: byte(rgb.r), g: byte(rgb.g), b: byte(rgb.b) }).into_bytes());
            }
            TermEvent::ChildExit(status) => {
                self.ended = true;
                // A shell that told its process id has ended itself. An attached program can also have lost the connection, so `stop` still ends the debug container.
                let hang_up = self.keep.hang_up.take().filter(|_| self.pid.is_none());
                self.keep = Keep { hang_up, ..Keep::default() };
                cx.emit(Exited((!status.success()).then(|| status.to_string())));
                cx.notify();
            }
            TermEvent::Title(title) if self.pid.is_none() => self.pid = rens_core::menu::shell_pid(&title),
            // The rest is about the bell and a clipboard that programs may not use.
            _ => {}
        }
    }

    fn send(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        let bytes = bytes.into();
        if !bytes.is_empty() && !self.ended {
            // It fails only after the program ended.
            _ = self.sender.send(Msg::Input(bytes));
        }
    }

    /// Ends the program. The tab is closed or the app quits.
    pub fn stop(&mut self) {
        // It fails only when the program has ended.
        _ = self.sender.send(Msg::Shutdown);
        self.ended = true;
        let keep = std::mem::take(&mut self.keep);
        if let Some(hang_up) = keep.hang_up {
            hang_up(self.pid);
        }
    }

    fn copy(&self, cx: &mut Context<Self>) {
        // The emulator must not wait for the clipboard.
        let text = self.term.lock().selection_to_string().filter(|t| !t.is_empty());
        if let Some(text) = text {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.paste_text(&text, cx);
        }
    }

    fn paste_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let bracketed = self.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
        self.type_bytes(pasted(text, bracketed), cx);
    }

    fn type_bytes(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        let mut term = self.term.lock();
        term.selection = None;
        term.scroll_display(Scroll::Bottom);
        drop(term);
        self.send(bytes);
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        // AltGr on Windows is Ctrl+Alt, and it writes a character.
        if event.prefer_character_input {
            return;
        }
        let key = &event.keystroke;
        if key.modifiers.platform && !key.modifiers.control && !key.modifiers.alt {
            match key.key.as_str() {
                "c" => self.copy(cx),
                "v" => self.paste(cx),
                "k" => {
                    // As ⌘K in the terminals of macOS: the history goes and the shell draws its prompt again.
                    self.term.lock().grid_mut().clear_history();
                    self.send(b"\x0c".as_slice());
                }
                "a" => {
                    let mut term = self.term.lock();
                    let mut selection = Selection::new(SelectionType::Simple, CellPoint::new(term.topmost_line(), Column(0)), Side::Left);
                    selection.update(CellPoint::new(term.bottommost_line(), term.last_column()), Side::Right);
                    term.selection = Some(selection);
                }
                _ => {
                    let mode = *self.term.lock().mode();
                    // Another part of the app can know this shortcut.
                    let Some(bytes) = key_bytes(key, mode) else { return };
                    self.send(bytes);
                }
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }
        let mode = *self.term.lock().mode();
        if let Some(scroll) = scroll_of(key).filter(|_| !mode.contains(TermMode::ALT_SCREEN)) {
            self.term.lock().scroll_display(scroll);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if let Some(bytes) = key_bytes(key, mode) {
            self.type_bytes(bytes, cx);
            cx.stop_propagation();
        }
    }

    /// Tells the program about the mouse. Says no if the program does not want that, or if Shift keeps the mouse for the terminal.
    fn report(&mut self, button: Option<MouseButton>, act: Mouse, position: Point<Pixels>, modifiers: Modifiers) -> bool {
        let mode = *self.term.lock().mode();
        // A button that the program saw going down goes up for it too.
        let is_end = act == Mouse::Up && self.pressed.is_some();
        if self.ended || !mode.intersects(TermMode::MOUSE_MODE) || modifiers.shift && !is_end {
            return false;
        }
        let cell = self.size.get().at(position, 0).0;
        let is_told = act != Mouse::Move || mode.contains(TermMode::MOUSE_MOTION) || mode.contains(TermMode::MOUSE_DRAG) && button.is_some();
        if is_told && (act != Mouse::Move || self.reported != Some(cell)) {
            self.reported = Some(cell);
            self.send(mouse_bytes(mode, button, act, cell, modifiers).unwrap_or_default());
        }
        true
    }

    fn on_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        self.pointer = event.position;
        if event.button == MouseButton::Left && event.modifiers.secondary(cx) {
            self.find_link(event.modifiers, cx);
            if let Some(link) = &self.link {
                cx.open_url(&link.url);
                return;
            }
        }
        if self.report(Some(event.button), Mouse::Down, event.position, event.modifiers) {
            self.pressed = Some(event.button);
            self.term.lock().selection = None;
            return cx.notify();
        }
        match event.button {
            MouseButton::Right if copies_on_select(cx) => return self.paste(cx),
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            MouseButton::Middle => {
                if let Some(text) = cx.read_from_primary().and_then(|item| item.text()) {
                    self.paste_text(&text, cx);
                }
                return;
            }
            MouseButton::Left => {}
            _ => return,
        }
        let mut term = self.term.lock();
        let (point, side) = self.size.get().at(event.position, term.grid().display_offset());
        let kind = match event.click_count {
            1 => SelectionType::Simple,
            2 => SelectionType::Semantic,
            _ => SelectionType::Lines,
        };
        term.selection = Some(Selection::new(kind, point, side));
        self.selecting = true;
        cx.notify();
    }

    /// A button that went down here is still down.
    fn is_dragging(&self) -> bool {
        self.selecting || self.pressed.is_some()
    }

    /// Gets the moves over the text, and all moves of the window while a button is down.
    fn on_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        self.pointer = event.position;
        if self.selecting && event.pressed_button == Some(MouseButton::Left) {
            return self.select(cx);
        }
        if self.is_dragging() && event.pressed_button.is_none() {
            // The button went up while another tab was on the screen.
            self.release(event.position, event.modifiers, cx);
        }
        self.find_link(event.modifiers, cx);
        // Another part of the window can drag something over the terminal.
        if event.pressed_button == self.pressed {
            self.report(self.pressed, Mouse::Move, event.position, event.modifiers);
        }
    }

    /// Takes the selection to the pointer. Above and below the text it also scrolls until the pointer comes back.
    fn select(&mut self, cx: &mut Context<Self>) {
        let grid = self.size.get();
        let lines = if self.pointer.y < grid.origin.y {
            1
        } else if self.pointer.y > grid.origin.y + grid.cell.height * grid.lines as f32 {
            -1
        } else {
            0
        };
        let mut term = self.term.lock();
        term.scroll_display(Scroll::Delta(lines));
        let (point, side) = grid.at(self.pointer, term.grid().display_offset());
        if let Some(selection) = &mut term.selection {
            selection.update(point, side);
        }
        drop(term);
        self.scroller = (lines != 0).then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SCROLL).await;
                // It fails only when the tab is closed.
                _ = this.update(cx, |this, cx| this.select(cx));
            })
        });
        cx.notify();
    }

    fn on_up(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        if self.is_dragging() && event.button == self.pressed.unwrap_or(MouseButton::Left) {
            self.release(event.position, event.modifiers, cx);
        }
    }

    fn release(&mut self, position: Point<Pixels>, modifiers: Modifiers, cx: &mut Context<Self>) {
        if self.pressed.is_some() {
            self.report(self.pressed, Mouse::Up, position, modifiers);
            self.pressed = None;
        }
        if !std::mem::take(&mut self.selecting) {
            return;
        }
        self.scroller = None;
        let mut term = self.term.lock();
        if term.selection.as_ref().is_some_and(Selection::is_empty) {
            term.selection = None;
        }
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        let selected = term.selection_to_string().filter(|t| !t.is_empty());
        drop(term);
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        if let Some(text) = selected {
            cx.write_to_primary(ClipboardItem::new_string(text));
        }
        if copies_on_select(cx) {
            self.copy(cx);
        }
        cx.notify();
    }

    fn on_wheel(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let height = self.size.get().cell.height;
        self.wheel += event.delta.pixel_delta(height).y / height;
        let lines = self.wheel.trunc();
        self.wheel -= lines;
        let lines = lines as i32;
        if lines == 0 {
            return;
        }
        let turn = if lines > 0 { Mouse::WheelUp } else { Mouse::WheelDown };
        if self.report(None, turn, event.position, event.modifiers) {
            for _ in 1..lines.unsigned_abs() {
                self.report(None, turn, event.position, event.modifiers);
            }
            return;
        }
        let mut term = self.term.lock();
        if term.mode().contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
            let arrow = if lines > 0 { b'A' } else { b'B' };
            let start = if term.mode().contains(TermMode::APP_CURSOR) { b'O' } else { b'[' };
            drop(term);
            self.send([0x1b, start, arrow].repeat(lines.unsigned_abs() as usize));
        } else {
            term.scroll_display(Scroll::Delta(lines));
        }
        cx.notify();
    }

    fn find_link(&mut self, modifiers: Modifiers, cx: &mut Context<Self>) {
        let link = modifiers.secondary(cx).then(|| {
            let term = self.term.lock();
            link_at(&term, self.size.get().at(self.pointer, term.grid().display_offset()).0)
        });
        let link = link.flatten();
        if self.link != link {
            self.link = link;
            cx.notify();
        }
    }

    /// Editors read a changed file again when the focus comes back.
    fn on_focus(&mut self, window: &Window, cx: &mut Context<Self>) {
        let focused = self.focus.is_focused(window) && window.is_window_active();
        if self.focused == focused {
            return;
        }
        self.focused = focused;
        if self.term.lock().mode().contains(TermMode::FOCUS_IN_OUT) {
            self.send(if focused { b"\x1b[I" } else { b"\x1b[O" }.as_slice());
        }
        cx.notify();
    }
}

/// Takes the text of the keyboard and of input methods, such as the ones for Chinese and for accents.
struct Input {
    /// Weak, because the frame keeps this and a closed tab must end its program at once.
    terminal: WeakEntity<Terminal>,
    /// The cell of the cursor.
    cursor: Bounds<Pixels>,
}

impl InputHandler for Input {
    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut App) -> Option<UTF16Selection> {
        // An input method does not start without a place for its text.
        Some(UTF16Selection { range: 0..0, reversed: false })
    }

    fn marked_text_range(&mut self, _: &mut Window, cx: &mut App) -> Option<Range<usize>> {
        let count = self.terminal.read_with(cx, |this, _| this.marked.encode_utf16().count()).unwrap_or_default();
        (count > 0).then_some(0..count)
    }

    fn text_for_range(&mut self, _: Range<usize>, _: &mut Option<Range<usize>>, _: &mut Window, _: &mut App) -> Option<String> {
        None
    }

    fn replace_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, _: &mut Window, cx: &mut App) {
        // This and the others fail only when the tab is closed.
        _ = self.terminal.update(cx, |this, cx| {
            this.marked.clear();
            cx.notify();
            if !text.is_empty() {
                this.type_bytes(text.replace('\n', "\r").into_bytes(), cx);
            }
        });
    }

    fn replace_and_mark_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, _: Option<Range<usize>>, _: &mut Window, cx: &mut App) {
        _ = self.terminal.update(cx, |this, cx| {
            this.marked = text.into();
            cx.notify();
        });
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut App) {
        _ = self.terminal.update(cx, |this, cx| {
            this.marked.clear();
            cx.notify();
        });
    }

    fn bounds_for_range(&mut self, _: Range<usize>, _: &mut Window, _: &mut App) -> Option<Bounds<Pixels>> {
        Some(self.cursor)
    }

    fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut App) -> Option<usize> {
        None
    }

    fn apple_press_and_hold_enabled(&mut self) -> bool {
        // A key that is held repeats, as `j` in vim.
        false
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Focusable for Terminal {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

actions!(terminal, [Tab, BackTab, Escape]);

/// GPUI Kit moves the focus with these keys everywhere else.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", Tab, Some("Terminal")),
        KeyBinding::new("shift-tab", BackTab, Some("Terminal")),
        KeyBinding::new("escape", Escape, Some("Terminal")),
    ]);
    // Ctrl with one of these is for the program, so copy and paste have a Shift as in the other terminals.
    if cfg!(not(target_os = "macos")) {
        // GPUI Kit copies with the first one in the whole window. The others are shortcuts of the app, with ⌘ on macOS.
        cx.bind_keys(["ctrl-c", "ctrl-w", "ctrl-r", "ctrl-q", "ctrl-[", "ctrl-]"].map(|key| KeyBinding::new(key, NoAction, Some("Terminal"))));
        cx.bind_keys([
            KeyBinding::new("ctrl-shift-c", Copy, Some("Terminal")),
            KeyBinding::new("ctrl-shift-v", Paste, Some("Terminal")),
            KeyBinding::new("shift-insert", Paste, Some("Terminal")),
        ]);
    }
}

fn copies_on_select(cx: &App) -> bool {
    store(cx).read(cx).state.preferences.terminal_copy_on_select
}

impl Render for Terminal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.focus_events.is_empty() {
            let focus = self.focus.clone();
            self.focus_events = vec![
                cx.on_focus(&focus, window, |this, window, cx| this.on_focus(window, cx)),
                cx.on_blur(&focus, window, |this, window, cx| this.on_focus(window, cx)),
                cx.observe_window_activation(window, |this, window, cx| this.on_focus(window, cx)),
            ];
        }
        self.on_focus(window, cx);
        let palette = cx.global::<ActiveTheme>().terminal.clone();
        let (term, sender, shared, last) = (self.term.clone(), self.sender.clone(), self.size.clone(), self.screen.clone());
        let config = &store(cx).read(cx).state.preferences.terminal_config;
        let family = theme::mono(&config.font_family, cx);
        let font_size = px(config.font_size.clamp(6., 60.));
        let focused = self.focused && !self.ended;
        let (background, foreground) = (palette.background, palette.foreground);
        let link = self.link.as_ref().map(|l| l.cells.clone());
        let is_link = link.is_some();
        let (terminal, focus, marked) = (cx.weak_entity(), self.focus.clone(), SharedString::from(self.marked.clone()));
        let mark_font = font(family.clone());
        let screen = canvas(
            move |bounds, window, _| {
                let font = font(family);
                let cell = cell(window.text_system(), &font, font_size);
                let grid = Grid {
                    origin: bounds.origin,
                    cell,
                    columns: ((bounds.size.width / cell.width) as usize).clamp(2, 1000),
                    lines: ((bounds.size.height / cell.height) as usize).clamp(1, 1000),
                };
                let old = shared.replace(grid);
                let (frame, is_new) = last.borrow_mut().next(&term, |term| {
                    if (old.columns, old.lines) != (grid.columns, grid.lines) || (term.columns(), term.screen_lines()) != (grid.columns, grid.lines) {
                        term.resize(grid);
                        // It fails only after the program ended.
                        _ = sender.send(Msg::Resize(grid.window()));
                    }
                    Frame::new(term, cell, &palette, &font, focused, link.as_ref())
                });
                if !is_new {
                    // The program can be quiet after this, and then nothing else would show its last lines.
                    window.request_animation_frame();
                }
                (frame, window.insert_hitbox(bounds, HitboxBehavior::Normal))
            },
            move |bounds, (frame, hitbox), window, cx| {
                let mut cursor = Bounds::new(bounds.origin, Size::default());
                if let Some(frame) = frame {
                    frame.paint(bounds.origin, font_size, window, cx);
                    cursor = frame.area(bounds.origin, frame.place.0, frame.place.1, 1);
                }
                if !marked.is_empty() {
                    let underline = Some(UnderlineStyle { thickness: px(1.), color: Some(foreground), wavy: false });
                    let run = TextRun { len: marked.len(), font: mark_font, color: foreground, background_color: None, underline, strikethrough: None };
                    let line = window.text_system().shape_line(marked, font_size, &[run], None);
                    let left = cursor.origin.x.min(bounds.right() - line.width()).max(bounds.left());
                    let origin = point(left, cursor.origin.y);
                    window.paint_quad(fill(Bounds::new(origin, size(line.width(), cursor.size.height)), background));
                    // It fails for a glyph that no font has.
                    _ = line.paint(origin, cursor.size.height, TextAlign::Left, None, window, cx);
                }
                window.handle_input(&focus, Input { terminal: terminal.clone(), cursor }, cx);
                // The listeners of an element end at its edge, but a selection goes on.
                let moved = terminal.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble && (hitbox.is_hovered(window) || moved.read_with(cx, |this, _| this.is_dragging()).unwrap_or_default()) {
                        _ = moved.update(cx, |this, cx| this.on_move(event, cx));
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        _ = terminal.update(cx, |this, cx| this.on_up(event, cx));
                    }
                });
            },
        );
        div()
            .id("terminal")
            .key_context("Terminal")
            .track_focus(&self.focus)
            .role(gpui_kit::Role::Terminal)
            .aria_label("Terminal")
            .size_full()
            .p(px(PADDING))
            .bg(background)
            .cursor(if is_link { CursorStyle::PointingHand } else { CursorStyle::IBeam })
            .on_action(cx.listener(|this, _: &Tab, _, cx| this.type_bytes(b"\t".to_vec(), cx)))
            .on_action(cx.listener(|this, _: &BackTab, _, cx| this.type_bytes(b"\x1b[Z".to_vec(), cx)))
            .on_action(cx.listener(|this, _: &Escape, _, cx| this.type_bytes(b"\x1b".to_vec(), cx)))
            .on_action(cx.listener(|this, _: &Copy, _, cx| this.copy(cx)))
            .on_action(cx.listener(|this, _: &Paste, _, cx| this.paste(cx)))
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_down))
            .on_modifiers_changed(cx.listener(|this, event: &ModifiersChangedEvent, _, cx| this.find_link(event.modifiers, cx)))
            .on_scroll(cx.listener(Self::on_wheel))
            .child(screen.size_full())
    }
}

fn cell(system: &TextSystem, font: &Font, font_size: Pixels) -> Size<Pixels> {
    let width = system.ch_advance(system.resolve_font(font), font_size).unwrap_or(font_size * 0.6);
    size(width, (font_size * 1.35).round())
}

/// What the settings show. A line feed alone keeps the column, so each line ends with `\r\n`.
const SAMPLE: &str = "\x1b[1;32mrens\x1b[0m:\x1b[1;34m~\x1b[0m$ kubectl get pods\r\n\
    NAME          READY   STATUS             RESTARTS\r\n\
    api-7d9f      1/1     \x1b[32mRunning\x1b[0m            0\r\n\
    worker-0      0/1     \x1b[33mPending\x1b[0m            0\r\n\
    cache-x2k     0/1     \x1b[31mCrashLoopBackOff\x1b[0m   12\r\n\
    \x1b[1mbold\x1b[0m \x1b[3mitalic\x1b[0m \x1b[4munderline\x1b[0m  0O 1lI  {}[]() => != ┌─┐\r\n\
    \x1b[1;32mrens\x1b[0m:\x1b[1;34m~\x1b[0m$ ";

/// The screen of a terminal without a program, in the font and the colours of the settings.
pub fn sample(cx: &App) -> Div {
    let palette = cx.global::<ActiveTheme>().terminal.clone();
    let config = &store(cx).read(cx).state.preferences.terminal_config;
    let (font, font_size) = (font(theme::mono(&config.font_family, cx)), px(config.font_size.clamp(6., 60.)));
    let cell = cell(cx.text_system(), &font, font_size);
    // The size does not follow the window, because a table with wrapped lines shows nothing.
    let grid = Grid { cell, columns: 60, lines: SAMPLE.lines().count(), ..Grid::default() };
    let mut term = Term::new(Config::default(), &grid, VoidListener);
    let mut parser: Processor = Processor::new();
    parser.advance(&mut term, SAMPLE.as_bytes());
    let frame = Frame::new(&term, cell, &palette, &font, true, None);
    let screen = canvas(|_, _, _| (), move |bounds, (), window, cx| frame.paint(bounds.origin, font_size, window, cx));
    div().p(px(PADDING)).bg(palette.background).overflow_hidden().child(screen.w_full().h(cell.height * grid.lines as f32))
}

/// Cells of one line that are drawn together.
struct Segment {
    line: usize,
    column: usize,
    text: String,
    runs: Vec<TextRun>,
}

/// The last frame. It stays on the screen while the emulator is busy, so that the window does not wait for the output of a program.
#[derive(Default)]
struct Screen {
    frame: Option<Rc<Frame>>,
    misses: u8,
}

impl Screen {
    /// The frame to draw, and whether it has the cells of now.
    fn next(&mut self, term: &FairMutex<Term<Proxy>>, new: impl FnOnce(&mut Term<Proxy>) -> Frame) -> (Option<Rc<Frame>>, bool) {
        // A program that writes without a pause would keep the old cells on the screen. The emulator lets others in after each 64 KiB, so this wait is short.
        let free = if self.misses < MISSES { term.try_lock_unfair() } else { Some(term.lock()) };
        let is_new = free.is_some();
        self.misses = if is_new { 0 } else { self.misses + 1 };
        if let Some(mut term) = free {
            self.frame = Some(Rc::new(new(&mut term)));
        }
        (self.frame.clone(), is_new)
    }
}

/// A copy of the visible cells, so that the program can go on while they are drawn.
struct Frame {
    cell: Size<Pixels>,
    segments: Vec<Segment>,
    /// Line, first column, number of columns and colour.
    boxes: Vec<(usize, usize, usize, Hsla)>,
    cursor: Option<(usize, usize, usize, Hsla, CursorShape)>,
    /// The line and the column of the cursor, also of a hidden one. An input method writes there.
    place: (usize, usize),
}

impl Frame {
    fn new<T: EventListener>(term: &Term<T>, cell: Size<Pixels>, palette: &TerminalPalette<Hsla>, font: &Font, focused: bool, link: Option<&RangeInclusive<CellPoint>>) -> Self {
        let content = term.renderable_content();
        let offset = content.display_offset as i32;
        let (mut segments, mut boxes) = (Vec::<Segment>::new(), Vec::<(usize, usize, usize, Hsla)>::new());
        let selected = if focused { palette.selection_background } else { palette.selection_inactive_background };
        let cursor_line = content.cursor.point.line.0 + offset;
        let place = (usize::try_from(cursor_line).unwrap_or(0).min(term.screen_lines().saturating_sub(1)), content.cursor.point.column.0);
        let mut cursor = None;
        // The column after the last cell of the open segment.
        let mut next = (usize::MAX, 0);
        for item in content.display_iter {
            let (line, column) = (item.point.line.0 + offset, item.point.column.0);
            let Ok(line) = usize::try_from(line) else { continue };
            if item.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            let wide = item.flags.contains(Flags::WIDE_CHAR);
            let width = if wide { 2 } else { 1 };
            let resolve = |color: Color| match color {
                Color::Spec(Rgb { r, g, b }) => rgb(u32::from_be_bytes([0, r, g, b])).into(),
                Color::Indexed(index) => overridden(content.colors, usize::from(index)).unwrap_or_else(|| indexed(usize::from(index), palette)),
                Color::Named(name) => {
                    // Bold text of the eight basic colours is bright, as in xterm.
                    let bright = item.flags.contains(Flags::BOLD) && (name as usize) < 8;
                    let name = if bright { name.to_bright() } else { name };
                    overridden(content.colors, name as usize).unwrap_or_else(|| indexed(name as usize, palette))
                }
            };
            let (mut fg, mut bg): (Hsla, Hsla) = (resolve(item.fg), resolve(item.bg));
            let mut own_background = item.bg != Color::Named(NamedColor::Background);
            if item.flags.contains(Flags::INVERSE) {
                (fg, bg, own_background) = (bg, fg, true);
            }
            if item.flags.contains(Flags::DIM) {
                fg = fg.opacity(0.6);
            }
            if content.selection.is_some_and(|s| s.contains(item.point)) {
                (bg, own_background) = (selected, true);
            }
            if own_background {
                match boxes.last_mut() {
                    Some((l, start, count, color)) if *l == line && *start + *count == column && *color == bg => *count += width,
                    _ => boxes.push((line, column, width, bg)),
                }
            }
            if line as i32 == cursor_line && column == content.cursor.point.column.0 && content.cursor.shape != CursorShape::Hidden {
                let shape = if focused { content.cursor.shape } else { CursorShape::HollowBlock };
                if shape == CursorShape::Block {
                    fg = palette.cursor_accent;
                }
                cursor = Some((line, column, width, palette.cursor, shape));
            }
            let underlined = item.flags.intersects(Flags::ALL_UNDERLINES) || link.is_some_and(|l| l.contains(&item.point));
            let struck = item.flags.contains(Flags::STRIKEOUT);
            if item.c == ' ' && !underlined && !struck || item.flags.contains(Flags::HIDDEN) || item.c.is_control() {
                continue;
            }
            let mut font = font.clone();
            if item.flags.contains(Flags::BOLD) {
                font.weight = FontWeight::BOLD;
            }
            if item.flags.contains(Flags::ITALIC) {
                font.style = FontStyle::Italic;
            }
            let run = TextRun {
                len: 0,
                font,
                color: fg,
                background_color: None,
                underline: underlined.then(|| UnderlineStyle { thickness: px(1.), color: Some(fg), wavy: item.flags.contains(Flags::UNDERCURL) }),
                strikethrough: struck.then(|| StrikethroughStyle { thickness: px(1.), color: Some(fg) }),
            };
            // A wide or a combined character has its own place, because the fixed width of the text counts glyphs.
            let marks = item.zerowidth().unwrap_or_default();
            let alone = wide || !marks.is_empty();
            if alone || next != (line, column) {
                segments.push(Segment { line, column, text: String::new(), runs: Vec::new() });
            }
            next = if alone { (usize::MAX, 0) } else { (line, column + 1) };
            let Some(segment) = segments.last_mut() else { continue };
            let start = segment.text.len();
            segment.text.push(item.c);
            segment.text.extend(marks);
            let len = segment.text.len() - start;
            match segment.runs.last_mut() {
                Some(last) if (TextRun { len: 0, ..last.clone() }) == run => last.len += len,
                _ => segment.runs.push(TextRun { len, ..run }),
            }
        }
        Self { cell, segments, boxes, cursor, place }
    }

    /// Where some cells of a line are on the screen.
    fn area(&self, origin: Point<Pixels>, line: usize, column: usize, count: usize) -> Bounds<Pixels> {
        let cell = self.cell;
        Bounds::new(origin + point(cell.width * column as f32, cell.height * line as f32), size(cell.width * count as f32, cell.height))
    }

    fn paint(&self, origin: Point<Pixels>, font_size: Pixels, window: &mut Window, cx: &mut App) {
        let cell = self.cell;
        let area = |line, column, count| self.area(origin, line, column, count);
        for &(line, column, count, color) in &self.boxes {
            window.paint_quad(fill(area(line, column, count), color));
        }
        if let Some((line, column, count, color, shape)) = self.cursor {
            let mut bounds = area(line, column, count);
            match shape {
                CursorShape::HollowBlock => window.paint_quad(outline(bounds, color, BorderStyle::Solid)),
                CursorShape::Beam => {
                    bounds.size.width = px(2.);
                    window.paint_quad(fill(bounds, color));
                }
                CursorShape::Underline => {
                    bounds.origin.y += cell.height - px(2.);
                    bounds.size.height = px(2.);
                    window.paint_quad(fill(bounds, color));
                }
                _ => window.paint_quad(fill(bounds, color)),
            }
        }
        for segment in &self.segments {
            let line = window.text_system().shape_line(segment.text.clone().into(), font_size, &segment.runs, Some(cell.width));
            // It fails for a glyph that no font has. The other cells stay readable.
            _ = line.paint(area(segment.line, segment.column, 1).origin, cell.height, TextAlign::Left, None, window, cx);
        }
    }
}

/// A colour that the program changed.
fn overridden(colors: &alacritty_terminal::term::color::Colors, index: usize) -> Option<Hsla> {
    let Rgb { r, g, b } = colors[index]?;
    Some(rgb(u32::from_be_bytes([0, r, g, b])).into())
}

/// The colours of the theme, then the fixed cube and greys of xterm.
pub fn indexed(index: usize, p: &TerminalPalette<Hsla>) -> Hsla {
    let basic = [
        p.black, p.red, p.green, p.yellow, p.blue, p.magenta, p.cyan, p.white, p.bright_black, p.bright_red, p.bright_green, p.bright_yellow,
        p.bright_blue, p.bright_magenta, p.bright_cyan, p.bright_white,
    ];
    if let Some(color) = basic.get(index) {
        return *color;
    }
    let level = |n: usize| if n == 0 { 0 } else { 55 + 40 * n as u32 };
    match index {
        16..=231 => {
            let n = index - 16;
            rgb(level(n / 36) << 16 | level(n / 6 % 6) << 8 | level(n % 6)).into()
        }
        232..=255 => rgb((8 + 10 * (index as u32 - 232)) * 0x01_01_01).into(),
        i if i == NamedColor::Background as usize => p.background,
        i if i == NamedColor::Cursor as usize => p.cursor,
        i if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize).contains(&i) => {
            basic.get(i - NamedColor::DimBlack as usize).map_or(p.foreground, |c| c.opacity(0.6))
        }
        _ => p.foreground,
    }
}

/// A pasted text must not end the paste itself and run the rest as typed keys.
fn pasted(text: &str, bracketed: bool) -> Vec<u8> {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    if bracketed { format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', "")).into_bytes() } else { text.into_bytes() }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mouse {
    Down,
    Up,
    Move,
    WheelUp,
    WheelDown,
}

/// What xterm sends for the mouse. `None` when the encoding of the program has no room for the cell.
fn mouse_bytes(mode: TermMode, button: Option<MouseButton>, act: Mouse, cell: CellPoint, modifiers: Modifiers) -> Option<Vec<u8>> {
    let button = match button {
        Some(MouseButton::Left) => 0,
        Some(MouseButton::Middle) => 1,
        Some(MouseButton::Right) => 2,
        _ => 3,
    };
    let sgr = mode.contains(TermMode::SGR_MOUSE);
    let code = match act {
        // The old encodings do not say which button went up.
        Mouse::Up if !sgr => 3,
        Mouse::Down | Mouse::Up => button,
        Mouse::Move => 32 + button,
        Mouse::WheelUp => 64,
        Mouse::WheelDown => 65,
    } + 4 * u8::from(modifiers.shift) + 8 * u8::from(modifiers.alt) + 16 * u8::from(modifiers.control);
    let (column, line) = (cell.column.0 + 1, usize::try_from(cell.line.0).ok()? + 1);
    if sgr {
        let end = if act == Mouse::Up { 'm' } else { 'M' };
        return Some(format!("\x1b[<{code};{column};{line}{end}").into_bytes());
    }
    let mut bytes = vec![0x1b, b'[', b'M', 32 + code];
    for place in [column, line] {
        let place = u32::try_from(32 + place).ok()?;
        if mode.contains(TermMode::UTF8_MOUSE) {
            // Two bytes are the limit of this encoding.
            let place = char::from_u32(place).filter(|c| c.len_utf8() < 3)?;
            bytes.extend(place.encode_utf8(&mut [0; 4]).as_bytes());
        } else {
            bytes.push(u8::try_from(place).ok()?);
        }
    }
    Some(bytes)
}

/// The web address at a cell, from the text or from a program that marked its text as a link.
fn link_at<T>(term: &Term<T>, at: CellPoint) -> Option<Link> {
    // The window can be larger than the grid, while the emulator is too busy to resize.
    let line = at.line.max(term.topmost_line()).min(term.bottommost_line());
    let at = CellPoint::new(line, at.column.min(term.last_column()));
    let mut start = term.line_search_left(at);
    start.line = start.line.max(at.line - LINK_LINES);
    let mut end = term.line_search_right(at);
    end.line = end.line.min(at.line + LINK_LINES);
    let mut cells = Vec::new();
    let mut point = start;
    while point <= end {
        let cell = &term.grid()[point];
        if !cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            cells.push((point, cell.c, cell.hyperlink()));
        }
        point.column += 1;
        if point.column > term.last_column() {
            point = CellPoint::new(point.line + 1, Column(0));
        }
    }
    // The second cell of a wide character belongs to the first one.
    let index = cells.iter().rposition(|(p, ..)| *p <= at)?;
    let (url, range) = if let (.., Some(link)) = cells.get(index)? {
        let is_other = |(.., other): &(CellPoint, char, Option<Hyperlink>)| other.as_ref() != Some(link);
        let start = cells.get(..index)?.iter().rposition(is_other).map_or(0, |i| i + 1);
        let end = cells.get(index..)?.iter().position(is_other).map_or(cells.len(), |i| index + i);
        (link.uri().to_owned(), start..end)
    } else {
        let line: Vec<char> = cells.iter().map(|(_, c, _)| *c).collect();
        let range = url_at(&line, index)?;
        (line.get(range.clone())?.iter().collect(), range)
    };
    // The text comes from a program in a cluster, so it must not open other apps.
    if !crate::preferences::is_url(&url, &["http://", "https://"]) {
        return None;
    }
    Some(Link { url, cells: cells.get(range.start)?.0..=cells.get(range.end.checked_sub(1)?)?.0 })
}

/// The characters of the web address around one of them.
fn url_at(line: &[char], index: usize) -> Option<Range<usize>> {
    let is_end = |c: &char| !c.is_alphanumeric() && !"-._~:/?#[]@!$&'()*+,;=%".contains(*c);
    let left = line.get(..index)?.iter().rposition(is_end).map_or(0, |i| i + 1);
    let right = line.get(index..)?.iter().position(is_end).map_or(line.len(), |i| index + i);
    let word = line.get(left..right)?;
    let starts = |i: usize| ["http://", "https://"].iter().any(|s| word.get(i..).is_some_and(|w| w.iter().copied().take(s.len()).eq(s.chars())));
    let start = (0..=index - left).rev().find(|i| starts(*i))?;
    let mut url = word.get(start..)?;
    while let Some((last, rest)) = url.split_last() {
        let count = |c: char| url.iter().filter(|x| **x == c).count();
        let is_loose = match last {
            ')' => count(')') > count('('),
            ']' => count(']') > count('['),
            _ => ".,:;!?'".contains(*last),
        };
        if !is_loose {
            break;
        }
        url = rest;
    }
    let range = left + start..left + start + url.len();
    range.contains(&index).then_some(range)
}

/// The keys that show the history, as in the other terminals.
fn scroll_of(key: &Keystroke) -> Option<Scroll> {
    if key.modifiers != Modifiers::shift() {
        return None;
    }
    match key.key.as_str() {
        "pageup" => Some(Scroll::PageUp),
        "pagedown" => Some(Scroll::PageDown),
        "home" => Some(Scroll::Top),
        "end" => Some(Scroll::Bottom),
        _ => None,
    }
}

/// What xterm sends for a key. `None` when the key is not for the terminal or writes a text, which comes from `Input`.
fn key_bytes(key: &Keystroke, mode: TermMode) -> Option<Vec<u8>> {
    let m = &key.modifiers;
    let name = key.key.as_str();
    if m.platform {
        // The presets of Freelens for the line editor of a shell.
        return match name {
            "left" => Some(b"\x01".to_vec()),
            "right" => Some(b"\x05".to_vec()),
            "backspace" => Some(b"\x15".to_vec()),
            "delete" => Some(b"\x0b".to_vec()),
            _ => None,
        };
    }
    let code = 1 + u8::from(m.shift) + 2 * u8::from(m.alt) + 4 * u8::from(m.control);
    let letter = |c: char| {
        let start = if mode.contains(TermMode::APP_CURSOR) { 'O' } else { '[' };
        if code == 1 { format!("\x1b{start}{c}") } else { format!("\x1b[1;{code}{c}") }
    };
    let tilde = |n: u8| if code == 1 { format!("\x1b[{n}~") } else { format!("\x1b[{n};{code}~") };
    let function = |c: char| if code == 1 { format!("\x1bO{c}") } else { format!("\x1b[1;{code}{c}") };
    let special = match name {
        "left" if m.alt && code == 3 => "\x1bb".into(),
        "right" if m.alt && code == 3 => "\x1bf".into(),
        "delete" if m.alt && code == 3 => "\x1bd".into(),
        "up" => letter('A'),
        "down" => letter('B'),
        "right" => letter('C'),
        "left" => letter('D'),
        "home" => letter('H'),
        "end" => letter('F'),
        "insert" => tilde(2),
        "delete" => tilde(3),
        "pageup" => tilde(5),
        "pagedown" => tilde(6),
        "f1" => function('P'),
        "f2" => function('Q'),
        "f3" => function('R'),
        "f4" => function('S'),
        "f5" => tilde(15),
        "f6" => tilde(17),
        "f7" => tilde(18),
        "f8" => tilde(19),
        "f9" => tilde(20),
        "f10" => tilde(21),
        "f11" => tilde(23),
        "f12" => tilde(24),
        "enter" => if m.alt { "\x1b\r" } else { "\r" }.into(),
        "backspace" => match (m.control, m.alt) {
            (true, _) => "\x08",
            (_, true) => "\x1b\x7f",
            _ => "\x7f",
        }
        .into(),
        "tab" => if m.shift { "\x1b[Z" } else { "\t" }.into(),
        "escape" => "\x1b".into(),
        _ => String::new(),
    };
    if !special.is_empty() {
        return Some(special.into_bytes());
    }
    if m.control {
        let byte = match name {
            "space" | "@" | "2" => 0,
            "[" | "3" => 0x1b,
            "\\" | "4" => 0x1c,
            "]" | "5" => 0x1d,
            "^" | "6" => 0x1e,
            "_" | "/" | "-" | "7" => 0x1f,
            _ => match name.as_bytes() {
                [c @ b'a'..=b'z'] => c & 0x1f,
                _ => return None,
            },
        };
        return Some(if m.alt { vec![0x1b, byte] } else { vec![byte] });
    }
    // Option writes other characters on macOS, as in the default settings of Freelens.
    if m.alt && cfg!(not(target_os = "macos")) {
        let name = if name == "space" { " " } else { name };
        let mut chars = name.chars();
        let (c, None) = (chars.next()?, chars.next()) else { return None };
        let c = if m.shift { c.to_ascii_uppercase() } else { c };
        return Some(format!("\x1b{c}").into_bytes());
    }
    None
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;
    use std::sync::Arc;

    use alacritty_terminal::Term;
    use alacritty_terminal::sync::FairMutex;
    use alacritty_terminal::term::{Config, TermMode};
    use futures::channel::mpsc;
    use gpui_kit::{Keystroke, Modifiers, MouseButton, Size};

    use super::{Frame, Grid, MISSES, Mouse, Proxy, Screen, key_bytes, link_at, mouse_bytes, pasted};

    #[test]
    fn a_busy_emulator_does_not_hold_the_window() {
        let grid = Grid { columns: 10, lines: 2, ..Grid::default() };
        let proxy = Proxy { events: mpsc::unbounded().0, awake: Arc::default() };
        let term = FairMutex::new(Term::new(Config::default(), &grid, proxy));
        let frame = |_: &mut Term<Proxy>| Frame { cell: Size::default(), segments: Vec::new(), boxes: Vec::new(), cursor: None, place: (0, 0) };
        let mut screen = Screen::default();
        let busy = term.lock();
        assert!(matches!(screen.next(&term, frame), (None, false)));
        drop(busy);
        let (first, is_new) = screen.next(&term, frame);
        assert!(first.is_some() && is_new);
        let busy = term.lock();
        for _ in 0..MISSES {
            let (old, is_new) = screen.next(&term, frame);
            assert!(Rc::ptr_eq(old.as_ref().unwrap(), first.as_ref().unwrap()) && !is_new);
        }
        drop(busy);
        // Now it waits for its turn.
        assert!(screen.next(&term, frame).1 && screen.misses == 0);
    }

    fn key(text: &'static str) -> Option<String> {
        let mut key = Keystroke::parse(text).unwrap();
        if key.key.chars().count() == 1 && !key.modifiers.control && !key.modifiers.platform {
            key.key_char = Some(key.key.clone());
        }
        key_bytes(&key, TermMode::NONE).map(|b| String::from_utf8(b).unwrap())
    }

    #[test]
    fn keys() {
        let cases = [("ctrl-c", "\x03"), ("ctrl-space", "\0"), ("up", "\x1b[A"), ("ctrl-right", "\x1b[1;5C"), ("alt-left", "\x1bb"), ("delete", "\x1b[3~"),
            ("shift-f5", "\x1b[15;2~"), ("enter", "\r"), ("backspace", "\x7f"), ("cmd-left", "\x01"), ("ctrl-alt-a", "\x1b\x01")];
        for (name, expected) in cases {
            assert_eq!(key(name).as_deref(), Some(expected), "{name}");
        }
        assert_eq!(key("cmd-w"), None);
        // `Input` gets the text, so that an input method can change it first.
        assert_eq!((key("a"), key("space"), key("shift-a")), (None, None, None));
        // The line editor of a shell moves by words with these. On macOS Option writes characters.
        let meta = |bytes: &str| cfg!(not(target_os = "macos")).then(|| bytes.to_owned());
        assert_eq!((key("alt-b"), key("alt-."), key("alt-shift-b"), key("alt-space")), (meta("\x1bb"), meta("\x1b."), meta("\x1bB"), meta("\x1b ")));
        assert_eq!(key_bytes(&Keystroke::parse("up").unwrap(), TermMode::APP_CURSOR).unwrap(), b"\x1bOA");
    }

    #[test]
    fn a_paste_cannot_end_itself() {
        assert_eq!(pasted("a\nb", false), b"a\rb");
        assert_eq!(pasted("a\x1b[201~\nrm x\r\n", true), b"\x1b[200~a[201~\rrm x\r\x1b[201~");
    }

    #[test]
    fn the_mouse_is_told_as_in_xterm() {
        use alacritty_terminal::index::{Column, Line, Point};
        let sgr = TermMode::MOUSE_REPORT_CLICK | TermMode::SGR_MOUSE;
        let told = |mode, button, act, column, modifiers| mouse_bytes(mode, button, act, Point::new(Line(4), Column(column)), modifiers);
        let (left, right, none) = (Some(MouseButton::Left), Some(MouseButton::Right), Modifiers::default());
        assert_eq!(told(sgr, left, Mouse::Down, 9, none).unwrap(), b"\x1b[<0;10;5M");
        assert_eq!(told(sgr, right, Mouse::Up, 9, none).unwrap(), b"\x1b[<2;10;5m");
        assert_eq!(told(sgr, left, Mouse::Move, 300, none).unwrap(), b"\x1b[<32;301;5M");
        assert_eq!(told(sgr, None, Mouse::Move, 9, none).unwrap(), b"\x1b[<35;10;5M");
        assert_eq!(told(sgr, None, Mouse::WheelDown, 9, Modifiers::control()).unwrap(), b"\x1b[<81;10;5M");
        let old = TermMode::MOUSE_REPORT_CLICK;
        assert_eq!(told(old, left, Mouse::Down, 9, none).unwrap(), b"\x1b[M \x2a\x25");
        assert_eq!(told(old, left, Mouse::Up, 9, none).unwrap(), b"\x1b[M#\x2a\x25");
        // One byte has no room for this column.
        assert_eq!(told(old, left, Mouse::Down, 222, none).unwrap(), b"\x1b[M \xff\x25");
        assert_eq!(told(old, left, Mouse::Down, 223, none), None);
        assert_eq!(told(old | TermMode::UTF8_MOUSE, left, Mouse::Down, 223, none).unwrap(), "\x1b[M \u{100}\x25".as_bytes());
        assert_eq!(told(old | TermMode::UTF8_MOUSE, left, Mouse::Down, 3000, none), None);
    }

    #[test]
    fn links_are_found() {
        use alacritty_terminal::index::{Column, Line, Point};
        use alacritty_terminal::vte::ansi::Processor;
        let grid = Grid { columns: 30, lines: 8, ..Grid::default() };
        let proxy = Proxy { events: mpsc::unbounded().0, awake: Arc::default() };
        let mut term = Term::new(Config::default(), &grid, proxy);
        let text = "see https://a.io/x?b=1 http://\r\n\
            (https://a.io/(b)), x\r\n\
            日本 https://a.io/ü\r\n\
            0123456789 https://a.io/a-long-path/of/it end\r\n\
            \x1b]8;;https://b.io/\x1b\\here\x1b]8;;\x1b\\ \x1b]8;;file:///etc/passwd\x1b\\bad\x1b]8;;\x1b\\ ftp://a.io";
        Processor::<alacritty_terminal::vte::ansi::StdSyncHandler>::new().advance(&mut term, text.as_bytes());
        let link = |line, column| link_at(&term, Point::new(Line(line), Column(column))).map(|l| (l.url, l.cells.start().column.0, (l.cells.end().line.0, l.cells.end().column.0)));
        let found = |url: &str, start, end| Some((url.to_owned(), start, end));
        // The space after it is no part of it, and the last word has no address.
        assert_eq!((link(0, 4), link(0, 21)), (found("https://a.io/x?b=1", 4, (0, 21)), found("https://a.io/x?b=1", 4, (0, 21))));
        assert_eq!((link(0, 3), link(0, 22), link(0, 25), link(0, 0)), (None, None, None, None));
        assert_eq!((link(1, 5), link(1, 0), link(1, 17)), (found("https://a.io/(b)", 1, (1, 16)), None, None));
        // The second cell of a wide character has no character of its own.
        assert_eq!((link(2, 6), link(2, 3)), (found("https://a.io/ü", 5, (2, 18)), None));
        // Both parts of a wrapped line give the same address.
        let long = found("https://a.io/a-long-path/of/it", 11, (4, 10));
        assert_eq!((link(3, 20), link(4, 2)), (long.clone(), long));
        assert_eq!(link(5, 1), found("https://b.io/", 0, (5, 3)));
        // These would open other apps.
        assert_eq!((link(5, 6), link(5, 12)), (None, None));
        assert_eq!(link(7, 29), None);
        // The window is larger than the grid.
        assert_eq!((link(99, 99), link(-99, 99)), (None, None));
    }

    /// ⌘C and ⌘V do this on macOS.
    #[cfg(all(unix, not(target_os = "macos")))]
    #[gpui_kit::test]
    fn the_keys_copy_paste_and_reach_the_program(cx: &mut gpui_kit::TestAppContext) {
        use alacritty_terminal::index::{Column, Line, Point, Side};
        use alacritty_terminal::selection::{Selection, SelectionType};
        use gpui_kit::{ClipboardItem, Focusable, prelude::*, test::TestWindowExt};

        struct Holder(gpui_kit::Entity<super::Terminal>);

        impl gpui_kit::Render for Holder {
            fn render(&mut self, _: &mut gpui_kit::Window, _: &mut gpui_kit::Context<Self>) -> impl gpui_kit::IntoElement {
                // As in the dock, where Ctrl+W closes the tab.
                gpui_kit::div().size_full().key_context("Dock").on_action(|_: &crate::dock::CloseTab, _, _| ()).child(self.0.clone())
            }
        }

        // The program writes from its own thread.
        cx.executor().allow_parking();
        let profile = tempfile::tempdir().unwrap();
        // The program shows each byte that it gets.
        let program = super::Program {
            path: "/bin/sh".into(),
            args: vec!["-c".into(), "stty raw -echo; echo ready; exec cat -v".into()],
            env: std::env::vars().collect(),
            folder: profile.path().into(),
        };
        let terminal = cx.update(|cx| super::Terminal::open(program, super::Keep::default(), cx)).unwrap();
        let shown = terminal.clone();
        let (_, window) = crate::store::test_window(profile.path(), cx, |_, _| Holder(shown));
        cx.update(crate::init_keys);
        let term = cx.update(|cx| terminal.read(cx).term.clone());
        let wait = |text: &str| {
            for _ in 0..500 {
                let term = term.lock();
                let all = term.bounds_to_string(Point::new(Line(0), Column(0)), Point::new(Line(5), Column(20)));
                drop(term);
                if all.contains(text) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("the terminal does not show {text}");
        };
        let mut press = |key: &str| {
            cx.update_window(window.into(), |_, window, cx| {
                window.render_frame(cx);
                window.focus(&terminal.focus_handle(cx), cx);
                window.render_frame(cx);
                window.press(key, cx);
            }).unwrap();
            cx.run_until_parked();
            cx.update(|cx| cx.read_from_clipboard()).and_then(|item| item.text())
        };
        wait("ready");
        let mut selection = Selection::new(SelectionType::Simple, Point::new(Line(0), Column(0)), Side::Left);
        selection.update(Point::new(Line(0), Column(4)), Side::Right);
        term.lock().selection = Some(selection);
        assert_eq!(press("ctrl-shift-c").as_deref(), Some("ready"));

        for (key, shown) in [("ctrl-c", "^C"), ("ctrl-w", "^C^W"), ("ctrl-r", "^W^R"), ("ctrl-q", "^R^Q"), ("ctrl-[", "^Q^["), ("ctrl-]", "^[^]")] {
            press(key);
            wait(shown);
        }

        cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string("pasted".into())));
        let mut press = |key: &str| {
            cx.update_window(window.into(), |_, window, cx| window.press(key, cx)).unwrap();
        };
        press("ctrl-shift-v");
        wait("pasted");
    }
}

/// These need a real program in a pseudo-terminal.
#[cfg(test)]
#[cfg(unix)]
mod program_tests {
    use alacritty_terminal::grid::Dimensions;
    use alacritty_terminal::index::{Column, Point as CellPoint};
    use gpui_kit::prelude::*;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        App, Bounds, Entity, InputEvent, InputHandler, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollDelta, ScrollEvent, TestAppContext, Window,
        div, point, px,
    };

    use super::{Input, Keep, Program, Terminal};

    const LEFT: MouseButton = MouseButton::Left;

    struct Holder(Option<Entity<Terminal>>);

    impl Render for Holder {
        fn render(&mut self, _: &mut Window, _: &mut gpui_kit::Context<Self>) -> impl IntoElement {
            div().size_full().p(px(100.)).children(self.0.clone())
        }
    }

    /// Draws the window after `act`.
    fn step(holder: &gpui_kit::WindowHandle<gpui_kit::component::Root>, cx: &mut TestAppContext, act: impl FnOnce(&mut Window, &mut App)) {
        cx.update_window((*holder).into(), |_, window, cx| {
            act(window, cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    /// A program that writes `setup` and then shows each byte that it gets. The terminal starts 100 pixels from the edges of the window.
    fn open(setup: &str, cx: &mut TestAppContext) -> (Entity<Holder>, gpui_kit::WindowHandle<gpui_kit::component::Root>, tempfile::TempDir) {
        // The program writes from its own thread.
        cx.executor().allow_parking();
        let profile = tempfile::tempdir().unwrap();
        let program = Program {
            path: "/bin/sh".into(),
            args: vec!["-c".into(), format!("stty raw -echo; printf '{setup}ready'; exec cat -v")],
            env: std::env::vars().collect(),
            folder: profile.path().into(),
        };
        let terminal = cx.update(|cx| Terminal::open(program, Keep::default(), cx)).unwrap();
        let (holder, window) = crate::store::test_window(profile.path(), cx, |_, _| Holder(Some(terminal)));
        cx.update(crate::init_keys);
        wait(&holder, cx, "ready");
        step(&window, cx, |window, cx| {
            window.activate_window();
            window.render_frame(cx);
            let focus = terminal_of(&holder, cx).read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        (holder, window, profile)
    }

    fn terminal_of(holder: &Entity<Holder>, cx: &App) -> Entity<Terminal> {
        holder.read(cx).0.clone().unwrap()
    }

    fn wait(holder: &Entity<Holder>, cx: &mut TestAppContext, text: &str) {
        let term = cx.update(|cx| terminal_of(holder, cx).read(cx).term.clone());
        let mut all = String::new();
        for _ in 0..500 {
            let term = term.lock();
            all = term.bounds_to_string(CellPoint::new(term.topmost_line(), Column(0)), CellPoint::new(term.bottommost_line(), term.last_column()));
            drop(term);
            if all.contains(text) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the terminal does not show {text}, but {all}");
    }

    fn selected(holder: &Entity<Holder>, cx: &mut TestAppContext) -> Option<String> {
        cx.update(|cx| terminal_of(holder, cx).read(cx).term.lock().selection_to_string())
    }

    fn down(at: Point<Pixels>, modifiers: Modifiers, window: &mut Window, cx: &mut App) {
        window.dispatch_event(MouseDownEvent { button: LEFT, position: at, modifiers, click_count: 1, first_mouse: false }.to_platform_input(), cx);
    }

    fn drag(at: Point<Pixels>, modifiers: Modifiers, window: &mut Window, cx: &mut App) {
        window.dispatch_event(MouseMoveEvent { position: at, pressed_button: Some(LEFT), modifiers }.to_platform_input(), cx);
    }

    #[gpui_kit::test]
    fn a_text_arrives_once_and_an_unfinished_one_does_not(cx: &mut TestAppContext) {
        let (holder, window, _profile) = open("", cx);
        step(&window, cx, |window, cx| {
            for key in ["a", "space", "shift-b", "up"] {
                window.press(key, cx);
            }
            let mut input = Input { terminal: terminal_of(&holder, cx).downgrade(), cursor: Bounds::default() };
            input.replace_and_mark_text_in_range(None, "nihao", None, window, cx);
            assert_eq!(input.marked_text_range(window, cx), Some(0..5));
            window.render_frame(cx);
            input.replace_text_in_range(None, "ok", window, cx);
            assert_eq!(input.marked_text_range(window, cx), None);
        });
        wait(&holder, cx, "readya B^[[Aok");
    }

    #[gpui_kit::test]
    fn the_mouse_goes_to_the_program_unless_shift_is_down(cx: &mut TestAppContext) {
        let (holder, window, _profile) = open(r"\033[?1002h\033[?1006h", cx);
        let from = point(px(109.), px(109.));
        let all = |modifiers: Modifiers, window: &mut Window, cx: &mut App| {
            down(from, modifiers, window, cx);
            // The first move stays in the cell, so the program does not hear of it.
            drag(from + point(px(1.), px(0.)), modifiers, window, cx);
            drag(from + point(px(30.), px(0.)), modifiers, window, cx);
            // The button goes up outside the terminal.
            window.dispatch_event(MouseUpEvent { button: LEFT, position: point(px(20.), px(20.)), modifiers, click_count: 1 }.to_platform_input(), cx);
        };
        step(&window, cx, |window, cx| all(Modifiers::default(), window, cx));
        wait(&holder, cx, "ready^[[<0;1;1M^[[<32;");
        wait(&holder, cx, ";1M^[[<0;1;1m");
        step(&window, cx, |window, cx| {
            window.dispatch_event(ScrollEvent { position: from, delta: ScrollDelta::Lines(point(0., -2.)), ..Default::default() }.to_platform_input(), cx);
        });
        wait(&holder, cx, "m^[[<65;1;1M^[[<65;1;1M");
        assert_eq!(selected(&holder, cx), None);
        step(&window, cx, |window, cx| all(Modifiers::shift(), window, cx));
        assert!(selected(&holder, cx).is_some_and(|text| text.starts_with('r')));
    }

    #[gpui_kit::test]
    fn a_link_opens_with_the_key_of_the_shortcuts(cx: &mut TestAppContext) {
        // The program has the mouse, and the link still opens.
        let (holder, window, _profile) = open(r"\033[?1000hhttps://a.io/x ", cx);
        let at = point(px(130.), px(109.));
        step(&window, cx, |window, cx| down(at, Modifiers::default(), window, cx));
        assert_eq!(cx.opened_url(), None);
        step(&window, cx, |window, cx| {
            let modifiers = Modifiers::secondary_key(cx);
            window.dispatch_event(MouseUpEvent { button: LEFT, position: at, modifiers, click_count: 1 }.to_platform_input(), cx);
            window.dispatch_event(MouseMoveEvent { position: at, pressed_button: None, modifiers }.to_platform_input(), cx);
            assert!(terminal_of(&holder, cx).read(cx).link.is_some());
            window.render_frame(cx);
            down(at, modifiers, window, cx);
        });
        assert_eq!(cx.opened_url().as_deref(), Some("https://a.io/x"));
    }

    #[gpui_kit::test]
    fn a_selection_goes_on_above_the_text(cx: &mut TestAppContext) {
        // More lines than the window has.
        let lines: String = (0..200).map(|i| format!("line{i}\\r\\n")).collect();
        let (holder, window, _profile) = open(&lines, cx);
        step(&window, cx, |window, cx| {
            down(point(px(130.), px(130.)), Modifiers::default(), window, cx);
            drag(point(px(130.), px(10.)), Modifiers::default(), window, cx);
        });
        let offset = |cx: &mut TestAppContext| cx.update(|cx| terminal_of(&holder, cx).read(cx).term.lock().grid().display_offset());
        let before = offset(cx);
        assert!(before > 0);
        // The pointer stays, and the text goes on.
        cx.executor().advance_clock(super::SCROLL);
        cx.run_until_parked();
        assert!(offset(cx) > before);
        assert!(selected(&holder, cx).unwrap().lines().count() > 2);
    }

    #[gpui_kit::test]
    fn shift_shows_the_history(cx: &mut TestAppContext) {
        let lines: String = (0..200).map(|i| format!("line{i}\\r\\n")).collect();
        let (holder, window, _profile) = open(&lines, cx);
        for (key, is_down) in [("shift-pageup", false), ("shift-end", true), ("shift-home", false), ("x", true)] {
            step(&window, cx, |window, cx| window.press(key, cx));
            assert_eq!(cx.update(|cx| terminal_of(&holder, cx).read(cx).term.lock().grid().display_offset()) == 0, is_down, "{key}");
        }
    }

    #[gpui_kit::test]
    fn the_program_knows_the_focus_and_ends_with_the_tab(cx: &mut TestAppContext) {
        let (holder, window, _profile) = open(r"\033[?1004h", cx);
        step(&window, cx, |window, cx| window.blur(cx));
        wait(&holder, cx, "^[[O");
        // No frame comes after this when the app quits, and the last one must not keep the program.
        let terminal = cx.update(|cx| terminal_of(&holder, cx).downgrade());
        cx.update(|cx| holder.update(cx, |holder, _| holder.0 = None));
        assert!(terminal.upgrade().is_none());
    }
}
