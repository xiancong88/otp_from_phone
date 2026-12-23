// Talking to the helper, shared by the service worker and the setup page.

const HOST = "com.otpfromphone.helper";

// One request per native port. Chrome starts the shim, which relays to the daemon (and starts the
// daemon if needed). An open port also keeps the service worker alive while the user approves.
//
// `giveUp` (an AbortSignal): stop waiting. Closing the port takes the request back all the way to the
// phone, which stops asking the user. The reply is then the error "given_up".
export function askHelper(msg, giveUp) {
  return new Promise((resolve) => {
    const port = chrome.runtime.connectNative(HOST);
    let answered = false;
    giveUp?.addEventListener("abort", () => {
      if (answered) return;
      answered = true;
      port.disconnect();
      resolve({ event: "error", code: "given_up" });
    });
    port.onMessage.addListener((reply) => {
      answered = true;
      resolve(reply);
      port.disconnect();
    });
    port.onDisconnect.addListener(() => {
      if (answered) return;
      const why = chrome.runtime.lastError?.message ?? "";
      const missing = /not found|forbidden/i.test(why);
      resolve({ event: "error", code: missing ? "host_missing" : "helper_error", message: why || "helper exited" });
    });
    port.postMessage(msg);
  });
}

// What each error means to the person at the keyboard. `setup: true` errors are fixed on the
// laptop, so the setup page is opened for them.
const ERRORS = {
  host_missing: { title: "Helper app not installed", detail: "Finish setup on this computer.", setup: true },
  not_paired: { title: "No phone paired yet", detail: "Pair your phone on the setup page: it takes a minute.", setup: true },
  daemon_not_running: { title: "Helper couldn't start", detail: "Open setup to see what went wrong.", setup: true },
  phone_unreachable: { title: "Can't reach your phone", detail: "Make sure the app is open and Bluetooth is on, then try again." },
  link_lost: { title: "Lost the connection to your phone", detail: "Try again. It reconnects automatically." },
  no_match: { title: "No account for this site", detail: "Check the address bar first: scam sites use names that look similar. If the site is right, open the phone app and link its account: ⋮ next to it, then Link to a site." },
  denied: { title: "Request declined", detail: "It was declined on your phone." },
  timeout: { title: "No response from your phone", detail: "The request expired before it was approved. Try again." },
  busy: { title: "Already waiting for your phone", detail: "Approve or decline the request that's already on your phone." },
  locked_out: { title: "Fingerprint locked", detail: "Too many failed attempts. Unlock your phone with your PIN, then try again." },
};

export function describeError(reply) {
  return (
    ERRORS[reply.code] ?? {
      title: "Something went wrong",
      detail: reply.message ? `${reply.code}: ${reply.message}` : String(reply.code ?? "unknown error"),
    }
  );
}
