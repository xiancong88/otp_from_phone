// Toolbar click, Alt+Shift+O, or the context menu on a text field: ask the helper for the current
// tab's code, then fill it. Rules from PROTOCOL.md section 8:
// - the origin comes from tab.url (top-level frame), never from the page;
// - a request is only sent in response to one of those explicit user actions, or, at addresses where
//   the user turned that on (automatic.js), when a code box shows up on the page they are looking at;
// - the extension holds no keys; the helper daemon and the phone do the crypto.
// activeTab grants access to the clicked tab only, so no host permissions are needed.
//
// Progress is shown in a small card on the page (closed shadow root, so page scripts can't read it),
// with the toolbar badge as a fallback where scripts can't run.
//
// Optional, per site (remember.js): where the phone has several accounts, the user can let the
// extension note the username on the login page; it is sent as a hint with the code request.

import { askHelper, describeError } from "./native.js";
import {
  automaticGivenUp, automaticHosts, declinedHosts, mayAskAutomatically, pauseAutomatic, setAutomatic, syncAutomatic,
} from "./automatic.js";
import { fillCode } from "./fill.js";
import { iconFor, markIconSent } from "./icon.js";
import {
  allowedSites, declinedSites, noteUsername, recentUsername, setDeclined, syncWatchers,
} from "./remember.js";

const SETUP_URL = chrome.runtime.getURL("setup.html");
const inFlight = new Set();

function badge(tabId, text, title, color = "#555") {
  const gone = () => {}; // the tab was closed meanwhile
  chrome.action.setBadgeBackgroundColor({ tabId, color }).catch(gone);
  chrome.action.setBadgeText({ tabId, text }).catch(gone);
  chrome.action.setTitle({ tabId, title: title || "Fill code from phone" }).catch(gone);
}

// Show `card` on the page, or in the badge if the page can't be scripted.
async function notify(tabId, card) {
  const colors = { pending: "#555", ok: "#137333", error: "#c5221f" };
  badge(tabId, { pending: "…", ok: "", error: "!" }[card.kind], `${card.title}. ${card.detail ?? ""}`, colors[card.kind]);
  if (card.kind === "error") setTimeout(() => badge(tabId, ""), 10000);
  try {
    await chrome.scripting.executeScript({ target: { tabId, frameIds: [0] }, func: renderCard, args: [card] });
  } catch {
    // Not scriptable (navigated away, or a browser page): the badge and tooltip carry the message.
  }
}

/** Take the card and badge away again. */
async function dismiss(tabId) {
  badge(tabId, "");
  await chrome.scripting
    .executeScript({ target: { tabId, frameIds: [0] }, func: () => window.__otpFromPhoneCard?.remove() })
    .catch(() => {}); // the tab is closed, or on another site
}

/** How clearly the tab shows a code box at `origin`: 2 clearly, 1 perhaps, 0 no (or not that site any more). */
async function codeBoxIn(tabId, origin) {
  const target = { tabId, frameIds: [0] };
  try {
    await chrome.scripting.executeScript({ target, files: ["boxes.js"] });
    const [{ result }] = await chrome.scripting.executeScript({
      target,
      func: (expected) => {
        const box = location.origin === expected && globalThis.__otpFromPhoneBoxes?.find(6);
        return box ? (box.sure ? 2 : 1) : 0;
      },
      args: [origin],
    });
    return result ?? 0;
  } catch {
    return 0;
  }
}

/**
 * True once the user has walked away from the request made in this tab: the tab is closed, or its code
 * box has been gone for a few seconds (they typed the code by hand, or left). Not at once, as a page
 * being reloaded has none for a moment. False if `answered` is aborted first.
 */
async function walkedAway(tabId, origin, answered) {
  const CHECK_EVERY_MS = 1000;
  const GONE_AFTER = 4;
  const before = await codeBoxIn(tabId, origin);
  for (let gone = 0; gone < GONE_AFTER; ) {
    await new Promise((r) => setTimeout(r, CHECK_EVERY_MS));
    if (answered.aborted) return false;
    if (!(await chrome.tabs.get(tabId).catch(() => null))) return true;
    gone = (await codeBoxIn(tabId, origin)) < before ? gone + 1 : 0;
  }
  return true;
}

function openSetup() {
  chrome.tabs.create({ url: SETUP_URL });
}

/** The phone's answers after which it isn't asked again without a click: someone or nobody said no. */
const PAUSE_AFTER = ["denied", "timeout", "locked_out", "no_match"];

/**
 * `pointedAt`: the user right-clicked the box to fill, so there is nothing to guess.
 * `automatic`: a code box showed up (auto.js); nobody clicked.
 */
async function fillFromPhone(tab, { pointedAt = false, automatic = false } = {}) {
  let url;
  try {
    url = new URL(tab.url);
  } catch {
    url = null;
  }
  if (url?.protocol !== "https:") {
    await notify(tab.id, {
      kind: "error",
      title: "Only works on secure sites",
      detail: "Codes are only sent to pages that start with https://.",
    });
    return;
  }
  const site = url.host;
  if (inFlight.has(tab.id)) {
    await notify(tab.id, { kind: "pending", title: "Still waiting for your phone", detail: `Approve the request for ${site}.` });
    return;
  }

  inFlight.add(tab.id);
  const answered = new AbortController();
  const failed = async (reply) => {
    const pause = automatic && PAUSE_AFTER.includes(reply.code);
    if (pause) await pauseAutomatic(site, true);
    await fail(tab.id, reply, { automatic, pause });
  };
  try {
    if (!automatic) await pauseAutomatic(site, false);
    await notify(tab.id, { kind: "pending", title: "Contacting your phone…", detail: site });
    // A quick status check first: it starts the helper if needed and catches setup problems early.
    const status = await askHelper({ cmd: "status" });
    if (status.event === "error") return await failed(status);
    if (status.state === "not_paired" || status.state === "pairing") return await failed({ code: "not_paired" });
    await notify(tab.id, {
      kind: "pending",
      title: status.state === "connected" ? "Check your phone" : "Connecting to your phone…",
      detail: `Tap the notification and approve the code for ${site}.`,
    });

    const username = await recentUsername(url.host);
    const icon = await iconFor(url.href);
    const giveUp = new AbortController();
    walkedAway(tab.id, url.origin, answered.signal).then((left) => left && giveUp.abort());
    const request = { cmd: "get_code", origin: url.origin, ...(username && { username }), ...(icon && { icon }) };
    const r = await askHelper(request, giveUp.signal);
    answered.abort();
    if (r.code === "given_up") {
      if (automatic) await automaticGivenUp(site);
      return await dismiss(tab.id);
    }
    if (automatic && r.event === "code") await pauseAutomatic(site, false);
    // The phone keeps the icon only when you approve (so it belongs to one of your accounts).
    if (icon && r.event === "code") await markIconSent(url.href);
    if (r.event !== "code") return await failed(r);

    const target = { tabId: tab.id, frameIds: [0] };
    await chrome.scripting.executeScript({ target, files: ["boxes.js"] });
    const [{ result: { result, sure } }] = await chrome.scripting.executeScript({
      target,
      func: fillCode,
      args: [url.origin, r.code, pointedAt],
    });
    const account = r.label ? ` for ${r.label}` : "";
    if (result === "navigated") {
      await notify(tab.id, {
        kind: "error",
        title: "Not filled: the page changed",
        detail: "You left the site before the code arrived. Click again on the code page.",
      });
    } else if (result === "filled") {
      await notify(tab.id, {
        kind: "ok",
        title: "Code filled",
        detail: `Code${account} entered.`,
        validUntil: r.valid_until,
        offer: (sure && (await automaticOffer(url))) || (await rememberOffer(r)),
      });
    } else {
      await notify(tab.id, {
        kind: "ok",
        title: "Here's your code",
        detail: `No code box found on this page. Copy the code${account} and paste it in.`,
        code: r.code,
        validUntil: r.valid_until,
      });
    }
  } catch (e) {
    // executeScript fails if the tab navigated away (activeTab is revoked on navigation).
    await notify(tab.id, { kind: "error", title: "Couldn't fill the code", detail: e.message });
  } finally {
    answered.abort();
    inFlight.delete(tab.id);
  }
}

/** Offer to ask the phone without a click at this address, once. Only where auto.js would see the box. */
async function automaticOffer(url) {
  if (url.port || (await automaticHosts()).includes(url.host) || (await declinedHosts()).includes(url.host)) return undefined;
  return {
    text: `Next time, let your phone ask by itself as soon as ${url.host} shows the code box? You still approve every code.`,
    yes: "Ask automatically",
    message: { type: "automatic-offer" },
  };
}

/** Offer "remember which account" only where the phone has several accounts, once per site. */
async function rememberOffer(reply) {
  const site = reply.site;
  if (!reply.multiple_accounts || !site) return undefined;
  if ((await allowedSites()).includes(site) || (await declinedSites()).includes(site)) return undefined;
  return {
    text:
      `Your phone has more than one account for ${site}. Let the extension note the username ` +
      `you sign in with here, so the matching code is picked automatically? Only the username, nothing else.`,
    yes: "Match by username",
    message: { type: "remember-offer", site },
  };
}

/** `automatic`: nobody clicked, so don't open tabs. `pause`: it won't ask by itself here for now. */
async function fail(tabId, reply, { automatic = false, pause = false } = {}) {
  const { title, detail, setup } = describeError(reply);
  if (setup && !automatic) openSetup();
  const more = pause
    ? " Your phone won't be asked automatically here until you click the extension's icon."
    : setup && !automatic
      ? " Setup help is open in a new tab."
      : "";
  await notify(tabId, { kind: "error", title, detail: detail + more });
}

// Runs inside the page: the status card. Self-contained. Re-rendering updates the same card.
// card = { kind: "pending" | "ok" | "error", title, detail?, code?, validUntil? (unix ms), offer? }
// offer = { text, yes: the accepting button, message: sent back with `accept` added }
function renderCard(card) {
  let host = window.__otpFromPhoneCard; // an isolated-world global: page scripts can't see it
  if (!host?.isConnected) {
    host = document.createElement("otp_from_phone-card");
    const root = host.attachShadow({ mode: "closed" });
    root.innerHTML = `
      <style>
        :host { all: initial; position: fixed; top: 16px; right: 16px; z-index: 2147483647; }
        .card {
          --bg: #fff; --fg: #1f1f1f; --muted: #5f6368; --line: #dadce0; --chip: #f1f3f4;
          --ok: #137333; --err: #c5221f; --accent: #1a73e8;
          box-sizing: border-box; width: min(360px, calc(100vw - 32px));
          display: grid; grid-template-columns: 28px 1fr 24px; gap: 4px 12px; align-items: start;
          padding: 14px 14px 14px 16px; border-radius: 12px; border: 1px solid var(--line);
          background: var(--bg); color: var(--fg); box-shadow: 0 6px 24px rgba(0,0,0,.18);
          font: 14px/1.4 system-ui, -apple-system, "Segoe UI", Roboto, sans-serif;
          animation: in .18s ease-out;
        }
        @media (prefers-color-scheme: dark) {
          .card { --bg: #202124; --fg: #e8eaed; --muted: #9aa0a6; --line: #3c4043; --chip: #303134;
                  --ok: #81c995; --err: #f28b82; --accent: #8ab4f8; }
        }
        @keyframes in { from { opacity: 0; transform: translateY(-6px); } }
        @keyframes spin { to { transform: rotate(360deg); } }
        @media (prefers-reduced-motion: reduce) { .card, .spinner { animation: none !important; } }
        .icon { width: 24px; height: 24px; grid-row: span 2; display: grid; place-items: center; }
        .spinner { width: 18px; height: 18px; border: 2.5px solid var(--line); border-top-color: var(--accent);
                   border-radius: 50%; animation: spin .8s linear infinite; }
        .ok { color: var(--ok); } .error { color: var(--err); }
        .title { font-weight: 600; }
        .detail { grid-column: 2; color: var(--muted); }
        .close { all: unset; cursor: pointer; width: 24px; height: 24px; border-radius: 6px; display: grid;
                 place-items: center; color: var(--muted); font-size: 18px; line-height: 1; }
        .close:hover, .close:focus-visible { background: var(--chip); color: var(--fg); }
        .coderow { grid-column: 2 / 4; display: flex; gap: 8px; align-items: center; margin-top: 6px; }
        .code { flex: 1; font: 600 22px/1 ui-monospace, "Cascadia Mono", Consolas, monospace; letter-spacing: 3px;
                padding: 8px 10px; border-radius: 8px; background: var(--chip); user-select: all; }
        .copy { all: unset; cursor: pointer; padding: 8px 12px; border-radius: 8px; font-weight: 600;
                background: var(--accent); color: var(--bg); }
        .copy:focus-visible, .close:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
        .timer { grid-column: 2 / 4; color: var(--muted); font-size: 12px; }
        .offer { grid-column: 2 / 4; margin-top: 8px; padding-top: 10px; border-top: 1px solid var(--line); }
        .offer p { margin: 0 0 8px; }
        .offer .row { display: flex; gap: 8px; justify-content: flex-end; }
        .offer button { all: unset; cursor: pointer; padding: 6px 12px; border-radius: 8px; font-weight: 600; }
        .offer .yes { background: var(--accent); color: var(--bg); }
        .offer .no { color: var(--accent); }
        .offer button:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
        [hidden] { display: none !important; }
      </style>
      <div class="card" role="status" aria-live="polite">
        <div class="icon"></div>
        <div class="title"></div>
        <button class="close" title="Dismiss" aria-label="Dismiss">×</button>
        <div class="detail"></div>
        <div class="coderow" hidden><span class="code"></span><button class="copy">Copy</button></div>
        <div class="timer" hidden></div>
        <div class="offer" hidden>
          <p></p>
          <div class="row"><button class="no">No thanks</button><button class="yes"></button></div>
        </div>
      </div>`;
    const $ = (s) => root.querySelector(s);
    host.ui = { $, root };
    $(".close").addEventListener("click", () => host.remove());
    $(".copy").addEventListener("click", async () => {
      try {
        await navigator.clipboard.writeText(host.code);
        $(".copy").textContent = "Copied";
      } catch {
        getSelection().selectAllChildren($(".code")); // let the user press Ctrl+C
        $(".copy").textContent = "Press Ctrl+C";
      }
    });
    const answer = (accept) => {
      chrome.runtime.sendMessage({ ...host.offer.message, accept });
      $(".offer").hidden = true;
      if (!accept) host.hideTimer = setTimeout(() => host.remove(), 1500);
    };
    $(".offer .yes").addEventListener("click", () => answer(true));
    $(".offer .no").addEventListener("click", () => answer(false));
    document.documentElement.appendChild(host);
    window.__otpFromPhoneCard = host;
  }

  const { $ } = host.ui;
  clearTimeout(host.hideTimer);
  clearInterval(host.tick);
  const icon = $(".icon");
  icon.className = `icon ${card.kind}`;
  icon.innerHTML =
    card.kind === "pending"
      ? '<div class="spinner"></div>'
      : card.kind === "ok"
        ? '<svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><path d="m7.5 12.5 3 3 6-6.5"/></svg>'
        : '<svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round"><circle cx="12" cy="12" r="10"/><path d="M12 7v6M12 16.5v.5"/></svg>';
  $(".title").textContent = card.title;
  $(".detail").textContent = card.detail ?? "";
  $(".detail").hidden = !card.detail;

  host.code = card.code ?? "";
  $(".coderow").hidden = !card.code;
  $(".code").textContent = host.code;
  $(".copy").textContent = "Copy";

  const timer = $(".timer");
  timer.hidden = !card.validUntil;
  if (card.validUntil) {
    const until = card.validUntil < 1e12 ? card.validUntil * 1000 : card.validUntil; // tolerate seconds
    const update = () => {
      const left = Math.round((until - Date.now()) / 1000);
      if (left > 0) {
        timer.textContent = `Valid for ${left} s`;
      } else {
        timer.textContent = "This code has expired. Click the extension again for a new one.";
        clearInterval(host.tick);
      }
    };
    update();
    host.tick = setInterval(update, 1000);
  }

  host.offer = card.offer;
  $(".offer").hidden = !card.offer;
  if (card.offer) {
    $(".offer p").textContent = card.offer.text;
    $(".offer .yes").textContent = card.offer.yes;
  }

  // Waiting stays up; a filled code goes quickly; a code to copy, an offer or an error stays longer.
  const ms = card.kind === "pending" ? 0 : card.code || card.offer ? 60000 : card.kind === "ok" ? 4000 : 12000;
  if (ms) host.hideTimer = setTimeout(() => host.remove(), ms);
}

chrome.action.onClicked.addListener((tab) => fillFromPhone(tab));

/** auto.js saw a code box in `tab`. */
async function codeBoxAppeared(tab) {
  const { protocol, host } = new URL(tab.url);
  if (protocol !== "https:" || !tab.active || !(await mayAskAutomatically(host)) || inFlight.has(tab.id)) return;
  await fillFromPhone(tab, { automatic: true });
}

/** Chrome's permission prompt needs a click on an extension page. */
function openPermissionPage(query) {
  chrome.windows.create({
    url: chrome.runtime.getURL(`remember.html?${new URLSearchParams(query)}`),
    type: "popup",
    width: 480,
    height: 560, // both questions fit without scrolling to the buttons
  });
}

chrome.runtime.onMessage.addListener((msg, sender) => {
  if (sender.id !== chrome.runtime.id || !sender.tab?.url) return;
  if (msg.type === "code-box" && sender.frameId === 0) {
    codeBoxAppeared(sender.tab);
  } else if (msg.type === "automatic-offer" && sender.frameId === 0) {
    const { host } = new URL(sender.tab.url); // from the tab, not the page's message
    if (msg.accept) openPermissionPage({ automatic: host });
    else setAutomatic(host, false);
  } else if (msg.type === "username" && typeof msg.value === "string") {
    // From watch.js, which only runs on allowed sites; noteUsername checks the site again.
    noteUsername(new URL(sender.tab.url).host, msg.value.slice(0, 200));
  } else if (msg.type === "remember-offer" && /^[a-z0-9.-]+$/.test(msg.site ?? "")) {
    // From the card's buttons.
    if (msg.accept) openPermissionPage({ site: msg.site });
    else setDeclined(msg.site, true);
  }
});

// Keep watch.js and auto.js registered on exactly the sites the user allowed each on.
const syncScripts = () => Promise.all([syncWatchers(), syncAutomatic()]);
chrome.permissions.onAdded.addListener(syncScripts);
chrome.permissions.onRemoved.addListener(syncScripts);
chrome.runtime.onStartup.addListener(syncScripts);

chrome.runtime.onInstalled.addListener(({ reason }) => {
  chrome.contextMenus.create({ id: "fill-otp", title: "Fill code from phone", contexts: ["editable"] });
  chrome.contextMenus.create({ id: "setup", title: "Setup and status", contexts: ["action"] });
  chrome.contextMenus.create({ id: "remembered", title: "Site settings…", contexts: ["action"] });
  if (reason === "install") openSetup();
  syncScripts();
});

chrome.contextMenus.onClicked.addListener((info, tab) => {
  if (info.menuItemId === "setup") return openSetup();
  if (info.menuItemId === "remembered") return chrome.tabs.create({ url: SETUP_URL + "#sites" });
  if (info.menuItemId !== "fill-otp" || !tab) return;
  if (info.frameId) {
    // The origin rule is about the top-level page; a field inside a frame is not filled.
    notify(tab.id, {
      kind: "error",
      title: "Can't fill this box",
      detail: "It's inside an embedded frame. Click into a code box on the main page instead.",
    });
    return;
  }
  fillFromPhone(tab, { pointedAt: true });
});
