# Rens feature parity with Freelens 2.2.0

This checklist is based on the Freelens source at tag `v2.2.0`.

- `[x]` Implemented and verified in the UI or with a live test.
- `[~]` Implemented and partially verified. Live tests build each type of details panel from a real object. Only some panels have been checked visually.
- `[ ]` Pending.
- `[-]` Out of scope.

## Excluded at the user's request

- [-] Extensions page, loader, API and settings
- [-] Marketplace page, index and installation registry
- [-] `Extensions: Installed` and `Extensions: Marketplace` commands and the `Extensions` menu item

## Desktop builds

- [~] GitHub Actions packages Rens for macOS on Apple Silicon, Windows x64 and Linux x64. Windows and Linux still need UI testing.

## Resource lists

- [x] Horizontal Pod Autoscalers (`configuration_hpa`): Name, Namespace, Metrics, Min Pods, Max Pods, Replicas, Age, Conditions
- [x] Leases (`configuration_leases`): Name, Namespace, Holder, Age
- [x] Limit Ranges (`configuration_limitranges`): Name, Namespace, Age
- [x] Config Maps (`configuration_configmaps`): Name, Namespace, Keys, Age
- [x] Mutating Admission Policies (`config_mutating_admission_policies`): Name, Mutations, Age
- [x] Mutating Admission Policy Bindings (`config_mutating_admission_policy_bindings`): Name, Policy, Age
- [x] Mutating Webhook Configs (`config_mutating_webhook_configurations`): Name, Webhooks, Age
- [x] Pod Disruption Budgets (`configuration_distribution_budgets`): Name, Namespace, Min Available, Max Unavailable, Current Healthy, Desired Healthy, Age
- [x] Priority Classes (`configuration_priority_classes`): Name, Value, Global Default, Age
- [x] Resource Quotas (`configuration_quotas`): Name, Namespace, Age
- [x] Runtime Classes (`configuration_runtime_classes`): Name, Handler, Age
- [x] Secrets (`configuration_secrets`): Name, Namespace, Keys, Type, Age
- [x] Validating Admission Policies (`config_validating_admission_policies`): Name, Validations, Age
- [x] Validating Admission Policy Bindings (`config_validating_admission_policy_bindings`): Name, Policy, Actions, Age
- [x] Validating Webhook Configs (`config_validating_webhook_configurations`): Name, Webhooks, Age
- [~] Vertical Pod Autoscalers (`configuration_vpa`): Name, Namespace, Mode, Age, Conditions. The kind test cluster lacks this CRD.
- [x] Custom Resources (`crd`): Resource, Group, Version, Short Names, Scope, Age
- [x] view.tsx (`custom`): Name, Namespace, Age
- [x] Events (`events`): Type, Reason, Message, Namespace, Involved Object, Source, Count, Last Seen
- [x] Namespaces (`namespaces`): Name, Labels, Age, Status
- [x] Endpoint Slices (`network_endpoint_slices`): Name, Namespace, Address Type, Ports, Endpoints, Age
- [x] Endpoints (`network_endpoints`): Name, Namespace, Endpoints, Age
- [x] Ingress Classes (`network_ingress_classess`): Name, Controller, API Group, Scope, Kind, Age
- [x] Ingresses (`network_ingresses`): Name, Namespace, Class, LoadBalancers, Rules, Age
- [x] Network Policies (`network_policies`): Name, Namespace, Policy Types, Age
- [x] Services (`network_services`): Name, Namespace, Type, Cluster IP, External IP, Ports, Age, Status
- [x] Nodes (`nodes`): Name, CPU, Memory, Disk, Pods, Instance Type, Node Group, Capacity, Roles, Taints, Version, Kernel Version, Internal IP, Age, Schedulable, Conditions. Rens also lists the taints in the tip of their number.
- [~] Pod Security Policies (`access_pod_security_policies`): Name, Privileged, Volumes, Age. Recent Kubernetes versions no longer support this resource kind.
- [x] Storage Classes (`storage_classes`): Name, Provisioner, Reclaim Policy, Default, Age
- [x] Volume Attachments (`storage_volume_attachments`): Name, Attacher, Node, Persistent Volume, Attached, Age
- [x] Persistent Volume Claims (`storage_volume_claims`): Name, Namespace, Storage class, Size, Pods, Age, Status
- [x] Persistent Volumes (`storage_volumes`): Name, Storage Class, Capacity, Claim, Age, Status
- [x] Certificate Signing Requests (`access_certificate_signing_requests`): Name, Signer, Requestor, Requested Duration, State, Age
- [x] Cluster Role Bindings (`access_cluster_role_bindings`): Name, Cluster Role, Types, Bindings, Age
- [x] Cluster Roles (`access_cluster_roles`): Name, Age
- [x] Role Bindings (`access_role_bindings`): Name, Namespace, Role, Types, Bindings, Age
- [x] Roles (`access_roles`): Name, Namespace, Age
- [x] Service Accounts (`access_service_accounts`): Name, Namespace, Age
- [x] Cron Jobs (`workload_cronjobs`): Name, Namespace, Schedule, Timezone, Resumed, Active, Last schedule, Age
- [x] Daemon Sets (`workload_daemonsets`): Name, Namespace, Desired, Current, Ready, Updated, Available, Node Selector, Age
- [x] Deployments (`workload_deployments`): Name, Namespace, Replicas, Ready, Desired, Updated, Available, Age, Conditions
- [x] Jobs (`workload_jobs`): Name, Namespace, Resumed, Status, Succeeded, Completions, Parallelism, Duration, Age
- [x] Pods (`workloads_pods`): Name, (warning), Namespace, Containers, CPU, Memory, Restarts, Controlled By, Node, IP, Ports, QoS, Age, Status, (logs).
- [x] Replica Sets (`workload_replicasets`): Name, Namespace, Desired, Current, Ready, Age
- [x] Replication Controllers (`workload_replication_controllers`): Name, Namespace, Desired, Current, Ready, Selector
- [x] Stateful Sets (`workload_statefulsets`): Name, Namespace, Ready, Desired, Age

### Differences

- Rens corrects the reversed Desired and Current columns in the Freelens Replication Controllers list.
- Rens sorts Persistent Volumes by Claim too.

## Details panels

- [x] certificate-signing-request-details
- [~] config-map-details (Rens also shows the certificates in the data.)
- [x] cronjob-details
- [~] daemonset-details
- [x] deployment-details
- [~] details
- [x] details-images
- [x] details-resources
- [~] endpoint-details
- [~] endpoint-slice-details
- [~] event-details
- [-] extension-details
- [x] helm-chart-details
- [~] ingress-class-details
- [x] Gateway API: Rens has a sidebar group with ten lists, and details for gateways, classes, listener sets, routes, backend TLS policies and reference grants. Freelens shows them only as custom resources.
- [~] ingress-details (The names in TLS open the secret with the certificate. In Freelens they are plain text.)
- [~] job-details
- [x] kube-event-details
- [x] kube-object-details (In Rens the menu of a label or an annotation also copies all of it, its key or its value.)
- [x] kubernetes-cluster-details.injectable
- [~] lease-details
- [~] limit-range-details
- [~] mutating-admission-policies-details
- [~] mutating-admission-policy-bindings-details
- [~] mutating-webhook-configurations-details
- [~] namespace-details
- [~] network-policy-details
- [x] pod-details
- [~] pod-details-affinities
- [x] pod-details-container
- [x] pod-details-containers
- [~] pod-details-ephemeral-containers
- [~] pod-details-init-containers
- [x] pod-details-list
- [~] pod-details-resources
- [~] pod-details-secrets
- [~] pod-details-statuses
- [x] pod-details-tolerations
- [~] pod-details-topology-spread-constraints
- [~] pod-disruption-budgets-details
- [~] pod-security-policy-details
- [-] port-forward-details. Clicking a row opens the underlying object because the Freelens details panel repeats the fields in the row.
- [~] priority-classes-details
- [x] release-details
- [x] release-details-content
- [x] release-details-drawer
- [x] release-details-drawer-toolbar
- [x] release-details-model.injectable
- [~] replicaset-details
- [~] replication-controller-details
- [~] resource-quota-details
- [~] runtime-classes-details
- [~] runtime-classes-details-tolerations
- [x] secret-details
- [~] service-details
- [~] service-details-endpoint-slices
- [~] statefulset-details
- [x] storage-class-details
- [~] validating-admission-policies-details
- [~] validating-admission-policy-bindings-details
- [~] validating-webhook-configurations-details
- [~] volume-attachment-details
- [x] volume-claim-details
- [~] volume-details
- [x] volume-details-list
- [~] vpa-details
- [x] weblink-details.injectable

### Differences

- `MemoryPressure`, `DiskPressure`, `PIDPressure` and `NetworkUnavailable` use a neutral badge when their status is `False`. Freelens displays an error badge.
- Secret details omit Last Applied Configuration because it may contain plaintext values.
- Rens reads ConfigMap values referenced by environment variables once, when the panel opens.
- The Replication Controller menu opens the same scaling dialog as the Deployment menu. Freelens puts a slider in the panel.
- Rens applies the `resourceFieldRef` divisor the same way the kubelet does.

## Resource actions

All actions were tested through the UI on a kind cluster.

- [x] Edit
- [x] Delete, force delete and remove finalizers. Rens sends the UID to protect any replacement object with the same name.
- [x] Bulk deletion
- [x] Pod: Shell, Attach, Logs, Debug, Stop Debug Container (Freelens has the stop in the details of the container. In Rens a closed debug tab also stops it.)
- [x] Workload: Logs, Scale, Restart
- [-] Deployment rollback. Freelens 2.2.0 only supports rollback for Helm releases (M4).
- [x] ReplicaSet, ReplicationController: Scale. A number field next to the slider also takes a number above the end of the slider.
- [x] Job: Logs, Suspend, Resume
- [x] CronJob: Trigger, Suspend, Resume
- [x] Node: Shell, Cordon, Uncordon, Drain, Stop draining. A test with a mock `kubectl` confirmed that stopping a drain terminates the process.
- [x] ServiceAccount: Kubeconfig. Both apps require a Secret containing a token. Rens sets `current-context` to an existing context. Freelens leaves a reference to a missing context.
- [x] IngressClass: Set as default
- [x] Service/Pod port: Start, Stop, Open port-forward. Opening the browser remains untested.
- [x] View and edit Secret values
- [~] The `+` button above the list creates Namespace, Secret, ResourceQuota, ServiceAccount, Role, ClusterRole, RoleBinding and ClusterRoleBinding objects. UI checks covered Namespace, Secret, ResourceQuota and RoleBinding. Live tests covered ServiceAccount and RoleBinding.
- [x] Add and remove subjects in RoleBinding and ClusterRoleBinding objects
- [x] Edit ConfigMap values. Binary values and values larger than 50,000 bytes are read-only.

## Dock

- [x] Terminal (cluster shell with `kubectl`)
- [~] Logs: container selection, timestamps, previous logs, follow mode, search, downloads and multiple pods. Tests covered file writes. The native file dialog remains untested.
- [x] Create resources from templates. Rens creates the objects through the API. If an object already exists, Rens shows what your text changes and asks for confirmation. Then it uses the server-side apply. The Preview button shows the changes without making them.
- [x] Edit resources, show managed fields, sort keys, Preview, Save and Save & Close. When someone else changes the same fields in the cluster, Rens pauses the save and offers to compare versions, reapply your edits or discard them. It matches containers, volumes and environment variables by `name`, `volumeMounts` by `mountPath` and ports by number and protocol. For other lists, it keeps your entire list. Rens identifies the places where your edits override someone else's changes.
- [x] Install chart
- [x] Upgrade chart
- [~] Full screen, minimize, resize vertically and close tabs. Minimizing tabs remains untested in the UI.

### Differences

- On Linux and Windows, Ctrl+Shift+C and Ctrl+Shift+V copy and paste in a terminal. Freelens opens the catalog with Ctrl+Shift+C.
- On Linux and Windows, Ctrl with W, R, Q, `[` or `]` goes to the program in a terminal. Outside a terminal they are shortcuts of the app.
- When a program in a terminal uses the mouse, such as `vim` or `htop`, it gets the clicks and the wheel. Hold Shift to select text.
- ⌘+click (Ctrl+click on Linux and Windows) opens a web address in a terminal.
- Shift with Page Up, Page Down, Home and End shows the history of a terminal.
- On Linux and Windows, Ctrl+Shift+W closes the tab of a terminal, and Shift+Insert also pastes. On Linux the middle button pastes the last selection.
- A terminal accepts text from an IME and from keys for accents. Accents and emoji were tested on macOS. Other input methods remain untested.
- Shell sessions in Windows containers are unsupported.
- Log selection covers whole lines.
- A resumed Job shows “Running”. Freelens continues to show “Suspended”.
- Workload logs cover up to 20 pods by default. Both apps let you change this limit in settings.

## Command palette

- [x] Catalog: Open
- [x] Preferences: Open
- [x] Clusters: Search ...
- [x] Cluster: Open terminal
- [x] Terminal: Open
- [x] Hotbar: Switch ...
- [x] Hotbar: Add Hotbar ...
- [x] Hotbar: Remove Hotbar ...
- [x] Hotbar: Rename Hotbar ...
- [x] Navigate to any sidebar item

## Application menu

- [x] Edit
- [x] Add Cluster
- [x] Close Window
- [x] File
- [x] Help
- [x] Welcome
- [-] Documentation. Rens has no dedicated website.
- [x] Licenses
- [-] Support. Rens has no dedicated website.
- [-] What's new. About Rens shows if there is a newer version and links to its release page.
- [x] Quit
- [x] Back
- [x] Forward
- [x] Catalog
- [x] Command Palette...
- [x] Reload refreshes only the cluster page.
- [x] View
- [x] Actual Size
- [x] Zoom In
- [x] Zoom Out

Keyboard shortcuts match Freelens, except for the shortcuts of the terminal. Selecting items directly from the native menu remains untested.

## Application preferences

- [x] Auto-Hide Hotbar
- [x] Menu-bar Settings
- [x] Sidebar menu order
- [~] Start-up. Tests cover creating and removing the login item file. Launching at login remains untested.
- [x] Updates. Rens tells the user about a new version on GitHub and does not install it.
- [x] Locale Timezone
- [~] Font family. A list shows the installed fonts with characters of one width, and a preview shows the font in the editor and in the terminal. Rens bundles only RobotoMono for this setting and uses system fonts for other choices. Short names work too. `Liberation` finds Liberation Mono and `FiraCode` finds FiraCode Nerd Font. Unknown names fall back to RobotoMono.
- [x] Font size. The buttons − and + change it by 1.
- [~] Line numbers. The GPUI Kit editor supports On and Off. Relative and Interval are unavailable.
- [~] Minimap. The GPUI Kit editor has no minimap.
- [x] Tab size
- [x] Pods in a combined logs tab
- [x] Path to helm binary
- [x] Server-side apply
- [x] Synced Items
- [x] Kubectl binary download. Freelens bundles `kubectl` and `helm`. Rens looks for them in `PATH` and downloads `helm` if it is missing. Both apps use the same checksums.
- [x] Directory for binaries
- [x] Download mirror
- [x] Custom mirror URL
- [x] Path to kubectl binary
- [x] Accent color
- [x] Overview style
- [x] Variant
- [x] Theme
- [x] Files not applied
- [x] Zoom
- [~] Certificate Trust. Untested with an untrusted certificate.
- [~] HTTP Proxy. The terminal receives the environment variable. Downloads through a live proxy remain untested.
- [~] Terminal copy & paste. The native clipboard remains untested with the mouse.
- [x] Terminal Shell Path
- [x] Terminal theme
- [x] Kubeconfig syncs
- [~] Select, import and export themes. Native file dialogs remain untested in the UI.

## Cluster settings

- [x] Accessible Namespaces
- [x] Path to kubectl binary
- [x] Path to helm binary
- [x] Label
- [~] Icon Color. Custom icons can be PNG, JPEG, GIF or WebP files up to 1 MB. SVG is unsupported. The native file dialog remains untested in the UI.
- [x] Accent Color
- [x] Kubeconfig
- [x] Working Directory
- [x] Default Namespace
- [x] Hide metrics from the UI
- [x] Cluster Name
- [x] Performance
- [x] Node shell image for Linux
- [~] Node shell image for Windows. Untested on a Windows node.
- [x] Image pull secret
- [x] Debug container image (The default is debugbox with a choice of lite, balanced or power. Freelens uses alpine. Rens also has this setting in its preferences, for all clusters.)
- [x] Prometheus
- [x] Prometheus service address
- [x] Prometheus HTTPS requests
- [x] Custom path prefix
- [~] Prometheus ingress/route. Untested on OpenShift.
- [~] Bearer token. Untested on OpenShift.
- [x] Prometheus request method
- [x] Filesystem mountpoints
- [~] HTTP Proxy. A live test covered `proxy-url` in the kubeconfig. The form field remains untested.

## Application shell

- [~] Catalog with categories, search, sorting, item menus, details and an option to add items to the hotbar. Columns are always visible. Version and distribution appear only for connected clusters.
- [x] Delete a cluster from the catalog. Freelens removes the context from the kubeconfig. Rens deletes only a pasted kubeconfig. It hides a cluster from any other file, and you can restore it in Preferences.
- [x] Weblinks
- [~] Add clusters from pasted text or files. The native file picker remains untested in the UI.
- [x] Kubeconfig synchronization. A switch in Preferences turns the files of the variable `KUBECONFIG` off.
- [x] Create, rename, delete, drag and auto-hide hotbars
- [x] Open the Welcome page from the Help menu
- [x] Favorites and Favorites Overview
- [x] Search and reorder sidebar items
- [x] Unsaved text. Rens asks before a tab, a panel or a disconnect discards it. Rens does not ask when you quit the app or close the window.
- [x] Terminal history has 10,000 lines. Freelens has 50,000.
- [x] Namespace filter
- [x] A role with few rights. Rens hides the namespaces and the actions that the role does not allow. The page of such a kind says Access Denied and has the error of the cluster. A list without the right to watch is read again every 10 seconds, and an object that only `get` allows every 5 seconds. Tests used a kind cluster with RBAC. Clusters with a webhook authorizer were only simulated.
- [x] Rens refreshes permissions and discovers new CRDs every 15 minutes. Freelens displays new CRDs immediately.
- [x] Back and forward navigation
- [~] Notifications
- [x] Cluster overview
- [x] Workloads overview
- [x] Port Forwarding
- [x] Helm charts, releases and repositories
- [x] Open a standalone terminal with the button on the right of the top bar.
- [x] System tray. Tests invoked menu items programmatically. Mouse clicks remain untested. When the window closes, Rens disconnects from clusters and stops port forwarding.
- [x] Import data from kubeconfigs, Freelens and OpenLens. Rens asks at the first start. An import from the Welcome page only adds. Tests used artificial folders of both apps.
- [~] Rens opens the last page, cluster and window again. A window without its display opens in the center. Tabs of the dock and the details of an object do not open again. Tests ran on macOS with one display.
- [x] Connection loss. The bottom bar turns orange and shows when the connection dropped, the error, a countdown to the next attempt and a `Try now` button. Rows stay visible. After a refused or expired login, or after five failed attempts, an error page replaces the cluster, as in Freelens. The tabs at the bottom stay, and the page returns after a successful attempt. Lists, logs and port forwarding resume automatically. Freelens has no equivalent bar.
- [~] System sleep. Rens starts reconnecting immediately on wake. Tests simulated a sleep event. Actual system sleep remains untested. Pod terminals do not reconnect automatically.

## Metrics and overviews

Tests ran on a kind cluster with Prometheus (chart `prometheus-community/prometheus` 31.3.1) and metrics-server. A temporary mock node was used to test the Control plane / Worker switch.

### Untested cases

- Real deployments of Lens, OpenShift, Stacklight, Prometheus Operator, a VictoriaMetrics cluster with `vmselect` and Google Managed Prometheus. Tests only confirmed that Prometheus accepts all their queries.
- Values on PersistentVolumeClaim and Ingress charts. The test cluster lacks these metrics, so the panel shows “Metrics not available at the moment”.
- The “Specified limits are higher than node capacity!” warning and the kubelet version warning icon in the UI. A unit test covers the kubelet version rule.

### Differences

- Rens connects data points with straight lines. Freelens draws smooth curves.
- Overview tables do not retain column widths or sort order and have no column menu.
- Rens also finds VictoriaMetrics, installed by its operator or its Helm charts. Freelens needs the address of its service.
- Rens uses the direct Prometheus URL and token only for the OpenShift provider. Freelens continues using them after the user switches providers and the fields disappear.
- Rens stops requesting metrics for clusters that are off screen. The API server request counter recorded zero Prometheus requests in 110 seconds.

## Helm

Tests ran on a kind cluster with Helm 4.3.0 and a separate repository list. They covered installation, upgrades, editing values, rollbacks, removing single and multiple releases, and adding and removing repositories.

### Untested cases

- Helm 3. Rens omits server-side apply arguments for Helm 3. This behavior remains untested with an actual Helm 3 binary.
- Repositories with a custom CA and a client certificate. Tests with a password-protected repository confirmed that the password stays out of the process list and error messages.
- Selecting a key file and a certificate in the native file dialog.

### Differences

- The Repositories button on the Charts page opens the repository list. Access from preferences is planned for M5.
- Rens watches for release changes and updates the list automatically. Freelens polls Helm.
- Rens sends Helm only the values that differ from the defaults of the chart, and the values that the release had already. So a new version of the chart uses its own image tag.
- If you close the tab during installation, Helm finishes the operation and Rens sends a notification with the result.
- Both apps substitute the Helm icon for SVG chart icons.
- The README viewer omits nested links such as `[[text](url)](url)`.
