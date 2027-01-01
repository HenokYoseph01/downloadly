'use strict'

// Share the same defaults between the popup, page and native-message relay.
// Only explicit opt-outs are stored. Visiting a page never writes its host.
async function overlaySettings(hostname, mediaHost) {
  const storage = (globalThis.browser ?? chrome).storage.local
  const siteKey = 'hideVideo:' + hostname
  const prefs = await storage.get(['settings', 'videoButton', siteKey])
  const excluded = (prefs.settings?.excluded ?? []).some((domain) =>
    [hostname, mediaHost].some((host) => host === domain || host?.endsWith('.' + domain)),
  )
  const global = prefs.videoButton !== false
  const enabled = global && !excluded && !prefs[siteKey]
  return { global, enabled, excluded, siteKey }
}
