'use strict'

const selection = new Set()
const verifying = new Set()
const menu = $('#job-menu')
const manage = (request) => mutate(request, 'manage')
const editable = (j) => ['Paused', 'Queued', 'Failed'].includes(j.status) && !verifying.has(j.id)
const cancellable = (j) => editable(j) || ['Running', 'Pausing'].includes(j.status)
const removable = (j) => ['Completed', 'Failed', 'Cancelled'].includes(j.status) && !verifying.has(j.id)
const pausable = (j) => ['Running', 'Queued'].includes(j.status)
let visible = []

function updateSelection(filtered) {
  visible = filtered
  const ids = new Set(visible.map((j) => j.id))
  for (const id of selection) if (!ids.has(id)) selection.delete(id)
  if (
    !menu.hidden &&
    !filtered.some((j) => j.id === Number(menu.dataset.id) && j.status === menu.dataset.status)
  )
    hideMenu()
  const count = selection.size
  const all = $('#select-all')
  all.indeterminate = count > 0 && count < visible.length
  all.checked = count > 0 && count === visible.length
  $('#count').textContent = count ? count + ' selected' : visible.length
  const targets = count ? visible.filter((j) => selection.has(j.id)) : jobs
  for (const [id, label, allowed] of [
    ['pause-all', 'Pause', pausable],
    ['resume-all', 'Resume', (j) => j.status === 'Paused' && !verifying.has(j.id)],
  ]) {
    const button = $('#' + id)
    const text = label + (count ? ' selected' : ' all')
    button.lastElementChild.textContent = text
    button.title = text
    button.setAttribute('aria-label', text)
    const ids = targets.filter(allowed).map((j) => j.id)
    button.disabled = !ids.length
    button.onclick = () => manage({ cmd: 'bulk', action: label.toLowerCase(), ids })
  }
  $('#batch').hidden = !!count
  $('#clear-selected').hidden = !count
  const remove = $('#remove-selected')
  remove.hidden = !count
  remove.disabled = !targets.every(removable)
  remove.title = remove.disabled
    ? 'Only completed, failed or cancelled items can be removed'
    : 'Remove selected from history'
  remove.onclick = () => confirmRemoval(targets)
}
$('#select-all').onchange = () => {
  selection.clear()
  if ($('#select-all').checked) for (const j of visible) selection.add(j.id)
  render()
}
$('#clear-selected').onclick = () => {
  selection.clear()
  render()
}

function hideMenu() {
  menu.hidden = true
}
function showMenu(id, x, y, anchor) {
  const job = jobs.find((j) => j.id === id)
  if (!job || changing) return
  menu.replaceChildren()
  menu.dataset.scroll = $('main').scrollTop
  menu.dataset.id = id
  menu.dataset.status = job.status
  function option(label, glyph, click, kind = '') {
    const button = document.createElement('button')
    button.setAttribute('role', 'menuitem')
    button.className = kind
    button.innerHTML = icon(glyph)
    button.append(label)
    button.onclick = () => {
      hideMenu()
      anchor.focus({ preventScroll: true })
      click()
    }
    menu.append(button)
  }
  const divider = () => menu.append(document.createElement('hr'))
  const complete = job.status === 'Completed'
  if (!verifying.has(id)) {
    if (pausable(job)) option('Pause download', 'hold', () => mutate({ cmd: 'pause', id }))
    if (['Paused', 'Failed'].includes(job.status))
      option(job.status === 'Failed' ? 'Retry download' : 'Resume download', 'play', () =>
        online ? mutate({ cmd: 'resume', id }) : service(),
      )
    if (editable(job)) {
      option('Restart download', 'retry', () => confirmRestart(job))
      option('Edit download', 'edit', () => editDownload(job))
    }
    if (cancellable(job)) option('Cancel download', 'x', () => confirmCancel(job))
    if (cancellable(job)) divider()
  }
  if (complete) option('Open file', 'open', () => manage({ cmd: 'open', id }))
  option('Open folder', 'folder', () => mutate({ cmd: 'folder', id }))
  const publicLink = complete || job.status === 'Cancelled'
  option(publicLink ? 'Copy source URL' : 'Copy download URL', 'copy', async () => {
    try {
      await invoke('copy_link', { id })
      notify(
        publicLink
          ? 'Source URL copied without private parameters'
          : 'Download URL copied. It may include private parameters.',
      )
    } catch (e) {
      notify(e)
    }
  })
  if (job.video_height == null && ['Paused', 'Failed'].includes(job.status) && !verifying.has(id))
    option('Refresh download URL', 'retry', () => refreshLink(job))
  option('Properties', 'info', () => details(id))
  if (removable(job)) {
    divider()
    option('Remove from history', 'x', () => confirmRemoval([job]))
    if (complete) option('Move file to Trash', 'trash', () => confirmTrash(job), 'danger')
  }
  menu.hidden = false
  menu.style.left = Math.max(8, Math.min(x, innerWidth - menu.offsetWidth - 8)) + 'px'
  menu.style.top = Math.max(8, Math.min(y, innerHeight - menu.offsetHeight - 8)) + 'px'
  menu.firstElementChild.focus({ preventScroll: true })
  menu.onkeydown = (e) => {
    if (e.key === 'Escape') {
      hideMenu()
      anchor.focus({ preventScroll: true })
      e.preventDefault()
      return
    }
    if (e.key === 'Tab') {
      hideMenu()
      return
    }
    if (!['ArrowDown', 'ArrowUp'].includes(e.key)) return
    e.preventDefault()
    const buttons = [...menu.querySelectorAll('button')]
    buttons[
      (buttons.indexOf(document.activeElement) + (e.key === 'ArrowDown' ? 1 : -1) + buttons.length) %
        buttons.length
    ].focus()
  }
}
document.addEventListener('pointerdown', (e) => {
  if (!menu.contains(e.target)) hideMenu()
})
window.addEventListener('blur', hideMenu)
window.addEventListener('resize', hideMenu)
$('main').addEventListener('scroll', () => {
  if ($('main').scrollTop !== Number(menu.dataset.scroll)) hideMenu()
})
function confirmAction(title, text, submit, fn) {
  modal(title)
  paragraph(text)
  action('Go back', '', () => info.close())
  action(submit, 'danger', fn)
  $('#info footer button').focus()
}
function confirmRemoval(targets) {
  const subject = targets.length === 1 ? nameOf(targets[0]) : targets.length + ' downloads'
  confirmAction(
    'Remove from history?',
    subject +
      ' will leave the list. Files and partial data stay on disk. Saved links and error history will be removed.',
    'Remove',
    () => manage({ cmd: 'bulk', action: 'remove', ids: targets.map((j) => j.id) }),
  )
}
function confirmTrash(job) {
  confirmAction(
    'Move file to Trash?',
    pathOf(job) + ' will move to your system Trash and leave the download list.',
    'Move to Trash',
    () => manage({ cmd: 'trash', id: job.id, expected: pathOf(job) }),
  )
}
function confirmRestart(job) {
  confirmAction(
    'Restart from the beginning?',
    nameOf(job) + ' will lose its saved progress and active time, then return to the queue.',
    'Restart',
    () => manage({ cmd: 'restart', id: job.id }),
  )
}
function confirmCancel(job) {
  confirmAction(
    'Cancel download?',
    nameOf(job) + ' will stop permanently. Any partial files stay on disk.',
    'Cancel download',
    () => mutate({ cmd: 'cancel', id: job.id }),
  )
}
function editField(text, type, value, min, max) {
  const label = document.createElement('label')
  const input = document.createElement('input')
  input.type = type
  input.value = value
  input.required = true
  if (min != null) {
    input.min = min
    input.max = max
  }
  label.append(text, input)
  $('#details').append(label)
  return input
}
function editDownload(job) {
  modal('Edit download')
  paragraph(nameOf(job))
  const connections = editField('Connections', 'number', job.connections, 1, 16)
  connections.disabled = job.video_height != null
  const priority = editField(
    'Priority · higher numbers start first',
    'number',
    job.priority,
    -2147483648,
    2147483647,
  )
  paragraph(
    job.video_height != null
      ? 'LinuxIDM manages video connections.'
      : 'Changes apply on the next attempt. Existing partial files keep their original segment layout.',
  )
  action('Cancel', '', () => info.close())
  action('Save changes', 'primary', () => {
    if (connections.reportValidity() && priority.reportValidity())
      manage({
        cmd: 'edit',
        id: job.id,
        connections: connections.valueAsNumber,
        priority: priority.valueAsNumber,
      })
  })
  if (job.video_height != null) priority.focus()
  else connections.focus()
}
function refreshLink(job) {
  modal('Refresh download URL')
  paragraph(nameOf(job))
  const input = editField('New direct link to the same file', 'url', '')
  input.placeholder = 'https://example.com/file'
  paragraph(
    'LinuxIDM will download saved ranges again to verify them. Keep this window open during verification. If the file matches, it returns to the queue.',
  )
  action('Cancel', '', () => info.close())
  action('Verify and queue', 'primary', async () => {
    if (!input.reportValidity()) return
    const id = job.id
    verifying.add(id)
    info.close()
    render()
    try {
      notify(await invoke('manage', { request: { cmd: 'refresh', id, url: input.value.trim() } }))
    } catch (e) {
      notify(e)
    } finally {
      verifying.delete(id)
      refresh()
    }
  })
  input.focus()
}

function youtubeHost(url) {
  return ['youtube.com', 'www.youtube.com', 'm.youtube.com', 'youtu.be'].includes(url.hostname)
}
function linkName(value) {
  const url = new URL(value)
  if (!['http:', 'https:'].includes(url.protocol)) throw Error('Use HTTP or HTTPS links.')
  if (youtubeHost(url)) {
    const id =
      url.pathname.replace(/\/$/, '') === '/watch'
        ? url.searchParams.get('v')
        : url.pathname.split('/').filter(Boolean).at(-1)
    return /^[a-zA-Z0-9_-]{11}$/.test(id || '') ? 'youtube-' + id + '.mkv' : 'youtube.mkv'
  }
  const name = decodeURIComponent(url.pathname.split('/').at(-1))
    .replace(/[\/\\\x00-\x1f]/g, '_')
    .trim()
  return name.startsWith('.') ? '_' + name : name || 'download'
}
function isStream(value) {
  try {
    const url = new URL(value)
    return youtubeHost(url) || /\.(m3u8|mpd)$/i.test(url.pathname)
  } catch {
    return false
  }
}

let originalName = ''
$('#extract-audio').onchange = () => {
  const file = $('#filename')
  const audio = $('#extract-audio').checked
  if (audio) originalName = file.value
  const previous = file.value
  file.value = audio ? previous.replace(/\.[^.]+$/, '') + '.mka' : originalName
  if (previous === suggested) suggested = file.value
  $('#connections').disabled = audio
  $('#connections').parentElement.hidden = audio
}
let streamRevision = 0
function updateStream() {
  streamRevision++
  const batch = !$('#urls').disabled
  const stream = !batch && isStream($('#url').value)
  const audio = $('#extract-audio')
  if (audio.checked) {
    audio.checked = false
    audio.onchange()
  }
  audio.parentElement.hidden =
    batch || stream || !/\.(mp4|m4v|mov|mkv|webm|ogv)$/i.test($('#url').value.split(/[?#]/)[0])
  const quality = $('#quality')
  $('#stream-note').hidden = !stream
  $('#connections').disabled = stream
  $('#connections').parentElement.hidden = stream
  quality.parentElement.hidden = !stream
  quality.disabled = true
  quality.replaceChildren(new Option('Check to see options', ''))
  $('#submit').disabled = changing
  $('#submit').textContent = stream
    ? 'Check quality'
    : online || config.auto_start
      ? batch
        ? 'Start downloads'
        : 'Start download'
      : 'Add to queue'
}
async function checkQuality(url) {
  const revision = ++streamRevision
  const submit = $('#submit')
  const quality = $('#quality')
  submit.disabled = true
  submit.textContent = 'Checking…'
  try {
    const { options, title } = await invoke('video_qualities', { url })
    if (revision !== streamRevision || !add.open) return
    const file = $('#filename')
    if (title && (!file.value || file.value === suggested)) {
      suggested = title + '.mkv'
      file.value = suggested
    }
    quality.replaceChildren(
      ...options.map(
        ({ height, bytes }) =>
          new Option(
            (height ? height + 'p' : 'Audio only') + (bytes ? ' · ≈' + format(bytes) : ''),
            height,
          ),
      ),
    )
    quality.onchange = () => {
      const previous = file.value
      const extension = quality.value === '0' ? '.mka' : '.mkv'
      file.value = previous.replace(/\.mk[av]$/i, '') + extension
      if (previous === suggested) suggested = file.value
    }
    quality.onchange()
    quality.disabled = false
    submit.textContent = online || config.auto_start ? 'Start download' : 'Add to queue'
    quality.focus()
  } catch (error) {
    if (revision !== streamRevision || !add.open) return
    submit.textContent = 'Check quality'
    notify(error)
  } finally {
    if (revision === streamRevision) submit.disabled = false
  }
}
function linkMode(batch) {
  $('#add h3').textContent = batch ? 'Add multiple downloads' : 'New download'
  $('#one-link').setAttribute('aria-pressed', String(!batch))
  $('#many-links').setAttribute('aria-pressed', String(batch))
  for (const input of [$('#url'), $('#filename'), $('#urls')]) {
    input.disabled = (input.id === 'urls') !== batch
    input.parentElement.hidden = input.disabled
  }
  updateStream()
  $('#add .message').hidden = true
  if (add.open) $(batch ? '#urls' : '#url').focus()
}
$('#one-link').onclick = () => linkMode(false)
$('#many-links').onclick = () => linkMode(true)
$('#batch').onclick = () => {
  newDownload()
  linkMode(true)
}
$('#paste').onclick = async () => {
  try {
    const links = await invoke('paste_links')
    if (!add.open) return
    if (!links.length) return notify('No direct links found. Copy one link per line.')
    if (links.length > 200) return notify('Paste up to 200 links at once.')
    const batch = links.length > 1 || !$('#urls').disabled || !!$('#url').value
    if (batch) {
      const current = $('#urls').disabled ? $('#url').value : $('#urls').value
      $('#urls').value = [current, ...links].filter(Boolean).join('\n')
    } else {
      $('#url').value = links[0]
      $('#url').oninput()
    }
    linkMode(batch)
  } catch (e) {
    notify(e)
  }
}
$('#form').onsubmit = (e) => {
  e.preventDefault()
  const batch = !$('#urls').disabled
  const values = (batch ? $('#urls').value : $('#url').value)
    .split(/\r?\n/)
    .map((v) => v.trim())
    .filter(Boolean)
  if (!values.length || values.length > 200) return notify('Enter 1 to 200 links.')
  if (batch && values.some(isStream)) return notify('Add streams one at a time to choose video quality.')
  if (!batch && isStream(values[0]) && !$('#quality').value) return checkQuality(values[0])
  const folder = $('#folder').value.trim()
  if (!folder.startsWith('/')) return notify('Enter an absolute folder path.')
  const entries = []
  for (const [i, url] of values.entries()) {
    try {
      if (!/^https?:\/\//i.test(url)) throw Error()
      const name = linkName(url)
      entries.push([url, batch ? name : $('#filename').value.trim()])
    } catch {
      return notify('Check the direct link on line ' + (i + 1) + '.')
    }
  }
  if (!batch && (isStream(values[0]) || $('#extract-audio').checked)) {
    const [url, name] = entries[0]
    return manage({
      cmd: 'video',
      folder,
      url,
      name,
      height: $('#extract-audio').checked ? 0 : Number($('#quality').value),
      priority: Number($('#priority').value),
      rename: $('#rename').checked,
    })
  }
  manage({
    cmd: 'import',
    folder,
    entries,
    connections: Number($('#connections').value),
    priority: Number($('#priority').value),
    rename: $('#rename').checked,
  })
}

loadPreferences()
refresh()
setInterval(refresh, 1000)
