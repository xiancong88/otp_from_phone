import { automaticHosts, declinedHosts, originOf, setAutomatic } from "./automatic.js";
import { askHelper } from "./native.js";
import { allowedSites, declinedSites, forgetUsernames, patternFor, setDeclined, syncWatchers } from "./remember.js";

// Donation links shown at the bottom of this page, by the id of their button in setup.html.
const SUPPORT_LINKS = {
  bmc: "https://buymeacoffee.com/xiancong88g",
};

// Where people download the Windows helper: the latest GitHub release's installer.
const HELPER_DOWNLOAD = "https://github.com/xiancong88/otp_from_phone/releases/latest/download/OTP_from_phone_Setup.exe";
// Older helpers lack features this extension uses (and don't report a version at all).
const MIN_HELPER_VERSION = "0.5.0";
const PLAY_URL = "https://play.google.com/store/apps/details?id=com.otpfromphone.bluetooth";

/** -1, 0 or 1, comparing dotted version numbers ("0.10.0" > "0.9.2"). */
function compareVersions(a, b) {
  const pa = a.split(".").map(Number);
  const pb = b.split(".").map(Number);
  for (let i = 0; i < Math.max(pa.length, pb.length); i++) {
    const d = (pa[i] ?? 0) - (pb[i] ?? 0);
    if (d) return Math.sign(d);
  }
  return 0;
}

const MARKS = { ok: "✓", warn: "!", err: "✕", wait: "…" };

// state: ok | warn | err | wait. `info` is a list of paragraphs; `cmd` adds a copyable command.
function setStep(id, state, info, cmd) {
  const li = document.getElementById(id);
  li.className = state;
  li.querySelector(".mark").textContent = MARKS[state];
  const box = li.querySelector(".info");
  box.replaceChildren(
    ...[].concat(info).map((t) => Object.assign(document.createElement("p"), { textContent: t })),
  );
  if (cmd) {
    const row = document.createElement("div");
    row.className = "cmd";
    const code = Object.assign(document.createElement("code"), { textContent: cmd });
    const copy = Object.assign(document.createElement("button"), { textContent: "Copy" });
    copy.onclick = async () => {
      await navigator.clipboard.writeText(cmd);
      copy.textContent = "Copied";
      setTimeout(() => (copy.textContent = "Copy"), 1500);
    };
    row.append(code, copy);
    box.append(row);
  }
}

const SETUP_CMD = String.raw`.\otp_from_phone_helper.exe setup`;
let pollTimer;

const el = (tag, props = {}, ...children) => {
  const e = Object.assign(document.createElement(tag), props);
  e.append(...children);
  return e;
};

// Like setStep, with arbitrary content (buttons, the QR code).
function setStepNodes(id, state, nodes) {
  const li = document.getElementById(id);
  li.className = state;
  li.querySelector(".mark").textContent = MARKS[state];
  li.querySelector(".info").replaceChildren(...nodes);
}

// ---- helper and phone app ----------------------------------------------------------------------

function downloadButton(label) {
  return el("a", { className: "button", href: HELPER_DOWNLOAD, target: "_blank", rel: "noopener" },
    el("button", { className: "primary", textContent: label, tabIndex: -1 }));
}

/** The helper isn't installed: offer the installer, and keep checking so the page moves on by itself. */
function showHelperMissing() {
  const dev = el("details", {},
    el("summary", { textContent: "Building it yourself?" }),
    el("p", { textContent: "Run this from the build folder (target\\release); it installs the helper and connects it to Chrome:" }),
    el("div", { className: "cmd" }, el("code", { textContent: SETUP_CMD })));
  setStepNodes("step-helper", "err", [
    el("p", { textContent: "A small program that lets Chrome talk to your phone over Bluetooth. Free, no admin rights needed." }),
    el("div", { className: "cmd" }, downloadButton("Download for Windows")),
    el("p", { textContent: "Open the downloaded file to install it. This page continues by itself." }),
    el("p", { className: "timer", textContent: "If Windows says it protected your PC: More info → Run anyway." }),
    dev,
  ]);
}

function showHelperOk(version) {
  if (!version || compareVersions(version, MIN_HELPER_VERSION) < 0) {
    setStepNodes("step-helper", "warn", [
      el("p", { textContent: `Installed, but this extension needs a newer helper (${MIN_HELPER_VERSION} or later).` }),
      el("div", { className: "cmd" }, downloadButton("Update the helper")),
    ]);
  } else {
    setStep("step-helper", "ok", "Installed and running.");
  }
}

function showPhoneApp(paired) {
  if (paired) return setStep("step-app", "ok", "Installed.");
  setStepNodes("step-app", "warn", [
    el("div", { className: "pairbox" },
      el("img", { className: "qr small", alt: "QR code for the app on Google Play", src: "play-qr.svg" }),
      el("ol", { className: "how" },
        el("li", { textContent: "Scan this with your Android phone's camera, or search Google Play for OTP from phone." }),
        el("li", { textContent: "Install and open the app, and allow what it asks for." }),
        el("li", { textContent: "Then pair it in the next step." }))),
    el("p", {}, el("a", { href: PLAY_URL, target: "_blank", rel: "noopener", textContent: "Open on Google Play" })),
  ]);
}

// ---- pairing --------------------------------------------------------------------------------
// The helper issues a one-time code and keeps trying to reach the phone; this page shows the code
// as a QR image and watches the helper's status until the phone has connected.

let offer = null; // { svg, name, expiresAt } while a code from this page is out
let countdown;
let pairedMessage = ""; // shown once after a successful pairing

async function startPairing() {
  setStepNodes("step-paired", "wait", [el("p", { textContent: "Getting a pairing code…" })]);
  const r = await askHelper({ cmd: "pair_begin" });
  if (r.event !== "pair_offer") {
    showNotPaired(r.message ?? r.code ?? "Couldn't start pairing.");
    return;
  }
  offer = { svg: r.svg, name: r.name, expiresAt: Date.now() + r.expires_in * 1000 };
  renderPairing();
  pollPairing();
}

function renderPairing() {
  const qr = el("img", {
    className: "qr",
    alt: "Pairing QR code",
    src: "data:image/svg+xml;charset=utf-8," + encodeURIComponent(offer.svg),
  });
  const how = el(
    "ol",
    { className: "how" },
    el("li", { textContent: "On your phone, open OTP from phone." }),
    el("li", { textContent: "Tap \"Pair with a computer (scan QR)\" and scan this code." }),
    el("li", { textContent: `Confirm pairing with "${offer.name}". This page finishes by itself.` }),
  );
  const timer = el("p", { className: "timer" });
  const cancel = el("button", { textContent: "Cancel" });
  cancel.onclick = async () => {
    await askHelper({ cmd: "pair_cancel" });
    stopPairing();
    check();
  };
  setStepNodes("step-paired", "wait", [el("div", { className: "pairbox" }, qr, how), timer, cancel]);
  const tick = () => {
    const left = Math.max(0, Math.round((offer.expiresAt - Date.now()) / 1000));
    timer.textContent = left ? `The code works for ${left} more seconds.` : "The code has expired.";
  };
  tick();
  clearInterval(countdown);
  countdown = setInterval(tick, 1000);
}

function stopPairing() {
  offer = null;
  clearInterval(countdown);
}

async function pollPairing() {
  clearTimeout(pollTimer);
  const r = await askHelper({ cmd: "status" });
  if (!offer) return; // cancelled meanwhile
  if (r.state === "pairing") {
    pollTimer = setTimeout(pollPairing, 1500);
    return;
  }
  if (r.state === "connecting" || r.state === "connected") pairedMessage = r.message;
  stopPairing();
  check();
}

function showNotPaired(message) {
  const pair = el("button", { className: "primary", textContent: "Pair a phone" });
  pair.onclick = startPairing;
  setStepNodes("step-paired", "err", [
    el("p", { textContent: message || "Not paired with a phone yet." }),
    el("p", { textContent: "You'll need the OTP from phone app on your phone." }),
    el("div", { className: "cmd" }, pair),
  ]);
}

function showPaired() {
  const forget = el("button", { textContent: "Forget this phone" });
  forget.onclick = async () => {
    if (!confirm("Forget your phone? This computer can't get codes until you pair again.")) return;
    forget.disabled = true;
    const r = await askHelper({ cmd: "unpair" });
    pairedMessage = "";
    if (r.event === "unpaired" && !r.told_phone) {
      alert("Removed from this computer. The phone wasn't reachable, so also remove this computer in the phone app.");
    }
    check();
  };
  setStepNodes("step-paired", "ok", [el("p", { textContent: pairedMessage || "Paired." }), el("div", { className: "cmd" }, forget)]);
}

/** `quiet`: a background re-check, which updates the steps without flashing "Checking…". */
async function check(quiet = false) {
  clearTimeout(pollTimer);
  if (!quiet) for (const id of ["step-helper", "step-app", "step-paired", "step-link"]) setStep(id, "wait", "Checking…");
  const r = await askHelper({ cmd: "status" });

  // A running daemon reports not_paired as a link state (the phone unpaired this computer).
  const notPaired = r.code === "not_paired" || r.state === "not_paired";
  if (r.code === "host_missing") {
    showHelperMissing();
    showPhoneApp(false);
    setStep("step-paired", "wait", "Waiting for step 1.");
    setStep("step-link", "wait", "Waiting for step 1.");
    pollTimer = setTimeout(() => check(true), 2000);
  } else if (notPaired) {
    showHelperOk(r.version);
    showPhoneApp(false);
    showNotPaired(r.message);
    setStep("step-link", "wait", "Waiting for step 3.");
  } else if (r.state === "pairing") {
    // A code is out, but not from this page (another tab, or this page was reloaded).
    showHelperOk(r.version);
    showPhoneApp(false);
    const again = el("button", { className: "primary", textContent: "Show a new code" });
    again.onclick = startPairing;
    setStepNodes("step-paired", "wait", [
      el("p", { textContent: "A pairing code is already waiting, maybe in another tab." }),
      el("div", { className: "cmd" }, again),
    ]);
    setStep("step-link", "wait", "Waiting for step 3.");
  } else if (r.event === "error") {
    setStep("step-helper", "warn", [
      "The helper is installed but couldn't start.",
      r.message ?? r.code,
      "Its log is daemon.log in %APPDATA%\\otp_from_phone.",
    ]);
    setStep("step-app", "wait", "Unknown until the helper starts.");
    setStep("step-paired", "wait", "Unknown until the helper starts.");
    setStep("step-link", "wait", "Unknown until the helper starts.");
  } else {
    showHelperOk(r.version);
    showPhoneApp(true);
    showPaired();
    if (r.state === "connected") {
      setStep("step-link", "ok", "Connected. Clicks reach your phone in about a second.");
    } else if (r.state === "connecting") {
      setStep("step-link", "wait", "Connecting to your phone…");
      pollTimer = setTimeout(() => check(true), 2000);
    } else {
      setStep("step-link", "warn", [
        "Can't reach your phone right now.",
        "Open the phone app and make sure Bluetooth is on. It keeps retrying in the background.",
      ]);
      pollTimer = setTimeout(() => check(true), 5000);
    }
  }

  const { isOnToolbar } = await chrome.action.getUserSettings();
  setStep(
    "step-pin",
    isOnToolbar ? "ok" : "warn",
    isOnToolbar
      ? "Pinned."
      : "Optional but handy: click the puzzle-piece icon next to the address bar, then the pin next to OTP from phone.",
  );
  document.getElementById("checked").textContent = `Last checked ${new Date().toLocaleTimeString()}`;
}

async function showShortcut() {
  const cmd = (await chrome.commands.getAll()).find((c) => c.name === "_execute_action");
  const el = document.getElementById("shortcut");
  if (cmd?.shortcut) {
    el.replaceChildren(
      ...cmd.shortcut.split("+").flatMap((k, i) => [
        ...(i ? ["+"] : []),
        Object.assign(document.createElement("kbd"), { textContent: k }),
      ]),
    );
  } else {
    const link = Object.assign(document.createElement("a"), { href: "#", textContent: "set a keyboard shortcut" });
    link.onclick = (e) => {
      e.preventDefault();
      chrome.tabs.create({ url: "chrome://extensions/shortcuts" });
    };
    el.replaceChildren(link);
  }
}

function showSupport() {
  let any = false;
  for (const [id, url] of Object.entries(SUPPORT_LINKS)) {
    if (!url) continue;
    const a = document.getElementById(id);
    a.href = url;
    a.hidden = false;
    any = true;
  }
  document.getElementById("support").hidden = !any;
}

// While a pairing code is on screen, re-checking would replace it: just refresh the pairing state.
const refresh = () => (offer ? pollPairing() : check());
// ---- site settings ---------------------------------------------------------------------------

/** Fill the list `id` with rows of [site, state, button label, action]. */
function showSites(id, rows) {
  const items = rows.map(([site, state, label, action]) => {
    const b = el("button", { textContent: label });
    b.onclick = async () => {
      b.disabled = true;
      await action();
      showSiteSettings();
    };
    return el("li", {}, el("span", { className: "name", textContent: site }), el("span", { className: "state", textContent: state }), b);
  });
  if (!items.length) items.push(el("li", {}, el("span", { className: "state", textContent: "No sites yet." })));
  document.getElementById(id).replaceChildren(...items);
}

async function showSiteSettings() {
  const on = await automaticHosts();
  showSites("automaticList", [
    ...on.map((host) => [host, "Asks automatically", "Turn off", async () => {
      await setAutomatic(host, false);
      await chrome.permissions.remove({ origins: [originOf(host)] });
    }]),
    ...(await declinedHosts()).map((host) => [host, "Off", "Turn on", async () => {
      // This click is the user gesture Chrome's permission prompt needs.
      if (await chrome.permissions.request({ origins: [originOf(host)] })) await setAutomatic(host, true);
    }]),
  ]);

  const allowed = await allowedSites();
  const declined = (await declinedSites()).filter((s) => !allowed.includes(s));
  showSites("rememberedList", [
    ...allowed.map((site) => [site, "Matching by username", "Stop", async () => {
      await chrome.permissions.remove({ origins: [patternFor(site)] });
      await forgetUsernames(site);
      await setDeclined(site, true);
      await syncWatchers();
    }]),
    ...declined.map((site) => [site, "Off", "Turn on", async () => {
      if (await chrome.permissions.request({ origins: [patternFor(site)] })) {
        await setDeclined(site, false);
        await syncWatchers();
      }
    }]),
  ]);
  if (location.hash === "#sites") document.getElementById("sites").scrollIntoView();
}

document.getElementById("recheck").onclick = refresh;
document.addEventListener("visibilitychange", () => document.visibilityState === "visible" && refresh());
showShortcut();
showSupport();
showSiteSettings();
check();
