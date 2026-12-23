// Stands in for otp_from_phone_helper in the extension's tests. Chrome starts it per request, with the
// folder to use: each get_code is appended to `requests` and gets the reply in `answer`, or none if
// that is null: the user hasn't answered. If Chrome closes the port meanwhile, `given-up` says so.
const fs = require("node:fs");
const path = require("node:path");

const dir = process.argv[2];
const chunks = [];
let waiting = false;
process.stdin.on("data", (chunk) => {
  chunks.push(chunk);
  const all = Buffer.concat(chunks);
  if (all.length < 4 || all.length < 4 + all.readUInt32LE(0)) return;
  const msg = JSON.parse(all.subarray(4, 4 + all.readUInt32LE(0)));
  let reply = { event: "link", state: "connected", message: "Connected to your phone.", version: "99.0.0" };
  if (msg.cmd === "get_code") {
    fs.appendFileSync(path.join(dir, "requests"), JSON.stringify(msg) + "\n");
    reply = JSON.parse(fs.readFileSync(path.join(dir, "answer")));
  }
  if (!reply) {
    waiting = true;
    return;
  }
  const body = Buffer.from(JSON.stringify(reply));
  const length = Buffer.alloc(4);
  length.writeUInt32LE(body.length);
  process.stdout.write(Buffer.concat([length, body]));
});
process.stdin.on("end", () => {
  if (waiting) fs.appendFileSync(path.join(dir, "given-up"), "1\n");
  process.exit(0);
});
