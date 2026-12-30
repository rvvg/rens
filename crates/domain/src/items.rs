//! The state of a list: its rows by uid, its errors, and the rows of closed lists.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use crate::model::Row;

/// What is kept of an object of a list.
pub trait Item: Send + Sync + 'static {
    fn uid(&self) -> &Arc<str>;
    fn namespace(&self) -> Option<&Arc<str>>;
}

impl Item for Row {
    fn uid(&self) -> &Arc<str> {
        &self.uid
    }

    fn namespace(&self) -> Option<&Arc<str>> {
        self.namespace.as_ref()
    }
}

pub enum Update<T = Row> {
    /// All rows of one namespace, or of the whole cluster.
    Reset(Option<Arc<str>>, Vec<Arc<T>>),
    /// Changed rows, then the uids of the deleted ones.
    Change(Vec<Arc<T>>, Vec<Arc<str>>),
    /// All namespaces of the query have sent their first rows.
    Complete,
    /// The user may not watch, so the list is read again and again.
    Polled,
    /// The list of one namespace, or of the whole cluster. The watcher tries again by itself. `true` when the role of the user does not allow it.
    Failed(Option<Arc<str>>, String, bool),
}

// `derive` would ask for `T: Clone`.
impl<T> Clone for Update<T> {
    fn clone(&self) -> Self {
        match self {
            Self::Reset(scope, rows) => Self::Reset(scope.clone(), rows.clone()),
            Self::Change(rows, deleted) => Self::Change(rows.clone(), deleted.clone()),
            Self::Complete => Self::Complete,
            Self::Polled => Self::Polled,
            Self::Failed(scope, text, is_forbidden) => Self::Failed(scope.clone(), text.clone(), *is_forbidden),
        }
    }
}

impl<T> Update<T> {
    /// The same update with only the rows that pass the test.
    pub fn keep(mut self, test: impl Fn(&T) -> bool) -> Self {
        if let Self::Reset(_, rows) | Self::Change(rows, _) = &mut self {
            rows.retain(|row| test(row));
        }
        self
    }
}

/// The namespaces whose list cannot be read now. An answer of one does not hide the error of another.
#[derive(Default)]
pub struct Errors(BTreeMap<Option<Arc<str>>, (String, bool)>);

impl Errors {
    pub fn see<T: Item>(&mut self, update: &Update<T>) {
        match update {
            Update::Failed(scope, text, is_forbidden) => _ = self.0.insert(scope.clone(), (text.clone(), *is_forbidden)),
            Update::Reset(None, _) => self.0.clear(),
            Update::Reset(scope, _) => _ = self.0.remove(scope),
            Update::Change(rows, deleted) if !self.0.is_empty() => {
                // A deleted row does not say its namespace, but the whole cluster has one list.
                if !rows.is_empty() || !deleted.is_empty() {
                    self.0.remove(&None);
                }
                rows.iter().for_each(|row| _ = self.0.remove(&row.namespace().cloned()));
            }
            Update::Change(..) | Update::Complete | Update::Polled => {}
        }
    }

    pub fn text(&self) -> Option<String> {
        let (first, _) = self.0.values().next()?;
        Some(if self.0.len() == 1 { first.clone() } else { format!("{first} (and {} more namespaces)", self.0.len() - 1) })
    }

    /// The role of the user is the reason of all of them.
    pub fn is_forbidden(&self) -> bool {
        !self.0.is_empty() && self.0.values().all(|(_, is_forbidden)| *is_forbidden)
    }
}

/// The state of a list after its updates.
pub struct Items<T> {
    rows: HashMap<Arc<str>, Arc<T>>,
    errors: Errors,
    /// What was reset: namespaces, or the whole cluster.
    scopes: BTreeSet<Option<Arc<str>>>,
    complete: bool,
    polled: bool,
}

impl<T> Default for Items<T> {
    fn default() -> Self {
        Self { rows: HashMap::new(), errors: Errors::default(), scopes: BTreeSet::new(), complete: false, polled: false }
    }
}

impl<T: Item> Items<T> {
    /// A failed update changes nothing and gives its text back.
    pub fn apply(&mut self, update: Update<T>) -> Result<(), String> {
        self.errors.see(&update);
        let (rows, deleted) = match update {
            Update::Reset(scope, rows) => {
                if scope.is_none() {
                    self.scopes.clear();
                }
                if !self.scopes.contains(&None) {
                    self.scopes.insert(scope.clone());
                }
                self.rows.retain(|_, row| scope.is_some() && row.namespace() != scope.as_ref());
                (rows, Vec::new())
            }
            Update::Change(rows, deleted) => (rows, deleted),
            Update::Complete => {
                self.complete = true;
                return Ok(());
            }
            Update::Polled => {
                self.polled = true;
                return Ok(());
            }
            Update::Failed(_, text, _) => return Err(text),
        };
        for uid in deleted {
            self.rows.remove(&uid);
        }
        self.rows.extend(rows.into_iter().map(|row| (row.uid().clone(), row)));
        Ok(())
    }

    /// The updates that make the same state in another list.
    pub fn replay(&self) -> Vec<Update<T>> {
        // One pass over the rows, because a list can have many namespaces and the UI can wait for this.
        let is_whole = self.scopes.contains(&None);
        let mut groups = HashMap::<_, Vec<_>>::new();
        for row in self.rows.values() {
            groups.entry(row.namespace().filter(|_| !is_whole)).or_default().push(row.clone());
        }
        let mut out: Vec<_> = self.scopes.iter().map(|scope| Update::Reset(scope.clone(), groups.remove(&scope.as_ref()).unwrap_or_default())).collect();
        // The first pages of a list that is not complete.
        let pages: Vec<_> = groups.into_values().flatten().collect();
        if !pages.is_empty() {
            out.push(Update::Change(pages, Vec::new()));
        }
        out.extend(self.complete.then_some(Update::Complete));
        out.extend(self.polled.then_some(Update::Polled));
        out.extend(self.errors.0.iter().map(|(scope, (text, is_forbidden))| Update::Failed(scope.clone(), text.clone(), *is_forbidden)));
        out
    }

    /// The first answer of the cluster is here: rows or an error.
    pub fn is_loaded(&self) -> bool {
        !self.scopes.is_empty() || !self.errors.0.is_empty()
    }

    /// Why the list is not complete now.
    pub fn error(&self) -> Option<String> {
        self.errors.text()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Arc<T>> {
        self.rows.values()
    }

    pub fn get(&self, uid: &str) -> Option<&Arc<T>> {
        self.rows.get(uid)
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn into_rows(self) -> Vec<Arc<T>> {
        self.rows.into_values().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

/// The most rows that `Kept` has. A row takes about a kilobyte.
const KEPT_ROWS: usize = 30_000;

struct KeptList {
    table: String,
    /// Empty means the whole cluster.
    namespaces: Vec<String>,
    rows: Vec<Arc<Row>>,
}

/// `all` has each of the namespaces `some`. Empty means the whole cluster.
fn covers(all: &[String], some: &[String]) -> bool {
    all.is_empty() || !some.is_empty() && some.iter().all(|n| all.contains(n))
}

/// The rows of closed lists, the last one at the end. A list shows them when it opens again, until the cluster answers.
#[derive(Default)]
pub struct Kept(Vec<KeptList>);

impl Kept {
    pub fn put(&mut self, table: String, namespaces: Vec<String>, rows: Vec<Arc<Row>>) {
        self.0.retain(|list| list.table != table);
        self.0.push(KeptList { table, namespaces, rows });
        while self.0.len() > 1 && self.0.iter().map(|list| list.rows.len()).sum::<usize>() > KEPT_ROWS {
            self.0.remove(0);
        }
    }

    pub fn has(&self, table: &str) -> bool {
        self.0.iter().any(|list| list.table == table)
    }

    /// The open list has all rows of `namespaces` now, so older rows of the same ones only take memory.
    pub fn release(&mut self, table: &str, namespaces: &[String]) {
        self.0.retain(|list| list.table != table || !covers(namespaces, &list.namespaces));
    }

    /// `None` when the kept list does not have all of `namespaces`.
    pub fn get(&self, table: &str, namespaces: &[String]) -> Option<Vec<Arc<Row>>> {
        let list = self.0.iter().find(|list| list.table == table)?;
        let wanted = |row: &&Arc<Row>| namespaces.is_empty() || row.namespace.as_deref().is_some_and(|own| namespaces.iter().any(|n| n == own));
        covers(&list.namespaces, namespaces).then(|| list.rows.iter().filter(wanted).cloned().collect())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn rows(count: usize, namespace: &str) -> Vec<Arc<Row>> {
        let kind = crate::kinds::KINDS.iter().find(|k| k.api.kind == "Pod").unwrap();
        (0..count).map(|n| Arc::new(kind.row(&json!({"metadata": {"name": n.to_string(), "namespace": namespace, "uid": format!("{namespace}{n}")}})))).collect()
    }

    #[test]
    fn kept_rows() {
        let names = |list: &[&str]| list.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        let mut kept = Kept::default();
        kept.put("pods".into(), Vec::new(), [rows(2, "a"), rows(3, "b")].concat());
        assert_eq!(kept.get("pods", &[]).unwrap().len(), 5);
        assert_eq!(kept.get("pods", &names(&["b"])).unwrap().len(), 3);
        assert!(kept.get("nodes", &[]).is_none());
        // Rows of one namespace do not stand for the others.
        kept.put("pods".into(), names(&["a"]), rows(2, "a"));
        assert!(kept.get("pods", &[]).is_none());
        assert!(kept.get("pods", &names(&["a", "b"])).is_none());
        assert_eq!(kept.get("pods", &names(&["a"])).unwrap().len(), 2);
        // Newer rows of another namespace or of another table do not stand for these.
        kept.release("pods", &names(&["b"]));
        kept.release("nodes", &[]);
        assert!(kept.has("pods"));
        kept.release("pods", &names(&["a", "b"]));
        assert!(!kept.has("pods"));
        kept.put("pods".into(), Vec::new(), rows(2, "a"));
        kept.release("pods", &names(&["a"]));
        assert!(kept.has("pods"));
        kept.release("pods", &[]);
        assert!(!kept.has("pods"));
        kept.put("pods".into(), Vec::new(), rows(2, "a"));
        // The oldest list goes first, and the newest one stays at any size.
        kept.put("jobs".into(), Vec::new(), rows(KEPT_ROWS - 1, "a"));
        assert!(!kept.has("pods") && kept.has("jobs"));
        kept.put("events".into(), Vec::new(), rows(KEPT_ROWS + 1, "a"));
        assert!(!kept.has("jobs") && kept.has("events"));
    }

    #[test]
    fn an_error_belongs_to_its_namespace() {
        let mut items = Items::default();
        let bad = |scope: Option<&str>| Update::<Row>::Failed(scope.map(Into::into), format!("no {scope:?}"), scope != Some("b"));
        assert!(items.apply(bad(Some("a"))).is_err() && items.apply(bad(Some("b"))).is_err());
        items.apply(Update::Reset(Some("c".into()), rows(1, "c"))).unwrap();
        items.apply(Update::Change(rows(1, "c"), Vec::new())).unwrap();
        assert!(items.error().unwrap().ends_with("(and 1 more namespaces)") && !items.errors.is_forbidden());
        items.apply(Update::Reset(Some("a".into()), Vec::new())).unwrap();
        assert_eq!(items.error().unwrap(), "no Some(\"b\")");
        items.apply(Update::Change(rows(1, "b"), Vec::new())).unwrap();
        assert_eq!(items.error(), None);
        assert!(!items.errors.is_forbidden() && items.apply(bad(None)).is_err() && items.errors.is_forbidden());
        items.apply(Update::Reset(None, Vec::new())).unwrap();
        assert_eq!((items.error(), items.len()), (None, 0));
    }

    #[test]
    fn a_replay_makes_the_same_list() {
        let state = |items: &Items<Row>| {
            let mut uids: Vec<_> = items.iter().map(|row| row.uid.to_string()).collect();
            uids.sort_unstable();
            (uids, items.scopes.clone(), items.complete, items.error(), items.is_loaded())
        };
        let mut items = Items::default();
        assert!(items.replay().is_empty() && !items.is_loaded());
        let updates = [
            Update::Change(rows(1, "b"), Vec::new()),
            Update::Reset(Some("a".into()), rows(2, "a")),
            Update::Reset(Some("d".into()), rows(3, "d")),
            Update::Reset(Some("e".into()), Vec::new()),
            Update::Failed(Some("c".into()), "no".into(), false),
            Update::Complete,
            Update::Reset(None, rows(3, "a")),
            Update::Change(rows(1, "b"), vec!["a1".into()]),
            Update::Failed(None, "gone".into(), false),
        ];
        for update in updates {
            _ = items.apply(update);
            let mut copy = Items::default();
            items.replay().into_iter().for_each(|update| _ = copy.apply(update));
            assert_eq!(state(&copy), state(&items));
        }
    }
}
