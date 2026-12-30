//! What a list keeps of an object. The object itself is dropped after projection.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::sync::{Arc, LazyLock};

/// Texts that many rows of a list have.
static COMMON: LazyLock<HashSet<Arc<str>>> = LazyLock::new(|| {
    let texts = "0 1 2 3 4 5 6 7 8 9 - N/A Yes No v1 apps/v1 batch/v1 storage.k8s.io/v1 rbac.authorization.k8s.io/v1 \
        Pod Node Deployment ReplicaSet StatefulSet DaemonSet Job CronJob StorageClass PersistentVolume PersistentVolumeClaim Role ClusterRole \
        Running Pending Waiting Evicted Succeeded Failed Terminating Finalizing Complete Suspended Active Bound Available Released Lost \
        Ready Progressing Initialized ContainersReady PodScheduled Burstable BestEffort Guaranteed Normal Warning ClusterIP";
    texts.split_whitespace().map(Into::into).collect()
});

/// The text, without a copy of its own when it is a common one. The set never changes, so nothing here waits.
pub fn shared(text: &str) -> Arc<str> {
    COMMON.get(text).cloned().unwrap_or_else(|| text.into())
}

/// Meaning of a status, mapped to a theme colour by the UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum Tone {
    #[default]
    Plain,
    Ok,
    Success,
    Info,
    Warning,
    Error,
    SoftError,
    Vague,
    Terminated,
    /// A colour Freelens has outside its themes, `0xRRGGBB`.
    Hex(u32),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Brick {
    pub tone: Tone,
    /// A container that is not ready is drawn as an outline.
    pub filled: bool,
    pub tip: Box<str>,
}

/// Another object a cell links to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ObjectRef {
    pub api_version: Arc<str>,
    pub kind: Arc<str>,
    pub namespace: Option<Arc<str>>,
    pub name: Arc<str>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub enum Cell {
    #[default]
    Empty,
    Text(Arc<str>),
    /// Click sets the namespace filter.
    Namespace(Arc<str>),
    Bool(bool),
    /// Text that sorts by a number, such as a quantity.
    Number(f64, Arc<str>),
    /// Seconds since the epoch, drawn as a running age.
    Age(i64),
    Status(Arc<str>, Tone),
    /// Several short texts, each with its own colour, such as conditions.
    Tags(Box<[(Arc<str>, Tone)]>),
    Bricks(Box<[Brick]>),
    /// Drawn as the number of the items. The tip lists them.
    Count(Box<[Arc<str>]>),
    Link(Arc<str>, Box<ObjectRef>),
    Meter(Box<Meter>),
    /// The object needs attention.
    Issue(Box<Issue>),
}

/// Why an object needs attention.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Issue {
    /// What the object itself says.
    pub own: Box<str>,
    /// The text of the newest warning event and its time. It comes later, and Kubernetes deletes old events.
    pub event: Option<(Arc<str>, i64)>,
}

/// A used part of a whole, drawn as a bar over a text.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Meter {
    /// Read from the object. The other fields come later, from metrics.
    pub allocatable: f64,
    pub used: Option<f64>,
    pub asked: Option<f64>,
    pub max: f64,
    pub text: Box<str>,
    pub tip: Box<str>,
}

impl Cell {
    pub fn text(text: impl Into<Arc<str>>) -> Self {
        let text = text.into();
        if text.is_empty() { Self::Empty } else { Self::Text(text) }
    }

    pub fn int(value: i64) -> Self {
        Self::Number(value as f64, shared(&value.to_string()))
    }

    /// The text search and copy use.
    pub fn plain(&self) -> String {
        match self {
            Self::Empty | Self::Age(_) | Self::Bricks(_) => String::new(),
            Self::Bool(value) => if *value { "True" } else { "False" }.into(),
            Self::Text(t) | Self::Namespace(t) | Self::Number(_, t) | Self::Status(t, _) | Self::Link(t, _) => t.to_string(),
            Self::Count(items) => items.len().to_string(),
            Self::Meter(meter) => meter.text.to_string(),
            Self::Issue(issue) => issue.event.as_ref().map_or(&*issue.own, |(text, _)| text).to_owned(),
            Self::Tags(tags) => tags.iter().map(|(t, _)| &**t).collect::<Vec<_>>().join(", "),
        }
    }

    pub fn compare(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Number(a, _), Self::Number(b, _)) => a.total_cmp(b),
            (Self::Meter(a), Self::Meter(b)) => a.used.unwrap_or(-1.).total_cmp(&b.used.unwrap_or(-1.)),
            // An older object has the greater age.
            (Self::Age(a), Self::Age(b)) => b.cmp(a),
            (Self::Bricks(a), Self::Bricks(b)) => a.len().cmp(&b.len()),
            (Self::Count(a), Self::Count(b)) => a.len().cmp(&b.len()),
            (Self::Empty, Self::Empty) => Ordering::Equal,
            (Self::Empty, _) => Ordering::Less,
            (_, Self::Empty) => Ordering::Greater,
            (
                Self::Text(a) | Self::Namespace(a) | Self::Status(a, _) | Self::Link(a, _),
                Self::Text(b) | Self::Namespace(b) | Self::Status(b, _) | Self::Link(b, _),
            ) => natural(a, b),
            _ => natural(&self.plain(), &other.plain()),
        }
    }
}

/// `pod-2` sorts before `pod-10`.
pub fn natural(a: &str, b: &str) -> Ordering {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    while let (Some(&x), Some(&y)) = (a.get(i), b.get(j)) {
        if x.is_ascii_digit() && y.is_ascii_digit() {
            let run = |s: &[u8], from: usize| s[from..].iter().take_while(|c| c.is_ascii_digit()).count();
            let (n, m) = (run(a, i), run(b, j));
            let trim = |s: &[u8]| s.iter().take_while(|c| **c == b'0').count();
            let (left, right) = (&a[i..i + n], &b[j..j + m]);
            let (left, right) = (&left[trim(left)..], &right[trim(right)..]);
            let order = left.len().cmp(&right.len()).then_with(|| left.cmp(right));
            if order != Ordering::Equal {
                return order;
            }
            i += n;
            j += m;
        } else {
            let order = x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase());
            if order != Ordering::Equal {
                return order;
            }
            i += 1;
            j += 1;
        }
    }
    (a.len() - i).cmp(&(b.len() - j))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    /// Unique in one list, stable while the object lives.
    pub uid: Arc<str>,
    pub name: Arc<str>,
    pub namespace: Option<Arc<str>>,
    pub cells: Box<[Cell]>,
    /// `key=value`, for search and for selectors.
    pub labels: Box<[Arc<str>]>,
    /// Uids of the owner references.
    pub owners: Box<[Arc<str>]>,
    /// Names of the persistent volume claims a pod mounts, or the parents of a route. See `kinds::gateway::Reference::key`.
    pub claims: Box<[Arc<str>]>,
    /// Lower-case text that search matches besides the name, namespace and labels.
    pub search: Box<str>,
}

impl Row {
    /// `needle` is lower-case.
    pub fn matches(&self, needle: &str) -> bool {
        let contains = |text: &str| {
            text.len() >= needle.len()
                && (text.contains(needle) || (!text.is_ascii() || text.bytes().any(|b| b.is_ascii_uppercase())) && text.to_lowercase().contains(needle))
        };
        contains(&self.name)
            || contains(&self.uid)
            || self.namespace.as_deref().is_some_and(contains)
            || self.search.contains(needle)
            || self.labels.iter().any(|l| contains(l))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_texts_are_shared() {
        assert!(Arc::ptr_eq(&shared("Running"), &shared("Running")));
        assert_eq!((&*shared("Running"), &*shared("some-pod"), &*shared("")), ("Running", "some-pod", ""));
    }

    #[test]
    fn natural_order() {
        let mut names = vec!["pod-10", "pod-2", "Pod-1", "pod-02a", "pod", ""];
        names.sort_by(|a, b| natural(a, b));
        assert_eq!(names, ["", "pod", "Pod-1", "pod-2", "pod-02a", "pod-10"]);
    }

    #[test]
    fn cells_sort_by_meaning() {
        assert_eq!(Cell::int(9).compare(&Cell::int(10)), Ordering::Less);
        assert_eq!(Cell::Age(100).compare(&Cell::Age(50)), Ordering::Less);
        assert_eq!(Cell::Empty.compare(&Cell::text("a")), Ordering::Less);
        assert_eq!(Cell::Number(f64::NAN, "".into()).compare(&Cell::int(1)), Ordering::Greater);
    }
}
