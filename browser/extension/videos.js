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
    const result = await api.tabs.sendMessage(tab.id, { cmd: 'findVideos' }).catch(async () => {
      // Already-open tabs may predate installation or an extension update.
      const [frame] = await api.scripting.executeScript({ target: { tabId: tab.id }, func: findVideos })
      return frame.result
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

async function siteButton() {
  const [tab] = await api.tabs.query({ active: true, currentWindow: true })
  // Ask the content script for just its hostname. Restricted pages and
  // private tabs don't have an overlay, so only show the global switch.
  const hostname =
    tab && !tab.incognito
      ? await api.tabs.sendMessage(tab.id, { cmd: 'overlayHost' }).catch(() => '')
      : ''
  const master = $('#video-button')
  const site = $('#overlay')
  const hint = $('#overlay-hint')
  async function refresh() {
    const { global, enabled, excluded } = await overlaySettings(hostname)
    master.checked = global
    master.disabled = false
    $('#overlay-setting').hidden = !hostname || !global
    site.checked = enabled
    site.disabled = !hostname || excluded
    hint.textContent = !global
      ? 'Use Find videos for a one-time scan.'
      : excluded
        ? 'This site is in your exclusions.'
        : hostname
  }
  async function save(key, value) {
    master.disabled = site.disabled = true
    try {
      if (value !== undefined) await api.storage.local.set({ [key]: value })
      else await api.storage.local.remove(key)
      await refresh()
    } catch {
      await refresh()
      hint.textContent = 'Could not save the video button setting.'
    }
  }
  master.onchange = () => save('videoButton', master.checked ? undefined : false)
  site.onchange = () => hostname && save('hideVideo:' + hostname, site.checked ? undefined : true)
  api.storage.onChanged.addListener((changes, area) => {
    if (
      area === 'local' &&
      (changes.settings || changes.videoButton || changes['hideVideo:' + hostname])
    )
      refresh()
  })
  await refresh()
}
siteButton().catch(() => {})
