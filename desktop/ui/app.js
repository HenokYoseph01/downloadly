'use strict'
const $ = (selector) => document.querySelector(selector)
const shapes = {
  left: 'M15 6 9 12l6 6',
  right: 'm9 6 6 6-6 6',
  trash: 'M3 6h18M9 6V3h6v3M5 6l1 15h12l1-15M10 10v7m4-7v7',
  links: 'M8 6h13M8 12h13M8 18h13M3 6h.3M3 12h.3M3 18h.3',
  copy: 'M8 8h12v13H8zM4 16V3h12',
  open: 'M14 3h7v7M21 3 11 13M10 5H4v15h15v-6',
  edit: 'M4 16 17 3l4 4-13 13-5 1zM14 6l4 4',
  info: 'M12 11v6m0-10v.1M22 12a10 10 0 1 1-20 0 10 10 0 0 1 20 0',
  all: 'M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM14 14h7v7h-7z',
  download: 'M12 3v12m-5-5 5 5 5-5M4 16v4h16v-4',
  pause: 'M9 8v8m6-8v8M22 12a10 10 0 1 1-20 0 10 10 0 0 1 20 0',
  clock: 'M12 6v6l4 2M22 12a10 10 0 1 1-20 0 10 10 0 0 1 20 0',
  check: 'm8 12 3 3 5-6M22 12a10 10 0 1 1-20 0 10 10 0 0 1 20 0',
  error: 'M12 7v6m0 4v-.1M22 12a10 10 0 1 1-20 0 10 10 0 0 1 20 0',
  video: 'M4 5h10q2 0 2 2v10q0 2-2 2H4q-2 0-2-2V7q0-2 2-2zm12 5 6-4v12l-6-4',
  music:
    'M9 17V6l12-3v12M9 17.5a3.5 2.5 0 1 1-7 0 3.5 2.5 0 1 1 7 0M21 15a3.5 2.5 0 1 1-7 0 3.5 2.5 0 1 1 7 0',
  archive: 'M3 4h18v5H3zM5 9v11h14V9m-9 4h4',
  document: 'M5 3h9l5 5v13H5zM14 3v6h5M9 13h6m-6 4h4',
  image:
    'M5 3h14q2 0 2 2v14q0 2-2 2H5q-2 0-2-2V5q0-2 2-2zM3 17l5-5 5 5 3-3 5 5M16 8a1.5 1.5 0 1 1-3 0 1.5 1.5 0 1 1 3 0',
  other: 'M5 3h9l5 5v13H5zM14 3v6h5',
  settings:
    'M10 2h4l.6 2.6 2.3 1.3 2.5-.8 2 3.5-2 1.9v3l2 1.9-2 3.5-2.5-.8-2.3 1.3L14 22h-4l-.6-2.6-2.3-1.3-2.5.8-2-3.5 2-1.9v-3l-2-1.9 2-3.5 2.5.8 2.3-1.3zM16 12a4 4 0 1 1-8 0 4 4 0 1 1 8 0',
  plus: 'M12 5v14M5 12h14',
  search: 'M18 10.5a7.5 7.5 0 1 1-15 0 7.5 7.5 0 1 1 15 0M16 16l5 5',
  sort: 'M3 6h12M3 12h9M3 18h6M18 10v10m-3-3 3 3 3-3',
  down: 'm6 9 6 6 6-6',
  activity: 'M2 12h5l3-9 4 18 3-9h5',
  x: 'M6 6l12 12M6 18 18 6',
  tray: 'M12 2v12m-5-5 5 5 5-5M3 13v6q0 2 2 2h14q2 0 2-2v-6',
  more: 'M5 12h.01M12 12h.01M19 12h.01',
  play: 'M7 4v16l12-8z',
  hold: 'M8 5v14m8-14v14',
  folder: 'M3 7V5h7l2 3h9v12H3zM3 11h18',
  retry: 'M3 4v6h6M3 10a9 9 0 1 1 2 8',
}
function icon(name) {
  const width = ['more', 'hold'].includes(name) ? 3.2 : 1.75
  return (
    '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="' +
    width +
    '" aria-hidden="true"><path d="' +
    shapes[name] +
    '"/></svg>'
  )
}
document.querySelectorAll('[data-icon]').forEach((el) => (el.innerHTML = icon(el.dataset.icon)))

const library = [
  ['All downloads', 'all'],
  ['Downloading', 'download', 'Running'],
  ['Queued', 'clock', 'Queued'],
  ['Paused', 'pause', 'Paused'],
  ['Completed', 'check', 'Completed'],
  ['Failed', 'error', 'Failed'],
]
const types = [
  ['Videos', 'video', '#b99aff', 'mp4 mkv webm mov avi m4v flv mpeg ts'],
  ['Audio', 'music', '#ff94b2', 'mp3 m4a mka wav flac aac ogg opus'],
  ['Archives', 'archive', '#ffba73', 'zip 7z rar tar gz bz2 xz zst iso deb rpm'],
  ['Documents', 'document', '#79adff', 'pdf doc docx xls xlsx txt md odt epub ppt pptx csv html'],
  ['Images', 'image', '#6cddcf', 'jpg png jpeg gif svg avif webp tiff bmp'],
  ['Other', 'other', '#a7afbc', ''],
]
const states = {
  Running: ['Downloading', 'download', 'var(--accent)'],
  Completed: ['Completed', 'check', 'var(--success)'],
  Paused: ['Paused', 'pause', 'var(--peach)'],
  Failed: ['Failed', 'error', 'var(--red)'],
  Queued: ['Queued', 'clock'],
  Cancelled: ['Cancelled', 'x'],
  Pausing: ['Pausing', 'pause'],
  Cancelling: ['Cancelling', 'x'],
}
const search = $('input[type=search]')
const info = $('#info')
const add = $('#add')
const prefs = $('#preferences')
let config = { directory: null, connections: 8, adaptive_connections: true }

const filters = [...library, ...types]
let selected = library[0],
  jobs = [],
  online = false,
  upgrade = null,
  limit = 2,
  directory = ''
let fetching = false,
  changing = false,
  revision = 0,
  toastTimer,
  lastFailure
const rates = new Map()
const samples = []
const pathOf = (job) =>
  typeof job.output === 'string' ? job.output : new TextDecoder().decode(new Uint8Array(job.output))
const nameOf = (job) => pathOf(job).split('/').at(-1)
const typeOf = (job) => {
  const ext = nameOf(job).toLowerCase().split('.').pop()
  return types.find((t) => t[3].split(' ').includes(ext)) || types.at(-1)
}
function matches(job, filter) {
  return filter === library[0] || job.status === filter[2] || typeOf(job) === filter
}
function choose(filter) {
  selected = filter
  search.value = ''
  render()
}
for (const filter of filters) {
  const [name, glyph, color] = filter
  const btn = document.createElement('button')
  btn.title = name
  btn.innerHTML = icon(glyph) + name + '<small></small>'
  if (types.includes(filter)) btn.style.setProperty('--tone', color)
  btn.onclick = () => choose(filter)
  $(types.includes(filter) ? '#types' : '#library').append(btn)
  filter.button = btn
}

function format(bytes, speed = false) {
  if (bytes == null) return 'Unknown'
  const unit = speed && !bytes ? 2 : Math.min(4, Math.floor(Math.log10(Math.max(1, bytes)) / 3))
  return (
    (bytes / 1000 ** unit).toFixed(unit ? (speed || unit > 2 ? 2 : 1) : 0) +
    ' ' +
    ['B', 'KB', 'MB', 'GB', 'TB'][unit] +
    (speed ? '/s' : '')
  )
}
function elapsed(ms) {
  if (ms == null) return 'Unavailable'
  if (ms < 1000) return ms + ' ms'
  const seconds = Math.floor(ms / 1000)
  return [Math.floor(seconds / 3600), Math.floor(seconds / 60) % 60, seconds % 60]
    .map((v, i) => (v || i === 2 ? v + ['h', 'm', 's'][i] : ''))
    .filter(Boolean)
    .join(' ')
}
function timeLeft(j, rate) {
  if (!(rate && j.size && j.size > j.bytes)) return '—'
  const s = Math.ceil((j.size - j.bytes) / rate)
  return s >= 3600
    ? Math.floor(s / 3600) + 'h ' + Math.floor((s % 3600) / 60) + 'm'
    : s >= 60
      ? Math.floor(s / 60) + 'm ' + (s % 60) + 's'
      : s + 's'
}
function measure() {
  const now = performance.now()
  let total = 0
  const active = jobs.filter((j) => j.status === 'Running')
  for (const key of rates.keys()) if (!active.some((j) => j.id === key)) rates.delete(key)
  for (const job of active) {
    const prev = rates.get(job.id)
    const delta = prev ? now - prev.t : 0
    if (prev && delta < 300) {
      total += prev.speed
      continue
    }
    let speed = 0
    if (prev && job.bytes >= prev.bytes) {
      const current = ((job.bytes - prev.bytes) * 1000) / delta
      speed = current && prev.speed ? prev.speed * 0.45 + current * 0.55 : current
    }
    rates.set(job.id, { t: now, bytes: job.bytes, speed })
    total += speed
  }
  const [number, unit] = format(total, true).split(' ')
  $('#speed').textContent = number
  $('#unit').textContent = unit
  const queued = jobs.filter((j) => j.status === 'Queued').length
  $('#summary').textContent = active.length + ' active  ·  ' + queued + ' queued'
  samples.push({ time: now, total })
  while (samples[0].time < now - 60000) samples.shift()
  const max = Math.max(1, ...samples.map((s) => s.total))
  const points = samples.map((s) => [600 - (now - s.time) / 100, 91 - (75 * s.total) / max])
  let path = 'M0 91 L' + points[0][0] + ' 91'
  let x = points[0][0],
    y = 91
  for (const [nx, ny] of points) {
    const mid = (nx + x) / 2
    path += ' C' + [mid, y, mid, ny, nx, ny].join(' ')
    x = nx
    y = ny
  }
  $('#line').setAttribute('d', path)
  $('#fill').setAttribute('d', path + ' V100 H0Z')
  $('#point').style.top = y * 0.87 + 'px'
}

function makeRow(job) {
  const row = document.createElement('div')
  row.className = 'item row'
  row.innerHTML =
    '<button class="file"><span class="file-icon"></span><span><span class="name"></span><small></small></span></button><div class="progress"></div><div class="metric"></div><div class="metric"></div><div class="actions"><button class="quick icon"></button><button class="more icon" title="Details and actions">' +
    icon('more') +
    '</button></div>'
  const [file, progress, speed, eta, actions] = row.children
  const [quick, more] = actions.children
  file.onclick = () => details(job.id)
  const check = document.createElement('input')
  check.className = 'select-job'
  check.type = 'checkbox'
  check.setAttribute('aria-label', 'Select ' + nameOf(job))
  check.onchange = () => {
    if (check.checked) selection.add(job.id)
    else selection.delete(job.id)
    render()
  }
  row.append(check)
  more.setAttribute('aria-haspopup', 'menu')
  more.setAttribute('aria-label', 'Actions for ' + nameOf(job))
  more.onclick = () => {
    const box = more.getBoundingClientRect()
    showMenu(job.id, box.right, box.bottom, more)
  }
  row.oncontextmenu = (e) => {
    e.preventDefault()
    showMenu(job.id, e.clientX, e.clientY, more)
  }
  row.update = (j) => {
    check.checked = selection.has(j.id)
    row.classList.toggle('selected', check.checked)
    const wait = j.status === 'Running' && j.retry
    const [label, glyph, tone] = verifying.has(j.id)
      ? ['Verifying…', 'retry', 'var(--accent)']
      : wait
        ? [`Retry in ${Number(wait.seconds)}s`, 'retry', 'var(--peach)']
        : states[j.status]
    const [, kind, color] = typeOf(j)
    const pct = j.size ? Math.min(100, (100 * j.bytes) / j.size) : null
    const running = j.status === 'Running'
    const rate = wait ? 0 : rates.get(j.id)?.speed || 0
    file.style.setProperty('--tone', color)
    file.firstChild.innerHTML = icon(kind)
    file.title = pathOf(j)
    file.querySelector('.name').textContent = nameOf(j)
    file.querySelector('small').textContent =
      j.status === 'Completed'
        ? format(j.bytes) + (j.elapsed_ms == null ? '' : ' · ' + elapsed(j.elapsed_ms))
        : format(j.bytes) +
          ' / ' +
          format(j.size) +
          (wait
            ? ` · ${wait.reason} · Retry ${wait.attempt}/${wait.limit}`
            : running && j.active_connections != null && j.connections > 1
              ? ' · ' + j.active_connections + '/' + j.connections + ' connections'
              : '')
    progress.style.setProperty('--tone', tone || 'var(--muted)')
    const partial = running || j.status === 'Paused'
    progress.innerHTML =
      '<div class="status">' +
      (partial ? '' : icon(glyph)) +
      label +
      (partial && pct != null ? '<b>' + pct.toFixed(0) + '%</b>' : '') +
      '</div>'
    if (partial) {
      const bar = document.createElement('div')
      bar.className = 'track' + (running && !wait && !j.size ? ' unknown' : '')
      bar.append(document.createElement('i'))
      bar.firstChild.style.width = (pct ?? (running && !wait ? 25 : 0)) + '%'
      progress.append(bar)
    }
    speed.textContent = running && rate ? format(rate, true) : '—'
    eta.textContent = timeLeft(j, rate)
    for (const cell of [speed, eta]) cell.classList.toggle('dim', cell.textContent === '—')
    const action = {
      Running: ['pause', 'hold', 'Pause'],
      Queued: ['pause', 'hold', 'Pause'],
      Paused: ['resume', 'play', 'Resume'],
      Failed: ['resume', 'retry', 'Retry'],
      Completed: ['folder', 'folder', 'Open folder'],
    }[j.status]
    quick.hidden = !action || verifying.has(j.id)
    if (action) {
      quick.innerHTML = icon(action[1])
      quick.title = action[2]
      quick.setAttribute('aria-label', action[2] + ' ' + nameOf(j))
      quick.onclick = () =>
        action[0] === 'resume' && !online ? service() : mutate({ cmd: action[0], id: j.id })
    }
  }
  return row
}
const rows = new Map()
function render() {
  for (const f of filters) {
    f.button.classList.toggle('active', f === selected)
    f.button.setAttribute('aria-pressed', String(f === selected))
    if (library.includes(f)) f.button.lastChild.textContent = jobs.filter((j) => matches(j, f)).length
  }
  $('#service').classList.toggle('online', online)
  $('#service span').textContent = online ? 'Service running' : 'Service stopped'
  $('#offline').hidden = online && !upgrade
  $('#offline span').textContent =
    upgrade === 'pending'
      ? 'The service will update automatically when the queue is idle. Downloads can continue.'
      : upgrade ||
        (config.auto_start
          ? 'The next download will start the service and run the queue.'
          : 'The background service is stopped. New downloads will wait in the queue.')
  $('#start').hidden = online
  $('#heading').textContent = selected[0]
  const query = search.value.toLowerCase().trim()
  const filtered = jobs.filter((j) => matches(j, selected) && nameOf(j).toLowerCase().includes(query))
  const sort = $('#sort')
  $('#order').textContent = sort.selectedOptions[0].textContent
  filtered.sort(
    {
      new: (a, b) => b.id - a.id,
      old: (a, b) => a.id - b.id,
      name: (a, b) => nameOf(a).localeCompare(nameOf(b)),
      size: (a, b) => (b.size || 0) - (a.size || 0),
      priority: (a, b) => b.priority - a.priority || a.id - b.id,
    }[sort.value],
  )
  updateSelection(filtered)
  $('#empty').hidden = filtered.length > 0
  $('.head').hidden = !filtered.length
  if (!filtered.length) {
    const first = !jobs.length
    $('#empty h3').textContent = first ? 'Your downloads start here' : 'No matching downloads'
    $('#empty p').textContent = first
      ? 'Add a direct link to download your first file.'
      : 'Try another file type, status or search term.'
    $('#empty-action').textContent = first ? 'New download' : 'Show all downloads'
    $('#empty-action').onclick = () => (first ? newDownload() : choose(library[0]))
  }
  const list = $('#list')
  const ids = new Set(filtered.map((j) => j.id))
  for (const [id, row] of rows)
    if (!ids.has(id)) {
      row.remove()
      rows.delete(id)
    }
  filtered.forEach((job, i) => {
    if (!rows.has(job.id)) rows.set(job.id, makeRow(job))
    const row = rows.get(job.id)
    row.update(job)
    if (list.children[i] !== row) list.insertBefore(row, list.children[i] || null)
  })
}

const invoke = (cmd, args = {}) => window.__TAURI__.core.invoke(cmd, args)
function notify(text) {
  const el = document.querySelector('dialog[open] .message') || $('#toast')
  clearTimeout(toastTimer)
  el.textContent = String(text)
  el.hidden = false
  toastTimer = setTimeout(() => (el.hidden = true), 4500)
}
async function refresh() {
  if (fetching || changing) return
  fetching = true
  const seq = revision
  try {
    const data = await invoke('snapshot')
    if (seq !== revision) return
    jobs = data.jobs
    online = data.online
    upgrade = data.upgrade || null
    limit = data.limit
    directory = data.directory
    lastFailure = null
    measure()
    render()
  } catch (e) {
    $('#service span').textContent = 'Connection error'
    $('#service').classList.remove('online')
    if (String(e) !== lastFailure) notify(e)
    lastFailure = String(e)
  } finally {
    fetching = false
    if (seq !== revision) refresh()
  }
}
async function mutate(request, command = 'control') {
  if (changing) return
  revision++
  changing = true
  document.querySelectorAll('dialog button, #start').forEach((b) => (b.disabled = true))
  try {
    const message = await invoke(command, { request })
    for (const modal of [add, info]) if (modal.open) modal.close()
    if (['import', 'video'].includes(request.cmd)) choose(library[0])
    if (request.cmd === 'bulk') selection.clear()
    if (message) notify(message)
  } catch (e) {
    notify(e)
  } finally {
    changing = false
    document.querySelectorAll('dialog button, #start').forEach((b) => (b.disabled = false))
    refresh()
  }
}
function modal(title) {
  $('#info h3').textContent = title
  $('#details').replaceChildren()
  $('#info footer').replaceChildren()
  $('#info .message').hidden = true
  if (!info.open) info.showModal()
}
function action(text, kind, fn) {
  const btn = document.createElement('button')
  btn.textContent = text
  btn.className = kind
  btn.onclick = fn
  $('#info footer').append(btn)
}
function describe(label, text) {
  const line = document.createElement('div')
  const key = document.createElement('span')
  key.textContent = label
  line.append(key, document.createTextNode(text))
  $('#details').append(line)
}
function paragraph(text) {
  const p = document.createElement('p')
  p.textContent = text
  $('#details').append(p)
}
function service() {
  modal('Background service')
  describe('Status', online ? 'Running' : 'Stopped')
  if (online) describe('Job limit', limit)
  paragraph(
    online
      ? 'Downloads continue after you close this window. Stopping the service pauses active downloads and leaves queued files waiting.'
      : 'Start the service to process all queued downloads. Paused and failed downloads will wait for you to resume them.',
  )
  action('Close', '', () => info.close())
  action(online ? 'Stop service' : 'Start service', online ? 'danger' : 'primary', () =>
    mutate({ cmd: online ? 'stop' : 'start' }),
  )
}
function details(id) {
  const job = jobs.find((j) => j.id === id)
  if (!job) return
  modal('Download details')
  describe('File', nameOf(job))
  describe('Job', id + ' · ' + states[job.status][0])
  if (job.retry) {
    const { reason, attempt, limit } = job.retry
    describe('Retry', `${reason} · Attempt ${attempt} of ${limit}`)
  }
  describe('Source', job.source)
  describe('Location', pathOf(job))
  describe('Size', format(job.bytes) + ' / ' + format(job.size))
  describe('Active time', elapsed(job.elapsed_ms))
  if (job.status === 'Completed' && job.finished_at)
    describe('Finished', new Date(job.finished_at * 1000).toLocaleString())
  if (job.video_height === 0) describe('Audio', 'Audio only · MKA')
  else if (job.video_height) describe('Video', job.video_height + 'p · MKV')
  else {
    describe('Connection limit', job.connections)
    if (job.active_connections != null) describe('Active connections', job.active_connections)
  }
  describe('Priority', job.priority)
  describe('Added', new Date(job.created_at * 1000).toLocaleString())
  if (job.error) describe('Error', job.error)
  if (cancellable(job)) action('Cancel download', 'danger', () => confirmCancel(job))
  if (job.status === 'Completed') action('Open file', 'primary', () => manage({ cmd: 'open', id }))
  action('Open folder', '', () => mutate({ cmd: 'folder', id }))
}
function newDownload() {
  if (add.open || info.open || prefs.open) return
  $('#form').reset()
  linkMode(false)
  suggested = ''
  $('#folder').value = config.directory || directory
  $('#connections').value = config.connections
  $('#add .message').hidden = true
  $('#notice').textContent = online
    ? ''
    : config.auto_start
      ? 'Starting this download also starts other queued jobs.'
      : 'The service is stopped. Your file will wait in the queue until you start it.'
  add.showModal()
}
let suggested = ''
$('#url').oninput = () => {
  updateStream()
  const file = $('#filename')
  if (file.value && file.value !== suggested) return
  try {
    suggested = linkName($('#url').value)
    if (!$('#stream-note').hidden) suggested = suggested.replace(/\.(m3u8|mpd)$/i, '.mkv')
    file.value = suggested
  } catch {
    file.value = ''
  }
}
for (const dialog of [add, info, prefs]) {
  const msg = document.createElement('p')
  msg.className = 'message danger'
  msg.hidden = true
  dialog.querySelector('footer').before(msg)
  dialog.querySelectorAll('.close').forEach((b) => (b.onclick = () => dialog.close()))
}
for (const [picker, field] of [
  ['#browse', '#folder'],
  ['#pick-default', '#default-folder'],
]) {
  const button = $(picker)
  button.onclick = async () => {
    button.disabled = true
    try {
      const folder = await invoke('choose_folder')
      if (folder && button.closest('dialog').open) $(field).value = folder
    } catch (e) {
      notify(e)
    } finally {
      button.disabled = false
    }
  }
}

function applyAppearance({ light, color_theme }) {
  document.documentElement.classList.toggle('light', light)
  document.documentElement.dataset.accent = color_theme || 'mint'
}
function chosenAppearance() {
  return { light: $('#light').checked, color_theme: $('#palette input:checked').value }
}
function applyPreferences(value) {
  config = value.preferences
  applyAppearance(config)
}
$('#palette').onchange = $('#light').onchange = () => applyAppearance(chosenAppearance())
prefs.onclose = () => applyAppearance(config)
function connectionHint() {
  const max = $('#default-connections').valueAsNumber
  $('#adaptive-hint').textContent = !$('#adaptive').checked
    ? 'Use the full limit when possible. Server rate limits still apply.'
    : max === 1
      ? 'One connection is fixed. Raise the maximum to enable scaling. Try 8.'
      : 'Adjust to speed and server load up to the limit. Applies on the next start or resume.'
}
$('#adaptive').onchange = $('#default-connections').oninput = connectionHint
async function loadPreferences(show = false) {
  try {
    const value = await invoke('settings')
    applyPreferences(value)
    if (!show || document.querySelector('dialog[open]')) return
    $('#default-folder').value = config.directory || directory
    $('#default-connections').value = config.connections
    $('#adaptive').checked = config.adaptive_connections !== false
    connectionHint()
    // On first save, preserve the running service's --jobs override.
    $('#job-limit').value = !value.saved && online ? limit : config.jobs
    $('#speed-limit').value = config.speed_kbps
    $('#startup').checked = value.startup
    $('#auto-start').checked = config.auto_start !== false
    for (const radio of document.querySelectorAll('#palette input'))
      radio.checked = radio.value === (config.color_theme || 'mint')
    for (const key of ['light', 'notifications', 'tray']) $('#' + key).checked = config[key]
    $('#preferences .message').hidden = true
    prefs.showModal()
    $('.preference-fields').scrollTop = 0
    centerTheme('instant')
  } catch (e) {
    notify(e)
  }
}
$('#settings').onclick = () => loadPreferences(true)
$('#preferences-form').onsubmit = async (event) => {
  event.preventDefault()
  const save = $('#save-settings')
  if (save.disabled) return
  const value = {
    startup: $('#startup').checked,
    preferences: {
      directory: $('#default-folder').value.trim(),
      connections: Number($('#default-connections').value),
      adaptive_connections: $('#adaptive').checked,
      jobs: Number($('#job-limit').value),
      speed_kbps: Number($('#speed-limit').value),
      auto_start: $('#auto-start').checked,
      notifications: $('#notifications').checked,
      tray: $('#tray').checked,
      ...chosenAppearance(),
    },
  }
  save.disabled = true
  try {
    await invoke('save_settings', { value })
    applyPreferences(value)
    prefs.close()
    notify(
      upgrade === 'pending'
        ? 'Preferences saved. Service settings will apply when the queue is idle.'
        : 'Preferences saved',
    )
    refresh()
  } catch (e) {
    notify(e)
  } finally {
    save.disabled = false
  }
}
$('#new').onclick = newDownload
$('#service').onclick = service
$('#start').onclick = () => mutate({ cmd: 'start' })
$('#sort').onchange = render
search.oninput = render
document.onkeydown = (e) => {
  if (add.open || info.open || prefs.open || !e.ctrlKey) return
  if (e.key === 'a' && !e.target.matches('input,textarea')) {
    e.preventDefault()
    $('#select-all').checked = true
    $('#select-all').onchange()
  }
  if (e.key === ',') {
    e.preventDefault()
    loadPreferences(true)
  }
  if (e.key === 'k') {
    e.preventDefault()
    search.focus()
  }
  if (e.key === 'n') {
    e.preventDefault()
    newDownload()
  }
}
