use std::cmp::Reverse;

use serde_json::Value;

use super::{cells, conditions, field, from_cell, in_namespace, linked, lines, pod_columns, table, tip, upper_first, words};
use crate::details::{Detail, Part, Related, badges, item, plain};
use crate::format;
use crate::json::{Json, text};
use crate::kinds::cells as list;
use crate::kinds::preferred_version;
use crate::model::{Cell, Tone};

pub fn node(n: &Value) -> Vec<Detail> {
    let (status, info) = (n.at("/status"), n.at("/status/nodeInfo"));
    let mut out = Vec::new();
    if status.has("/addresses") {
        out.push(item("Addresses", lines(status.list("/addresses").iter().map(|a| plain(format!("{}: {}", a.str("/type"), a.str("/address")))))));
    }
    out.extend(super::if_filled("Provider ID", n, "/spec/providerID"));
    if !info.is_null() {
        out.extend([
            item("OS", plain(format!("{} ({})", info.str("/operatingSystem"), info.str("/architecture")))),
            field("OS Image", info, "/osImage"),
            field("Kernel version", info, "/kernelVersion"),
            field("Container runtime", info, "/containerRuntimeVersion"),
            field("Kubelet version", info, "/kubeletVersion"),
        ]);
    }
    out.extend(super::badge_list("Taints", n.list("/spec/taints").iter().map(list::taint).collect()));
    // Freelens draws these in the colour of an error on a healthy node.
    out.extend(conditions(n, &["MemoryPressure", "DiskPressure", "PIDPressure", "NetworkUnavailable"]));
    for (title, path) in [("Capacity", "/capacity"), ("Allocatable", "/allocatable")] {
        out.push(Detail::Title(title.into()));
        out.extend(status.pairs(path).filter(|(_, amount)| !amount.is_null()).map(|(name, amount)| {
            let amount = text(amount);
            let bytes = format::quantity(&amount).filter(|_| matches!(name.as_str(), "memory" | "ephemeral-storage"));
            Detail::Item(name.clone().into(), words(bytes.map_or(amount, format::bytes)))
        }));
    }
    out.extend(images(status.list("/images")));
    out.push(Detail::Related(Related {
        title: "Pods".into(),
        kind: "Pod",
        fields: format!("spec.nodeName={}", n.str("/metadata/name")),
        columns: pod_columns(false),
        ..Related::default()
    }));
    out
}

fn images(images: &[Value]) -> Vec<Detail> {
    if images.is_empty() {
        return Vec::new();
    }
    let mut out = vec![Detail::Title(format!("Images ({})", images.len()).into())];
    // The default of `nodeStatusMaxImages` of the kubelet.
    if images.len() == 50 {
        let note = "The kubelet reports at most 50 images of a node by default, the largest first (nodeStatusMaxImages). \
                    A smaller image can be on the node and not in this list.";
        out.push(item("", plain(note)));
    }
    let mut images: Vec<_> = images.iter().collect();
    images.sort_by_key(|i| Reverse(i.int("/sizeBytes")));
    let rows = images.into_iter().map(|image| {
        let (digests, tags): (Vec<_>, Vec<_>) = image.texts("/names").into_iter().partition(|name| name.contains('@'));
        // An image that was pulled by digest has no tag.
        let names = if tags.is_empty() { badges(digests) } else { tags.iter().map(|tag| tip(tag, &digests.join(", "))).collect() };
        [names, image.at("/sizeBytes").as_f64().map_or_else(Vec::new, |size| plain(format::bytes(size)))]
    });
    out.push(table(["Name", "Size"], rows));
    out
}

pub fn namespace(n: &Value) -> Vec<Detail> {
    let name = n.str("/metadata/name");
    let status = list::namespace(n).pop().map(from_cell).unwrap_or_default();
    vec![item("Status", status), in_namespace("Resource Quotas", "ResourceQuota", name), in_namespace("Limit Ranges", "LimitRange", name)]
}

pub fn event(e: &Value) -> Vec<Detail> {
    let to = e.at("/involvedObject");
    let mut row = list::event(e).into_iter().skip(4);
    let (source, count) = (row.next().unwrap_or_default(), row.next().unwrap_or_default());
    let time = |seconds: Option<i64>| seconds.map(Part::Time).into_iter().collect();
    let kind = e.str("/type");
    let tone = if kind == "Warning" { Tone::Error } else { Tone::Plain };
    let own = e.str("/metadata/namespace");
    let link = linked(to.str("/apiVersion"), to.str("/kind"), Some(to.at("/namespace").as_str().unwrap_or(own)), to.str("/name"));
    let [namespace, object, path] = cells(to, ["/namespace", "/kind", "/fieldPath"]);
    vec![
        field("Message", e, "/message"),
        field("Reason", e, "/reason"),
        item("Source", from_cell(source)),
        item("First seen", time(e.time("/firstTimestamp").or_else(|| e.time("/eventTime")))),
        item("Last seen", time(list::event_last_seen(e))),
        item("Count", from_cell(count)),
        item("Type", vec![Part::Status(kind.into(), tone)]),
        Detail::Title("Involved object".into()),
        table(["Name", "Namespace", "Kind", "Field Path"], [[link, namespace, object, path]].into_iter()),
    ]
}

pub fn crd(c: &Value) -> Vec<Detail> {
    let (spec, names) = (c.at("/spec"), c.at("/spec/names"));
    let preferred = preferred_version(c).unwrap_or(&Value::Null);
    let title = upper_first(names.str("/plural"));
    let resource = match list::crd(c).into_iter().next() {
        Some(Cell::Link(_, target)) => vec![Part::Link(title, *target)],
        _ => words(title),
    };
    let versions = spec.list("/versions").iter().map(|v| {
        let name = v.str("/name");
        if name == preferred.str("/name") { vec![Part::Text(format!("{name} ★"))] } else { plain(name) }
    });
    let mut out = vec![
        field("Group", spec, "/group"),
        item("Versions", lines(versions)),
        item("Stored Versions", lines(c.texts("/status/storedVersions").into_iter().map(plain))),
        field("Scope", spec, "/scope"),
        item("Resource", resource),
        field("Conversion", spec, "/conversion"),
    ];
    out.extend(conditions(c, &[]));
    out.push(Detail::Title("Names".into()));
    let row = cells(names, ["/plural", "/singular", "/kind", "/listKind", "/shortNames"]);
    out.push(table(["plural", "singular", "kind", "listKind", "shortNames"], [row].into_iter()));
    let columns: Vec<_> = preferred.list("/additionalPrinterColumns").iter().filter(|p| !p.str("/name").eq_ignore_ascii_case("age")).collect();
    if !columns.is_empty() {
        out.push(Detail::Title("Additional Printer Columns".into()));
        let rows = columns.into_iter().map(|p| {
            let [name, kind] = cells(p, ["/name", "/type"]);
            [name, kind, vec![tip(p.str("/jsonPath"), "")]]
        });
        out.push(table(["Name", "Type", "JSON Path"], rows));
    }
    if preferred.has("/schema") {
        out.push(Detail::Title("Validation".into()));
        out.push(Detail::Code("Validation".into(), format!("{:#}", preferred.at("/schema")), "json"));
    }
    out
}
