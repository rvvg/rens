//! Everything Rens remembers. The fields have the names of the Freelens stores, so an import is a plain read.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::json::Json;
use crate::kubeconfig::{self, Entry};
use crate::prometheus::Range;
use crate::{Error, Result, files};

const LIMIT: u64 = 64 << 20;
pub const HOTBAR_CELLS: usize = 12;

/// A secret. A debug text does not show it.
#[derive(Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Token(pub String);

impl Token {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.is_empty() { "none" } else { "***" })
    }
}

macro_rules! stored {
    ($($(#[$doc:meta])* struct $name:ident { $($(#[$meta:meta])* $field:ident: $type:ty,)* })*) => {$(
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
        #[serde(default, rename_all = "camelCase")]
        pub struct $name { $($(#[$meta])* pub $field: $type,)* }
    )*};
}

stored! {
    struct State {
        clusters: Vec<ClusterSettings>,
        hotbars: Vec<Hotbar>,
        active_hotbar_id: String,
        favorites: Favorites,
        #[serde(rename = "weblinks")]
        web_links: Vec<WebLink>,
        preferences: Preferences,
        /// By the id of the cluster.
        views: BTreeMap<String, ClusterView>,
        /// The clusters that the user deleted from the catalog and whose kubeconfig stays.
        removed_clusters: Vec<RemovedCluster>,
        /// The user did not choose yet what Rens imports.
        first_start: bool,
        last_page: LastPage,
        window: Option<WindowPlace>,
    }

    /// The page that the user saw last. Without a name it is the catalog.
    struct LastPage {
        name: String,
        /// The id of the cluster, if the page belongs to one.
        cluster: String,
    }

    /// Where the window was. The numbers start at the corner of its display.
    struct WindowPlace {
        /// The UUID of the display.
        display: String,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        is_maximized: bool,
        is_fullscreen: bool,
    }

    struct RemovedCluster {
        id: String,
        kube_config_path: PathBuf,
        context_name: String,
    }

    /// What the user set for a cluster. A cluster without settings is not here.
    struct ClusterSettings {
        id: String,
        kube_config_path: PathBuf,
        context_name: String,
        accessible_namespaces: Vec<String>,
        labels: BTreeMap<String, String>,
        preferences: ClusterPreferences,
    }

    struct ClusterPreferences {
        cluster_name: String,
        icon: Option<String>,
        icon_short_name: Option<String>,
        accent_color: String,
        https_proxy: String,
        #[serde(rename = "terminalCWD")]
        terminal_cwd: String,
        default_namespace: String,
        hidden_metrics: Vec<String>,
        node_shell_image: String,
        node_shell_windows_image: String,
        image_pull_secret: String,
        debug_container_image: String,
        skip_namespace_authorization_check: bool,
        kubectl_path: String,
        helm_path: String,
        prometheus_request_method: String,
        prometheus: Option<PrometheusService>,
        prometheus_provider: Option<PrometheusProvider>,
        filesystem_mountpoints: String,
    }

    struct PrometheusService {
        namespace: String,
        service: String,
        port: u16,
        prefix: String,
        https: bool,
        /// Used instead of the service, for a Prometheus behind an ingress or a route.
        #[serde(skip_serializing_if = "String::is_empty")]
        direct_url: String,
        /// The file has it only while the keychain of the system does not.
        #[serde(skip_serializing_if = "Token::is_empty")]
        bearer_token: Token,
        /// The name of this token in the keychain of the system. Empty: it is not there.
        #[serde(skip_serializing_if = "String::is_empty")]
        bearer_token_id: String,
    }

    struct PrometheusProvider {
        #[serde(rename = "type")]
        kind: String,
    }

    struct Hotbar {
        id: String,
        name: String,
        items: Vec<Option<HotbarItem>>,
    }

    struct HotbarItem {
        entity: HotbarEntity,
    }

    struct HotbarEntity {
        uid: String,
        name: String,
        source: Option<String>,
    }

    struct Favorites {
        items: Vec<Favorite>,
        #[serde(default = "yes")]
        use_short_names: bool,
    }

    struct Favorite {
        id: String,
        #[serde(rename = "type")]
        kind: String,
        title: String,
        order: i64,
    }

    struct WebLink {
        id: String,
        name: String,
        url: String,
    }

    /// How the window of one cluster was left.
    struct ClusterView {
        namespaces: Vec<String>,
        expanded: BTreeMap<String, bool>,
        sidebar_width: f32,
        dock_height: f32,
        sort: BTreeMap<String, (String, bool)>,
        widths: BTreeMap<String, BTreeMap<String, f32>>,
        last_page: String,
        port_forwards: Vec<PortForward>,
        metrics_range: Range,
        /// The overview of the cluster shows the control plane, not the workers.
        overview_control_plane: bool,
        overview_memory: bool,
    }

    struct PortForward {
        namespace: String,
        kind: String,
        name: String,
        port: u16,
        local: u16,
        address: String,
        https: bool,
        active: bool,
    }

    struct LogPreferences {
        show_timestamps: bool,
        #[serde(default = "yes")]
        show_word_wrap: bool,
        /// How many pods the logs of a workload read, from 1 to 100.
        #[serde(default = "twenty")]
        max_combined_logs_pods: usize,
    }

    struct EditorPreferences {
        #[serde(default = "two")]
        tab_size: usize,
        #[serde(default = "on")]
        line_numbers: String,
        #[serde(default = "font_size")]
        font_size: f32,
        font_family: String,
    }

    struct TerminalPreferences {
        #[serde(default = "font_size")]
        font_size: f32,
        font_family: String,
    }

    struct SyncEntry {
        file_path: String,
    }
}

fn yes() -> bool {
    true
}
fn twenty() -> usize {
    20
}

fn two() -> usize {
    2
}
fn on() -> String {
    "on".into()
}
fn font_size() -> f32 {
    12.
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Preferences {
    pub https_proxy: String,
    pub shell: String,
    pub theme: String,
    /// `system`, `dark` or `light`.
    pub theme_variant: String,
    pub accent_color_dark: String,
    pub accent_color_light: String,
    pub overview_style: String,
    /// In percent.
    pub zoom: u32,
    pub terminal_theme: String,
    pub terminal_theme_variant: String,
    pub locale_timezone: String,
    #[serde(rename = "allowUntrustedCAs")]
    pub allow_untrusted_cas: bool,
    pub download_kubectl_binaries: bool,
    pub download_binaries_path: String,
    /// `default` or `custom`.
    pub download_mirror: String,
    pub download_custom_mirror: String,
    pub kubectl_binaries_path: String,
    pub helm_binaries_path: String,
    pub helm_server_side: bool,
    /// Empty: the versions of `menu::DEBUG_IMAGE`.
    pub debug_container_image: String,
    pub open_at_login: bool,
    pub check_for_updates: bool,
    pub show_tray_icon: bool,
    pub hotbar_auto_hide: bool,
    pub persistent_search: bool,
    pub log_viewer_preferences: LogPreferences,
    pub terminal_copy_on_select: bool,
    /// The columns whose visibility is not the default, by table.
    pub hidden_table_columns: Vec<(String, Vec<String>)>,
    pub sync_kubeconfig_entries: Vec<SyncEntry>,
    /// Follows the files of `KUBECONFIG` too.
    pub sync_kubeconfig_env: bool,
    pub editor_configuration: EditorPreferences,
    pub terminal_config: TerminalPreferences,
    pub cluster_page_menu_order: BTreeMap<String, i64>,
}

impl Hotbar {
    fn is_used(&self) -> bool {
        self.items.iter().any(Option::is_some)
    }

    /// Puts an item in another cell. An item that is there moves towards the cell that is now empty.
    pub fn move_item(&mut self, from: usize, to: usize) {
        if from == to || to >= self.items.len() {
            return;
        }
        let Some(item) = self.items.get_mut(from).and_then(Option::take) else { return };
        // The cell `from` is empty now, so the search always finds one.
        let is_empty = |ix: &usize| self.items.get(*ix).is_some_and(Option::is_none);
        let hole = if from < to { (from..=to).rev().find(is_empty) } else { (to..=from).find(is_empty) };
        self.items.remove(hole.unwrap_or(from));
        self.items.insert(to, Some(item));
    }
}

/// Takes the item at `from` out and puts it at `to`.
fn shift<T>(list: &mut Vec<T>, from: usize, to: usize) {
    if from < list.len() && to < list.len() {
        let item = list.remove(from);
        list.insert(to, item);
    }
}

impl Favorites {
    /// The numbers are places in the order that the user sees.
    pub fn move_item(&mut self, from: usize, to: usize) {
        self.items.sort_by_key(|f| f.order);
        shift(&mut self.items, from, to);
        (10..).step_by(10).zip(&mut self.items).for_each(|(order, item)| item.order = order);
    }
}

/// The zooms that the user can choose, in percent.
pub const ZOOM_STEPS: [u32; 10] = [67, 75, 80, 90, 100, 110, 125, 150, 175, 200];

impl Preferences {
    /// The items of the sidebar as the user sees them. `all` has their usual order.
    pub fn menu_order(&self, all: &[(&str, i64)]) -> Vec<String> {
        // A saved item that this app does not know keeps its place for Freelens.
        let mut order = self.cluster_page_menu_order.clone();
        all.iter().for_each(|(id, place)| _ = order.entry((*id).into()).or_insert(*place));
        let mut order: Vec<_> = order.into_iter().collect();
        order.sort_by_key(|(_, place)| *place);
        order.into_iter().map(|(id, _)| id).collect()
    }

    /// Puts an item of the sidebar in the place of another one.
    pub fn move_menu(&mut self, all: &[(&str, i64)], from: &str, to: &str) {
        let mut order = self.menu_order(all);
        let place = |id: &str| order.iter().position(|o| o == id);
        if let (Some(from), Some(to)) = (place(from), place(to)) {
            shift(&mut order, from, to);
            self.cluster_page_menu_order = order.into_iter().zip((10..).step_by(10)).collect();
        }
    }

    pub fn zoom(&self) -> u32 {
        if ZOOM_STEPS.contains(&self.zoom) { self.zoom } else { 100 }
    }

    /// The next step, or the same zoom at the end.
    pub fn next_zoom(&self, larger: bool) -> u32 {
        let now = self.zoom();
        let next = if larger { ZOOM_STEPS.into_iter().find(|z| *z > now) } else { ZOOM_STEPS.into_iter().rev().find(|z| *z < now) };
        next.unwrap_or(now)
    }

    /// The kubeconfig files and folders that the user chose.
    pub fn paths(&self) -> Vec<PathBuf> {
        self.sync_kubeconfig_entries.iter().map(|e| files::expand(&e.file_path)).collect()
    }

    /// Follows these kubeconfig files and folders too.
    pub fn sync(&mut self, paths: &[PathBuf]) {
        for path in paths {
            if !self.paths().contains(path) {
                self.sync_kubeconfig_entries.push(SyncEntry { file_path: path.display().to_string() });
            }
        }
    }
}

impl Default for Preferences {
    fn default() -> Self {
        // `parsed` fills the defaults that serde knows and `Default` of the parts does not.
        fn parsed<T: DeserializeOwned + Default>() -> T {
            serde_json::from_str("{}").unwrap_or_default()
        }
        Self {
            https_proxy: String::new(),
            shell: String::new(),
            theme: String::new(),
            theme_variant: "system".into(),
            accent_color_dark: String::new(),
            accent_color_light: String::new(),
            overview_style: String::new(),
            zoom: 100,
            terminal_theme: String::new(),
            terminal_theme_variant: "dark".into(),
            locale_timezone: String::new(),
            allow_untrusted_cas: false,
            download_kubectl_binaries: true,
            download_binaries_path: String::new(),
            download_mirror: "default".into(),
            download_custom_mirror: String::new(),
            kubectl_binaries_path: String::new(),
            helm_binaries_path: String::new(),
            helm_server_side: true,
            debug_container_image: String::new(),
            open_at_login: false,
            check_for_updates: true,
            show_tray_icon: true,
            hotbar_auto_hide: false,
            persistent_search: false,
            log_viewer_preferences: parsed(),
            terminal_copy_on_select: false,
            hidden_table_columns: Vec::new(),
            sync_kubeconfig_entries: vec![SyncEntry { file_path: files::home().join(".kube").display().to_string() }],
            sync_kubeconfig_env: true,
            editor_configuration: parsed(),
            terminal_config: parsed(),
            cluster_page_menu_order: BTreeMap::new(),
        }
    }
}

impl State {
    /// The state of an earlier run. On the first run it is empty and follows no kubeconfig, because the user chooses that.
    pub fn load(path: &Path) -> Result<Self> {
        let mut state = if path.exists() {
            let text = files::read_text(path, LIMIT)?;
            serde_json::from_str(&text).map_err(|e| Error::Invalid(format!("{} is damaged: {e}. Fix it or move it away.", path.display())))?
        } else {
            let preferences = Preferences { sync_kubeconfig_entries: Vec::new(), sync_kubeconfig_env: false, ..Default::default() };
            Self { first_start: true, preferences, ..Default::default() }
        };
        state.complete();
        Ok(state)
    }

    /// There is always an active hotbar, and each one has all cells.
    fn complete(&mut self) {
        if self.hotbars.is_empty() {
            self.hotbars.push(Hotbar { id: "default".into(), name: "Default".into(), items: Vec::new() });
        }
        if !self.hotbars.iter().any(|h| h.id == self.active_hotbar_id) {
            self.active_hotbar_id = self.hotbars.first().map(|h| h.id.clone()).unwrap_or_default();
        }
        for hotbar in &mut self.hotbars {
            hotbar.items.resize(hotbar.items.len().max(HOTBAR_CELLS), None);
        }
    }

    /// Takes the choice of the user: the usual kubeconfigs, and the states of other apps, as `of_app` reads them.
    /// On the first start the settings of the first app count. Later an import only adds.
    pub fn import(&mut self, kubeconfig: bool, apps: Vec<Self>) {
        let mut with_settings = std::mem::take(&mut self.first_start);
        if kubeconfig {
            self.preferences.sync(&[files::home().join(".kube")]);
            self.preferences.sync_kubeconfig_env = true;
        }
        for app in apps {
            self.add(app, std::mem::take(&mut with_settings));
        }
        self.complete();
    }

    /// Adds what the `other` state has and this one does not.
    fn add(&mut self, other: Self, with_settings: bool) {
        let mut followed = other.preferences.paths();
        if with_settings {
            followed.extend(self.preferences.paths());
            self.preferences = Preferences { sync_kubeconfig_env: self.preferences.sync_kubeconfig_env, ..other.preferences };
            self.favorites.use_short_names = other.favorites.use_short_names;
            if !other.hotbars.is_empty() {
                self.hotbars.retain(Hotbar::is_used);
                self.active_hotbar_id = other.active_hotbar_id;
            }
        }
        self.preferences.sync(&followed);
        for cluster in other.clusters {
            if self.settings(&cluster.id).is_none() && !self.is_removed(&cluster.id) {
                self.clusters.push(cluster);
            }
        }
        for hotbar in other.hotbars {
            if (with_settings || hotbar.is_used()) && !self.hotbars.iter().any(|h| h.id == hotbar.id) {
                self.hotbars.push(hotbar);
            }
        }
        for favorite in other.favorites.items {
            if !self.favorites.items.iter().any(|f| f.id == favorite.id) {
                self.favorites.items.push(favorite);
            }
        }
        for link in other.web_links {
            if !self.web_links.iter().any(|l| l.id == link.id) {
                self.web_links.push(link);
            }
        }
        for (id, view) in other.views {
            self.views.entry(id).or_insert(view);
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let mut state = self.clone();
        for service in state.clusters.iter_mut().filter_map(|c| c.preferences.prometheus.as_mut()).filter(|s| !s.bearer_token_id.is_empty()) {
            service.bearer_token = Token::default();
        }
        let text = serde_json::to_vec_pretty(&state).map_err(|e| Error::Invalid(format!("cannot store the settings: {e}")))?;
        files::write_private(path, &text)
    }

    /// Reads the stores of Freelens or `OpenLens` and changes nothing there. `None`: the folder has none.
    /// A broken part keeps its default, and the notes name it.
    pub fn of_app(folder: &Path) -> Option<(Self, Vec<String>)> {
        if !["lens-cluster-store.json", "lens-user-store.json"].iter().any(|file| folder.join(file).exists()) {
            return None;
        }
        let mut notes = Vec::new();
        let mut store = |file: &str| {
            let path = folder.join(file);
            if !path.exists() {
                return Value::Null;
            }
            files::read_text(&path, LIMIT)
                .and_then(|text| serde_json::from_str(&text).map_err(|e| Error::Invalid(format!("{file}: {e}"))))
                .unwrap_or_else(|e| {
                    notes.push(e.to_string());
                    Value::Null
                })
        };
        let (clusters, hotbars, favorites) =
            (store("lens-cluster-store.json"), store("lens-hotbar-store.json"), store("freelens-favorites-store.json"));
        let (user, links) = (store("lens-user-store.json"), store("lens-weblink-store.json"));
        let mut state = Self {
            clusters: each(clusters.at("/clusters"), "cluster", &mut notes),
            hotbars: each(hotbars.at("/hotbars"), "hotbar", &mut notes),
            active_hotbar_id: hotbars.str("/activeHotbarId").into(),
            favorites: field_by_field(&favorites, "favorites", &mut notes),
            web_links: each(links.at("/weblinks"), "web link", &mut notes),
            preferences: field_by_field(user.at("/preferences"), "preference", &mut notes),
            ..Default::default()
        };
        // The page of the import counts the clusters before the user answers, so a read of these files would bring a question of macOS.
        let (guarded, open): (Vec<_>, Vec<_>) = std::mem::take(&mut state.preferences.sync_kubeconfig_entries).into_iter().partition(|e| is_guarded(&files::expand(&e.file_path)));
        state.preferences.sync_kubeconfig_entries = open;
        if !guarded.is_empty() {
            let paths = guarded.iter().map(|e| e.file_path.as_str()).collect::<Vec<_>>().join(", ");
            notes.push(format!("macOS protects the folder of these kubeconfigs, so Rens does not read them until you choose them yourself: {paths}"));
        }
        for cluster in &state.clusters {
            let path = format!("lens-local-storage/{}.json", cluster.id);
            let store = folder.join(path);
            let Ok(local) = files::read_text(&store, LIMIT).and_then(|t| serde_json::from_str::<Value>(&t).map_err(|e| Error::Invalid(e.to_string())))
            else {
                continue;
            };
            let view = ClusterView {
                namespaces: local.texts("/selected_namespaces"),
                expanded: local.pairs("/sidebar/expanded").map(|(k, v)| (k.clone(), v.as_bool().unwrap_or_default())).collect(),
                sidebar_width: local.at("/sidebar/width").as_f64().unwrap_or_default() as f32,
                sort: local
                    .pairs("/table_settings/sortParams")
                    .map(|(table, sort)| (table.clone(), (sort.str("/sortBy").to_owned(), sort.str("/orderBy") != "desc")))
                    .collect(),
                ..Default::default()
            };
            state.views.insert(cluster.id.clone(), view);
        }
        Some((state, notes))
    }

    pub fn settings(&self, id: &str) -> Option<&ClusterSettings> {
        self.clusters.iter().find(|c| c.id == id)
    }

    /// The names of the tokens in the keychain of the system.
    pub fn token_ids(&self) -> impl Iterator<Item = &str> {
        self.clusters.iter().filter_map(|c| c.preferences.prometheus.as_ref()).map(|s| &*s.bearer_token_id).filter(|id| !id.is_empty())
    }

    /// The tokens that the keychain does not have, with the ids of their clusters.
    pub fn new_tokens(&self) -> Vec<(String, Token)> {
        let new = |c: &ClusterSettings| {
            let service = c.preferences.prometheus.as_ref().filter(|s| !s.bearer_token.is_empty() && s.bearer_token_id.is_empty())?;
            Some((c.id.clone(), service.bearer_token.clone()))
        };
        self.clusters.iter().filter_map(new).collect()
    }

    /// The keychain has this token of a cluster now. A newer token stays as it is.
    pub fn keep_token(&mut self, cluster: &str, token: &Token, id: &str) {
        let service = self.clusters.iter_mut().find(|c| c.id == cluster).and_then(|c| c.preferences.prometheus.as_mut());
        if let Some(service) = service.filter(|s| s.bearer_token == *token) {
            id.clone_into(&mut service.bearer_token_id);
        }
    }

    /// Sets the token that the keychain has with this name.
    pub fn set_kept_token(&mut self, id: &str, token: &Token) {
        for service in self.clusters.iter_mut().filter_map(|c| c.preferences.prometheus.as_mut()).filter(|s| s.bearer_token_id == id) {
            service.bearer_token = token.clone();
        }
    }

    pub fn is_removed(&self, id: &str) -> bool {
        self.removed_clusters.iter().any(|r| r.id == id)
    }

    /// Whether `own`, the folder of the pasted kubeconfigs, has the file of this cluster, and no other cluster in `all` uses it.
    pub fn owns_file_of(&self, entry: &Entry, all: &[Entry], own: &Path) -> bool {
        entry.path.starts_with(own) && !all.iter().any(|e| e.path == entry.path && e.id != entry.id)
    }

    /// Forgets a cluster and keeps it out of the catalog. `all` has the clusters of the catalog, `own` is the folder of the pasted kubeconfigs.
    /// Returns the file of a pasted kubeconfig that no other cluster needs. Such a cluster does not come back, so nothing about it stays.
    pub fn remove_cluster(&mut self, entry: &Entry, all: &[Entry], own: &Path) -> Option<PathBuf> {
        self.clusters.retain(|c| c.id != entry.id);
        self.views.remove(&entry.id);
        for cell in self.hotbars.iter_mut().flat_map(|h| &mut h.items) {
            cell.take_if(|item| item.entity.uid == entry.id);
        }
        self.removed_clusters.retain(|r| r.id != entry.id);
        if self.owns_file_of(entry, all, own) {
            self.removed_clusters.retain(|r| r.kube_config_path != entry.path);
            return Some(entry.path.clone());
        }
        self.removed_clusters.push(RemovedCluster { id: entry.id.clone(), kube_config_path: entry.path.clone(), context_name: entry.context.clone() });
        None
    }

    /// Shows a cluster again.
    pub fn restore_cluster(&mut self, id: &str) {
        let Some(at) = self.removed_clusters.iter().position(|r| r.id == id) else { return };
        let RemovedCluster { id, kube_config_path, context_name } = self.removed_clusters.remove(at);
        // Only its settings lead to a file that is not in a synced place.
        if self.settings(&id).is_none() {
            self.clusters.push(ClusterSettings { id, kube_config_path, context_name, ..Default::default() });
        }
    }

    /// The state after its folder moved from `old` to `new`. The paths change, and with them the ids of the clusters in that folder.
    pub fn moved(self, old: &Path, new: &Path) -> Result<Self> {
        let place = |path: &Path| path.strip_prefix(old).ok().map(|rest| new.join(rest));
        let known = self.clusters.iter().map(|c| (&c.id, &c.kube_config_path, &c.context_name));
        let removed = self.removed_clusters.iter().map(|r| (&r.id, &r.kube_config_path, &r.context_name));
        let ids: BTreeMap<_, _> = known.chain(removed).filter_map(|(id, path, context)| Some((id.clone(), kubeconfig::id(&place(path)?, context)))).collect();
        let change = |text: &str| ids.get(text).cloned().or_else(|| Some(place(&files::expand(text))?.display().to_string()));
        let failed = |e| Error::Invalid(format!("cannot move the settings to {}: {e}", new.display()));
        serde_json::from_value(changed(serde_json::to_value(&self).map_err(failed)?, &change)).map_err(failed)
    }

    pub fn active_hotbar(&mut self) -> Option<&mut Hotbar> {
        let id = self.active_hotbar_id.clone();
        self.hotbars.iter_mut().find(|h| h.id == id)
    }
}

/// Changes all texts and all names in `value`.
fn changed(value: Value, change: &impl Fn(&str) -> Option<String>) -> Value {
    match value {
        Value::String(text) => Value::String(change(&text).unwrap_or(text)),
        Value::Array(list) => list.into_iter().map(|v| changed(v, change)).collect(),
        Value::Object(map) => map.into_iter().map(|(key, v)| (change(&key).unwrap_or(key), changed(v, change))).collect(),
        other => other,
    }
}

fn each<T: DeserializeOwned>(list: &Value, what: &str, notes: &mut Vec<String>) -> Vec<T> {
    let parse = |item: &Value| {
        serde_json::from_value(item.clone()).map_err(|e| notes.push(format!("a {what} is not imported: {e}"))).ok()
    };
    list.list("").iter().filter_map(parse).collect()
}

/// Drops the fields that do not parse, and keeps the others.
fn field_by_field<T: DeserializeOwned + Default>(value: &Value, what: &str, notes: &mut Vec<String>) -> T {
    let mut good = serde_json::Map::new();
    for (key, field) in value.pairs("") {
        let one = Value::Object([(key.clone(), field.clone())].into_iter().collect());
        match serde_json::from_value::<T>(one) {
            Ok(_) => _ = good.insert(key.clone(), field.clone()),
            Err(e) => notes.push(format!("the {what} {key} is not imported: {e}")),
        }
    }
    serde_json::from_value(Value::Object(good)).unwrap_or_default()
}

/// macOS asks the user before an app reads these folders. It does not ask about a file that the user chooses in a dialog.
fn is_guarded(path: &Path) -> bool {
    cfg!(target_os = "macos") && ["Desktop", "Documents", "Downloads"].iter().any(|folder| path.starts_with(files::home().join(folder)))
}

/// The folder of the settings of an app on this system.
pub fn app_folder(app: &str) -> PathBuf {
    let home = files::home();
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support").join(app)
    } else if cfg!(windows) {
        std::env::var_os("APPDATA").map_or_else(|| home.join("AppData/Roaming"), PathBuf::from).join(app)
    } else {
        std::env::var_os("XDG_CONFIG_HOME").filter(|p| !p.is_empty()).map_or_else(|| home.join(".config"), PathBuf::from).join(app)
    }
}

/// The folder of Rens.
pub fn own_folder() -> PathBuf {
    app_folder(if cfg!(target_os = "linux") { "rens" } else { "Rens" })
}

/// Moves the content of the `old` folder of Rens to the `new` one. Without a move it returns `false`, and the old folder stays in use.
///
/// The state goes last. So after a crash the next start goes on, and a folder with a state is complete.
pub fn move_folder(old: &Path, new: &Path) -> std::io::Result<bool> {
    const STATE: &str = "state.json";
    if !old.join(STATE).exists() || new.join(STATE).exists() {
        return Ok(false);
    }
    std::fs::create_dir_all(new)?;
    let names = std::fs::read_dir(old)?.map(|e| Ok(e?.file_name())).collect::<std::io::Result<Vec<_>>>()?;
    if names.iter().any(|name| new.join(name).exists()) {
        return Err(std::io::Error::other(format!("{} has files with the same names", new.display())));
    }
    for name in names.iter().filter(|name| *name != STATE).chain(&[STATE.into()]) {
        std::fs::rename(old.join(name), new.join(name))?;
    }
    // Only an empty folder goes away. Any other one does no harm.
    let _ = std::fs::remove_dir(old);
    Ok(true)
}

impl PrometheusService {
    /// A token that the user typed. The keychain does not have it yet.
    pub fn set_token(&mut self, token: String) {
        (self.bearer_token, self.bearer_token_id) = (Token(token), String::new());
    }

    /// `namespace/service:port`, or nothing.
    pub fn address(&self) -> String {
        if self.service.is_empty() { String::new() } else { format!("{}/{}:{}", self.namespace, self.service, self.port) }
    }

    /// `false` when the text is not an address. An empty text removes the address.
    pub fn set_address(&mut self, text: &str) -> bool {
        let read = || {
            let (namespace, rest) = text.split_once('/')?;
            let (service, port) = rest.split_once(':')?;
            let is_name = |n: &str| !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.');
            let port = port.parse().ok().filter(|p| *p > 0)?;
            (is_name(namespace) && is_name(service)).then(|| (namespace.to_owned(), service.to_owned(), port))
        };
        let found = if text.is_empty() { Some(Default::default()) } else { read() };
        let is_good = found.is_some();
        if let Some(found) = found {
            (self.namespace, self.service, self.port) = found;
        }
        is_good
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::tests::TempDir;

    #[test]
    fn moves_items_of_the_sidebar() {
        let all = [("a", 0), ("b", 10), ("c", 20)];
        let mut p = Preferences { cluster_page_menu_order: [("x".to_owned(), 5)].into(), ..Default::default() };
        assert_eq!(p.menu_order(&all), ["a", "x", "b", "c"]);
        p.move_menu(&all, "c", "a");
        assert_eq!(p.menu_order(&all), ["c", "a", "x", "b"]);
        p.move_menu(&all, "c", "b");
        assert_eq!(p.menu_order(&all), ["a", "x", "b", "c"]);
        p.move_menu(&all, "c", "none");
        assert_eq!(p.menu_order(&all), ["a", "x", "b", "c"]);
        let item = |id: &str, order| Favorite { id: id.into(), order, ..Default::default() };
        let mut f = Favorites { items: vec![item("b", 7), item("a", 3)], ..Default::default() };
        f.move_item(1, 0);
        assert_eq!(f.items, [item("b", 10), item("a", 20)]);
        f.move_item(0, 9);
        assert_eq!(f.items.len(), 2);
    }

    #[test]
    fn syncs_each_path_once() {
        let mut preferences = Preferences::default();
        let count = preferences.sync_kubeconfig_entries.len();
        preferences.sync(&[files::home().join(".kube"), "/a".into(), "/a".into()]);
        assert_eq!(preferences.sync_kubeconfig_entries.len(), count + 1);
    }

    #[test]
    fn a_first_start_imports_then_saves_then_loads() {
        let dir = TempDir::new("state");
        let freelens = dir.0.join("Freelens");
        std::fs::create_dir_all(freelens.join("lens-local-storage")).unwrap();
        let write = |file: &str, text: &str| std::fs::write(freelens.join(file), text).unwrap();
        write(
            "lens-cluster-store.json",
            r#"{"clusters": [
                {"id": "a", "contextName": "dev", "kubeConfigPath": "/k", "preferences": {"clusterName": "Dev", "prometheus": {"service": "p", "port": 80}}, "metadata": {}},
                {"id": 5}
            ]}"#,
        );
        write("lens-hotbar-store.json", r#"{"hotbars": [{"id": "h", "name": "Main", "items": [{"entity": {"uid": "a", "name": "dev"}}, null]}], "activeHotbarId": "gone"}"#);
        write("lens-user-store.json", r#"{"preferences": {"themeVariant": "dark", "zoom": "big", "hiddenTableColumns": [["nodes", ["disk"]]], "extensionRegistryUrl": {"location": "npm"}, "editorConfiguration": {"tabSize": 4, "minimap": {}}}}"#);
        write("lens-weblink-store.json", "not json");
        write("lens-local-storage/a.json", r#"{"sidebar": {"width": 240, "expanded": {"x": true}}, "selected_namespaces": ["prod"], "table_settings": {"sortParams": {"nodes": {"sortBy": "age", "orderBy": "desc"}}}}"#);

        let path = dir.0.join("Rens/state.json");
        let mut state = State::load(&path).unwrap();
        assert!(state.first_start && state.preferences.paths().is_empty() && !state.preferences.sync_kubeconfig_env);
        let (app, notes) = State::of_app(&freelens).unwrap();
        assert_eq!(notes.len(), 3, "{notes:?}");
        state.import(false, vec![app]);
        // Freelens follows this folder, but it does not know `KUBECONFIG`.
        assert!(!state.first_start && state.preferences.paths() == [files::home().join(".kube")] && !state.preferences.sync_kubeconfig_env);
        assert_eq!(state.clusters.len(), 1);
        assert_eq!(state.clusters[0].preferences.cluster_name, "Dev");
        assert_eq!(state.clusters[0].preferences.prometheus.as_ref().unwrap().port, 80);
        assert_eq!((state.active_hotbar_id.as_str(), state.hotbars[0].items.len()), ("h", HOTBAR_CELLS));
        let preferences = &state.preferences;
        assert_eq!((preferences.theme_variant.as_str(), preferences.zoom, preferences.editor_configuration.tab_size), ("dark", 100, 4));
        assert!(preferences.download_kubectl_binaries && preferences.log_viewer_preferences.show_word_wrap);
        let view = &state.views["a"];
        assert_eq!((view.sidebar_width, &view.sort["nodes"]), (240., &("age".to_owned(), false)));

        state.last_page = LastPage { name: "cluster".into(), cluster: "a".into() };
        state.window = Some(WindowPlace { display: "d".into(), x: 1., y: 2.5, width: 800., height: 600., ..Default::default() });
        state.save(&path).unwrap();
        assert_eq!(State::load(&path).unwrap(), state);
        // Nobody who used an older version sees the page of the first start.
        std::fs::write(&path, "{}").unwrap();
        let old = State::load(&path).unwrap();
        assert!(!old.first_start && old.preferences.sync_kubeconfig_env && old.preferences.paths().len() == 1);

        std::fs::write(&path, "{").unwrap();
        assert!(State::load(&path).is_err());
        assert!(State::of_app(&dir.0.join("none")).is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_import_does_not_follow_files_that_macos_asks_about() {
        let dir = TempDir::new("guarded");
        let downloads = files::home().join("Downloads/a.yaml").display().to_string();
        let entries = [&downloads, "~/Documents/kube", "~/DownloadsOther/b", "/k"].map(|path| serde_json::json!({"filePath": path}));
        std::fs::write(dir.0.join("lens-user-store.json"), serde_json::json!({"preferences": {"syncKubeconfigEntries": entries}}).to_string()).unwrap();
        let (app, notes) = State::of_app(&dir.0).unwrap();
        assert_eq!(app.preferences.paths(), [files::home().join("DownloadsOther/b"), "/k".into()]);
        assert!(notes.len() == 1 && notes[0].contains(&downloads) && notes[0].contains("~/Documents/kube"), "{notes:?}");
    }

    #[test]
    fn only_the_first_import_changes_the_settings() {
        let dir = TempDir::new("apps");
        let app = |zoom: u32, folder: &str, cluster: &str, used: bool| {
            let item = used.then(|| HotbarItem { entity: HotbarEntity { uid: cluster.into(), ..Default::default() } });
            State {
                clusters: ["both", cluster].map(|id| ClusterSettings { id: id.into(), context_name: folder.into(), ..Default::default() }).into(),
                hotbars: vec![Hotbar { id: format!("h-{cluster}"), items: vec![item], ..Default::default() }],
                active_hotbar_id: format!("h-{cluster}"),
                web_links: vec![WebLink { id: "docs".into(), name: folder.into(), ..Default::default() }],
                preferences: Preferences { zoom, sync_kubeconfig_entries: vec![SyncEntry { file_path: folder.into() }], ..Default::default() },
                ..Default::default()
            }
        };
        let mut state = State::load(&dir.0.join("state.json")).unwrap();
        // The user chose a file on the page before the import.
        state.preferences.sync(&["/own".into()]);
        state.import(true, vec![app(125, "/freelens", "f", false), app(150, "/openlens", "o", true)]);
        let names = |state: &State| state.clusters.iter().map(|c| format!("{} {}", c.id, c.context_name)).collect::<Vec<_>>();
        let hotbars = |state: &State| state.hotbars.iter().map(|h| h.id.clone()).collect::<Vec<_>>();
        assert_eq!(names(&state), ["both /freelens", "f /freelens", "o /openlens"]);
        assert_eq!((hotbars(&state), state.active_hotbar_id.as_str(), state.preferences.zoom), (vec!["h-f".into(), "h-o".into()], "h-f", 125));
        assert_eq!((state.web_links.len(), state.preferences.paths().len(), state.preferences.sync_kubeconfig_env), (1, 4, true));

        // The user changed Rens and imports again.
        state.preferences.zoom = 90;
        state.active_hotbar_id = "h-o".into();
        state.clusters[0].preferences.cluster_name = "mine".into();
        let gone = Entry { id: "f".into(), path: "/freelens/f".into(), context: "f".into(), server: String::new() };
        state.remove_cluster(&gone, &[], Path::new("/r"));
        let before = state.clone();
        state.import(true, vec![app(125, "/freelens", "f", false), app(150, "/openlens", "o", true)]);
        assert_eq!(state, before);
        state.import(false, vec![app(200, "/new", "n", true)]);
        assert_eq!((state.clusters.len(), state.hotbars.len(), state.preferences.zoom, state.active_hotbar_id.as_str()), (3, 3, 90, "h-o"));
    }

    /// A state with a context of the user and two pasted ones in `folder`.
    fn with_clusters(folder: &Path) -> (State, Vec<Entry>) {
        let pasted = folder.join("kubeconfigs/abc");
        let entries: Vec<_> = [(PathBuf::from("/k/config"), "dev"), (pasted.clone(), "one"), (pasted, "two")]
            .into_iter()
            .map(|(path, context)| Entry { id: kubeconfig::id(&path, context), path, context: context.into(), server: String::new() })
            .collect();
        let mut state = State::default();
        let mut items = vec![None];
        for entry in &entries {
            state.clusters.push(ClusterSettings { id: entry.id.clone(), kube_config_path: entry.path.clone(), context_name: entry.context.clone(), ..Default::default() });
            state.views.insert(entry.id.clone(), ClusterView { last_page: entry.context.clone(), ..Default::default() });
            items.push(Some(HotbarItem { entity: HotbarEntity { uid: entry.id.clone(), name: entry.context.clone(), source: None } }));
        }
        state.hotbars.push(Hotbar { items, ..Default::default() });
        (state, entries)
    }

    #[test]
    fn a_deleted_cluster_stays_away_until_the_user_wants_it() {
        let own = Path::new("/r/kubeconfigs");
        let (mut state, mut all) = with_clusters(Path::new("/r"));
        let [dev, one, two] = [0, 1, 2].map(|ix| all[ix].clone());
        // The kubeconfig of the user stays, so the cluster is only hidden.
        assert_eq!(state.remove_cluster(&dev, &all, own), None);
        assert!(state.is_removed(&dev.id) && state.settings(&dev.id).is_none() && !state.views.contains_key(&dev.id));
        assert!(state.hotbars[0].items[1].is_none() && state.hotbars[0].items.len() == 4);
        state.restore_cluster(&dev.id);
        assert!(!state.is_removed(&dev.id) && state.settings(&dev.id).is_some_and(|c| c.context_name == "dev"));
        // The other context of the pasted file still needs the file. After it nothing does.
        assert_eq!(state.remove_cluster(&one, &all, own), None);
        assert!(state.is_removed(&one.id));
        all.remove(1);
        assert_eq!(state.remove_cluster(&two, &all, own), Some(two.path.clone()));
        assert!(state.removed_clusters.is_empty());
        assert_eq!(state.clusters.len(), 1);
    }

    #[test]
    fn a_new_folder_keeps_the_clusters() {
        let dir = TempDir::new("move");
        let (old, new) = (dir.0.join("before"), dir.0.join("after"));
        let (mut state, entries) = with_clusters(&old);
        state.preferences.download_binaries_path = old.join("tools").display().to_string();
        state.remove_cluster(&entries[2], &entries, &old.join("kubeconfigs"));
        state.save(&old.join("state.json")).unwrap();
        files::write_private(&entries[1].path, b"x").unwrap();
        // Only the folder of the running programs can be there before the move.
        std::fs::create_dir_all(new.join("run")).unwrap();
        assert!(move_folder(&old, &new).unwrap());
        assert!(!old.exists() && new.join("kubeconfigs/abc").exists());
        assert!(!move_folder(&old, &new).unwrap());

        let read = State::load(&new.join("state.json")).unwrap();
        let read = read.moved(&old, &new).unwrap();
        let path = new.join("kubeconfigs/abc");
        let (one, two) = (kubeconfig::id(&path, "one"), kubeconfig::id(&path, "two"));
        assert_eq!((&read.clusters[0].id, &read.clusters[0].kube_config_path), (&entries[0].id, &entries[0].path));
        assert_eq!((&read.clusters[1].id, &read.clusters[1].kube_config_path), (&one, &path));
        assert_eq!((read.views[&one].last_page.as_str(), read.hotbars[0].items[2].as_ref().unwrap().entity.uid.as_str()), ("one", one.as_str()));
        assert!(read.is_removed(&two));
        assert_eq!(read.preferences.download_binaries_path, new.join("tools").display().to_string());
        assert_eq!(read.clone().moved(&old, &new).unwrap(), read);

        // Two complete folders stay as they are, and a file with the same name stops the move.
        state.save(&old.join("state.json")).unwrap();
        assert!(!move_folder(&old, &new).unwrap());
        std::fs::remove_file(new.join("state.json")).unwrap();
        std::fs::create_dir_all(old.join("run")).unwrap();
        assert!(move_folder(&old, &new).is_err() && old.join("state.json").exists());
    }

    #[test]
    fn a_token_is_in_the_file_only_without_a_keychain() {
        let dir = TempDir::new("token");
        let path = dir.0.join("state.json");
        let mut service = PrometheusService::default();
        service.set_token("s3cret".into());
        let cluster = ClusterSettings { id: "c".into(), preferences: ClusterPreferences { prometheus: Some(service), ..Default::default() }, ..Default::default() };
        let state = State { clusters: vec![cluster], ..Default::default() };
        assert!(!format!("{state:?}").contains("s3cret"));
        // Without the keychain the token must not be lost.
        state.save(&path).unwrap();
        let mut state = State::load(&path).unwrap();
        let new = state.new_tokens();
        assert_eq!(new, [("c".to_owned(), Token("s3cret".into()))]);
        // The user typed another token while the keychain took this one.
        state.keep_token("c", &Token("old".into()), "id-0");
        assert_eq!(state.token_ids().count(), 0);
        state.keep_token("c", &new[0].1, "id-1");
        assert!(state.new_tokens().is_empty());
        state.save(&path).unwrap();
        assert!(!std::fs::read_to_string(&path).unwrap().contains("s3cret"));
        let mut state = State::load(&path).unwrap();
        assert_eq!(state.token_ids().collect::<Vec<_>>(), ["id-1"]);
        state.set_kept_token("id-1", &new[0].1);
        let service = state.clusters[0].preferences.prometheus.as_mut().unwrap();
        assert_eq!(service.bearer_token.0, "s3cret");
        service.set_token(String::new());
        assert_eq!(*service, PrometheusService::default());
    }

    #[test]
    fn address_of_prometheus() {
        let mut service = PrometheusService::default();
        assert_eq!(service.address(), "");
        assert!(service.set_address("monitoring/prometheus-server:80"));
        for bad in ["monitoring", "a/b", "a/b:x", "a/b:0", "a/b:70000", "/b:1", "a/:1", "a/b/c:1", "a/../x:1/y", "é/b:1"] {
            assert!(!service.set_address(bad), "{bad}");
        }
        assert_eq!(service.address(), "monitoring/prometheus-server:80");
        assert!(service.set_address(""));
        assert_eq!(service, PrometheusService::default());
    }

    #[test]
    fn a_first_start_can_be_empty() {
        let dir = TempDir::new("empty");
        let mut state = State::load(&dir.0.join("state.json")).unwrap();
        state.import(false, Vec::new());
        assert!(!state.first_start && state.clusters.is_empty() && state.preferences.paths().is_empty());
        assert_eq!((state.hotbars.len(), state.hotbars[0].items.len()), (1, HOTBAR_CELLS));
    }

    #[test]
    fn a_dropped_item_moves_only_the_items_up_to_the_next_hole() {
        let hotbar = |cells: &str| Hotbar {
            id: String::new(),
            name: String::new(),
            items: cells.chars().map(|c| (c != '.').then(|| HotbarItem { entity: HotbarEntity { uid: c.into(), ..Default::default() } })).collect(),
        };
        let moved = |cells: &str, from, to| {
            let mut bar = hotbar(cells);
            bar.move_item(from, to);
            bar.items.iter().map(|i| i.as_ref().map_or(".".into(), |i| i.entity.uid.clone())).collect::<String>()
        };
        assert_eq!(moved("ab.c", 0, 2), ".bac");
        assert_eq!(moved("abcd", 0, 2), "bcad");
        assert_eq!(moved("abcd", 3, 1), "adbc");
        assert_eq!(moved("a.bcd", 0, 3), ".bcad");
        assert_eq!(moved("ab", 0, 9), "ab");
        assert_eq!(moved(".b", 0, 1), ".b");
    }
}
