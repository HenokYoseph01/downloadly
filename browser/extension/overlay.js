'use strict'

;(() => {
  const browserApi = globalThis.browser ?? chrome
  if (browserApi.extension.inIncognitoContext || globalThis.linuxidmOverlay || window.top !== window)
    return
  const host = document.createElement('div')
  globalThis.linuxidmOverlay = host
  const root = host.attachShadow({ mode: 'closed' })
  const style = document.createElement('style')
  style.textContent = `
    :host { all:initial!important;position:fixed!important;left:var(--idm-x)!important;top:var(--idm-y)!important;z-index:2147483647!important;display:block!important; }
    * {box-sizing:border-box}
    section{--accent:#5de4b7;--on-accent:#101820;--surface:#171a1e;--edge:#353e48;--muted:#b3c5ce;--field:#303b45;position:absolute;right:0;top:0;font:13px/1.45 system-ui,sans-serif;color:#f3f7f9;display:grid;justify-items:end;gap:6px;color-scheme:dark}
    section.light{color-scheme:light;color:#18222e;--on-accent:#fff;--surface:#fff;--edge:#dfe4ea;--muted:#536171;--field:#eaf0f4}
    button,select {cursor:pointer;border:0;border-radius:8px;padding:9px 12px;font:600 13px system-ui;color:var(--on-accent);background:var(--accent);}
    button:focus-visible,select:focus-visible{outline:2px solid var(--accent);outline-offset:2px}
    section.garnet:not(.light) button {border:1px solid #c54c47;padding:8px 11px}
    section.garnet:not(.light) :focus-visible {outline-color:#ff8b80}
    button:hover {filter:brightness(1.1)}
    .light button:hover {filter:brightness(.88)}
    button:disabled{opacity:.6;cursor:wait}
    #toggle {white-space:nowrap;box-shadow:0 3px 16px #0006}
    #toggle span {margin-left:7px;font-size:11px}
    #list{width:min(312px,92vw);max-height:min(330px,52vh);overflow:auto;background:var(--surface);border:1px solid var(--edge);border-radius:13px;padding:4px 14px;box-shadow:0 10px 30px #0007}
    article {padding:11px 0;overflow-wrap:anywhere}
    article+article{border-top:1px solid var(--edge)}
    strong{display:block;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
    small{display:block;color:var(--muted);font-size:12px;margin-top:3px}
    article div{display:flex;gap:6px;margin-top:8px}
    select{min-width:0;flex:1;background:var(--field);color:inherit;padding:7px}
    [hidden]{display:none!important}
  `
  const panel = document.createElement('section')
  const toggle = document.createElement('button')
  toggle.id = 'toggle'
  toggle.textContent = '↓  Download video  ▾'
  toggle.title = 'LinuxIDM'
  toggle.setAttribute('aria-expanded', 'false')
  const list = document.createElement('div')
  list.id = 'list'
  list.hidden = true
  panel.append(toggle, list)
  root.append(style, panel)

  // Match the desktop palette. No page or media URL is needed to read it.
  const palette = {
    mint: ['#5de4b7', '#067356'],
    ocean: ['#70bcff', '#125fba'],
    iris: ['#b69aff', '#6841c4'],
    rose: ['#ff97c7', '#ad2067'],
    wine: ['#630509', '#500307'],
    tropical: ['#ffb044', '#a44404'],
    teal: ['#60d6c9', '#006f69'],
    vintage: ['#e7bd8b', '#673e27'],
    amber: ['#ffbf62', '#925000'],
    lime: ['#b2e471', '#406c15'],
  }
  let player, timer, frame
  let pendingTheme = false
  async function updateTheme() {
    if (!player || pendingTheme) return
    pendingTheme = true
    try {
      const theme = await browserApi.runtime.sendMessage({ linuxidm: { cmd: 'appearance' } })
      const accent = theme?.accent === 'crimson' ? 'wine' : theme?.accent
      if (!theme?.ok || !Object.hasOwn(palette, accent)) return
      panel.classList.toggle('light', theme.light === true)
      panel.classList.toggle('garnet', accent === 'wine')
      panel.style.setProperty('--accent', palette[accent][theme.light ? 1 : 0])
      panel.style.setProperty('--on-accent', accent === 'wine' ? '#fff' : '')
    } catch {
      // Keep the last usable theme when the native host is offline.
    } finally {
      pendingTheme = false
    }
  }
  function hide() {
    clearTimeout(timer)
    cancelAnimationFrame(frame)
    player = null
    list.hidden = true
    toggle.setAttribute('aria-expanded', 'false')
    list.replaceChildren()
    host.remove()
  }
  function position() {
    if (!player?.isConnected || player.mediaKeys || document.fullscreenElement) return hide()
    const r = player.getBoundingClientRect()
    if (
      r.width < 155 ||
      r.height < 85 ||
      r.bottom < 44 ||
      r.right < 160 ||
      r.top >= innerHeight - 40 ||
      r.left >= innerWidth
    )
      return hide()
    host.style.setProperty(
      '--idm-x',
      Math.min(
        innerWidth - 8,
        Math.max(list.hidden ? 160 : Math.min(innerWidth - 8, 320), r.right - 10),
      ) + 'px',
      'important',
    )
    host.style.setProperty(
      '--idm-y',
      Math.max(
        6,
        Math.min(r.top + 10, innerHeight - (list.hidden ? 46 : Math.min(390, innerHeight * 0.52 + 60))),
      ) + 'px',
      'important',
    )
  }
  function reposition() {
    cancelAnimationFrame(frame)
    if (player) frame = requestAnimationFrame(position)
  }
  function hover(event) {
    if (!event.isTrusted) return
    const target = event.target.closest?.('.html5-video-player')?.querySelector('video') ?? event.target
    if (target === host || target === player) {
      clearTimeout(timer)
      return
    }
    if (target instanceof HTMLVideoElement && !target.mediaKeys && findVideos(target).length) {
      hide()
      player = target
      updateTheme()
      document.documentElement.append(host)
      position()
    } else if (player && list.hidden) {
      clearTimeout(timer)
      timer = setTimeout(hide, 350)
    }
  }
  function close(event) {
    if (event.key === 'Escape' || (event.type === 'pointerdown' && event.target !== host)) hide()
  }
  toggle.onclick = (event) => {
    if (!event.isTrusted || !player) return
    if (!list.hidden) return hide()
    const items = findVideos(player)
    if (!items.length) return hide()
    list.replaceChildren(...items.map(videoRow))
    list.hidden = false
    toggle.setAttribute('aria-expanded', 'true')
    position()
  }
  const listeners = {
    pointerover: hover,
    focusin: hover,
    focus: (event) => {
      if (event.target === window) updateTheme()
    },
    pointerdown: close,
    keydown: close,
    scroll: reposition,
    resize: reposition,
    fullscreenchange: hide,
    pagehide: hide,
  }
  browserApi.runtime.onMessage.addListener((message, sender, respond) => {
    if (sender.id !== browserApi.runtime.id) return
    if (message.cmd === 'overlayHost') respond(location.hostname)
    if (message.cmd === 'findVideos') respond(findVideos())
  })
  let active = false
  let revision = 0
  async function sync() {
    const current = ++revision
    const { enabled } = await overlaySettings(location.hostname)
    if (current !== revision || active === enabled) return
    active = enabled
    for (const [type, handler] of Object.entries(listeners)) {
      if (active) window.addEventListener(type, handler, true)
      else window.removeEventListener(type, handler, true)
    }
    if (!active) hide()
  }
  browserApi.storage.onChanged.addListener((changes, area) => {
    if (
      area === 'local' &&
      (changes.videoButton || changes.settings || changes['hideVideo:' + location.hostname])
    )
      sync()
  })
  sync()
})()
