# Rens website

[rvvg.github.io/rens](https://rvvg.github.io/rens/) is a static GitHub Pages site.
Edit the HTML files in `pages/`, the shared `layout.html` and the files in `assets/`.
The build copies the icon and screenshots from the app repository. No npm install is needed.

## Local preview

From the repository root, with Node.js 22 or newer and a published release tag, run

```sh
node site/build.mjs v0.2.5
node site/check.mjs
python3 -m http.server 8080 --bind 127.0.0.1 --directory target/pages
```

Open <http://127.0.0.1:8080/rens/>. Rebuild after editing.
Use the release metadata to also verify that all package links exist.

```sh
gh api repos/rvvg/rens/releases/latest > target/site-release.json
node site/build.mjs "$(jq -r .tag_name target/site-release.json)"
node site/check.mjs target/site-release.json
```

## Publishing

The Website workflow validates pull requests and publishes from `develop` when site
inputs change. It also runs after a successful release from `main` to refresh links
and version metadata. Use the manual run on `develop` to deploy again.

The sitemap lives at <https://rvvg.github.io/rens/sitemap.xml>. A project site
cannot set host-wide robots rules at the root of `rvvg.github.io`.
Google Search Console and Bing Webmaster Tools require separate site verification.

To enable IndexNow, set the Actions secret `INDEXNOW_KEY` to a new random hex string
of 32 characters and run Website again. Use a dedicated value. The deployment
publishes the ownership file under `/rens/` and submits only the sitemap URLs in that
path. Removing the secret and redeploying turns notifications off.

The website uses the Inter typeface under the [SIL Open Font License](assets/inter-license.txt).
The coastal background was generated for this site with OpenAI image generation.
