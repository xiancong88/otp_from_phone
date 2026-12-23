// The extension end to end, in a real browser, with a stand-in for the helper (fake-helper.cjs) that
// answers as the phone would: automatic requests, when they are not sent, and clicks.
//
//   npm install --no-save playwright-core && npx playwright-core install chromium
//   node --test tools/extension-tests/*.test.cjs
//
// Needs Chromium (branded Chrome no longer loads extensions from the command line), or $CHROME.
const { after, before, beforeEach, test } = require("node:test");
const assert = require("node:assert");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { chromium } = require("playwright-core");

const ID = "ihemlijhghgnifafjhodmflecfoaaplc"; // from the manifest's key
const ON = "login.example";
const OFF = "other.example";
const OTP = "<form><input id=otp name=otp autocomplete=one-time-code></form>";
const CODE = { event: "code", code: "123456", label: "Example (alice)", valid_until: Date.now() + 30000, site: ON };

const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "otp-extension-"));
const file = (name) => path.join(tmp, name);
let context, settings, worker, html;

before(async () => {
  // A copy that already has the site permission: nobody can click Chrome's prompt here.
  const extension = file("extension");
  fs.cpSync(path.join(__dirname, "../../extension"), extension, { recursive: true });
  const manifest = JSON.parse(fs.readFileSync(path.join(extension, "manifest.json")));
  manifest.host_permissions = [`https://${ON}/*`, `https://${OFF}/*`];
  fs.writeFileSync(path.join(extension, "manifest.json"), JSON.stringify(manifest));

  const helper = file("helper.sh");
  fs.writeFileSync(helper, `#!/bin/sh\nexec "${process.execPath}" "${path.join(__dirname, "fake-helper.cjs")}" "${tmp}"\n`, { mode: 0o755 });
  const host = { name: "com.otpfromphone.helper", description: "test", type: "stdio", path: helper, allowed_origins: [`chrome-extension://${ID}/`] };
  fs.mkdirSync(file("profile/NativeMessagingHosts"), { recursive: true });
  fs.writeFileSync(file("profile/NativeMessagingHosts/com.otpfromphone.helper.json"), JSON.stringify(host));

  const { CHROME } = process.env;
  context = await chromium.launchPersistentContext(file("profile"), {
    ...(CHROME ? { executablePath: CHROME } : { channel: "chromium" }),
    args: [`--disable-extensions-except=${extension}`, `--load-extension=${extension}`],
  });
  await context.route(/^https:/, (r) => r.fulfill({ contentType: "text/html", body: `<!doctype html><body>${html}` }));
  worker = context.serviceWorkers()[0] ?? (await context.waitForEvent("serviceworker"));
  settings = await context.newPage();
  await settings.goto(`chrome-extension://${ID}/setup.html`);
  await automatic("setAutomatic", ON, true);
});
after(async () => {
  await context?.close();
  fs.rmSync(tmp, { recursive: true, force: true });
});
beforeEach(async () => {
  answer(CODE);
  fs.writeFileSync(file("requests"), "");
  fs.writeFileSync(file("given-up"), "");
  await automatic("pauseAutomatic", ON, false);
});

/** Call a function of extension/automatic.js in the extension. */
const automatic = (name, ...args) =>
  settings.evaluate(async ([n, a]) => (await import("./automatic.js"))[n](...a), [name, args]);
const answer = (reply) => fs.writeFileSync(file("answer"), JSON.stringify(reply));
const requests = () => fs.readFileSync(file("requests"), "utf8").split("\n").filter(Boolean).map((l) => JSON.parse(l));
/** Requests taken back while the phone was asking. */
const givenUp = () => fs.readFileSync(file("given-up"), "utf8").split("\n").filter(Boolean).length;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function until(what, check) {
  for (let i = 0; i < 160; i++) {
    if (await check()) return;
    await sleep(50);
  }
  assert.fail(`timed out waiting for: ${what}`);
}

/** Open `body` at `host` in a tab for the length of `run`. */
async function visit(host, body, run) {
  html = body;
  const page = await context.newPage();
  try {
    await page.goto(`https://${host}/signin`);
    await run(page);
  } finally {
    await page.close();
  }
}

/** Long enough for a request that shouldn't be sent. */
async function assertNothingAsked() {
  await sleep(1200);
  assert.deepStrictEqual(requests(), []);
}

const filled = (page, value = "123456") => until(`${value} filled in`, async () => (await page.inputValue("#otp")) === value);

test("a code box asks the phone, once, and is filled", () =>
  visit(ON, OTP, async (page) => {
    await filled(page);
    // The site refuses the code and empties the box, without loading a new page.
    await page.evaluate(() => {
      document.getElementById("otp").value = "";
      document.body.append("Wrong code");
    });
    await sleep(800);
    assert.deepStrictEqual(requests().map((r) => r.origin), [`https://${ON}`]);
  }));

test("a code box that shows up later, by a class", () =>
  visit(ON, `<style>.off { display: none }</style><input name=password type=password><div id=step class=off>${OTP}</div>`, async (page) => {
    await assertNothingAsked();
    await page.evaluate(() => (document.getElementById("step").className = ""));
    await filled(page);
  }));

for (const [what, body] of [
  ["a sign-in page", "<input name=username><input name=password type=password>"],
  ["a promo code", "<input name=promo_code>"],
  ["just any code", "<label>Code <input name=code></label>"],
  ["a code from an email", "<label>Enter the 6-digit code we emailed you <input autocomplete=one-time-code></label>"],
  ["a recovery code", "<label>Two-factor recovery code <input name=recovery_otp></label>"],
  ["a code box already filled in", "<input name=otp value=99>"],
]) {
  test(`not for ${what}`, () => visit(ON, body, assertNothingAsked));
}

test("not at an address where it isn't turned on", () => visit(OFF, OTP, assertNothingAsked));

test("not for a tab in the background", async () => {
  html = OTP;
  const opened = context.waitForEvent("page");
  await worker.evaluate(() => chrome.tabs.create({ url: "about:blank", active: false }));
  const page = await opened;
  await page.goto(`https://${ON}/signin`);
  assert.ok(await page.isVisible("#otp"));
  await assertNothingAsked();
  await page.close();
});

for (const code of ["denied", "timeout"]) {
  test(`after "${code}" it stops asking, however often the page reloads`, async () => {
    answer({ event: "error", code });
    await visit(ON, OTP, async (page) => {
      await until("the first request", () => requests().length === 1);
      await until("the pause", async () => !(await automatic("mayAskAutomatically", ON)));
      for (let i = 0; i < 3; i++) await page.reload();
      await sleep(800);
      assert.strictEqual(requests().length, 1);
    });
  });
}

test("a click on the icon always asks, and ends the pause", async () => {
  await automatic("pauseAutomatic", ON, true);
  await visit(ON, OTP, async (page) => {
    await assertNothingAsked();
    await worker.evaluate(async (url) => {
      const [tab] = await chrome.tabs.query({ url });
      chrome.action.onClicked.dispatch(tab);
    }, `https://${ON}/*`);
    await filled(page);
    assert.ok(await automatic("mayAskAutomatically", ON));
  });
});

test("a phone out of reach doesn't count as a no", async () => {
  answer({ event: "error", code: "phone_unreachable" });
  await visit(ON, OTP, async (page) => {
    await until("the first request", () => requests().length === 1);
    answer(CODE);
    await sleep(300);
    await page.reload();
    await filled(page);
  });
});

test("closing the tab takes the request back; twice in a row counts as a no", async () => {
  answer(null); // the phone is asking
  for (const times of [1, 2]) {
    await visit(ON, OTP, () => until("the request", () => requests().length === times));
    await until("the request taken back", () => givenUp() === times);
    await until("it to be noted", async () => (await automatic("mayAskAutomatically", ON)) === (times < 2));
  }
});

test("typing the code by hand and moving on takes the request back, reloading doesn't", async () => {
  answer(null);
  await visit(ON, OTP, async (page) => {
    await until("the request", () => requests().length === 1);
    await page.reload();
    await sleep(5500);
    assert.strictEqual(givenUp(), 0);
    html = "<h1>Welcome back, alice</h1><input name=search>";
    await page.goto(`https://${ON}/home`);
    await until("the request taken back", () => givenUp() === 1);
    assert.strictEqual(requests().length, 1);
  });
});

test("turned off, it asks no more", async () => {
  await automatic("setAutomatic", ON, false);
  await visit(ON, OTP, assertNothingAsked);
  assert.deepStrictEqual(await automatic("declinedHosts"), [ON], "and isn't offered again");
  await automatic("setAutomatic", ON, true);
});
