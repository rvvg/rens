import assert from 'node:assert/strict'
import { existsSync, readFileSync } from 'node:fs'

const output = 'target/pages'
const read = file => readFileSync(file, 'utf8')
const urls = [...read(output + '/rens/sitemap.xml').matchAll(/<loc>(.*?)<\/loc>/g)].map(m => m[1])
const release = process.argv[2] ? JSON.parse(read(process.argv[2])) : null
const titles = new Set()
const downloads = new Set()
assert(urls.length > 1)
for (const url of urls) {
  const html = read(output + new URL(url).pathname + 'index.html')
  assert(html.includes('<link rel="canonical" href="' + url + '">'), url)
  assert(!html.includes('{{'), url)
  assert.equal(html.match(/<h1>/g)?.length, 1, url)
  const title = html.match(/<title>(.+?)<\/title>/)?.[1]
  assert(title && !titles.has(title), url)
  titles.add(title)
  for (const [, ref] of html.matchAll(/(?:href|src)="(.*?)"/g)) {
    const link = new URL(ref, url)
    if (link.pathname.startsWith('/rvvg/rens/releases/download/')) downloads.add(link.href)
    if (link.origin !== new URL(url).origin) continue
    const path = link.pathname
    if (path.endsWith('/')) assert(urls.includes(link.origin + path), ref)
    const file = output + path + (path.endsWith('/') ? 'index.html' : '')
    assert(existsSync(file), ref + ' on ' + url)
    if (link.hash) assert(read(file).includes('id="' + link.hash.slice(1) + '"'), ref)
  }
}
assert.equal(downloads.size, 4)
if (release) {
  for (const href of downloads) {
    assert(release.assets.some(asset => asset.browser_download_url === href), 'Missing asset ' + href)
  }
}
console.log('Verified links on ' + urls.length + ' pages and ' + downloads.size + ' release URLs')
