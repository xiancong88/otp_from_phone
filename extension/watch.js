// Runs only on sites where the user chose "remember which account I sign in with" (see remember.js).
// Notes the username or email typed into a login form, never a password, and hands it to the
// extension, which keeps it in memory for 15 minutes.

(() => {
  const isUsernameField = (el) =>
    el instanceof HTMLInputElement &&
    !["password", "hidden", "checkbox", "radio", "submit", "button"].includes(el.type) &&
    (el.type === "email" ||
      /\b(username|email)\b/i.test(el.autocomplete || "") ||
      /user|e-?mail|login|account|identifier/i.test(`${el.name} ${el.id}`));

  let last = "";
  const note = (el) => {
    const value = el.value.trim();
    if (value.length < 2 || value.length > 200 || value === last) return;
    last = value;
    chrome.runtime.sendMessage({ type: "username", value }).catch(() => {});
  };

  // Changed and left (also fires when clicking "Next"), Enter pressed, or the form submitted.
  document.addEventListener("change", (e) => isUsernameField(e.target) && note(e.target), true);
  document.addEventListener("keydown", (e) => e.key === "Enter" && isUsernameField(e.target) && note(e.target), true);
  document.addEventListener(
    "submit",
    (e) => e.target.querySelectorAll?.("input").forEach((el) => isUsernameField(el) && note(el)),
    true,
  );
})();
