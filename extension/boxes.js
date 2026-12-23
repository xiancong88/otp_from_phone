// Finds the box on a page that wants the sign-in code. Loaded into pages as it is (a plain script, in
// the extension's own world, where page scripts can't see it), by both the filler (fill.js) and the
// watcher (auto.js), so they can't disagree about what a code box is.
//
// A wrong guess types the code into a search or promo box, so boxes are ranked by what the page calls
// them, and nothing convincing means no box. Being focused doesn't make a box the code box (sites
// focus their search box too): it only decides between equals.
//
// find(digits, pointedAt) -> null, or
//   field  the box
//   run    where a page has one box per digit: those boxes, else null
//   sure   the page clearly asks for an authenticator code here (enough to ask the phone unasked)
// `pointedAt`: the user right-clicked the focused box, so it is that one.

globalThis.__otpFromPhoneBoxes ??= (() => {
  const usable = (el) =>
    el instanceof HTMLInputElement &&
    !el.disabled && !el.readOnly &&
    ["text", "tel", "number", "password", ""].includes(el.type) &&
    el.getClientRects().length > 0;
  // "userOtpCode", "user-otp-code" -> "user otp code"
  const words = (...texts) =>
    texts.filter(Boolean).join(" ").replace(/['’]/g, "").replace(/([a-z0-9])([A-Z])/g, "$1 $2")
      .replace(/[\s_.:/()[\]-]+/g, " ").trim().toLowerCase();
  const surely = new RegExp(
    [
      "\\botp|otp\\b|totp|\\b2 ?fa|\\bmfa|\\btfa\\b|\\b(two|2) ?(factor|step)|\\bone ?time ?(code|pass|pin|token)",
      "\\b(verif\\w*|security|auth\\w*|log ?in|sign ?in|access|confirm\\w*) ?(code|pin|token)",
      "\\bauthenticator|\\bpasscode|\\b(6|six) ?digit",
    ].join("|"),
  );
  const maybe = /code\b|\b(token|pin|digits?|verif\w*)\b/;
  const somethingElse = new RegExp(
    "\\b(search|query|e ?mail|user\\w*|log ?in|phone|mobile|name|address|street|city|state|region|country|area|dial\\w*" +
      "|zip\\w*|postal|post ?code|pass|password|passwd|pwd|promo\\w*|coupon\\w*|voucher|discount|gift|referr\\w*|invit\\w*" +
      "|recovery|backup|captcha|card|cc|cvv|cvc|csc|amount|quantity|qty|birth\\w*|date|url|comment)\\b",
  );
  // A code from somewhere other than an authenticator: no use asking the phone for it.
  const elsewhere = /\b(e ?mail\w*|sms|text message|sent|recovery|backup|captcha|card|cc|cvv|cvc|csc)\b/;
  const ownWords = (el) => words(el.name, el.id, el.placeholder, el.getAttribute("aria-label"));
  const labelWords = (el) => words(...[...(el.labels ?? [])].map((l) => l.textContent));

  function find(digits, pointedAt = false) {
    const inputs = [...document.querySelectorAll("input")].filter(usable);
    const boxesWith = (el) => inputs.filter((b) => b.maxLength === 1 && b.form === el.form);
    const rank = (el) => {
      const autocomplete = (el.getAttribute("autocomplete") ?? "").toLowerCase();
      if (autocomplete.split(/\s+/).includes("one-time-code")) return 5;
      const [own, label] = [ownWords(el), labelWords(el)];
      // A long label is a sentence ("the code from the app on your phone"): its other words say little.
      // Sites put new-password on code boxes to keep password managers out.
      const other = somethingElse.test(
        words(own, label.split(" ").length <= 3 && label, autocomplete.replace(/(new|current)-password/, "")),
      ) || ["q", "s"].includes(el.name);
      if (surely.test(own) || surely.test(label)) return other ? 3 : 4;
      if (other) return 0;
      if (el.maxLength === 1 && boxesWith(el).length >= digits) return 4;
      if (maybe.test(own) || maybe.test(label)) return 2;
      const numeric = /numeric|decimal/.test(el.inputMode) || ["tel", "number"].includes(el.type);
      if (numeric && el.maxLength >= digits && el.maxLength <= 8) return 2;
      return el.type === "password" ? 0 : 1; // 1: no idea what it is
    };

    const focused = usable(document.activeElement) ? document.activeElement : null;
    const ranks = new Map(inputs.map((el) => [el, rank(el)]));
    const best = Math.max(0, ...ranks.values());
    const top = inputs.filter((el) => ranks.get(el) === best);
    let field = pointedAt ? focused : null;
    if (!field && best > 0 && top.includes(focused)) field = focused;
    if (!field && (best > 1 || (best === 1 && inputs.length === 1))) field = top[0];
    if (!field) return null;

    let run = null;
    if (field.maxLength === 1) {
      const boxes = boxesWith(field);
      const at = boxes.indexOf(field);
      const start = boxes.length - at >= digits ? at : 0;
      if (boxes.length >= digits) run = boxes.slice(start, start + digits);
    }
    const sure = ranks.get(field) >= 3 && !elsewhere.test(words(ownWords(field), labelWords(field)));
    return { field, run, sure };
  }

  return { find };
})();
