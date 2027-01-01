'use strict'

// Shared by the popup scan and the floating video button.
// Keep candidates transient and never display query parameters.
function findVideos(player = null) {
  const found = new Map()
  const all = [...document.querySelectorAll('video')]
  const players = player ? [player] : all
  // The player often uses blob: URLs. Resolve just the current video when
  // the user asks, ignoring playlist parameters and temporary player URLs.
  if (globalThis.location?.href) {
    const page = new URL(location.href)
    if (['youtube.com', 'www.youtube.com', 'm.youtube.com', 'youtu.be'].includes(page.hostname)) {
      if (page.port || page.username || page.password || players.some((v) => v.mediaKeys)) return []
      const path = page.pathname.replace(/\/$/, '')
      const id =
        page.hostname === 'youtu.be'
          ? path.slice(1)
          : path === '/watch'
            ? page.searchParams.get('v')
            : path.match(/^\/(?:shorts|embed)\/([^/]+)$/)?.[1]
      if (!/^[a-zA-Z0-9_-]{11}$/.test(id || '')) return []
      return [
        {
          url: 'https://youtu.be/' + id,
          stream: true,
          type: 'YouTube',
          label: document.title?.replace(/ - YouTube$/, '').slice(0, 100) || id,
          host: page.hostname,
        },
      ]
    }
  }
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
  if ((!player || all.length === 1) && !all.some((v) => v.mediaKeys)) {
    for (const entry of performance.getEntriesByType('resource')) {
      if (/\.(m3u8|mpd)(?:[?#]|$)/i.test(entry.name)) add(entry.name)
    }
  }
  if (!player || (all.length === 1 && !player.mediaKeys))
    for (const a of document.querySelectorAll('a[href]')) add(a.href)
  return [...found.values()]
}

async function videoRequest(message) {
  let reply
  try {
    const runtime = (globalThis.browser ?? chrome).runtime
    reply = runtime.sendNativeMessage
      ? await runtime.sendNativeMessage('org.linuxidm.browser', message)
      : await runtime.sendMessage({ linuxidm: message })
  } catch {
    throw Error('Check the LinuxIDM browser host installation.')
  }
  if (!reply?.ok) throw Error(reply?.error || 'Update the LinuxIDM browser host.')
  return reply
}

function videoRow(item) {
  let videoTitle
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
    action.textContent = typeof videoActionLabel === 'function' ? videoActionLabel() : 'Download'
  }
  if (item.stream) action.textContent = 'Check quality'
  else {
    if (item.type !== 'VIDEO') {
      quality.setAttribute('aria-label', 'Save as')
      quality.add(new Option('Original file', 'original'))
      quality.add(new Option('Audio only', '0'))
      quality.onchange = () => {
        note.textContent = quality.value === '0' ? 'Extract MKA from the full file' : item.host
      }
      controls.append(quality)
    }
    readyToQueue()
  }
  action.onclick = async (event) => {
    if (!event.isTrusted) return
    if (item.type === 'YouTube' && globalThis.linuxidmOverlay && findVideos()[0]?.url !== item.url) {
      note.textContent = 'Video changed. Reopen the download panel.'
      return
    }
    action.disabled = true
    const checking = item.stream && !quality.value
    note.textContent = checking ? 'Checking available resolutions…' : 'Adding to LinuxIDM…'
    try {
      if (checking) {
        const result = await videoRequest({ cmd: 'probe', url: item.url })
        if (item.type === 'YouTube' && result.title) {
          videoTitle = result.title
          title.textContent = 'YouTube · ' + videoTitle
        }
        const options = result.options ?? result.heights.map((height) => ({ height }))
        for (const { height, bytes } of options) {
          const size = bytes
            ? ' · ≈' +
              (bytes < 1e6
                ? Math.max(1, Math.round(bytes / 1000)) + ' KB'
                : (bytes / 1e6).toFixed(1) + ' MB')
            : ''
          quality.add(new Option((height ? height + 'p' : 'Audio only') + size, height))
        }
        controls.prepend(quality)
        quality.onchange = () => {
          note.textContent = quality.value === '0' ? 'Audio only · MKA' : 'Video · MKV'
        }
        quality.onchange()
        readyToQueue()
        action.disabled = false
      } else {
        const result = await videoRequest(
          quality.value === '0'
            ? { cmd: 'audio', url: item.url, title: videoTitle }
            : item.stream
              ? { cmd: 'video', url: item.url, height: Number(quality.value), title: videoTitle }
              : { cmd: 'add', url: item.url },
        )
        controls.remove()
        if (typeof showService === 'function') showService(result.online)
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
