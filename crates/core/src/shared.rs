//! One watcher for each list of a cluster, for all parts of the app that show or count it.

use std::any::{Any, TypeId};
use std::collections::VecDeque;
use std::future::poll_fn;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use futures::channel::mpsc;
use futures::stream::{BoxStream, SelectAll};
use futures::{SinkExt, StreamExt};
use kube::Client;
use serde_json::Value;
use tokio::sync::Notify;
use tokio::time::Instant;
use tracing::{Span, info_span};

use crate::cluster::{Cluster, RUNTIME};
use crate::kinds::Kind;
use crate::model::Row;
use crate::watch::{Item, Items, Query, Subscription, Update, start_list};

/// How long a watcher without readers goes on. A user often returns to the page before.
const LINGER: Duration = Duration::from_secs(30);

/// The time between two results of `Gather`. Nobody reads numbers faster, and to count thousands of objects takes a part of a core.
const PACE: Duration = Duration::from_millis(150);

/// The updates that wait for a reader. With more of them it gets the whole list instead.
const WAITING: usize = 16;

/// The locks here are held only to move what is ready: no request and no wait is inside.
/// The order is: the watches of a cluster, then the state of a list, then the queue of a reader.
fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Queue<T> {
    updates: Mutex<VecDeque<Update<T>>>,
    /// Wakes the reader.
    news: Notify,
}

struct State<T> {
    items: Items<T>,
    readers: Vec<Arc<Queue<T>>>,
}

impl<T: Item> State<T> {
    fn send(&mut self, update: Update<T>) {
        // The readers get the text of a failure too.
        _ = self.items.apply(update.clone());
        for reader in &self.readers {
            let mut waiting = lock(&reader.updates);
            if waiting.len() < WAITING {
                waiting.push_back(update.clone());
            } else {
                *waiting = self.items.replay().into();
            }
            reader.news.notify_one();
        }
    }
}

/// A watcher and the state of its list. It stops when nobody has it.
struct Shared<T> {
    state: Arc<Mutex<State<T>>>,
    task: tokio::task::AbortHandle,
}

impl<T> Drop for Shared<T> {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Entry {
    kind: Arc<Kind>,
    query: Query,
    item: TypeId,
    shared: Arc<dyn Any + Send + Sync>,
}

type Entries = Mutex<Vec<Entry>>;

/// The watchers of one cluster. Those without readers stop with the last copy of this.
#[derive(Clone, Default)]
pub struct Watches {
    entries: Arc<Entries>,
    /// The span of the cluster.
    span: Option<Span>,
}

impl Watches {
    pub(crate) fn of(span: Span) -> Self {
        Self { span: Some(span), ..Self::default() }
    }

    /// The next reader of each list gets a new watcher. The readers of now keep theirs.
    pub fn forget(&self) {
        // The state of a long list takes time to drop, so this is not under the lock.
        let old = std::mem::take(&mut *lock(&self.entries));
        RUNTIME.spawn_blocking(move || drop(old));
    }

    /// `T` and the kind must say which `project` it is.
    pub(crate) fn open<T: Item>(&self, client: &Client, kind: Arc<Kind>, query: Query, by_page: bool, project: impl Fn(&Value) -> T + Send + 'static) -> Reader<T> {
        let mut entries = lock(&self.entries);
        let is_same = |e: &Entry| Arc::ptr_eq(&e.kind, &kind) && e.item == TypeId::of::<T>() && e.query == query;
        let known = entries.iter().position(is_same);
        let shared = known.and_then(|ix| entries.get(ix)).and_then(|e| e.shared.clone().downcast::<Shared<T>>().ok());
        // A watcher with an error waits longer and longer. A new reader wants an answer now.
        let usable = shared.filter(|s| {
            let state = lock(&s.state);
            !state.readers.is_empty() || state.items.error().is_none()
        });
        let shared = usable.unwrap_or_else(|| {
            known.map(|ix| entries.swap_remove(ix));
            let state = Arc::new(Mutex::new(State { items: Items::default(), readers: Vec::new() }));
            let span = info_span!(parent: self.span.as_ref().and_then(Span::id), "watch", gvk = format!("{}/{}", kind.api.api_version, kind.api.kind), namespace = query.namespaces.join(","));
            let mut source = span.in_scope(|| start_list(client.clone(), kind.clone(), query.clone(), by_page, project));
            let target = state.clone();
            let task = RUNTIME.spawn(async move {
                while let Some(update) = source.updates.next().await {
                    lock(&target).send(update);
                }
            });
            let shared = Arc::new(Shared { state, task: task.abort_handle() });
            entries.push(Entry { kind, query, item: TypeId::of::<T>(), shared: shared.clone() });
            shared
        });
        let queue = {
            let mut state = lock(&shared.state);
            // shortcut: the rows are copied under the lock. Measure it with 50,000 rows in 100 namespaces, and keep ready copies if the UI waits too long.
            let queue = Arc::new(Queue { updates: Mutex::new(state.items.replay().into()), news: Notify::new() });
            state.readers.push(queue.clone());
            queue
        };
        Reader { queue, shared, entries: Arc::downgrade(&self.entries) }
    }
}

/// The updates of a list that others can read too. A late reader starts with the rows of now.
pub struct Reader<T: Item> {
    queue: Arc<Queue<T>>,
    shared: Arc<Shared<T>>,
    entries: Weak<Entries>,
}

impl<T: Item> Reader<T> {
    pub async fn next(&mut self) -> Update<T> {
        loop {
            let next = lock(&self.queue.updates).pop_front();
            if let Some(update) = next {
                return update;
            }
            self.queue.news.notified().await;
        }
    }
}

impl<T: Item> Drop for Reader<T> {
    fn drop(&mut self) {
        let is_last = {
            let mut state = lock(&self.shared.state);
            state.readers.retain(|q| !Arc::ptr_eq(q, &self.queue));
            state.readers.is_empty()
        };
        if !is_last {
            return;
        }
        let (shared, entries) = (Arc::downgrade(&self.shared), self.entries.clone());
        RUNTIME.spawn(async move {
            tokio::time::sleep(LINGER).await;
            let (Some(shared), Some(entries)) = (shared.upgrade(), entries.upgrade()) else { return };
            let mut entries = lock(&entries);
            // Another reader can have come and gone, and then its own timer is on the way.
            // It only makes this watcher live a little shorter.
            if lock(&shared.state).readers.is_empty() {
                let own = Arc::as_ptr(&shared).cast::<()>();
                entries.retain(|e| Arc::as_ptr(&e.shared).cast::<()>() != own);
            }
        });
    }
}

impl Cluster {
    /// The rows of a kind. Those of each page come at once as a change. The reset with all rows comes after the last page.
    pub fn list(&self, kind: Arc<Kind>, query: Query) -> Reader<Row> {
        let row = kind.clone();
        self.watches.open(&self.client, kind, query, true, move |object| row.row(object))
    }

    /// A list that keeps what `project` makes of each object. One type has one `project` for each kind.
    pub fn follow<T: Item>(&self, kind: Arc<Kind>, query: Query, project: impl Fn(&Value) -> T + Send + 'static) -> Reader<T> {
        self.watches.open(&self.client, kind, query, false, project)
    }

    /// All rows as they are now. `None` when the cluster refuses, or does not answer in a minute.
    pub async fn rows(&self, kind: Arc<Kind>, query: Query) -> Option<Vec<Arc<Row>>> {
        rows(self.list(kind, query)).await
    }
}

pub(crate) async fn rows(mut list: Reader<Row>) -> Option<Vec<Arc<Row>>> {
    let all = async {
        let mut items = Items::default();
        loop {
            let update = list.next().await;
            if matches!(update, Update::Complete) {
                return Some(items.into_rows());
            }
            items.apply(update).ok()?;
        }
    };
    tokio::time::timeout(Duration::from_secs(60), all).await.ok()?
}

type Step<S> = Box<dyn FnOnce(&mut S) + Send>;

/// Several lists that make one result. All of the work is away from the screen.
pub struct Gather<S>(SelectAll<BoxStream<'static, Step<S>>>);

impl<S: Default + Send + 'static> Default for Gather<S> {
    fn default() -> Self {
        Self(SelectAll::new())
    }
}

impl<S: Default + Send + 'static> Gather<S> {
    /// Without a `reader` the list is empty: the cluster does not have this kind, or the user may not list it.
    pub fn with<T: Item>(mut self, reader: Option<Reader<T>>, place: impl Fn(&mut S) -> Option<&mut Items<T>> + Clone + Send + 'static) -> Self {
        let step = move |update: Update<T>| -> Step<S> {
            let place = place.clone();
            Box::new(move |state| {
                if let Some(items) = place(state) {
                    // The items keep the text of a failure.
                    _ = items.apply(update);
                }
            })
        };
        self.0.push(match reader {
            Some(reader) => futures::stream::unfold(reader, |mut reader| async move { Some((reader.next().await, reader)) }).map(step).boxed(),
            None => futures::stream::iter([step(Update::Reset(None, Vec::new()))]).boxed(),
        });
        self
    }

    /// Sends what `count` makes of the lists after a change. It counts only when the reader has taken the last result.
    pub fn count<R: Send + 'static>(self, count: impl Fn(&S) -> R + Send + 'static) -> Subscription<R> {
        let (mut out, updates) = mpsc::channel(0);
        let task = RUNTIME.spawn(async move {
            let (mut state, mut steps) = (S::default(), self.0);
            let mut due = Instant::now();
            while let Some(step) = steps.next().await {
                step(&mut state);
                loop {
                    let ready = async {
                        tokio::time::sleep_until(due).await;
                        poll_fn(|cx| out.poll_ready(cx)).await
                    };
                    tokio::select! {
                        biased;
                        Some(step) = steps.next() => step(&mut state),
                        ready = ready => match ready {
                            Ok(()) => break,
                            Err(_) => return,
                        },
                    }
                }
                // Thousands of objects take milliseconds, and other requests must go on.
                let result = tokio::task::block_in_place(|| count(&state));
                if out.send(result).await.is_err() {
                    return;
                }
                due = Instant::now() + PACE;
            }
        });
        Subscription::new(updates, task.abort_handle())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::json;

    use super::*;
    use crate::connection::tests::server;
    use crate::overview::Pod;

    fn pod(name: &str) -> Value {
        json!({"metadata": {"name": name, "namespace": "a", "uid": name, "resourceVersion": "2"}, "spec": {"nodeName": "n"}})
    }

    /// Lists one pod and then sends a new one each `wait`. Counts the lists.
    fn cluster(wait: Duration, lists: &Arc<AtomicUsize>) -> Client {
        let lists = lists.clone();
        server(move |url| {
            if !url.contains("watch=") {
                lists.fetch_add(1, Ordering::Relaxed);
                let list = json!({"apiVersion": "v1", "kind": "PodList", "metadata": {"resourceVersion": "1"}, "items": [pod("first")]});
                return futures::stream::iter([Ok(list.to_string())]).boxed();
            }
            futures::stream::iter(0..).then(move |i| async move {
                tokio::time::sleep(wait).await;
                Ok(format!("{}\n", json!({"type": "ADDED", "object": pod(&format!("p{i}"))})))
            }).boxed()
        })
    }

    fn pods() -> Arc<Kind> {
        crate::kinds::find("", "Pod").unwrap().clone()
    }

    #[test]
    fn readers_share_one_watcher() {
        RUNTIME.block_on(async {
            let lists = Arc::new(AtomicUsize::new(0));
            let (client, watches) = (cluster(Duration::from_secs(60), &lists), Watches::default());
            let open = |query: Query| watches.open(&client, pods(), query, false, Pod::read);
            let mut first = open(Query::default());
            assert!(matches!(first.next().await, Update::Reset(None, rows) if rows.len() == 1));
            assert!(matches!(first.next().await, Update::Complete));
            // A late reader starts with the rows of now.
            let mut second = open(Query::default());
            assert!(matches!(second.next().await, Update::Reset(None, rows) if rows.len() == 1));
            assert!(matches!(second.next().await, Update::Complete));
            // The watcher goes on for a while without readers.
            drop((first, second));
            let mut third = open(Query::default());
            assert!(matches!(third.next().await, Update::Reset(..)));
            assert_eq!(lists.load(Ordering::Relaxed), 1);
            // Another question, another type or a reload is another watcher.
            _ = open(Query { labels: "a=b".into(), ..Query::default() }).next().await;
            _ = watches.open(&client, pods(), Query::default(), false, |o| pods().row(o)).next().await;
            assert_eq!((lists.load(Ordering::Relaxed), lock(&watches.entries).len()), (3, 3));
            watches.forget();
            _ = open(Query::default()).next().await;
            assert_eq!(lists.load(Ordering::Relaxed), 4);
            // The end of the cluster ends those that nobody reads. A reader keeps its own.
            let (used, unused) = (third.shared.task.clone(), lock(&watches.entries)[0].shared.clone().downcast::<Shared<Pod>>().unwrap().task.clone());
            drop(watches);
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(unused.is_finished() && !used.is_finished());
        });
    }

    #[test]
    fn a_new_reader_does_not_wait_for_a_failed_watcher() {
        RUNTIME.block_on(async {
            let asked = Arc::new(AtomicUsize::new(0));
            let count = asked.clone();
            let client = crate::connection::tests::server_with_status(move |_| {
                let status = json!({"kind": "Status", "apiVersion": "v1", "status": "Failure", "message": "no", "code": 500});
                count.fetch_add(1, Ordering::Relaxed);
                (500, futures::stream::iter([Ok(status.to_string())]).boxed())
            });
            let watches = Watches::default();
            for n in 1..3 {
                let mut list = watches.open(&client, pods(), Query::default(), false, Pod::read);
                assert!(matches!(list.next().await, Update::Failed(None, text, _) if text == "no"));
                assert_eq!(asked.load(Ordering::Relaxed), n);
            }
        });
    }

    #[test]
    fn a_slow_reader_gets_the_whole_list() {
        let mut state = State { items: Items::default(), readers: vec![Arc::new(Queue { updates: Mutex::default(), news: Notify::new() })] };
        state.send(Update::Reset(None, vec![Arc::new(Pod::read(&pod("0")))]));
        for i in 1..1000 {
            state.send(Update::Change(vec![Arc::new(Pod::read(&pod(&i.to_string())))], vec![(i - 1).to_string().into()]));
        }
        let mut items = Items::default();
        let waiting = std::mem::take(&mut *lock(&state.readers[0].updates));
        assert!(waiting.len() <= WAITING);
        waiting.into_iter().for_each(|update| items.apply(update).unwrap());
        assert_eq!(items.iter().map(|p| p.name.to_string()).collect::<Vec<_>>(), ["999"]);
    }

    #[test]
    fn a_result_is_counted_only_for_a_reader() {
        RUNTIME.block_on(async {
            let client = cluster(Duration::from_millis(5), &Arc::default());
            let counted = Arc::new(AtomicUsize::new(0));
            let watches = Watches::default();
            let list = watches.open(&client, pods(), Query::default(), false, Pod::read);
            let count = counted.clone();
            let mut results = Gather::<(Items<Pod>, Items<Pod>)>::default().with(Some(list), |s| Some(&mut s.0)).with(None, |s| Some(&mut s.1)).count(move |(pods, none)| {
                count.fetch_add(1, Ordering::Relaxed);
                (pods.len(), none.is_loaded())
            });
            // On a busy computer the first result can have more than one pod.
            while !matches!(results.updates.next().await.unwrap(), (1.., true)) {}
            let before = counted.load(Ordering::Relaxed);
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert!(counted.load(Ordering::Relaxed) <= before + 2);
            // At most two results are old.
            _ = (results.updates.next().await, results.updates.next().await);
            assert!(results.updates.next().await.unwrap().0 > 50);
        });
    }
}
