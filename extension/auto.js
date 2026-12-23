// Runs only on sites where the user turned on automatic requests (see automatic.js), after boxes.js.
// When the page they are looking at shows an authenticator code box, says so to the extension, once
// per page. It reads nothing else, and decides nothing: background.js checks whether to ask the phone.

(() => {
  if (globalThis.__otpFromPhoneAuto) return;
  globalThis.__otpFromPhoneAuto = true;

  const CHECK_EVERY_MS = 300;
  let scheduled;

  const check = () => {
    scheduled = undefined;
    // Not for a page in the background, e.g. one Chrome restored: nobody is signing in there.
    if (document.visibilityState !== "visible" || !document.hasFocus()) return;
    const box = globalThis.__otpFromPhoneBoxes.find(6);
    if (!box?.sure || box.field.value) return; // none, or the user is already typing
    observer.disconnect();
    ["focus", "visibilitychange"].forEach((e) => removeEventListener(e, later, true));
    try {
      chrome.runtime.sendMessage({ type: "code-box" }).catch(() => {});
    } catch {
      // The extension was updated since this page loaded: the toolbar icon still works.
    }
  };
  const later = () => (scheduled ??= setTimeout(check, CHECK_EVERY_MS));

  // Many sites show the code box without loading a page, some by only changing a class.
  const observer = new MutationObserver(later);
  observer.observe(document.documentElement, {
    childList: true,
    subtree: true,
    attributes: true,
    attributeFilter: ["class", "style", "hidden", "disabled", "type"],
  });
  ["focus", "visibilitychange"].forEach((e) => addEventListener(e, later, true));
  check();
})();
