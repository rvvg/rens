import { cpSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'

process.chdir(fileURLToPath(new URL('.', import.meta.url)))
const base = 'https://rvvg.github.io/rens/'
const repo = 'https://github.com/rvvg/rens'
const out = '../target/pages/rens'
const tag = process.argv[2]
if (!/^v\d+\.\d+\.\d+$/.test(tag)) throw Error('Usage: node site/build.mjs v0.2.5')
const version = tag.slice(1)
const pages = [
  ['', 'Rens — Native Kubernetes desktop client for macOS, Linux and Windows',
    'Explore Kubernetes clusters, stream pod logs and manage Helm releases in Rens, an open-source desktop client built with Rust and GPUI.'],
  ['install', 'Download Rens for macOS, Windows and Linux',
    'Install Rens with Homebrew on Apple Silicon or download the DMG, Windows ZIP or Linux tarball. Verify checksums and learn how to update.'],
  ['docs', 'Getting started with Rens and your kubeconfig',
    'Connect your first cluster, investigate a pending pod, read logs and check Kubernetes permissions and metrics in Rens.'],
  ['lens-alternative', 'Rens as an open-source alternative to Lens',
    'Evaluate Rens for your Kubernetes workflow. Check supported platforms, local configuration, cluster access, Helm and extension support.'],
  ['rens-vs-freelens', 'Rens vs Freelens — Features and migration',
    'Compare the two Kubernetes clients and learn how to import Freelens clusters, favorites, hotbars and settings into Rens.'],
  ['rens-vs-openlens', 'Moving from OpenLens to Rens',
    'Try Rens alongside OpenLens. Import your existing clusters, check kubeconfig access and keep the original configuration intact.'],
  ['benchmarks', 'Rens memory use and performance measurements',
    'See measurements for Kubernetes pod lists, log searches and the cluster overview on an Apple M1 Max, with test conditions and limitations.'],
  ['faq', 'Rens FAQ — Cluster access, settings and updates',
    'Answers about kubectl, Helm, limited permissions, kubeconfigs, settings and update checks in the Rens desktop app.']
]

mkdirSync(out, { recursive: true })
cpSync('assets', out + '/assets', { recursive: true })
for (const file of ['overview.png', 'pods.png']) cpSync('../docs/images/' + file, out + '/assets/' + file)
cpSync('../assets/app/about.png', out + '/assets/icon.png')
const template = readFileSync('layout.html', 'utf8')
const icons = JSON.parse(readFileSync('icons.json', 'utf8'))
const urls = []
for (const [slug, title, description] of pages) {
  const path = slug ? slug + '/' : ''
  const url = base + path
  urls.push(url)
  const schema = {
    '@context': 'https://schema.org', '@type': 'SoftwareApplication',
    name: 'Rens', url: base, description: pages[0][2], softwareVersion: version,
    applicationCategory: 'DeveloperApplication', operatingSystem: ['macOS', 'Windows', 'Linux'],
    downloadUrl: base + 'install/', screenshot: base + 'assets/overview.png',
    license: repo + '/blob/develop/LICENSE', offers: { '@type': 'Offer', price: 0, priceCurrency: 'USD' }
  }
  const values = {
    root: slug ? '../' : './', url, title, description, repo, tag, version,
    page: slug || 'home', schema: slug ? '' : '<script type="application/ld+json">' + JSON.stringify(schema) + '</script>',
    release: repo + '/releases/tag/' + tag, assets: repo + '/releases/download/' + tag + '/',
    social: base + 'assets/social.png'
  }
  const content = readFileSync('pages/' + values.page + '.html', 'utf8')
  const html = template.replace('{{content}}', () => content).replace(/{{([\w-]+)}}/g, (_, key) => {
    if (Object.hasOwn(values, key)) return values[key]
    if (Object.hasOwn(icons, key)) return '<svg aria-hidden="true" viewBox="0 0 24 24">' + icons[key] + '</svg>'
    throw Error('Unknown template field ' + key)
  })
  mkdirSync(out + '/' + path, { recursive: true })
  writeFileSync(out + '/' + path + 'index.html', html)
}
writeFileSync(out + '/sitemap.xml', '<?xml version="1.0" encoding="UTF-8"?>\n<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">\n' +
  urls.map(url => '  <url><loc>' + url + '</loc></url>').join('\n') + '\n</urlset>\n')
console.log('Built ' + urls.length + ' pages for ' + tag + ' in ' + out)
