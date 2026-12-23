// Which box the code goes into (extension/boxes.js and fill.js), in a real browser.
// How to run: see automatic.test.cjs.
const { after, before, test } = require("node:test");
const assert = require("node:assert");
const path = require("node:path");
const { chromium } = require("playwright-core");

const ORIGIN = "https://site.example";
let browser, page, fillCode, html;

before(async () => {
  ({ fillCode } = await import("../../extension/fill.js"));
  const { CHROME } = process.env;
  browser = await chromium.launch(CHROME ? { executablePath: CHROME } : { channel: "chromium" });
  page = await browser.newPage();
  await page.route("**/*", (r) => r.fulfill({ contentType: "text/html", body: html }));
});
after(() => browser?.close());

/** Fill 123456 into a page made of `body`. The box with `data-focus` is focused first. */
async function fill(body, { pointedAt = false, origin = ORIGIN } = {}) {
  html = `<!doctype html><body>${body}`;
  await page.goto(ORIGIN);
  await page.evaluate(() => document.querySelector("[data-focus]")?.focus());
  await page.addScriptTag({ path: path.join(__dirname, "../../extension/boxes.js") });
  const { result } = await page.evaluate(`(${fillCode})(${JSON.stringify(origin)}, "123456", ${pointedAt})`);
  const filled = await page.evaluate(() =>
    Object.fromEntries([...document.querySelectorAll("input")].filter((i) => i.value).map((i) => [i.id, i.value])));
  return { result, filled };
}

const BOXES = (name) => [1, 2, 3, 4, 5, 6].map((i) => `<input id=d${i} name=${name}${i} maxlength=1>`).join("");
const SPLIT = { d1: "1", d2: "2", d3: "3", d4: "4", d5: "5", d6: "6" };

// [what, page, the box that must get the code (null: none)]
for (const [what, body, box] of [
  ["the standard code box beats a focused search box",
    "<input id=q name=q data-focus><input id=otp autocomplete=one-time-code>", "otp"],
  ["the standard code box beats a focused email box",
    "<input id=mail name=email data-focus><input id=otp autocomplete='section-a one-time-code'>", "otp"],
  ["a box named otp beats a focused box that says nothing",
    "<input id=x data-focus><input id=box name=userOtp>", "box"],
  ["a zip code box before the code box", "<input id=zip name=zipcode><input id=pin name=pin>", "pin"],
  ["a promo code box", "<input id=promo name=promo_code><input id=qty name=qty>", null],
  ["a promo code box, focused", "<input id=promo name=promoCode data-focus><input id=x>", null],
  ["a promo code box known only by its label", "<label>Promo code <input id=x name=f1></label><input id=y>", null],
  ["a search box, the only box, focused", "<input id=s name=search data-focus>", null],
  ["a phone country code", "<input id=cc name=countryCode data-focus><input id=t type=tel name=phone>", null],
  ["a card's security code", "<input id=cvv name=cvc autocomplete=cc-csc><input id=x>", null],
  ["a password box", "<input id=p type=password name=password data-focus>", null],
  ["a one-time password box", "<input id=p type=password name=oneTimePassword>", "p"],
  ["a code box that keeps password managers out", "<input id=c name=code autocomplete=new-password><input id=x>", "c"],
  ["a code box known only by its label",
    "<label for=a>Search</label><input id=a><label for=b>Enter the 6-digit code from the app on your phone</label><input id=b>", "b"],
  ["a box taking either kind of code", "<label>Two-factor code or recovery code <input id=c name=c1></label><input id=x>", "c"],
  ["the code box, not the recovery code box", "<input id=r name=recovery_code><input id=c name=app_code>", "c"],
  ["six digits, otherwise unnamed", "<input id=x><input id=n inputmode=numeric maxlength=6>", "n"],
  ["'otp' inside another word", "<input id=f name=footprint><input id=x>", null],
  ["of two code boxes, the focused one", "<input id=a name=code1><input id=b name=code2 data-focus>", "b"],
  ["an unnamed box, focused", "<input id=a><input id=b data-focus>", "b"],
  ["an unnamed box, the only one", "<input id=a>", "a"],
  ["unnamed boxes, none focused", "<input id=a><input id=b>", null],
  ["hidden and disabled code boxes", "<input id=a name=otp hidden><input id=b name=otp disabled><input id=c name=otp>", "c"],
]) {
  test(`${what} -> ${box ?? "nothing, show the code"}`, async () => {
    const want = box ? { result: "filled", filled: { [box]: "123456" } } : { result: "none", filled: {} };
    assert.deepStrictEqual(await fill(body), want);
  });
}

test("one box per digit", async () => {
  const want = { result: "filled", filled: SPLIT };
  assert.deepStrictEqual(await fill(BOXES("otp")), want);
  assert.deepStrictEqual(await fill(BOXES("x")), want, "whatever they are called");
  assert.deepStrictEqual(await fill("<input id=q name=search data-focus>" + BOXES("x")), want);
  assert.deepStrictEqual(await fill(BOXES("x").replace("id=d4", "id=d4 data-focus")), want, "from the first, not the focused one");
});

test("right-clicking a box fills that box, whatever it is called", async () => {
  const body = "<input id=q name=search data-focus><input id=otp autocomplete=one-time-code>";
  assert.deepStrictEqual(await fill(body, { pointedAt: true }), { result: "filled", filled: { q: "123456" } });
});

test("nothing is filled on another site", async () => {
  const r = await fill("<input id=otp autocomplete=one-time-code>", { origin: "https://other.example" });
  assert.deepStrictEqual(r, { result: "navigated", filled: {} });
});
