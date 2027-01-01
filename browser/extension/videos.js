'use strict'

// Serialized by executeScript. Only read the current tab on a user gesture.
// Keep candidates transient and never display query parameters.
function findVideos() {
  const found = new Map()
  const players = [...document.querySelectorAll('video')]
  function add(raw, player = false) {
    if (!raw || raw.length > 16384 || found.size >= 40) return
    try {
      const url = new URL(raw)
      if (!['http:', 'https:'].includes(url.protocol) || url.username || url.password) return
      url.hash = ''
      const ext = url.pathname.match(/\.(m3u8|mpd|mp4|m4v|webm|ogv|mov|mkv)$/i)?.[1]?.toLowerCase()
      if (!ext && !player) return
      const stream = ext === 'm3u8' || ext === 'mpd'
      const type = stream ? (ext === 'm3u8' ? 'HLS' : 'DASH') : (ext || 'video').toUpperCase()
      found.set(url.href, {
        url: url.href,
        stream,
        type,
        label: url.pathname.split('/').pop()?.slice(0, 100) || url.hostname,
        host: url.hostname,
      })
    } catch {}
  }
  for (const video of players) {
    if (video.mediaKeys) continue
    add(video.currentSrc, true)
    add(video.src, true)
    for (const source of video.querySelectorAll('source')) add(source.src, true)
  }
  // MediaSource players typically set currentSrc to an unusable blob URL.
  if (!players.some((v) => v.mediaKeys)) {
    for (const entry of performance.getEntriesByType('resource')) {
      if (/\.(m3u8|mpd)(?:[?#]|$)/i.test(entry.name)) add(entry.name)
    }
  }
  for (const a of document.querySelectorAll('a[href]')) add(a.href)
  return [...found.values()]
}

async function videoRequest(message) {
  let reply
  try {
    reply = await api.runtime.sendNativeMessage('org.linuxidm.browser', message)
  } catch {
    throw Error('Check the LinuxIDM browser host installation.')
  }
  if (!reply?.ok) throw Error(reply?.error || 'Update the LinuxIDM browser host.')
  return reply
}

function videoRow(item) {
  const row = document.createElement('article')
  const title = document.createElement('strong')
  title.textContent = item.type + ' · ' + item.label
  const note = document.createElement('small')
  note.textContent = item.host
  note.setAttribute('role', 'status')
  const controls = document.createElement('div')
  const quality = document.createElement('select')
  quality.setAttribute('aria-label', 'Video quality')
  const action = document.createElement('button')
  function readyToQueue() {
    action.classList.add('submit-video')
    action.textContent = videoActionLabel()
  }
  if (item.stream) action.textContent = 'Check quality'
  else readyToQueue()
  action.onclick = async () => {
    action.disabled = true
    const checking = item.stream && !quality.value
    note.textContent = checking ? 'Checking available resolutions…' : 'Adding to LinuxIDM…'
    try {
      if (checking) {
        const { heights } = await videoRequest({ cmd: 'probe', url: item.url })
        for (const height of heights) quality.add(new Option(height + 'p', height))
        controls.prepend(quality)
        note.textContent = 'MKV · Resuming starts over'
        readyToQueue()
        action.disabled = false
      } else {
        const result = await videoRequest(
          item.stream
            ? { cmd: 'video', url: item.url, height: Number(quality.value) }
            : { cmd: 'add', url: item.url },
        )
        controls.remove()
        showService(result.online)
        note.textContent = result.online
          ? 'Queued #' + result.id
          : 'Queued #' + result.id + ' · Click Start service in the desktop app.'
      }
    } catch (e) {
      note.textContent = e.message
      action.disabled = false
    }
  }
  controls.append(action)
  row.append(title, note, controls)
  return row
}

async function scanVideos() {
  const status = $('#video-status')
  const results = $('#candidates')
  results.replaceChildren()
  $('#scan').disabled = true
  status.textContent = 'Looking for videos…'
  try {
    const [tab] = await api.tabs.query({ active: true, currentWindow: true })
    if (tab?.incognito) {
      status.textContent = 'Private browsing is excluded.'
      return
    }
    const [{ result }] = await api.scripting.executeScript({
      target: { tabId: tab.id },
      func: findVideos,
    })
    status.textContent = result.length
      ? 'Choose a file or stream below.'
      : 'No supported videos found. Try playing the video and scan again.'
    results.replaceChildren(...result.map(videoRow))
  } catch {
    status.textContent = 'Open a video page, then click the LinuxIDM icon again.'
  } finally {
    $('#scan').disabled = false
  }
}
$('#scan').onclick = scanVideos
