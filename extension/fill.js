// Puts the code into the page. `fillCode` runs inside the page (top frame) and must stay
// self-contained: executeScript serialises it.
//
// Which box: a wrong guess types the code into a search or promo box, so boxes are ranked by what the
// page calls them, and with nothing convincing the code is only shown, to copy. Being focused doesn't
// make a box the code box (sites focus their search box too): it only decides between equals. The
// exception is `pointedAt`: the user right-clicked that very box.
//
// Returns "filled", "none" (no code box) or "navigated" (the tab is on another site by now).

export function fillCode(expectedOrigin, code, pointedAt) {
  if (location.origin !== expectedOrigin) return "navigated";

  const usable = (el) =>
    el instanceof HTMLInputElement &&
    !el.disabled && !el.readOnly &&
    ["text", "tel", "number", "password", ""].includes(el.type) &&
    el.getClientRects().length > 0;
  const setValue = (el, v) => {
    // The native setter, so frameworks that track the value (React etc.) see the change.
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(el, v);
    el.dispatchEvent(new Event("input", { bubbles: true }));
    el.dispatchEvent(new Event("change", { bubbles: true }));
  };

  const inputs = [...document.querySelectorAll("input")].filter(usable);
  const boxesWith = (el) => inputs.filter((b) => b.maxLength === 1 && b.form === el.form);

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

  const rank = (el) => {
    const autocomplete = (el.getAttribute("autocomplete") ?? "").toLowerCase();
    if (autocomplete.split(/\s+/).includes("one-time-code")) return 5;
    const own = words(el.name, el.id, el.placeholder, el.getAttribute("aria-label"));
    const label = words(...[...(el.labels ?? [])].map((l) => l.textContent));
    // A long label is a sentence ("the code from the app on your phone"): its other words say little.
    // Sites put new-password on code boxes to keep password managers out.
    const other = somethingElse.test(
      words(own, label.split(" ").length <= 3 && label, autocomplete.replace(/(new|current)-password/, "")),
    ) || ["q", "s"].includes(el.name);
    if (surely.test(own) || surely.test(label)) return other ? 3 : 4;
    if (other) return 0;
    if (el.maxLength === 1 && boxesWith(el).length >= code.length) return 4;
    if (maybe.test(own) || maybe.test(label)) return 2;
    const digits = /numeric|decimal/.test(el.inputMode) || ["tel", "number"].includes(el.type);
    if (digits && el.maxLength >= code.length && el.maxLength <= 8) return 2;
    return el.type === "password" ? 0 : 1; // 1: no idea what it is
  };

  const focused = usable(document.activeElement) ? document.activeElement : null;
  let field = pointedAt ? focused : null;
  if (!field) {
    const ranks = new Map(inputs.map((el) => [el, rank(el)]));
    const best = Math.max(0, ...ranks.values());
    const top = inputs.filter((el) => ranks.get(el) === best);
    if (best > 0 && top.includes(focused)) field = focused;
    else if (best > 1 || (best === 1 && inputs.length === 1)) field = top[0];
  }
  if (!field) return "none";

  // One box per digit: spread the code over the run of single-character boxes.
  if (field.maxLength === 1) {
    const boxes = boxesWith(field);
    if (boxes.length >= code.length) {
      const at = boxes.indexOf(field);
      const start = boxes.length - at >= code.length ? at : 0;
      [...code].forEach((d, i) => setValue(boxes[start + i], d));
      boxes[start + code.length - 1].focus();
      return "filled";
    }
  }
  setValue(field, code);
  field.focus();
  return "filled";
}
