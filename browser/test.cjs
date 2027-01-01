// Run with node --test browser/test.cjs. No browser or npm packages needed.
const test = require('node:test')
const assert = require('node:assert/strict')
const fs = require('node:fs')
const vm = require('node:vm')
const script = fs.readFileSync(__dirname + '/extension/background.js', 'utf8')

function extension(reply, enabled = true, online = true) {
  const calls = []
  const settings = { enabled, types: ['zip', 'tar.gz'], excluded: ['private.example'] }
  const event = () => ({
    addListener(fn) {
      this.listener = fn
    },
    hasListener(fn) {
      return this.listener === fn
    },
  })
  const chrome = {
    runtime: {
      onInstalled: event(),
      async sendNativeMessage(host, message) {
        assert.equal(host, 'org.linuxidm.browser')
        if (message.cmd === 'status') return { ok: true, online }
        calls.push(message)
        if (reply instanceof Error) throw reply
        return reply
      },
    },
    action: { setBadgeText() {}, setBadgeBackgroundColor() {}, setTitle() {} },
    storage: {
      local: {
        get() {
          return { settings }
        },
        set({ last }) {
          assert.ok(!last.includes('token'))
        },
      },
    },
    permissions: { onAdded: event(), onRemoved: event() },
    contextMenus: { onClicked: event(), removeAll() {}, create() {} },
    downloads: {
      onCreated: event(),
      pause() {
        calls.push('pause')
      },
      resume() {
        calls.push('resume')
      },
      cancel() {
        calls.push('cancel')
      },
    },
  }
  vm.runInNewContext(script, { chrome, URL })
  return {
    calls,
    click: chrome.contextMenus.onClicked.listener,
    download: chrome.downloads.onCreated.listener,
  }
}

const item = {
  state: 'in_progress',
  url: 'https://cdn.example/movie.ZIP?token=123#fragment',
  id: 12,
  danger: 'safe',
}

test('context menu sends one direct link, strips the fragment and ignores private tabs', async () => {
  const { click, calls } = extension({ ok: true, id: 42, online: false }, false)
  const info = { menuItemId: 'linuxidm-download', linkUrl: item.url }
  await click(info, { incognito: true })
  await click({ ...info, linkUrl: 'file:///tmp/a' }, {})
  await click(info, {})
  assert.equal(calls.length, 1)
  assert.equal(calls[0].url, 'https://cdn.example/movie.ZIP?token=123')
  assert.equal(calls[0].automatic, false)
})

test('opt-in capture leaves excluded and unsupported downloads alone', async () => {
  const off = extension(null, false)
  await off.download(item)
  assert.deepEqual(off.calls, [])
  const offline = extension(null, true, false)
  await offline.download(item)
  assert.deepEqual(offline.calls, [])
  const { download, calls } = extension(null)
  for (const patch of [
    { incognito: true },
    { paused: true },
    { byExtensionId: 'other' },
    { danger: 'file' },
    { url: 'blob:https://host/file.zip' },
    { url: 'https://a.private.example/file.zip' },
    { url: 'https://example.org/file.exe?type=.zip' },
    { state: 'complete' },
    { referrer: 'https://private.example/page' },
    { finalUrl: 'https://redirect.example/file.zip' },
  ]) {
    await download({ ...item, ...patch })
  }
  assert.deepEqual(calls, [])
})

test('only a confirmed job cancels the browser copy', async () => {
  for (const response of [
    { ok: false, error: 'offline' },
    new Error('missing host'),
    null,
    { ok: true },
    { ok: true, id: 42, online: false },
    { ok: true, id: 23, online: true },
  ]) {
    const { download, calls } = extension(response)
    await download(item)
    assert.equal(calls.length, 3)
    assert.equal(calls[0], 'pause')
    assert.equal(calls[1].automatic, true)
    assert.equal(calls[2], response?.online ? 'cancel' : 'resume')
  }
})
