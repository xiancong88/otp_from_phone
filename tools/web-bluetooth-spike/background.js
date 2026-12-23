// Web Bluetooth is not available in MV3 service workers, so the BLE code lives in
// panel.html (a normal extension page opened in a tab). The worker only opens it.
chrome.action.onClicked.addListener(() => {
  chrome.tabs.create({ url: chrome.runtime.getURL("panel.html") });
});
