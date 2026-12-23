// The site's icon for the phone's account list, from Chrome's own favicon cache (the "favicon"
// permission): no request to the site or anyone else. Display only: the phone never uses it to
// decide anything, and it is not shown on the phone's "new site" warning.
//
// Sent at most once a month per host, small (48 px PNG, under 3 KB) so it fits in one request.

const SIZE = 48;
const MAX_BYTES = 2800;
const RESEND_MS = 30 * 24 * 3600 * 1000;
const KEY = "iconSent";

function faviconUrl(pageUrl, size) {
  const u = new URL(chrome.runtime.getURL("/_favicon/"));
  u.searchParams.set("pageUrl", pageUrl);
  u.searchParams.set("size", String(size));
  return u.toString();
}

async function fetchBitmap(pageUrl) {
  const res = await fetch(faviconUrl(pageUrl, 64));
  if (!res.ok) return null;
  return createImageBitmap(await res.blob());
}

/** Chrome serves a generic globe for pages it has no icon for: compare with a page that has none. */
async function pixels(bitmap) {
  const c = new OffscreenCanvas(16, 16);
  const g = c.getContext("2d");
  g.drawImage(bitmap, 0, 0, 16, 16);
  return g.getImageData(0, 0, 16, 16).data;
}

let globe;
async function isGeneric(bitmap) {
  globe ??= fetchBitmap("https://otp-from-phone-no-icon.invalid/").then((b) => b && pixels(b)).catch(() => null);
  const g = await globe;
  if (!g) return false;
  const p = await pixels(bitmap);
  return p.every((v, i) => Math.abs(v - g[i]) < 8);
}

async function png(bitmap, size) {
  const c = new OffscreenCanvas(size, size);
  c.getContext("2d").drawImage(bitmap, 0, 0, size, size);
  return new Uint8Array(await (await c.convertToBlob({ type: "image/png" })).arrayBuffer());
}

function base64(bytes) {
  let s = "";
  bytes.forEach((b) => (s += String.fromCharCode(b)));
  return btoa(s);
}

async function sentRecently(host) {
  const { [KEY]: sent = {} } = await chrome.storage.local.get(KEY);
  return Date.now() - (sent[host] ?? 0) < RESEND_MS;
}

/** The icon to send with a code request for this page, or undefined. Never throws. */
export async function iconFor(pageUrl) {
  try {
    const host = new URL(pageUrl).host;
    if (await sentRecently(host)) return undefined;
    const bitmap = await fetchBitmap(pageUrl);
    if (!bitmap || (await isGeneric(bitmap))) return undefined;
    for (const size of [SIZE, 32]) {
      const bytes = await png(bitmap, size);
      if (bytes.length <= MAX_BYTES) return base64(bytes);
    }
  } catch {
    // No icon is fine.
  }
  return undefined;
}

/** Call after the phone answered a request that carried an icon. */
export async function markIconSent(pageUrl) {
  try {
    const host = new URL(pageUrl).host;
    const { [KEY]: sent = {} } = await chrome.storage.local.get(KEY);
    sent[host] = Date.now();
    await chrome.storage.local.set({ [KEY]: sent });
  } catch {
    // Sent again next time.
  }
}
