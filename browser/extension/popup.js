'use strict'
const api = globalThis.browser ?? chrome
const $ = (selector) => document.querySelector(selector)
const permission = { permissions: ['downloads'] }
let serviceOnline
let autoStart = false

function showService(online) {
  serviceOnline = online
  $('#status').textContent = online ? 'Service running' : autoStart ? 'Auto-start on' : 'Service stopped'
  $('#status').classList.toggle('online', online)
  $('#help').textContent = online
    ? 'Right-click a direct file link and choose Download with LinuxIDM.'
    : autoStart
      ? 'Downloading starts the service and runs queued jobs. Paused downloads stay paused.'
      : 'Downloads will wait in the queue. Open the LinuxIDM desktop app and click Start service to run them.'
  $('#help').classList.toggle('waiting', !online && !autoStart)
  for (const button of document.querySelectorAll('#candidates .submit-video')) {
    button.textContent = videoActionLabel()
  }
}

function videoActionLabel() {
  return serviceOnline === false && !autoStart ? 'Add to queue' : 'Download'
}

async function status() {
  try {
    const result = await api.runtime.sendNativeMessage('org.linuxidm.browser', { cmd: 'status' })
    if (!result.ok) throw Error()
    autoStart = !!result.autoStart
    showService(result.online)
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
  $('#settings button').disabled = false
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
  $('#settings button').disabled = true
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
    $('#settings button').disabled = false
  }
}
status()
load()
