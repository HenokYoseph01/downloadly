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

function scan(players, links, resources) {
  const context = {
    URL,
    document: {
      querySelectorAll: (tag) => (tag === 'video' ? players : links.map((href) => ({ href }))),
    },
    performance: { getEntriesByType: () => resources.map((name) => ({ name })) },
    $: () => ({}),
  }
  vm.runInNewContext(fs.readFileSync(__dirname + '/extension/videos.js', 'utf8'), context)
  return Array.from(context.findVideos())
}

test('video scan handles blob players, ignores credentials and deduplicates direct links', () => {
  const player = {
    currentSrc: 'blob:https://example.org/123',
    querySelectorAll: () => [{ src: 'https://cdn.example/video.mp4?secret=123#t=1' }],
  }
  const results = scan(
    [player],
    [
      'https://cdn.example/video.mp4?secret=123',
      'file:///tmp/file.mkv',
      'https://user:secret@example.com/abc.mpd',
      'https://example.com/abc.MPD',
      'https://example.com/',
    ],
    ['https://cdn.example/stream.m3u8?token=secret', 'https://cdn.example/chunk.ts'],
  )
  assert.deepEqual(
    results.map((r) => r.type),
    ['MP4', 'HLS', 'DASH'],
  )
  assert.equal(results[0].url, 'https://cdn.example/video.mp4?secret=123')
  assert.ok(results.every((r) => !r.label.includes('secret')))
  assert.deepEqual(scan([{ ...player, mediaKeys: {} }], [], ['https://cdn.example/stream.m3u8']), [])
})

test('the context menu does not queue a raw playlist as an ordinary file', async () => {
  const { click, calls } = extension(null)
  await click({ menuItemId: 'linuxidm-download', linkUrl: 'https://example.com/file.m3u8?auth=123' }, {})
  assert.equal(calls.length, 0)
})

test('video buttons distinguish waiting for the desktop service from downloading', async () => {
  const nodes = {}
  const button = {}
  const context = vm.createContext({
    chrome: {
      runtime: { sendNativeMessage: async () => ({ ok: true, online: false }) },
      storage: { local: { get: async () => ({}) } },
      action: { setBadgeText() {} },
    },
    document: {
      querySelector: (selector) => (nodes[selector] ??= { classList: { toggle() {} } }),
      querySelectorAll: (selector) => (selector === '#candidates .submit-video' ? [button] : []),
    },
  })
  vm.runInContext(fs.readFileSync(__dirname + '/extension/popup.js', 'utf8'), context)
  await new Promise(setImmediate)
  assert.equal(button.textContent, 'Add to queue')
  assert.match(nodes['#help'].textContent, /Start service/)
  context.showService(true)
  assert.equal(button.textContent, 'Download')
  assert.equal(nodes['#status'].textContent, 'Service running')
})
