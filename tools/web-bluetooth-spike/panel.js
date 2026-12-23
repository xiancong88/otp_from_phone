const SERVICE = "7d2a0001-5a1b-4c3e-9f10-0a1b2c3d4e5f";
const CHAR = "7d2a0002-5a1b-4c3e-9f10-0a1b2c3d4e5f";

const logEl = document.getElementById("log");
const log = (msg) => {
  logEl.textContent += `[${new Date().toISOString().slice(11, 23)}] ${msg}\n`;
  logEl.scrollTop = logEl.scrollHeight;
};

let device = null;
let characteristic = null;
let requestSentAt = 0;

async function connect(dev) {
  device = dev;
  device.addEventListener("gattserverdisconnected", () => log("gattserverdisconnected"));
  const t0 = performance.now();
  const server = await dev.gatt.connect();
  const svc = await server.getPrimaryService(SERVICE);
  characteristic = await svc.getCharacteristic(CHAR);
  characteristic.addEventListener("characteristicvaluechanged", (e) => {
    const code = new TextDecoder().decode(e.target.value);
    log(`reply "${code}" ${Math.round(performance.now() - requestSentAt)} ms after request`);
  });
  await characteristic.startNotifications();
  log(`connected to "${dev.name}" in ${Math.round(performance.now() - t0)} ms`);
}

async function run(label, fn) {
  try { await fn(); } catch (e) { log(`${label} failed: ${e.name}: ${e.message}`); }
}

document.getElementById("pair").onclick = () => run("pair", async () => {
  const dev = await navigator.bluetooth.requestDevice({ filters: [{ services: [SERVICE] }] });
  await connect(dev);
});

document.getElementById("reconnect").onclick = () => run("reconnect", async () => {
  if (!navigator.bluetooth.getDevices) { log("getDevices() not available in this Chrome"); return; }
  const devs = await navigator.bluetooth.getDevices();
  log(`getDevices() returned ${devs.length} device(s)`);
  if (!devs.length) return;
  await connect(devs[0]);
});

document.getElementById("disconnect").onclick = () => {
  if (device?.gatt?.connected) device.gatt.disconnect();
};

document.getElementById("request").onclick = () => run("request", async () => {
  if (!characteristic || !device?.gatt?.connected) { log("not connected"); return; }
  const domain = document.getElementById("domain").value;
  requestSentAt = performance.now();
  await characteristic.writeValueWithResponse(new TextEncoder().encode(domain));
  log(`wrote "${domain}" (write acked in ${Math.round(performance.now() - requestSentAt)} ms)`);
});
