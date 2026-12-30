//! A terminal in a tab: a program in a pseudo-terminal, drawn as a grid of cells.

use std::any::Any;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use alacritty_terminal::Term;
use alacritty_terminal::event::{Event as TermEvent, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point as CellPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Osc52, TermMode};
use alacritty_terminal::tty::{self, Options, Shell};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};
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
    /// The part of a line that the wheel has moved so far.
    wheel: f32,
    ended: bool,
    keep: Keep,
    pid: Option<u32>,
    _events: Task<()>,
}

impl EventEmitter<Exited> for Terminal {}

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
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else { return };
        let bracketed = self.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
        self.type_bytes(pasted(&text, bracketed), cx);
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
        if let Some(bytes) = key_bytes(key, mode) {
            self.type_bytes(bytes, cx);
            cx.stop_propagation();
        }
    }

    fn on_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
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

    fn on_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selecting || event.pressed_button != Some(MouseButton::Left) {
            return;
        }
        let mut term = self.term.lock();
        let grid = self.size.get();
        if event.position.y < grid.origin.y {
            term.scroll_display(Scroll::Delta(1));
        } else if event.position.y > grid.origin.y + grid.cell.height * grid.lines as f32 {
            term.scroll_display(Scroll::Delta(-1));
        }
        let (point, side) = grid.at(event.position, term.grid().display_offset());
        if let Some(selection) = &mut term.selection {
            selection.update(point, side);
        }
        cx.notify();
    }

    fn on_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.selecting = false;
        let mut term = self.term.lock();
        if term.selection.as_ref().is_some_and(Selection::is_empty) {
            term.selection = None;
        }
        drop(term);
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
        let mut term = self.term.lock();
        // shortcut: programs get no mouse events, add mouse reports when somebody needs the mouse in htop or tmux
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
        ]);
    }
}

fn copies_on_select(cx: &App) -> bool {
    store(cx).read(cx).state.preferences.terminal_copy_on_select
}

impl Render for Terminal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = cx.global::<ActiveTheme>().terminal.clone();
        let (term, sender, shared, last) = (self.term.clone(), self.sender.clone(), self.size.clone(), self.screen.clone());
        let config = &store(cx).read(cx).state.preferences.terminal_config;
        let family = theme::mono(&config.font_family, cx);
        let font_size = px(config.font_size.clamp(6., 60.));
        let focused = self.focus.is_focused(window) && !self.ended;
        let background = palette.background;
        let screen = canvas(
            move |bounds, window, _| {
                let font = font(family);
                let system = window.text_system();
                let width = system.ch_advance(system.resolve_font(&font), font_size).unwrap_or(font_size * 0.6);
                let cell = size(width, (font_size * 1.35).round());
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
                    Frame::new(term, cell, &palette, &font, focused)
                });
                if !is_new {
                    // The program can be quiet after this, and then nothing else would show its last lines.
                    window.request_animation_frame();
                }
                frame
            },
            move |bounds, frame, window, cx| {
                if let Some(frame) = frame {
                    frame.paint(bounds.origin, font_size, window, cx);
                }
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
            .cursor_text()
            .on_action(cx.listener(|this, _: &Tab, _, cx| this.type_bytes(b"\t".to_vec(), cx)))
            .on_action(cx.listener(|this, _: &BackTab, _, cx| this.type_bytes(b"\x1b[Z".to_vec(), cx)))
            .on_action(cx.listener(|this, _: &Escape, _, cx| this.type_bytes(b"\x1b".to_vec(), cx)))
            .on_action(cx.listener(|this, _: &Copy, _, cx| this.copy(cx)))
            .on_action(cx.listener(|this, _: &Paste, _, cx| this.paste(cx)))
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_down))
            .on_mouse_down(MouseButton::Right, cx.listener(|this, _, window, cx| {
                window.focus(&this.focus, cx);
                if copies_on_select(cx) {
                    this.paste(cx);
                }
            }))
            .on_mouse_move(cx.listener(Self::on_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, event, window, cx| {
                if this.selecting {
                    this.on_up(event, window, cx);
                }
            }))
            .on_scroll(cx.listener(Self::on_wheel))
            .child(screen.size_full())
    }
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
}

impl Frame {
    fn new(term: &Term<Proxy>, cell: Size<Pixels>, palette: &TerminalPalette<Hsla>, font: &Font, focused: bool) -> Self {
        let content = term.renderable_content();
        let offset = content.display_offset as i32;
        let (mut segments, mut boxes) = (Vec::<Segment>::new(), Vec::<(usize, usize, usize, Hsla)>::new());
        let selected = if focused { palette.selection_background } else { palette.selection_inactive_background };
        let cursor_line = content.cursor.point.line.0 + offset;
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
            let underlined = item.flags.intersects(Flags::ALL_UNDERLINES);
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
        Self { cell, segments, boxes, cursor }
    }

    fn paint(&self, origin: Point<Pixels>, font_size: Pixels, window: &mut Window, cx: &mut App) {
        let cell = self.cell;
        let place = |line: usize, column: usize| origin + point(cell.width * column as f32, cell.height * line as f32);
        let area = |line, column, count: usize| Bounds::new(place(line, column), size(cell.width * count as f32, cell.height));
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
            _ = line.paint(place(segment.line, segment.column), cell.height, TextAlign::Left, None, window, cx);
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

/// What xterm sends for a key. `None` when the key is not for the terminal.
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
        "space" if !m.control => " ".into(),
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
    // Option gives other characters on macOS, as in the default settings of Freelens.
    // shortcut: no input methods for Chinese or Japanese, add an input handler when somebody needs them
    key.key_char.as_ref().filter(|c| !c.is_empty()).map(|c| c.clone().into_bytes())
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;
    use std::sync::Arc;

    use alacritty_terminal::Term;
    use alacritty_terminal::sync::FairMutex;
    use alacritty_terminal::term::{Config, TermMode};
    use futures::channel::mpsc;
    use gpui_kit::{Keystroke, Modifiers, Size};

    use super::{Frame, Grid, MISSES, Proxy, Screen, key_bytes, pasted};

    #[test]
    fn a_busy_emulator_does_not_hold_the_window() {
        let grid = Grid { columns: 10, lines: 2, ..Grid::default() };
        let proxy = Proxy { events: mpsc::unbounded().0, awake: Arc::default() };
        let term = FairMutex::new(Term::new(Config::default(), &grid, proxy));
        let frame = |_: &mut Term<Proxy>| Frame { cell: Size::default(), segments: Vec::new(), boxes: Vec::new(), cursor: None };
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
        let cases = [("a", "a"), ("ctrl-c", "\x03"), ("ctrl-space", "\0"), ("up", "\x1b[A"), ("ctrl-right", "\x1b[1;5C"), ("alt-left", "\x1bb"), ("delete", "\x1b[3~"),
            ("shift-f5", "\x1b[15;2~"), ("enter", "\r"), ("backspace", "\x7f"), ("cmd-left", "\x01"), ("ctrl-alt-a", "\x1b\x01"), ("space", " ")];
        for (name, expected) in cases {
            assert_eq!(key(name).as_deref(), Some(expected), "{name}");
        }
        assert_eq!(key("cmd-w"), None);
        assert_eq!(key_bytes(&Keystroke::parse("up").unwrap(), TermMode::APP_CURSOR).unwrap(), b"\x1bOA");
        let cyrillic = Keystroke { key: "a".into(), key_char: Some("\u{444}".into()), modifiers: Modifiers::default() };
        assert_eq!(key_bytes(&cyrillic, TermMode::NONE).unwrap(), "\u{444}".as_bytes());
    }

    #[test]
    fn a_paste_cannot_end_itself() {
        assert_eq!(pasted("a\nb", false), b"a\rb");
        assert_eq!(pasted("a\x1b[201~\nrm x\r\n", true), b"\x1b[200~a[201~\rrm x\r\x1b[201~");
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
