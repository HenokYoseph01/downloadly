'use strict'
const api = globalThis.browser ?? chrome
const $ = (selector) => document.querySelector(selector)
const permission = { permissions: ['downloads'] }

async function status() {
  try {
    const result = await api.runtime.sendNativeMessage('org.linuxidm.browser', { cmd: 'status' })
    if (!result.ok) throw Error()
    $('#status').textContent = result.online ? 'Service running' : 'Service stopped'
    $('#status').classList.toggle('online', result.online)
    if (!result.online)
      $('#help').textContent =
        'Right-click links to queue them. Start the service in LinuxIDM to download. Automatic capture waits until the service runs.'
  } catch {
    $('#status').textContent = 'Host unavailable'
    $('#help').textContent =
      'Run browser/install.py from the LinuxIDM project folder, then reopen this panel.'
  }
}

async function load() {
  const { settings, last } = await api.storage.local.get(['settings', 'last'])
  $('#enabled').checked = !!settings?.enabled && (await api.permissions.contains(permission))
  $('#types').value = settings?.types.join(', ') || 'zip, iso, tar.gz, 7z, deb, AppImage'
  $('#excluded').value = settings?.excluded.join(', ') || ''
  if (last) {
    $('#last').textContent = last
    $('#last').hidden = false
  }
  $('button').disabled = false
  await api.action.setBadgeText({ text: '' })
}

function entries(selector) {
  return [
    ...new Set(
      $(selector)
        .value.toLowerCase()
        .split(',')
        .map((s) => s.trim().replace(/^\./, ''))
        .filter(Boolean),
    ),
  ]
}

$('#settings').onsubmit = async (event) => {
  event.preventDefault()
  const enabled = $('#enabled').checked
  const types = entries('#types')
  const excluded = entries('#excluded')
  const message = $('#message')
  if (!types.length || types.some((t) => !/^[a-z0-9]+([.-][a-z0-9]+)*$/.test(t))) {
    message.textContent = 'Enter file extensions such as zip, iso.'
    return
  }
  if (excluded.some((d) => !/^([a-z0-9-]+\.)*[a-z0-9-]+$/.test(d))) {
    message.textContent = 'Use hostnames without paths or https://.'
    return
  }
  $('button').disabled = true
  try {
    if (enabled && !(await api.permissions.request(permission))) {
      $('#enabled').checked = false
      message.textContent = 'Download permission declined.'
      return
    }
    await api.storage.local.set({ settings: { enabled, types, excluded } })
    if (!enabled && (await api.permissions.contains(permission)))
      await api.permissions.remove(permission)
    message.textContent = 'Saved'
  } catch {
    message.textContent = 'Could not apply settings.'
  } finally {
    $('button').disabled = false
  }
}
status()
load()
