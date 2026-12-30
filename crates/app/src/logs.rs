//! The tab with the logs of a pod, or of all pods of a workload.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::ops::Range;

use alacritty_terminal::vte::ansi::{Attr, Color, Handler, NamedColor, Processor, Rgb};
use futures::StreamExt;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::{Disableable as _, WindowExt as _};
use gpui_kit::prelude::*;
use gpui_kit::*;
use rens_core::actions::run;
use rens_core::json::Json;
use rens_core::logs::{self, Line, Log, PAGE, Source, Update};
use rens_core::model::natural;
use rens_core::overview::Pod;
use rens_core::theme::TerminalPalette;
use rens_core::watch::{self, Item as _, Query};
use rens_core::{details, files, format, menu};
use regex::{Regex, RegexBuilder};
use serde_json::Value;

use crate::dock::Link;
use crate::store::store;
use crate::terminal::indexed;
use crate::theme::{ActiveTheme, pal};
use crate::ui::{self, px};

const FONT: &str = "RobotoMono Nerd Font";
const FONT_SIZE: f32 = 12.;
/// The colours of the pod names, as numbers of xterm.
const TAGS: [usize; 6] = [30, 130, 129, 28, 27, 162];

/// The lines with matches by the number of the line. Each has the number of matches up to its end, so that many matches in a line take no more memory than one.
#[derive(Default)]
struct Matches {
    lines: VecDeque<(u64, usize)>,
    /// The matches of the lines that went away.
    gone: usize,
}

impl Matches {
    fn end(&self) -> usize {
        self.lines.back().map_or(self.gone, |(_, end)| *end)
    }

    fn len(&self) -> usize {
        self.end() - self.gone
    }

    /// `line` comes after all lines that are here.
    fn push(&mut self, line: u64, count: usize) {
        if count > 0 {
            self.lines.push_back((line, self.end() + count));
        }
    }

    /// The line of a match, and the number of the match in this line.
    fn get(&self, n: usize) -> Option<(u64, usize)> {
        let n = self.gone + n;
        let at = self.lines.partition_point(|(_, end)| *end <= n);
        let before = at.checked_sub(1).and_then(|i| self.lines.get(i)).map_or(self.gone, |(_, end)| *end);
        self.lines.get(at).map(|(line, _)| (*line, n - before))
    }

    /// Keeps the matches of these lines. Returns how many went away at the top.
    fn keep(&mut self, lines: Range<u64>) -> usize {
        self.lines.truncate(self.lines.partition_point(|(line, _)| *line < lines.end));
        let before = self.gone;
        while let Some((_, end)) = self.lines.front().copied().filter(|(line, _)| *line < lines.start) {
            self.gone = end;
            self.lines.pop_front();
        }
        self.gone - before
    }
}

/// The search in the lines. It reads them in the background, and new lines wait until the end of the job before.
#[derive(Default)]
struct Finder {
    text: Option<Regex>,
    matches: Matches,
    /// The matches of the lines before this one are known.
    done: u64,
    /// While a job runs: the lines before this one are still as the job has them.
    valid: Option<u64>,
    /// The user wants to see the first match.
    reveal: bool,
    _job: Option<Task<()>>,
}

impl Finder {
    /// The lines from this number on changed.
    fn forget(&mut self, from: u64) {
        self.done = self.done.min(from);
        self.valid = self.valid.map(|valid| valid.min(from));
        self.matches.keep(0..from);
    }

    fn set(&mut self, text: Option<Regex>) {
        self.forget(0);
        (self.matches, self.text) = (Matches::default(), text);
        self.reveal = true;
    }

    /// Takes the counts of the lines from `start` on.
    fn take(&mut self, start: u64, counts: Vec<usize>) {
        let valid = self.valid.take().unwrap_or_default();
        if valid < start {
            return;
        }
        for (line, count) in (start..valid).zip(counts) {
            self.matches.push(line, count);
            self.done = line + 1;
        }
    }
}

fn count(find: &Regex, texts: &[Arc<str>]) -> Vec<usize> {
    // Only a few lines have colours.
    texts.iter().map(|text| if text.contains('\u{1b}') { find.find_iter(&Colored::parse(text).text).count() } else { find.find_iter(text).count() }).collect()
}

/// The text of lines as the user sees it, without colours.
struct Plain {
    lines: Vec<Line>,
    /// The names of the pods, when the text has them.
    sources: Vec<String>,
    timestamps: bool,
}

impl Plain {
    fn text(&self) -> String {
        let mut out = String::new();
        for line in &self.lines {
            if let Some(pod) = self.sources.get(usize::from(line.source)) {
                out.push_str(&format!("[{pod}] "));
            }
            if self.timestamps {
                out.push_str(&line.stamp());
                out.push(' ');
            }
            out.push_str(&Colored::parse(&line.text).text);
            out.push('\n');
        }
        out
    }
}

/// The tab shows another pod now.
pub struct Renamed(pub SharedString);

pub struct LogView {
    link: Link,
    namespace: String,
    /// The pod of the tab, or the workload with all its pods.
    name: String,
    /// `Deployment web`
    owner: Option<String>,
    is_workload: bool,
    /// All pods of the workload, or the ones with the same owner, in the order of their names.
    pods: Vec<String>,
    /// shortcut: the containers of the first pod or of the template, read each pod again if siblings can differ
    containers: Vec<(String, bool)>,
    default: String,
    container: String,
    previous: bool,
    tail: i64,
    /// The pods that lines belong to. A pod keeps its number when it is gone.
    sources: Vec<String>,
    streams: HashMap<String, Task<()>>,
    /// The pods that have not sent their first lines, and the lines of the others.
    waiting: Option<(HashSet<String>, Log)>,
    lines: Log,
    /// The bytes of the longest line, for the width without word wrap.
    longest: usize,
    errors: HashMap<String, SharedString>,
    list: ListState,
    across: ScrollHandle,
    search: Entity<InputState>,
    find: Finder,
    current: usize,
    /// The numbers of the first and of the last selected line. The first one can be below.
    selected: Option<(u64, u64)>,
    selecting: bool,
    focus: FocusHandle,
    _pods: Task<()>,
    _search: Subscription,
}

impl EventEmitter<Renamed> for LogView {}

impl Focusable for LogView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

actions!(logs, [Find, Copy, SelectAll]);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(secondary!("f"), Find, Some("Logs")),
        KeyBinding::new(secondary!("c"), Copy, Some("LogLines")),
        KeyBinding::new(secondary!("a"), SelectAll, Some("LogLines")),
    ]);
}

impl LogView {
    /// `object` is a pod or a workload. Without `container` the default one is shown.
    pub fn new(link: Link, object: &Value, container: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let kind = object.str("/kind");
        let is_workload = kind != "Pod";
        let name = object.str("/metadata/name").to_owned();
        let containers: Vec<_> = if is_workload {
            let of = |list, init| object.list(list).iter().map(move |c| (c.str("/name").to_owned(), init));
            of("/spec/template/spec/containers", false).chain(of("/spec/template/spec/initContainers", true)).collect()
        } else {
            menu::containers(object).into_iter().map(|c| (c.name.to_owned(), c.init)).collect()
        };
        let names: Vec<_> = containers.iter().map(|(name, _)| name.as_str()).collect();
        let template = if is_workload { object.at("/spec/template") } else { object };
        let default = logs::default_container(template, &names).unwrap_or_default().to_owned();
        let parent = object.list("/metadata/ownerReferences").first();
        let (owner, uid) = match parent {
            _ if is_workload => (Some(format!("{kind} {name}")), object.str("/metadata/uid")),
            Some(parent) => (Some(format!("{} {}", parent.str("/kind"), parent.str("/name"))), parent.str("/uid")),
            None => (None, ""),
        };
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search...").clean_on_escape());
        let _search = cx.subscribe_in(&search, window, |this, search, event, _, cx| match event {
            InputEvent::Change => {
                let text = search.read(cx).value();
                // An escaped text is always a correct expression.
                this.find.set(Some(text.as_str()).filter(|t| !t.is_empty()).and_then(|t| RegexBuilder::new(&regex::escape(t)).case_insensitive(true).build().ok()));
                this.current = 0;
                this.search(cx);
                cx.notify();
            }
            InputEvent::PressEnter { shift, .. } => this.step(!shift, cx),
            _ => {}
        });
        let mut this = Self {
            namespace: object.str("/metadata/namespace").to_owned(),
            pods: if is_workload { Vec::new() } else { vec![name.clone()] },
            name,
            owner,
            is_workload,
            container: container.unwrap_or_else(|| default.clone()),
            containers,
            default,
            previous: false,
            tail: PAGE,
            sources: Vec::new(),
            streams: HashMap::new(),
            waiting: None,
            lines: Log::default(),
            longest: 0,
            errors: HashMap::new(),
            list: ListState::new(0, ListAlignment::Top, px(400.)),
            across: ScrollHandle::new(),
            search,
            find: Finder::default(),
            current: 0,
            selected: None,
            selecting: false,
            focus: cx.focus_handle(),
            link,
            _pods: Task::ready(()),
            _search,
        };
        this.list.set_follow_mode(FollowMode::Tail);
        // The pods of a deployment belong to its replica sets.
        let labels = if kind == "Deployment" { details::query(object.at("/spec/selector")) } else { String::new() };
        this.follow_pods(labels, uid.to_owned(), cx);
        if !is_workload {
            this.reload(cx);
        }
        this
    }

    pub fn title(&self) -> String {
        if self.is_workload { self.owner.clone().unwrap_or_default() } else { format!("Pod {}", self.name) }
    }

    /// Keeps the list of pods. Without labels and without an owner there is nothing to follow.
    fn follow_pods(&mut self, labels: String, owner: String, cx: &mut Context<Self>) {
        if labels.is_empty() && owner.is_empty() {
            return;
        }
        let place = self.link.cluster.kind("", "Pod").and_then(|kind| Some((kind.clone(), self.link.cluster.query(kind, std::slice::from_ref(&self.namespace))?)));
        let Some((kind, place)) = place else {
            if self.is_workload {
                self.errors.insert(String::new(), "You may not list the pods of this workload.".into());
            }
            return;
        };
        let by_owner = labels.is_empty();
        let query = Query { labels, ..place };
        let mut updates = self.link.cluster.follow(kind, query, Pod::read);
        self._pods = cx.spawn(async move |this, cx| {
            let mut found: HashMap<_, String> = HashMap::new();
            loop {
                let (rows, deleted) = match updates.next().await {
                    watch::Update::Reset(_, rows) => {
                        found.clear();
                        (rows, Vec::new())
                    }
                    watch::Update::Change(rows, deleted) => (rows, deleted),
                    watch::Update::Complete | watch::Update::Polled => continue,
                    watch::Update::Failed(_, error, _) => {
                        _ = this.update(cx, |this, cx| {
                            this.errors.insert(String::new(), error.into());
                            cx.notify();
                        });
                        continue;
                    }
                };
                for uid in deleted {
                    found.remove(&uid);
                }
                let own = rows.into_iter().filter(|r| !by_owner || r.owners.iter().any(|o| **o == *owner));
                found.extend(own.map(|r| (r.uid().clone(), r.name.to_string())));
                let mut names: Vec<_> = found.values().cloned().collect();
                names.sort_by(|a, b| natural(a, b));
                if this.update(cx, |this, cx| this.set_pods(names, cx)).is_err() {
                    return;
                }
            }
        });
    }

    fn set_pods(&mut self, pods: Vec<String>, cx: &mut Context<Self>) {
        self.errors.remove("");
        self.pods = pods;
        cx.notify();
        if !self.is_workload {
            return;
        }
        let wanted = self.wanted(cx);
        self.streams.retain(|pod, _| wanted.contains(pod));
        self.errors.retain(|pod, _| wanted.contains(pod));
        // A pod that is gone sends no first lines.
        if let Some((pods, _)) = &mut self.waiting {
            pods.retain(|pod| wanted.contains(pod));
            if pods.is_empty() {
                self.replace(cx);
            }
        }
        if self.sources.is_empty() {
            return self.reload(cx);
        }
        for pod in wanted {
            // A pod that comes later adds its lines to the ones on the screen.
            if !self.streams.contains_key(&pod) {
                self.start(pod, cx);
            }
        }
    }

    /// The pods whose logs this tab reads.
    fn wanted(&self, cx: &App) -> Vec<String> {
        if !self.is_workload {
            return vec![self.name.clone()];
        }
        let limit = store(cx).read(cx).state.preferences.log_viewer_preferences.max_combined_logs_pods.clamp(1, 100);
        self.pods.iter().take(limit).cloned().collect()
    }

    /// Reads the logs again. The old lines stay until the first new ones are complete.
    fn reload(&mut self, cx: &mut Context<Self>) {
        let wanted = self.wanted(cx);
        self.streams.clear();
        self.sources.clear();
        self.errors.clear();
        self.waiting = (!wanted.is_empty()).then(|| (wanted.iter().cloned().collect(), Log::default()));
        for pod in wanted {
            self.start(pod, cx);
        }
        cx.notify();
    }

    fn start(&mut self, pod: String, cx: &mut Context<Self>) {
        let index = self.sources.iter().position(|s| *s == pod).unwrap_or_else(|| {
            self.sources.push(pod.clone());
            self.sources.len() - 1
        });
        let source = Source { pod: pod.clone(), container: self.container.clone() };
        let mut updates = logs::follow(self.link.cluster.client.clone(), &self.namespace, vec![source], self.tail, self.previous);
        let own = pod.clone();
        let task = cx.spawn(async move |this, cx| {
            while let Some(update) = updates.updates.next().await {
                let shown = this.update(cx, |this, cx| match update {
                    Update::Lines(mut lines) => {
                        lines.iter_mut().for_each(|l| l.source = index as u16);
                        if !lines.is_empty() {
                            this.errors.remove(&own);
                        }
                        match &mut this.waiting {
                            // This keeps the newest lines only.
                            Some((_, all)) => _ = all.merge(lines),
                            None => this.add(lines, cx),
                        }
                    }
                    Update::Loaded => {
                        if let Some((pods, _)) = &mut this.waiting {
                            pods.remove(&own);
                            if pods.is_empty() {
                                this.replace(cx);
                            }
                        }
                    }
                    Update::Failed(_, error) => {
                        this.errors.insert(own.clone(), error.into());
                        cx.notify();
                    }
                });
                if shown.is_err() {
                    return;
                }
            }
        });
        self.streams.insert(pod, task);
    }

    /// Puts the first lines of all pods on the screen.
    fn replace(&mut self, cx: &mut Context<Self>) {
        let Some((_, new)) = self.waiting.take() else { return };
        let top = self.list.logical_scroll_top();
        // The line at the top stays where it is when older lines come before it.
        let anchor = self.lines.get(top.item_ix).filter(|_| !self.list.is_following_tail()).cloned();
        self.lines = new;
        self.longest = self.lines.iter().map(|l| l.text.len()).max().unwrap_or_default();
        // The height of a line that does not wrap. Without it, the scroll bar knows only the drawn lines.
        self.list.reset_with_uniform_height(self.lines.len(), px(22.));
        let place = anchor.and_then(|a| self.lines.iter().position(|l| l.time == a.time && l.text == a.text));
        match place {
            Some(item_ix) => self.list.scroll_to(ListOffset { item_ix, offset_in_item: top.offset_in_item }),
            None => {
                self.list.set_follow_mode(FollowMode::Tail);
                self.list.scroll_to_end();
            }
        }
        (self.selected, self.current) = (None, 0);
        self.find.forget(0);
        self.search(cx);
        cx.notify();
    }

    fn add(&mut self, new: Vec<Line>, cx: &mut Context<Self>) {
        self.longest = new.iter().map(|l| l.text.len()).max().unwrap_or_default().max(self.longest);
        let (first, before) = (self.lines.start(), self.lines.len());
        let (moved, gone) = self.lines.merge(new);
        // First the end of the list, so the numbers at its start are still right.
        self.list.splice(moved..before, self.lines.len() + gone.min(moved) - moved);
        self.list.splice(0..gone.min(moved), 0);
        self.find.forget(first + moved as u64);
        self.current = self.current.saturating_sub(self.find.matches.keep(self.lines.start()..u64::MAX));
        self.selected = self.selected.filter(|(a, b)| *a.min(b) >= self.lines.start());
        self.search(cx);
        cx.notify();
    }

    /// Searches the lines that no search has read.
    fn search(&mut self, cx: &mut Context<Self>) {
        let Some(find) = self.find.text.clone().filter(|_| self.find.valid.is_none()) else { return };
        let (start, end) = (self.find.done.max(self.lines.start()), self.lines.end());
        let Some(from) = self.lines.place(start) else { return };
        let texts: Vec<_> = self.lines.range(from..).map(|l| l.text.clone()).collect();
        self.find.valid = Some(end);
        self.find._job = Some(cx.spawn(async move |this, cx| {
            let counts = cx.background_spawn(async move { count(&find, &texts) }).await;
            // The tab can be closed before the end of the search.
            _ = this.update(cx, |this, cx| {
                this.find.take(start, counts);
                this.find.matches.keep(this.lines.start()..u64::MAX);
                if this.find.reveal && this.find.matches.len() > 0 {
                    this.find.reveal = false;
                    this.show_match(cx);
                }
                this.search(cx);
                cx.notify();
            });
        }));
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let count = self.find.matches.len();
        if count > 0 {
            self.current = (self.current + if forward { 1 } else { count - 1 }) % count;
        }
        self.show_match(cx);
    }

    fn show_match(&mut self, cx: &mut Context<Self>) {
        if let Some(line) = self.find.matches.get(self.current).and_then(|(line, _)| self.lines.place(line)) {
            self.list.pause_following_tail();
            self.list.scroll_to_reveal_item(line);
        }
        cx.notify();
    }

    fn select_pod(&mut self, pod: String, cx: &mut Context<Self>) {
        self.name = pod;
        cx.emit(Renamed(self.title().into()));
        self.restart(cx);
    }

    /// Reads another log, so the place in the old one does not matter.
    fn restart(&mut self, cx: &mut Context<Self>) {
        self.tail = PAGE;
        self.lines = Log::default();
        self.list.reset(0);
        self.find.forget(0);
        self.selected = None;
        self.reload(cx);
    }

    /// The user scrolled to the first line.
    fn load_more(&mut self, cx: &mut Context<Self>) {
        // A log with fewer lines than asked for has no older ones.
        if self.waiting.is_none() && self.lines.len() as i64 >= self.tail && self.lines.len() < logs::MAX_LINES {
            self.tail += PAGE;
            self.reload(cx);
        }
    }

    fn set_preference(&self, change: impl FnOnce(&mut rens_core::state::LogPreferences), cx: &mut Context<Self>) {
        store(cx).update(cx, |store, cx| store.change(cx, |state| change(&mut state.preferences.log_viewer_preferences)));
        // The height of each line is another one now.
        self.list.remeasure();
        cx.notify();
    }

    fn plain(&self, range: Range<usize>, cx: &App) -> Plain {
        let timestamps = store(cx).read(cx).state.preferences.log_viewer_preferences.show_timestamps;
        let sources = if self.is_workload { self.sources.clone() } else { Vec::new() };
        Plain { lines: self.lines.iter().skip(range.start).take(range.len()).cloned().collect(), sources, timestamps }
    }

    fn copy(&self, cx: &mut Context<Self>) {
        let place = |number| self.lines.place(number);
        if let Some((a, b)) = self.selected.and_then(|(a, b)| Some((place(a.min(b))?, place(a.max(b))?))) {
            let plain = self.plain(a..b + 1, cx);
            cx.spawn(async move |_, cx| {
                let text = cx.background_spawn(async move { plain.text() }).await;
                cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(text)));
            })
            .detach();
        }
    }

    fn download(&self, all: bool, window: &mut Window, cx: &mut Context<Self>) {
        let answer = cx.prompt_for_new_path(&files::home().join("Downloads"), Some(&logs::file_name(&self.name)));
        let (client, namespace, previous) = (self.link.cluster.client.clone(), self.namespace.clone(), self.previous);
        let sources: Vec<_> = self.wanted(cx).into_iter().map(|pod| Source { pod, container: self.container.clone() }).collect();
        let timestamps = store(cx).read(cx).state.preferences.log_viewer_preferences.show_timestamps;
        cx.spawn_in(window, async move |this, cx| {
            // `None` is a dialog that the user cancelled.
            let path = match answer.await {
                Ok(Ok(Some(path))) => path,
                Ok(Err(error)) => {
                    _ = this.update_in(cx, |_, window, cx| window.push_notification(Notification::error(error.to_string()), cx));
                    return;
                }
                _ => return,
            };
            let file = path.clone();
            let result = if all {
                run(async move { logs::save(client, &namespace, &sources, previous, timestamps, &file).await }).await
            } else {
                let Ok(plain) = this.read_with(cx, |this, cx| this.plain(0..this.lines.len(), cx)) else { return };
                cx.background_spawn(async move { std::fs::write(file, plain.text()).map_err(Into::into) }).await
            };
            let note = match result {
                Ok(()) => Notification::success(format!("The log is in {}.", path.display())),
                Err(error) => Notification::error(format!("The log was not saved: {error}")),
            };
            // Without a window nobody can read the message.
            _ = this.update_in(cx, |_, window, cx| window.push_notification(note, cx));
        })
        .detach();
    }

    fn render_line(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(line) = self.lines.get(ix) else { return Empty.into_any_element() };
        let number = self.lines.start() + ix as u64;
        let p = pal(cx);
        let preferences = &store(cx).read(cx).state.preferences.log_viewer_preferences;
        let (wrap, timestamps) = (preferences.show_word_wrap, preferences.show_timestamps);
        let palette = &cx.global::<ActiveTheme>().terminal;
        let plain = TextRun { len: 0, font: font(FONT), color: p.logs_foreground, background_color: None, underline: None, strikethrough: None };
        let (mut text, mut runs) = (String::new(), Vec::new());
        if let Some(pod) = self.sources.get(usize::from(line.source)).filter(|_| self.is_workload) {
            let color = TAGS.get(usize::from(line.source) % TAGS.len()).map_or(p.logs_foreground, |n| indexed(*n, palette));
            text = format!("[{pod}] ");
            runs.push(TextRun { len: text.len(), color, ..plain.clone() });
        }
        if timestamps {
            let stamp = line.stamp() + " ";
            runs.push(TextRun { len: stamp.len(), ..plain.clone() });
            text.push_str(&stamp);
        }
        let styled = Colored::parse(&line.text);
        let active = self.find.matches.get(self.current).filter(|(l, _)| *l == number).map(|(_, n)| n);
        let found: Vec<_> = self.find.text.iter().flat_map(|f| f.find_iter(&styled.text)).map(|m| m.range()).collect();
        runs.extend(styled.runs(&found, active, &plain, palette));
        text.push_str(&styled.text);
        if text.is_empty() {
            // An empty line needs its height.
            text.push(' ');
            runs = vec![TextRun { len: 1, ..plain }];
        }
        let (hover, selected) = (p.log_row_hover_background, self.selected.is_some_and(|(a, b)| (a.min(b)..=a.max(b)).contains(&number)));
        div()
            .id(("log", number))
            .w_full()
            .px(px(16.))
            .py(px(2.))
            .min_h(px(18.))
            .when(!wrap, |el| el.whitespace_nowrap())
            .hover(move |s| s.bg(hover))
            .when(selected, |el| el.bg(p.primary.opacity(0.35)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    let first = this.selected.filter(|_| event.modifiers.shift).map_or(number, |(a, _)| a);
                    (this.selected, this.selecting) = (Some((first, number)), true);
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                if this.selecting && event.pressed_button == Some(MouseButton::Left) {
                    this.selected = this.selected.map(|(a, _)| (a, number));
                    cx.notify();
                }
            }))
            .child(StyledText::new(text).with_runs(runs))
            .into_any_element()
    }

    fn render_selectors(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let p = pal(cx);
        let badge = |name: &'static str, value: String| {
            div().flex().flex_none().items_center().gap(px(8.)).child(name).child(div().px(px(6.)).py(px(2.)).rounded(px(3.)).bg(p.dock_badge_background).child(value))
        };
        let this = cx.entity().downgrade();
        let pods = if self.is_workload {
            let (read, all) = (self.wanted(cx).len(), self.pods.len());
            badge("Pods", if read < all { format!("{read} of {all} pods") } else { format!("{all} {}", if all == 1 { "pod" } else { "pods" }) }).into_any_element()
        } else {
            let (this, pods, current) = (this.clone(), self.pods.clone(), self.name.clone());
            let button = Button::new("log-pod").outline().compact().label(self.name.clone()).dropdown_caret(true).dropdown_menu(move |mut menu, _, _| {
                for pod in &pods {
                    let (this, own) = (this.clone(), pod.clone());
                    // The tab can be closed while its menu is open.
                    menu = menu.item(PopupMenuItem::new(pod.clone()).checked(*pod == current).on_click(move |_, _, cx| _ = this.update(cx, |this, cx| this.select_pod(own.clone(), cx))));
                }
                menu.scrollable(true).max_h(px(320.))
            });
            div().flex().flex_none().items_center().gap(px(8.)).child("Pod").child(button).into_any_element()
        };
        let (containers, current, default) = (self.containers.clone(), self.container.clone(), self.default.clone());
        let title = |name: &str, default: &str| if name == default { format!("{name} (default)") } else { name.to_owned() };
        let label = title(&current, &default);
        let container = Button::new("log-container").outline().compact().label(label).dropdown_caret(true).dropdown_menu(move |mut menu, _, _| {
            for (head, init) in [("Containers", false), ("Init Containers", true)] {
                let group: Vec<_> = containers.iter().filter(|(_, i)| *i == init).collect();
                if group.is_empty() {
                    continue;
                }
                menu = menu.item(PopupMenuItem::label(head));
                for (name, _) in group {
                    let (this, own) = (this.clone(), name.clone());
                    menu = menu.item(PopupMenuItem::new(title(name, &default)).checked(*name == current).on_click(move |_, _, cx| {
                        _ = this.update(cx, |this, cx| {
                            this.container.clone_from(&own);
                            this.restart(cx);
                        });
                    }));
                }
            }
            menu.scrollable(true).max_h(px(320.))
        });
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .items_center()
            .gap(px(12.))
            .child(badge("Namespace", self.namespace.clone()))
            .children(self.owner.clone().map(|o| badge("Owner", o)))
            .child(pods)
            .child(div().flex().flex_none().items_center().gap(px(8.)).child("Container").child(container))
    }

    fn render_search(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let count = self.find.matches.len();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .when(self.find.text.is_some(), |el| el.child(format!("{} / {count}", if count == 0 { 0 } else { self.current + 1 })))
            .child(ui::icon_button("previous-match", "keyboard_arrow_up", "Previous", ui::ICON_SMALL, cx).on_click(cx.listener(|this, _, _, cx| this.step(false, cx))).test_support())
            .child(ui::icon_button("next-match", "keyboard_arrow_down", "Next", ui::ICON_SMALL, cx).on_click(cx.listener(|this, _, _, cx| this.step(true, cx))).test_support())
            .child(div().w(px(200.)).child(Input::new(&self.search).cleanable(true).suffix(ui::material("search", ui::ICON_SMALLEST))))
    }

    fn render_controls(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let p = pal(cx);
        let preferences = &store(cx).read(cx).state.preferences.log_viewer_preferences;
        let (timestamps, wrap, previous) = (preferences.show_timestamps, preferences.show_word_wrap, self.previous);
        let this = cx.entity().downgrade();
        let download = Button::new("download-logs").primary().compact().label("Download").disabled(self.lines.is_empty()).dropdown_caret(true).dropdown_menu(move |mut menu, _, _| {
            for (title, all) in [("Visible logs", false), ("All logs", true)] {
                let this = this.clone();
                menu = menu.item(PopupMenuItem::new(title).on_click(move |_, window, cx| _ = this.update(cx, |this, cx| this.download(all, window, cx))));
            }
            menu
        });
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(16.))
            .px(px(16.))
            .py(px(6.))
            .bg(p.dock_info_background)
            .child(div().flex_1().min_w_0().truncate().children(self.lines.front().map(|l| format!("Logs from {}", format::local_time(l.time.as_second())))))
            .child(
                ui::check("log-timestamps", "Show timestamps", timestamps, cx)
                    .on_click(cx.listener(move |this, _, _, cx| this.set_preference(|p| p.show_timestamps = !timestamps, cx)))
                    .test_support(),
            )
            .child(ui::check("log-wrap", "Word wrap", wrap, cx).on_click(cx.listener(move |this, _, _, cx| this.set_preference(|p| p.show_word_wrap = !wrap, cx))).test_support())
            .child(
                ui::check("log-previous", "Show previous terminated container", previous, cx)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.previous = !this.previous;
                        this.restart(cx);
                    }))
                    .test_support(),
            )
            .child(download)
    }
}

impl Render for LogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let preferences = &store(cx).read(cx).state.preferences.log_viewer_preferences;
        let (wrap, timestamps) = (preferences.show_word_wrap, preferences.show_timestamps);
        // The font is a part of the app. A failure gives a wide character.
        let advance = window.text_system().ch_advance(window.text_system().resolve_font(&font(FONT)), px(FONT_SIZE)).unwrap_or(px(FONT_SIZE));
        let tag = if self.is_workload { self.sources.iter().map(|s| s.len() + 3).max().unwrap_or_default() } else { 0 };
        let columns = self.longest + tag + if timestamps { 30 } else { 0 };
        let this = cx.entity().downgrade();
        self.list.set_scroll_handler(move |event, window, cx| {
            if event.visible_range.start == 0 {
                // The list calls this while the view is in use.
                let this = this.clone();
                window.defer(cx, move |_, cx| _ = this.update(cx, |this, cx| this.load_more(cx)));
            }
        });
        let note = if self.waiting.is_some() && self.lines.is_empty() {
            Some("Loading ...".to_owned())
        } else if self.lines.is_empty() {
            Some(if self.is_workload && self.pods.is_empty() { "This workload has no pods now.".into() } else { format!("There are no logs available for container {}", self.container) })
        } else {
            None
        };
        let mut errors: Vec<_> = self.errors.iter().map(|(pod, e)| if self.is_workload && !pod.is_empty() { format!("{pod}: {e}") } else { e.to_string() }).collect();
        errors.sort();
        errors.truncate(3);
        let rows = list(self.list.clone(), cx.processor(|this, ix, _, cx| this.render_line(ix, cx))).size_full();
        let lines = div()
            .id("log-lines")
            .key_context("LogLines")
            .track_focus(&self.focus)
            .size_full()
            .on_action(cx.listener(|this, _: &Copy, _, cx| this.copy(cx)))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                this.selected = (!this.lines.is_empty()).then(|| (this.lines.start(), this.lines.end() - 1));
                cx.notify();
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.selecting = false))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _, _, _| this.selecting = false))
            .map(|el| {
                if wrap {
                    el.child(rows)
                } else {
                    // Without the restriction the wheel moves the lines to the right first, because this area has no vertical scroll.
                    el.overflow_x_scroll().restrict_scroll_to_axis().track_scroll(&self.across).child(div().h_full().min_w_full().w(advance * columns as f32 + px(32.)).child(rows))
                }
            });
        div()
            .key_context("Logs")
            .on_action(cx.listener(|this, _: &Find, window, cx| this.search.update(cx, |search, cx| search.focus(window, cx))))
            .size_full()
            .flex()
            .flex_col()
            .child(div().flex().flex_none().items_center().gap(px(16.)).px(px(16.)).py(px(8.)).bg(p.dock_info_background).child(self.render_selectors(cx)).child(self.render_search(cx)))
            .children(errors.into_iter().map(|e| div().flex_none().px(px(16.)).py(px(4.)).text_color(p.color_error).child(e)))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .bg(p.logs_background)
                    .font_family(FONT)
                    .text_size(px(FONT_SIZE))
                    .line_height(px(18.))
                    .children(note.map(|n| div().absolute().inset_0().flex().items_center().justify_center().text_color(p.text_color_secondary).child(n)))
                    .child(lines)
                    .vertical_scrollbar(&self.list)
                    .when(!self.list.is_following_tail() && !self.lines.is_empty(), |el| {
                        el.child(div().absolute().top(px(12.)).right(px(16.)).child(Button::new("to-bottom").primary().compact().label("To bottom").on_click(cx.listener(|this, _, _, cx| {
                            this.list.set_follow_mode(FollowMode::Tail);
                            this.list.scroll_to_end();
                            cx.notify();
                        }))))
                    }),
            )
            .child(self.render_controls(cx))
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
struct Style {
    fg: Option<Color>,
    bg: Option<Color>,
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
    reverse: bool,
}

/// A line without its escape sequences, and the style of each part of it.
#[derive(Default)]
struct Colored {
    text: String,
    /// Where a style starts.
    marks: Vec<(usize, Style)>,
    style: Style,
}

impl Handler for Colored {
    fn input(&mut self, c: char) {
        if self.marks.last().map_or(Style::default(), |(_, s)| *s) != self.style {
            self.marks.push((self.text.len(), self.style));
        }
        self.text.push(c);
    }

    fn put_tab(&mut self, _: u16) {
        self.input('\t');
    }

    fn terminal_attribute(&mut self, attr: Attr) {
        let s = &mut self.style;
        match attr {
            Attr::Reset => *s = Style::default(),
            Attr::Bold => s.bold = true,
            Attr::Dim => s.dim = true,
            Attr::Italic => s.italic = true,
            Attr::Underline | Attr::DoubleUnderline | Attr::Undercurl | Attr::DottedUnderline | Attr::DashedUnderline => s.underline = true,
            Attr::Reverse => s.reverse = true,
            Attr::CancelBold => s.bold = false,
            Attr::CancelBoldDim => (s.bold, s.dim) = (false, false),
            Attr::CancelItalic => s.italic = false,
            Attr::CancelUnderline => s.underline = false,
            Attr::CancelReverse => s.reverse = false,
            Attr::Foreground(color) => s.fg = Some(color).filter(|c| *c != Color::Named(NamedColor::Foreground)),
            Attr::Background(color) => s.bg = Some(color).filter(|c| *c != Color::Named(NamedColor::Background)),
            _ => {}
        }
    }
}

impl Colored {
    fn parse(line: &str) -> Self {
        let mut out = Self::default();
        if line.contains('\u{1b}') {
            Processor::<alacritty_terminal::vte::ansi::StdSyncHandler>::new().advance(&mut out, line.as_bytes());
        } else {
            out.text.push_str(line);
        }
        out
    }

    /// The runs of the text, with the found parts marked. `active` is the number of the current one.
    fn runs(&self, found: &[Range<usize>], active: Option<usize>, plain: &TextRun, palette: &TerminalPalette<Hsla>) -> Vec<TextRun> {
        let mut cuts: Vec<_> = self.marks.iter().map(|(at, _)| *at).chain(found.iter().flat_map(|r| [r.start, r.end])).chain([0, self.text.len()]).collect();
        cuts.sort_unstable();
        cuts.dedup();
        let resolve = |color| match color {
            Color::Spec(Rgb { r, g, b }) => rgb(u32::from_be_bytes([0, r, g, b])).into(),
            Color::Indexed(index) => indexed(usize::from(index), palette),
            Color::Named(name) => indexed(name as usize, palette),
        };
        let run = |(start, end): (usize, usize)| {
            let style = self.marks.iter().rev().find(|(at, _)| *at <= start).map_or(Style::default(), |(_, s)| *s);
            let (mut fg, mut bg) = (style.fg.map_or(plain.color, resolve), style.bg.map(resolve));
            if style.reverse {
                (fg, bg) = (bg.unwrap_or(palette.background), Some(fg));
            }
            if let Some(n) = found.iter().position(|r| r.contains(&start)) {
                bg = Some(if active == Some(n) { rgb(0xff_a5_00).into() } else { rgba(0x8c_c4_74_b8).into() });
            }
            let mut run = TextRun { len: end - start, color: if style.dim { fg.opacity(0.6) } else { fg }, background_color: bg, ..plain.clone() };
            if style.bold {
                run.font.weight = FontWeight::BOLD;
            }
            if style.italic {
                run.font.style = FontStyle::Italic;
            }
            run.underline = style.underline.then(|| UnderlineStyle { thickness: px(1.), color: Some(fg), wavy: false });
            run
        };
        cuts.iter().copied().zip(cuts.iter().copied().skip(1)).map(run).collect()
    }
}

#[cfg(test)]
mod tests {
    use alacritty_terminal::vte::ansi::{Color, NamedColor};
    use gpui_kit::{TextRun, font, white};
    use regex::Regex;

    use rens_core::logs::Line;

    use super::{Colored, FONT, Finder, Matches, Plain};

    /// Compares with a list that has each match.
    #[test]
    fn matches_of_lines_that_come_and_go() {
        // The number of the first line, and how many matches each line has.
        let (mut start, mut lines) = (0, Vec::<usize>::new());
        let mut matches = Matches::default();
        for step in 0..60 {
            // New lines can come before some old ones, and the oldest lines go. Sometimes all old lines go.
            let moved = lines.len() - (step % 3).min(lines.len());
            lines.truncate(moved);
            matches.keep(0..start + moved as u64);
            for count in (0..step % 7).map(|n| (step + n) * 5 % 4) {
                matches.push(start + lines.len() as u64, count);
                lines.push(count);
            }
            let gone = if step % 17 == 16 { moved + 1 } else { (step % 5).min(moved) }.min(lines.len());
            let lost: usize = lines.drain(..gone).sum();
            start += gone as u64;
            assert_eq!(matches.keep(start..u64::MAX), lost);
            let wanted: Vec<_> = (start..).zip(&lines).flat_map(|(line, count)| (0..*count).map(move |n| (line, n))).collect();
            assert_eq!(matches.len(), wanted.len());
            assert_eq!((0..wanted.len()).filter_map(|n| matches.get(n)).collect::<Vec<_>>(), wanted);
            assert_eq!(matches.get(wanted.len()), None);
        }
    }

    #[test]
    fn a_search_reads_only_lines_that_did_not_move() {
        let find = || Some(Regex::new("x+").unwrap());
        let mut finder = Finder { text: find(), valid: Some(4), ..Finder::default() };
        // A late line moves the lines from 2 on while the job runs. The others keep their matches.
        finder.forget(2);
        finder.take(0, vec![1, 0, 5, 5]);
        assert_eq!((finder.matches.len(), finder.done, finder.valid), (1, 2, None));
        finder.valid = Some(4);
        finder.take(2, vec![0, 2]);
        assert_eq!((finder.matches.get(1), finder.done), (Some((3, 0)), 4));
        // Another text during a job.
        finder.valid = Some(5);
        finder.set(find());
        finder.take(4, vec![9]);
        assert_eq!((finder.matches.len(), finder.done, finder.valid), (0, 0, None));
        // All lines of the job changed.
        finder.valid = Some(9);
        finder.forget(3);
        finder.take(4, vec![9; 5]);
        assert_eq!((finder.matches.len(), finder.done), (0, 0));
    }

    #[test]
    fn plain_text_has_no_colours() {
        let line = |source, text: &str| Line { time: "2026-01-01T00:00:00Z".parse().unwrap(), source, text: text.into() };
        let lines = vec![line(0, "a \u{1b}[31mred"), line(1, "b")];
        let mut plain = Plain { lines, sources: vec!["p".into(), "q".into()], timestamps: false };
        assert_eq!(plain.text(), "[p] a red\n[q] b\n");
        plain.sources.clear();
        plain.timestamps = true;
        assert!(plain.text().lines().all(|l| l.starts_with("202") && !l.contains('[')));
    }

    #[test]
    fn colours_and_matches_make_runs() {
        let line = Colored::parse("a \u{1b}[1;31mréd\u{1b}[0m \u{1b}[38;5;200mx\u{1b}[2K\ty");
        assert_eq!(line.text, "a réd x\ty");
        let marks: Vec<_> = line.marks.iter().map(|(at, s)| (*at, s.bold, s.fg)).collect();
        assert_eq!(marks, [(2, true, Some(Color::Named(NamedColor::Red))), (6, false, None), (7, false, Some(Color::Indexed(200)))]);
        let theme = rens_core::theme::ThemeSource::parse(rens_core::theme::BUILT_IN[0]).unwrap().resolve(rens_core::theme::Variant::Dark, None).unwrap();
        let palette = theme.terminal.map(crate::theme::hsla);
        let plain = TextRun { len: 0, font: font(FONT), color: white(), background_color: None, underline: None, strikethrough: None };
        let found: Vec<_> = Regex::new("d +x").unwrap().find_iter(&line.text).map(|m| m.range()).collect();
        let runs = line.runs(&found, Some(0), &plain, &palette);
        assert_eq!(runs.iter().map(|r| r.len).sum::<usize>(), line.text.len());
        assert_eq!(runs.iter().map(|r| r.len).collect::<Vec<_>>(), [2, 3, 1, 1, 1, 2]);
        assert!(runs[2..5].iter().all(|r| r.background_color.is_some()) && runs[5].background_color.is_none());
    }
}
