<div align="center">

<img src="assets/app/rens.png" alt="Rens icon, a rusted letter R in a ship's wheel" width="112">

# Rens — Lightweight Kubernetes Desktop Client

An open-source alternative to Lens and Freelens for macOS, Linux and Windows.<br>
Built with Rust and GPUI, without Electron.

[![Release](https://img.shields.io/github/v/release/rvvg/rens)](https://github.com/rvvg/rens/releases/latest)
[![Tests](https://github.com/rvvg/rens/actions/workflows/release.yml/badge.svg?branch=develop)](https://github.com/rvvg/rens/actions/workflows/release.yml)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE)

[Website](https://rvvg.github.io/rens/) · [Download](#download) · [Features](#features) · [Rens and Freelens](#rens-and-freelens) · [FAQ](#faq) · [Contributing](CONTRIBUTING.md)

</div>

Browse clusters from your kubeconfig, stream logs from a whole deployment, open a pod
shell and manage Helm releases. Rens connects directly to the Kubernetes API.

**macOS on Apple Silicon** · [Homebrew](https://github.com/rvvg/homebrew-tap)

```sh
brew install --cask rvvg/tap/rens
```

Apple has not notarized Rens. See [installation notes](#download) for Gatekeeper,
upgrades and manual installs. [Download the Windows ZIP or Linux tarball](https://github.com/rvvg/rens/releases/latest).

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="docs/images/pods.png">
  <img src="docs/images/pod-warning.gif" alt="Rens shows an ImagePullBackOff warning for the pod named broken, then shows the same pod as Pending in the demo namespace.">
</picture>

The [cluster overview](docs/images/overview.png) flags an `ImagePullBackOff` warning.
The [pod list](docs/images/pods.png) shows the affected pod in the `demo` namespace.

## Why Rens exists

I've used Lens and its forks for years. I wanted to keep the familiar layout and
keyboard shortcuts while using less memory and CPU. That's why I built Rens in Rust.

## Features

- **Resources:** lists and details for workloads, configuration, network, the Gateway API, storage, access control and custom resources. Search, sort, filter by namespace and act on many rows at once.
- **Editing:** YAML editor, templates for new resources, and forms for ConfigMap and Secret values. If somebody else changes the same field, Rens asks before it replaces their value.
- **Logs:** follow, search, timestamps, previous containers, and one tab for all pods of a workload.
- **Terminals:** cluster shell, pod shell, attach, debug containers and node shell.
- **Operations:** scale, restart, cordon, drain, trigger a CronJob and forward ports.
- **Metrics:** charts and overviews from Prometheus, VictoriaMetrics or metrics-server.
- **Helm:** repositories, charts, installation, upgrades and rollbacks.
- **Connection loss:** a status bar shows the error and the time of the next attempt. If your login expires or five attempts fail, the error replaces the page. Lists, logs and port forwarding resume without a restart.
- **Appearance:** the Freelens themes, your own themes, accent colors and zoom.

## Rens and Freelens

Rens keeps the layout, the themes and the keyboard shortcuts of
[Freelens](https://github.com/freelensapp/freelens). The code is new.

| | Rens | Freelens 2.2.0 |
| --- | --- | --- |
| Technology | Rust and [GPUI](https://www.gpui.rs), drawn on the GPU | TypeScript, React and Electron |
| Memory, see the note | 78 to 92 MB | about 554 MB in five processes |
| Size on disk, macOS | 36 MB | 587 MB, with `kubectl` and `helm` |
| Connection to the cluster | Directly to the Kubernetes API | Through a local proxy program |
| `kubectl` and `helm` | Uses the programs in `PATH`, or downloads them where supported. To view a cluster you need neither. `kubectl` runs terminals, debug containers and drain | Included |
| Lost connection | Status bar with a countdown and `Try now`, then an error page | Error page |
| Somebody else changed the same field | Shows both versions and asks | Sends your change without a question |
| Extensions and marketplace | No | Yes |
| Editor minimap | No | Yes |
| Platforms | macOS arm64, Windows x64, Linux x64 | macOS, Windows and Linux, each on x64 and arm64 |

**Note about memory:** both apps ran on the same M1 Max, but not with the same load.
Rens had one test cluster with 13 to 30 pods. Freelens had real clusters open.
Read the numbers as an indication, not as a benchmark. [The measurements](docs/benchmark.md)
describe each case.

Rens is a young project. Most tests ran on macOS with a local kind cluster.
The Windows and Linux builds pass the automated tests, but nobody has checked their
windows by hand yet. The [feature checklist](docs/parity.md) lists each feature, its test
status and every known difference.

## FAQ

### Can I use Rens without kubectl or Helm?

Yes. You can browse resources, read logs and view metrics without either tool.
Rens uses `kubectl` for operations such as opening a pod shell or draining a node,
and `helm` for managing charts and releases.

### Can I keep using Freelens or OpenLens after importing my clusters?

Yes. Rens reads the other apps' files and stores its own [settings](#settings) separately.

On its first start, Rens asks what to import:

- **Kubeconfig**: the files in `~/.kube` and the files of the variable `KUBECONFIG`. Rens follows them from then on.
- **Freelens** and **OpenLens**: the clusters, hotbars and settings, and the favorites of Freelens. Rens then follows the same kubeconfigs.
  If you choose both, the settings come from Freelens.
  On macOS, Rens does not follow their kubeconfigs in Desktop, Documents and Downloads, because macOS asks before an app
  reads these folders. After the import, Rens names such files and shows how to add them.

You can also choose other files or start empty. Later, **Import** on the Welcome page
adds missing items and preserves your Rens settings.

After that, Rens opens the page, the cluster and the window where you stopped.

### Do I need cluster-admin access?

No. Rens checks your Kubernetes role and adapts the interface to your permissions.

- The sidebar has all kinds and custom resources of the cluster. If you may not list one, its page says **Access Denied**.
  Open **Details** there to see the error of the cluster.
- Namespaces that you may not use are hidden. So are actions that your role refuses.
- The namespace filter of each page has only the namespaces where you may list that kind. If you may list services in the
  whole cluster and pods in three namespaces, the page of the services has all namespaces and the page of the pods has three.
- The overviews and the page of the namespaces show all namespaces if you may list pods or deployments in the whole cluster.
  If not, they show the namespaces where your role allows more than in the whole cluster.
- The Helm releases need the right to list secrets, because Helm keeps them there. If your login shell sets
  `HELM_DRIVER=configmap`, the right to list config maps is enough.
- Custom resources also show when you may not read their definitions. Then the list has only the usual columns.
- Without the right to watch, Rens reads a list again every 10 seconds. The list says so.
- If you may not list the namespaces, add their names to **Accessible Namespaces** in the settings of the cluster.

For the charts, Rens looks for Prometheus or VictoriaMetrics in the services of the whole cluster, or of the namespaces where you may list them.
It takes the first one that answers with numbers. Your role needs `list` for `services`, and `create` for `services/proxy`
in the namespace of Prometheus. With the request method GET in the settings it needs `get` instead of `create`.
If there are no charts, their place shows the reason.
In a VictoriaMetrics cluster Rens reads the tenant 0. For another one, set **Custom path prefix**, for example `/select/7/prometheus`.

Some clusters, mostly managed ones, cannot tell all rights at once. Then Rens asks one question for each kind
and namespace. After 3 seconds you can work, and the questions go on in the background. The page on the screen comes first.
Until there is an answer, the namespace is hidden, and the filter shows how many namespaces are checked.
A namespace shows if the cluster cannot answer. Rens keeps the answers and the errors for 15 minutes, and then it checks the role again.
To check it at once, reload a page that says **Access Denied**. A new connection to the cluster also starts with a new check.

## Download

Download a package and `SHA256SUMS` from [GitHub Releases](https://github.com/rvvg/rens/releases).

| Platform | Package | Getting started |
| --- | --- | --- |
| macOS on Apple Silicon | DMG | Use Homebrew, run the install script below or drag Rens from the image to Applications. |
| Windows x64 | ZIP | Extract the archive and run `rens.exe`. The executable is unsigned. Install `kubectl` and `helm` separately and add them to `PATH`. |
| Linux x64 | tar.gz | Extract the archive and run `./rens` from its directory. The build targets Ubuntu 24.04 with Wayland or X11. |

If you installed Rens by hand, quit it and move the old app out of Applications
before switching to Homebrew with the command at the top of this page.

For updates, quit Rens and run `brew update && brew upgrade --cask rvvg/tap/rens`.
Apple has not notarized Rens, so Gatekeeper may block the first launch after installation or an update.

Alternatively, this script installs Rens in Applications. The same command updates it.
If Rens is open, the script asks before it closes Rens, and opens it again after the update.

```sh
curl -fsSL https://raw.githubusercontent.com/rvvg/rens/main/scripts/install-macos.sh | sh
```

The command checks the checksum and the signature, and macOS opens the app without a question.
If you download the DMG with a browser, macOS blocks each new version
until you select **Open Anyway** in System Settings, Privacy & Security.

For a Linux desktop launcher, run these commands from the extracted directory
with `~/.local/bin` on your `PATH`. Wayland uses the launcher to find the icon.

```sh
install -Dm755 rens ~/.local/bin/rens
install -Dm644 rens.png ~/.local/share/icons/hicolor/1024x1024/apps/rens.png
install -Dm644 rens.desktop ~/.local/share/applications/rens.desktop
```

## New versions

Rens asks GitHub for the last release 10 seconds after the start and then every 6 hours.
If there is a newer version, a button in the top bar opens its page. Rens does not
download or install it. **About Rens** checks again each time you open it.
To stop the automatic check, turn off **Updates** in Preferences.

## Settings

Rens stores its settings in `state.json`:

| Platform | Folder |
| --- | --- |
| macOS | `~/Library/Application Support/Rens` |
| Windows | `%APPDATA%\Rens` |
| Linux | `~/.config/rens`, or `$XDG_CONFIG_HOME/rens` |

Until version 0.1.6 the folder on Linux was `~/.config/Rens`. Version 0.1.7 moves
its content to the new folder at the first start. The kubeconfigs of running terminals
and of Helm are in `~/.config/rens/run`, and only you can read them.

A bearer token for Prometheus is not in this file. Rens keeps it in the keychain of the system:
Keychain on macOS, Credential Manager on Windows and the Secret Service on Linux. Without
a keychain, Rens tells you and keeps the token in `state.json`, which only you can read.

To use another profile, set `RENS_STATE` to the full path of its `state.json` before
you start Rens. Rens reads and writes that file in place. It looks for the `themes`
and `kubeconfigs` directories alongside it. Only one copy of Rens can use a profile
at the same time.

To delete a cluster from the catalog, right-click it and select **Delete**. If you pasted
its kubeconfig, Rens deletes that file. Rens does not change your other kubeconfig files.
You can restore a cluster from such a file in Preferences, **Kubernetes**.

Rens also shows the clusters of the `KUBECONFIG` variable of your login shell. When it names
many files, Rens reads them as one kubeconfig, as `kubectl` does.

Rens writes its messages to stderr. To see each request to the API server, start Rens from
a terminal with `RENS_LOG=debug`. The messages have no request bodies and no queries.

Local terminals use the shell selected in Preferences. With that field empty,
Rens uses `$SHELL` on macOS and Linux. If the executable is missing, Rens
checks the account's login shell and falls back to `/bin/sh`. Windows uses
`COMSPEC`. No particular Unix shell needs to be installed beyond the system shell.

An app started from Finder or from a desktop menu gets a short `PATH`. Rens therefore asks the same
shell for its environment and gives it to credential plugins, `kubectl` and `helm`. At the end of `PATH`
it adds its own `PATH` and the usual folders of Homebrew and `gcloud`.

## Development

Use a Rust toolchain that supports the 2024 edition. From the workspace root,
run `cargo run --locked -p rens` to launch the app.

The workspace provides three Cargo aliases for development. They all enable
the same driver feature so Cargo can reuse the build.

```sh
cargo b --locked
cargo t --locked
cargo lint --locked
```

Every pull request and each push to `develop` or `main` runs
`cargo test --workspace --locked --profile ci` on macOS, Windows and Linux.
The GPUI test renders the main window with a temporary profile, clicks the
toolbar buttons and checks navigation between the catalog and preferences.
It uses a headless window and does not check the GPU or native window manager.

The default test run skips live cluster tests. The workflow runs them in a job of its own.
To run them on your computer, make the kind cluster `rens-test` first. The script
does not change your kubeconfig. The tests refuse all other clusters.

```sh
scripts/test-cluster.sh
cargo test -p rens-core --locked --test kind --test changes -- --ignored
```

### Package for macOS

Run [`scripts/bundle.sh`](scripts/bundle.sh) to build `target/Rens.app` and
`target/Rens.dmg`. The script signs the app locally by default. Set `SIGN`
to a Developer ID Application identity for distribution.

### Release builds

The [release workflow](.github/workflows/release.yml) builds all three packages.
A merge into `main` builds them once, makes the version tag and publishes the release.
A manual run on another branch builds the packages without publishing them.
See [CONTRIBUTING.md](CONTRIBUTING.md) for the branches and the release steps.

## License

Rens is under the [Apache License 2.0](LICENSE). You can use, change and distribute it.
If you distribute Rens or a modified version, the license requires you to:

- include a copy of the license,
- keep the copyright notices and the attribution in [`NOTICE`](NOTICE), which names this repository as the original source,
- mark the files that you changed.

Rens contains themes, icons, templates and Prometheus queries from Freelens under the
MIT License. [`NOTICE`](NOTICE) lists them with the fonts and their licenses.

Rens is an independent project. The Freelens and Lens projects do not maintain or endorse it.
