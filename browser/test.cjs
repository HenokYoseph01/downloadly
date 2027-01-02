// Run with node --test browser/test.cjs. No browser or npm packages needed.
const test = require('node:test')
const assert = require('node:assert/strict')
const fs = require('node:fs')
const vm = require('node:vm')
const overlaySettings = fs.readFileSync(__dirname + '/extension/overlay-settings.js', 'utf8')
const script = overlaySettings + '\n' + fs.readFileSync(__dirname + '/extension/background.js', 'utf8')

function extension(reply, enabled = true, online = true, prefs = {}) {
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
      id: 'test',
      onInstalled: event(),
      onMessage: event(),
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
          return { settings, ...prefs }
        },
        set({ last }) {
          assert.ok(!last.includes('token'))
        },
      },
    },
    permissions: { contains: async () => true, onAdded: event(), onRemoved: event() },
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
    overlay: chrome.runtime.onMessage.listener,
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

function scan(players, links, resources, href) {
  const context = {
    location: { href },
    URL,
    document: {
      querySelectorAll: (tag) => (tag === 'video' ? players : links.map((href) => ({ href }))),
    },
    performance: { getEntriesByType: () => resources.map((name) => ({ name })) },
    $: () => ({}),
  }
  vm.runInNewContext(fs.readFileSync(__dirname + '/extension/video-ui.js', 'utf8'), context)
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

test('overlay relay rejects other senders, frames, private tabs and excluded hosts', async () => {
  const { overlay, calls } = extension({ ok: true, id: 2, online: true })
  const sender = { id: 'test', tab: {}, frameId: 0, url: 'https://video.example/' }
  const message = {
    linuxidm: { cmd: 'audio', url: 'https://cdn.example/demo.mpd#t=1', output: '/tmp/test' },
  }
  for (const override of [
    { id: 'other' },
    { frameId: 1 },
    { tab: { incognito: true } },
    { url: 'file:///tmp/foo' },
  ]) {
    assert.equal(
      overlay(message, { ...sender, ...override }, () => assert.fail()),
      false,
    )
  }
  const excluded = await new Promise((resolve) =>
    overlay(message, { ...sender, url: 'https://private.example/' }, resolve),
  )
  assert.equal(excluded.ok, false)
  assert.equal(calls.length, 0)
  const reply = await new Promise((resolve) => overlay(message, sender, resolve))
  assert.equal(reply.id, 2)
  assert.deepEqual({ ...calls[0] }, { cmd: 'audio', url: 'https://cdn.example/demo.mpd' })
})

test('the floating button is active on normal pages without a site prompt', async () => {
  const manifest = JSON.parse(fs.readFileSync(__dirname + '/extension/manifest.json'))
  const overlay = manifest.content_scripts.find((script) => script.js.includes('overlay.js'))
  assert.deepEqual(overlay.matches, ['http://*/*', 'https://*/*'])
  assert.ok(!overlay.all_frames)
  const prefs = {}
  const context = { chrome: { storage: { local: { get: async () => prefs } } } }
  vm.runInNewContext(overlaySettings, context)
  const active = async (host) => (await context.overlaySettings(host)).enabled
  assert.equal(await active('one.example'), true)
  assert.deepEqual(prefs, {})
  prefs['hideVideo:one.example'] = true
  assert.equal(await active('one.example'), false)
  assert.equal(await active('two.example'), true)
  prefs.videoButton = false
  assert.equal(await active('two.example'), false)
  delete prefs.videoButton
  assert.equal(await active('one.example'), false)
  prefs.settings = { excluded: ['example.org'] }
  assert.equal(await active('video.example.org'), false)
})

test('disabled floating buttons cannot forward requests from existing tabs', async () => {
  for (const prefs of [{ videoButton: false }, { 'hideVideo:video.example': true }]) {
    const { overlay, calls } = extension(null, false, true, prefs)
    const sender = { id: 'test', tab: {}, frameId: 0, url: 'https://video.example/' }
    const message = { linuxidm: { cmd: 'add', url: 'https://cdn.example/demo.mp4' } }
    const reply = await new Promise((resolve) => overlay(message, sender, resolve))
    assert.equal(reply.ok, false)
    assert.deepEqual(calls, [])
  }
})

test('popup saves site switches without asking for permission or reading the tab URL', async () => {
  const prefs = {}
  const nodes = {}
  const chrome = {
    tabs: {
      query: async () => [{ id: 1, incognito: false }],
      sendMessage: async (_, message) => {
        assert.equal(message.cmd, 'overlayHost')
        return 'watch.example'
      },
    },
    storage: {
      local: {
        get: async () => prefs,
        set: async (patch) => Object.assign(prefs, patch),
        remove: async (key) => delete prefs[key],
      },
      onChanged: { addListener() {} },
    },
  }
  const context = { chrome, api: chrome, $: (selector) => (nodes[selector] ??= {}) }
  vm.runInNewContext(
    overlaySettings + '\n' + fs.readFileSync(__dirname + '/extension/videos.js', 'utf8'),
    context,
  )
  await new Promise(setImmediate)
  const site = nodes['#overlay']
  assert.equal(site.checked, true)
  assert.equal(nodes['#overlay-setting'].hidden, false)
  site.checked = false
  await site.onchange()
  assert.deepEqual(prefs, { 'hideVideo:watch.example': true })
  site.checked = true
  await site.onchange()
  assert.deepEqual(prefs, {})
})

test('YouTube scan returns just the selected video without playlist or tracking data', () => {
  const player = { currentSrc: 'blob:media', querySelectorAll: () => [] }
  const urls = [
    'https://www.youtube.com/watch?v=Test_123-45&list=other',
    'https://m.youtube.com/shorts/Test_123-45?si=test',
    'https://youtu.be/Test_123-45',
  ]
  for (const page of urls) {
    const candidates = scan([player], ['https://cdn.example/ad.mp4'], [], page)
    assert.equal(candidates.length, 1)
    assert.equal(candidates[0].url, urls[2])
    assert.equal(candidates[0].stream, true)
  }
  for (const page of [
    'https://www.youtube.com/playlist?list=foo',
    'https://www.youtube.com/watch?v=bad',
    'https://www.youtube.com.example/watch?v=Test_123-45',
  ]) {
    assert.deepEqual(scan([player], [], [], page), [])
  }
  assert.deepEqual(scan([{ ...player, mediaKeys: {} }], [], [], urls[0]), [])
})

test('appearance relay omits URLs and checks exclusions before requesting the desktop colors', async () => {
  const { overlay, calls } = extension({ ok: true, accent: 'crimson', light: true })
  const request = { linuxidm: { cmd: 'appearance', url: item.url } }
  const sender = { id: 'test', frameId: 0, tab: {}, url: 'https://site.example/video?token=secret' }
  const send = (s) => new Promise((resolve) => overlay(request, s, resolve))
  assert.equal((await send({ ...sender, url: 'https://private.example/' })).ok, false)
  assert.equal(calls.length, 0)
  assert.equal((await send(sender)).accent, 'crimson')
  assert.deepEqual({ ...calls[0] }, { cmd: 'appearance' })
})

test('the floating button uses every desktop dark and light accent pair', () => {
  const css = fs.readFileSync(__dirname + '/../desktop/ui/themes.css', 'utf8')
  const js = fs.readFileSync(__dirname + '/extension/overlay.js', 'utf8')
  const pairs = [
    ...css.matchAll(
      /data-accent='(\w+)'\] \{\s+--dark-color: (#[\da-f]+);\s+--light-color: (#[\da-f]+);/g,
    ),
  ]
  assert.equal(pairs.length, 10)
  for (const [, accent, dark, light] of pairs)
    assert.ok(js.includes(accent + ": ['" + dark + "', '" + light + "']"))
})

test('the overlay relays YouTube titles with audio and video selections', async () => {
  const { overlay, calls } = extension({ ok: true, id: 1 })
  const sender = { id: 'test', frameId: 0, tab: {}, url: 'https://www.youtube.com/watch?v=Test_123-45' }
  for (const cmd of ['video', 'audio']) {
    const request = { cmd, url: 'https://youtu.be/Test_123-45', title: 'A real title' }
    if (cmd === 'video') request.height = 720
    await new Promise((resolve) => overlay({ linuxidm: request }, sender, resolve))
    assert.deepEqual({ ...calls.at(-1) }, request)
  }
})
