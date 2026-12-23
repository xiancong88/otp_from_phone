// Puts the code into the page. `fillCode` runs inside the page (top frame) after boxes.js, which picks
// the box, and must stay self-contained: executeScript serialises it.
//
// Returns { result, sure }: "filled", "none" (no code box) or "navigated" (the tab is on another site
// by now), and whether the box was clearly a code box.

export function fillCode(expectedOrigin, code, pointedAt) {
  if (location.origin !== expectedOrigin) return { result: "navigated" };
  const setValue = (el, v) => {
    // The native setter, so frameworks that track the value (React etc.) see the change.
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(el, v);
    el.dispatchEvent(new Event("input", { bubbles: true }));
    el.dispatchEvent(new Event("change", { bubbles: true }));
  };

  const box = globalThis.__otpFromPhoneBoxes.find(code.length, pointedAt);
  if (!box) return { result: "none" };
  if (box.run) box.run.forEach((el, i) => setValue(el, code[i]));
  else setValue(box.field, code);
  (box.run?.at(-1) ?? box.field).focus();
  return { result: "filled", sure: box.sure };
}
