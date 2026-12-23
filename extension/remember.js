// "Remember which account you sign in with" (optional, per site).
//
// Offered only for sites where the phone has several accounts. If the user agrees, Chrome grants
// access to that one site and watch.js runs there: it notes the username typed on the login form,
// so a later code request (often on a page that doesn't show the username) can tell the phone
// which account to offer. Usernames stay in session memory for 15 minutes; passwords are never read.

const WATCH_ID = "watch-usernames";
const FRESH_MS = 15 * 60 * 1000;

/** The match pattern for a registrable domain and all its subdomains. */
export const patternFor = (site) => `https://*.${site}/*`;

const siteOfPattern = (p) => p.match(/^https:\/\/\*\.([^/*]+)\/\*$/)?.[1];

/** Sites the user has allowed (from Chrome's granted permissions, the source of truth). */
export async function allowedSites() {
  const { origins = [] } = await chrome.permissions.getAll();
  return origins.map(siteOfPattern).filter(Boolean);
}

/** `site` covers `host` (exact, or a subdomain of it). */
export const covers = (site, host) => host === site || host.endsWith("." + site);

export async function declinedSites() {
  const { declined = [] } = await chrome.storage.local.get("declined");
  return declined;
}

export async function setDeclined(site, on) {
  const list = new Set(await declinedSites());
  on ? list.add(site) : list.delete(site);
  await chrome.storage.local.set({ declined: [...list] });
}

/** Run watch.js exactly on the allowed sites. Call whenever permissions change. */
export async function syncWatchers() {
  const sites = await allowedSites();
  const existing = await chrome.scripting.getRegisteredContentScripts({ ids: [WATCH_ID] });
  if (!sites.length) {
    if (existing.length) await chrome.scripting.unregisterContentScripts({ ids: [WATCH_ID] });
    return;
  }
  const script = { id: WATCH_ID, matches: sites.map(patternFor), js: ["watch.js"], runAt: "document_idle" };
  if (existing.length) await chrome.scripting.updateContentScripts([script]);
  else await chrome.scripting.registerContentScripts([script]);
}

/** Store the username watch.js saw on `host`, if `host` belongs to an allowed site. */
export async function noteUsername(host, username) {
  const site = (await allowedSites()).find((s) => covers(s, host));
  if (!site) return;
  const { usernames = {} } = await chrome.storage.session.get("usernames");
  usernames[site] = { username, at: Date.now() };
  await chrome.storage.session.set({ usernames });
}

/** The username recently seen on the site `host` belongs to, if any. */
export async function recentUsername(host) {
  const { usernames = {} } = await chrome.storage.session.get("usernames");
  const site = Object.keys(usernames).find((s) => covers(s, host));
  const seen = site && usernames[site];
  return seen && Date.now() - seen.at < FRESH_MS ? seen.username : undefined;
}

export async function forgetUsernames(site) {
  const { usernames = {} } = await chrome.storage.session.get("usernames");
  delete usernames[site];
  await chrome.storage.session.set({ usernames });
}
