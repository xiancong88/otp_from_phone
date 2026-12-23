// Explains one of the two per-site options and asks Chrome for access to that site:
//   ?site=example.com                match codes by username (remember.js)
//   ?automatic=accounts.example.com  ask the phone automatically (automatic.js)
import { originOf, setAutomatic } from "./automatic.js";
import { patternFor, setDeclined, syncWatchers } from "./remember.js";

const params = new URLSearchParams(location.search);
const automatic = params.has("automatic");
const site = params.get(automatic ? "automatic" : "site") ?? "";

document.getElementById(automatic ? "automatic" : "username").hidden = false;
document.querySelectorAll(".site").forEach((e) => (e.textContent = site));

async function answer(granted) {
  if (automatic) {
    await setAutomatic(site, granted);
  } else {
    await setDeclined(site, !granted);
    if (granted) await syncWatchers();
  }
  window.close();
}

// Needs this click (a user gesture), which is why this is a page and not the in-page card.
document.getElementById("yes").onclick = async () =>
  answer(await chrome.permissions.request({ origins: [automatic ? originOf(site) : patternFor(site)] }));
document.getElementById("no").onclick = () => answer(false);
