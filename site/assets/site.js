const menu = document.querySelector('#menu')
const links = document.querySelector('#links')
function toggleMenu(open) {
  menu.setAttribute('aria-expanded', String(open))
  links.classList.toggle('open', open)
}
menu.onclick = () => toggleMenu(!links.classList.contains('open'))
links.onclick = () => toggleMenu(false)
document.addEventListener('keydown', event => {
  if (event.key === 'Escape' && links.classList.contains('open')) {
    toggleMenu(false)
    menu.focus()
  }
})
for (const link of links.querySelectorAll('a')) {
  if (link.href === location.href) link.setAttribute('aria-current', 'page')
}

for (const button of document.querySelectorAll('.command button')) {
  const text = button.previousElementSibling
  const status = document.createElement('span')
  status.setAttribute('role', 'status')
  button.append(status)
  let timer
  button.onclick = async () => {
    try {
      await navigator.clipboard.writeText(text.textContent)
      status.textContent = 'Copied'
    } catch {
      const selection = getSelection()
      selection.selectAllChildren(text)
      status.textContent = 'Select and copy'
    }
    clearTimeout(timer)
    timer = setTimeout(() => { status.textContent = '' }, 2200)
  }
}

const preview = document.querySelector('#preview')
if (preview) {
  const dialog = document.querySelector('dialog')
  const expand = document.querySelector('.expand')
  const captions = { overview: preview.alt, pods: 'Pods across all namespaces, including a pending pod named broken' }
  const views = document.querySelectorAll('[data-view]')
  for (const button of views) {
    button.onclick = () => {
      const view = button.dataset.view
      for (const item of views) item.setAttribute('aria-pressed', String(item === button))
      expand.href = preview.src = 'assets/' + view + '.png'
      preview.alt = captions[view]
    }
  }
  expand.onclick = event => {
    if (!dialog.showModal || event.metaKey || event.ctrlKey) return
    event.preventDefault()
    const full = dialog.querySelector('img')
    full.src = preview.src
    full.alt = preview.alt
    dialog.showModal()
  }
  dialog.querySelector('button').onclick = () => dialog.close()
  dialog.onclick = event => { if (event.target === dialog) dialog.close() }
}
