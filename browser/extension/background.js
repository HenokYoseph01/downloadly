'use strict'
const api = globalThis.browser ?? chrome
const host = 'org.linuxidm.browser'
const menu = 'linuxidm-download'

api.runtime.onInstalled.addListener(async () => {
  await api.contextMenus.removeAll()
  api.contextMenus.create({
    id: menu,
    title: 'Download with LinuxIDM',
    contexts: ['link', 'image', 'audio', 'video'],
    targetUrlPatterns: ['http://*/*', 'https://*/*'],
  })
})

async function report(text, success) {
  // Keep only a result, never a signed URL, page, or file name.
  await api.storage.local.set({ last: text })
  await api.action.setTitle({ title: 'LinuxIDM · ' + text })
  await api.action.setBadgeBackgroundColor({ color: success ? '#087356' : '#ad2040' })
  await api.action.setBadgeText({ text: success ? 'OK' : '!' })
}

function direct(link) {
  try {
    const url = new URL(link)
    if (!['http:', 'https:'].includes(url.protocol) || url.username || url.password) return null
    url.hash = ''
    return url
  } catch {
    return null
  }
}

async function submit(url, automatic) {
  try {
    const result = await api.runtime.sendNativeMessage(host, { cmd: 'add', url: url.href, automatic })
    if (
      result?.ok &&
      Number.isSafeInteger(result.id) &&
      result.id > 0 &&
      (!automatic || result.online === true)
    )
      return result
    return { error: result?.error || 'No confirmation. Check the LinuxIDM queue.' }
  } catch {
    return { error: 'Cannot connect. Check the LinuxIDM browser host installation.' }
  }
}

function confirmation(result) {
  return (
    'Added #' +
    result.id +
    (result.online ? ' to LinuxIDM.' : '. Start the service in LinuxIDM to download.')
  )
}

api.contextMenus.onClicked.addListener(async (info, tab) => {
  if (info.menuItemId !== menu) return
  if (tab?.incognito) return report('Private browsing is excluded.', false)
  const url = direct(info.linkUrl || info.srcUrl)
  if (!url) return report('Select a direct HTTP or HTTPS link.', false)
  if (/\.(m3u8|mpd)$/i.test(url.pathname))
    return report('Open the LinuxIDM toolbar and choose Find videos to select quality.', false)
  const result = await submit(url, false)
  return report(result.ok ? confirmation(result) : result.error, !!result.ok)
})

function matches(item, settings) {
  if (
    !settings?.enabled ||
    item.state !== 'in_progress' ||
    item.paused ||
    item.incognito ||
    item.byExtensionId ||
    (item.danger && item.danger !== 'safe')
  )
    return false
  const url = direct(item.url)
  if (!url || (item.finalUrl && direct(item.finalUrl)?.href !== url.href)) return false
  if (/\.(m3u8|mpd)$/i.test(url.pathname)) return false
  const domains = [url.hostname, direct(item.referrer)?.hostname]
    .filter(Boolean)
    .map((h) => h.replace(/\.$/, ''))
  if (settings.excluded.some((d) => domains.some((h) => h === d || h.endsWith('.' + d)))) return false
  return settings.types.some((type) => url.pathname.toLowerCase().endsWith('.' + type))
}

async function capture(item) {
  const { settings } = await api.storage.local.get('settings')
  if (!matches(item, settings)) return
  const downloads = api.downloads
  try {
    // Never pause a transfer when the service is already offline.
    const status = await api.runtime.sendNativeMessage(host, { cmd: 'status' })
    if (!status?.ok || !status.online) return
    await downloads.pause(item.id)
  } catch {
    // No host, already finished, or not pausable. Leave the browser in charge.
    return
  }
  const result = await submit(direct(item.url), true)
  if (!result.ok) {
    try {
      await downloads.resume(item.id)
    } catch {
      return report('Handoff failed. Resume the paused file in your browser.', false)
    }
    return report(result.error, false)
  }
  // Only discard the browser transfer after the engine confirms a durable job.
  try {
    await downloads.cancel(item.id)
  } catch {
    return report('Added #' + result.id + '. Check the paused browser copy.', false)
  }
  return report(confirmation(result), true)
}

function listen() {
  const event = api.downloads?.onCreated
  if (event && !event.hasListener(capture)) event.addListener(capture)
}
listen()
api.permissions.onAdded.addListener(listen)
api.permissions.onRemoved.addListener(({ permissions }) => {
  if (permissions?.includes('downloads')) api.downloads?.onCreated.removeListener(capture)
})
