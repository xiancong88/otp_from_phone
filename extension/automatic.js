// "Ask my phone automatically" (optional, per site address).
//
// Offered after a code was filled into a clear code box. If the user agrees, Chrome grants access to
// that one address and auto.js runs there: when a code box shows up, the phone is asked without a
// click. It is the exact address (accounts.example.com), not the whole domain: other people's pages
// may live elsewhere on it, and a page the user didn't choose must not be able to make the phone ask.
//
// If the phone says no, or nobody answers, it pauses there until the user clicks the icon again, so
// neither a mistake nor a page that keeps reloading can keep the phone buzzing. A request the user
// walked away from (closed the tab, typed the code by hand) counts as that the second time in a row.

const SCRIPT_ID = "watch-code-boxes";
const KEY = "automatic"; // storage.local: { on: [host], declined: [host] }
const PAUSED = "automaticPaused"; // storage.session: [host]
const GIVEN_UP = "automaticGivenUp"; // storage.session: [host], those whose last request was given up

export const originOf = (host) => `https://${host}/*`;

async function settings() {
  const { [KEY]: s = {} } = await chrome.storage.local.get(KEY);
  return { on: s.on ?? [], declined: s.declined ?? [] };
}

/** Addresses with automatic requests on. Chrome's permission counts too: it can be taken back there. */
export async function automaticHosts() {
  const { on } = await settings();
  const granted = await Promise.all(on.map((h) => chrome.permissions.contains({ origins: [originOf(h)] })));
  return on.filter((_, i) => granted[i]);
}

/** Addresses where the user said no, or turned it off: not offered again. */
export async function declinedHosts() {
  return (await settings()).declined;
}

export async function setAutomatic(host, on) {
  const s = await settings();
  const without = (list) => list.filter((h) => h !== host);
  await chrome.storage.local.set({
    [KEY]: on
      ? { on: [...without(s.on), host], declined: without(s.declined) }
      : { on: without(s.on), declined: [...without(s.declined), host] },
  });
  await syncAutomatic();
}

/** Run auto.js exactly on the addresses that have it on. Call whenever permissions change. */
export async function syncAutomatic() {
  const hosts = await automaticHosts();
  const existing = await chrome.scripting.getRegisteredContentScripts({ ids: [SCRIPT_ID] });
  if (!hosts.length) {
    if (existing.length) await chrome.scripting.unregisterContentScripts({ ids: [SCRIPT_ID] });
    return;
  }
  const script = { id: SCRIPT_ID, matches: hosts.map(originOf), js: ["boxes.js", "auto.js"], runAt: "document_idle" };
  if (existing.length) await chrome.scripting.updateContentScripts([script]);
  else await chrome.scripting.registerContentScripts([script]);
}

async function sessionHosts(key) {
  const { [key]: hosts = [] } = await chrome.storage.session.get(key);
  return hosts;
}

async function setSessionHost(key, host, on) {
  const others = (await sessionHosts(key)).filter((h) => h !== host);
  await chrome.storage.session.set({ [key]: on ? [...others, host] : others });
}

/** May the phone be asked for `host` without a click right now? */
export async function mayAskAutomatically(host) {
  return (await automaticHosts()).includes(host) && !(await sessionHosts(PAUSED)).includes(host);
}

/** Pause `host`, or start afresh there (after a click, or a code). */
export async function pauseAutomatic(host, paused) {
  await setSessionHost(PAUSED, host, paused);
  await setSessionHost(GIVEN_UP, host, false);
}

/** The user walked away from an automatic request for `host`. */
export async function automaticGivenUp(host) {
  if ((await sessionHosts(GIVEN_UP)).includes(host)) await pauseAutomatic(host, true);
  else await setSessionHost(GIVEN_UP, host, true);
}
