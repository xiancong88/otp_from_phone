import { patternFor, setDeclined, syncWatchers } from "./remember.js";

const site = new URLSearchParams(location.search).get("site") ?? "";
document.getElementById("site").textContent = site;
document.querySelectorAll(".site").forEach((e) => (e.textContent = site));

document.getElementById("yes").onclick = async () => {
  // Needs this click (a user gesture), which is why this is a page and not the in-page card.
  const granted = await chrome.permissions.request({ origins: [patternFor(site)] });
  await setDeclined(site, !granted);
  if (granted) await syncWatchers();
  window.close();
};

document.getElementById("no").onclick = async () => {
  await setDeclined(site, true);
  window.close();
};
