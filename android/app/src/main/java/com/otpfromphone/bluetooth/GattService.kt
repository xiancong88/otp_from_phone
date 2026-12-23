package com.otpfromphone.bluetooth

import android.annotation.SuppressLint
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.bluetooth.*
import android.bluetooth.le.AdvertiseCallback
import android.bluetooth.le.AdvertiseData
import android.bluetooth.le.AdvertiseSettings
import android.bluetooth.le.BluetoothLeAdvertiser
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.graphics.drawable.Icon
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.ParcelUuid
import android.os.SystemClock
import androidx.core.content.ContextCompat
import uniffi.otp_from_phone_ffi.DenyReason
import uniffi.otp_from_phone_ffi.Output
import uniffi.otp_from_phone_ffi.Phone
import uniffi.otp_from_phone_ffi.PhoneEvent
import uniffi.otp_from_phone_ffi.totpCode
import java.util.ArrayDeque
import java.util.UUID

/**
 * Milestone 1: foreground service holding the GATT server.
 *
 *   REQ (write)  -> Phone.onPacket()  (all framing, Noise and CBOR live in the Rust crate)
 *   RSP (notify) <- packets the engine asks us to send
 *
 * get_code raises ApprovalRequested -> high-priority notification -> tap -> ApproveActivity ->
 * account choice + BiometricPrompt (which unlocks the account's secret) -> approve()/deny(). The
 * TOTP code is computed here at release time.
 */
@SuppressLint("MissingPermission")
class GattService : Service() {

    companion object {
        val SERVICE_UUID: UUID = UUID.fromString("7d2a0001-5a1b-4c3e-9f10-0a1b2c3d4e5f")
        val REQ_UUID: UUID = UUID.fromString("7d2a0002-5a1b-4c3e-9f10-0a1b2c3d4e5f")
        val RSP_UUID: UUID = UUID.fromString("7d2a0003-5a1b-4c3e-9f10-0a1b2c3d4e5f")
        val CCCD_UUID: UUID = UUID.fromString("00002902-0000-1000-8000-00805f9b34fb")

        const val FG_ID = 1
        /** Approval notifications use REQUEST_NOTIF_BASE + request id, clear of the foreground one. */
        const val REQUEST_NOTIF_BASE = 1000
        const val CH_FOREGROUND = "foreground"
        const val CH_APPROVAL = "approval"
        const val EXTRA_ID = "request_id"
        const val EXTRA_ORIGIN = "origin"
        /** Username seen on the site's login page, if the extension was allowed to watch it. A hint only. */
        const val EXTRA_USERNAME = "username"
        const val APPROVAL_TIMEOUT_MS = 60_000L
        /** Don't release a code with less than this left in its period (PROTOCOL.md section 6). */
        const val MIN_VALIDITY_MS = 2_000L
        const val NO_ACCOUNTS_NOTIF = 2
        const val PAIRING_WINDOW_MS = 120_000L

        @Volatile var instance: GattService? = null
    }

    private val main = Handler(Looper.getMainLooper())
    private lateinit var phone: Phone
    private var gattServer: BluetoothGattServer? = null
    private var advertiser: BluetoothLeAdvertiser? = null
    private var rsp: BluetoothGattCharacteristic? = null
    @Volatile private var central: BluetoothDevice? = null

    private val sendQueue = ArrayDeque<ByteArray>()
    private var sending = false
    private val requestedAt = HashMap<Long, Long>()
    /** Site icons that came with pending requests, kept if the request is approved. */
    private val requestIcons = HashMap<Long, ByteArray>()

    /** How the link is doing, for the colour of the status dot in the app. */
    enum class Health { STARTING, READY, CONNECTED, PROBLEM }

    /** One line for the ongoing notification and the app's status card. */
    @Volatile var status = "Starting…"
        private set
    @Volatile var health = Health.STARTING
        private set

    /** Bluetooth can be switched off and on while we run: tear down and rebuild the server with it. */
    private val btReceiver = object : BroadcastReceiver() {
        override fun onReceive(ctx: Context, intent: Intent) {
            when (intent.getIntExtra(BluetoothAdapter.EXTRA_STATE, BluetoothAdapter.ERROR)) {
                BluetoothAdapter.STATE_ON -> if (gattServer == null) {
                    UiLog.d("Bluetooth turned on: starting the GATT server")
                    startServer()
                }
                BluetoothAdapter.STATE_TURNING_OFF, BluetoothAdapter.STATE_OFF -> if (gattServer != null) {
                    UiLog.d("Bluetooth turned off: stopping the GATT server")
                    stopServer()
                }
            }
        }
    }

    // ---- lifecycle -----------------------------------------------------------------------

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        instance = this
        phone = Phone(Vault.privateKey(this), Vault.pairedHelpers(this), "0.3")
        UiLog.d("phone key ${Vault.fingerprint(phone.publicKey())}; ${Vault.pairedHelpers(this).size} paired laptop(s)")
        val nm = getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(
            NotificationChannel(CH_FOREGROUND, "Connection", NotificationManager.IMPORTANCE_LOW)
        )
        nm.createNotificationChannel(
            NotificationChannel(CH_APPROVAL, "Code requests", NotificationManager.IMPORTANCE_HIGH)
        )
        ContextCompat.registerReceiver(
            this, btReceiver, IntentFilter(BluetoothAdapter.ACTION_STATE_CHANGED), ContextCompat.RECEIVER_NOT_EXPORTED,
        )
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        startForeground(FG_ID, foregroundNotification(status), ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
        if (gattServer == null) startServer()
        return START_STICKY
    }

    override fun onDestroy() {
        instance = null
        unregisterReceiver(btReceiver)
        stopServer(updateStatus = false) // the service is going away: no notification to update
        super.onDestroy()
    }

    private fun foregroundNotification(text: String): Notification {
        val open = PendingIntent.getActivity(
            this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE,
        )
        return Notification.Builder(this, CH_FOREGROUND)
            .setSmallIcon(R.drawable.ic_stat_otp)
            .setContentTitle(getString(R.string.app_name))
            .setContentText(text)
            .setContentIntent(open)
            .setOngoing(true)
            .build()
    }

    private fun setStatus(text: String, health: Health) {
        if (text == status && health == this.health) return
        status = text
        this.health = health
        getSystemService(NotificationManager::class.java).notify(FG_ID, foregroundNotification(text))
        UiLog.d("status: $text")
    }

    // ---- GATT server ---------------------------------------------------------------------

    private fun startServer() {
        val mgr = getSystemService(BluetoothManager::class.java)
        val adapter = mgr.adapter
        if (!adapter.isEnabled) { setStatus("Bluetooth is off. Turn it on to receive code requests.", Health.PROBLEM); return }
        if (!adapter.isMultipleAdvertisementSupported) { setStatus("This phone can't act as a Bluetooth peripheral.", Health.PROBLEM); return }
        advertiser = adapter.bluetoothLeAdvertiser
        gattServer = mgr.openGattServer(this, serverCallback)

        val service = BluetoothGattService(SERVICE_UUID, BluetoothGattService.SERVICE_TYPE_PRIMARY)
        service.addCharacteristic(
            BluetoothGattCharacteristic(
                REQ_UUID,
                BluetoothGattCharacteristic.PROPERTY_WRITE,
                BluetoothGattCharacteristic.PERMISSION_WRITE,
            )
        )
        val rspChar = BluetoothGattCharacteristic(
            RSP_UUID,
            BluetoothGattCharacteristic.PROPERTY_NOTIFY,
            BluetoothGattCharacteristic.PERMISSION_READ,
        )
        rspChar.addDescriptor(
            BluetoothGattDescriptor(
                CCCD_UUID,
                BluetoothGattDescriptor.PERMISSION_READ or BluetoothGattDescriptor.PERMISSION_WRITE,
            )
        )
        service.addCharacteristic(rspChar)
        rsp = rspChar
        gattServer!!.addService(service) // advertising starts in onServiceAdded
    }

    private fun stopServer(updateStatus: Boolean = true) {
        advertiser?.let { a -> runCatching { a.stopAdvertising(advertiseCallback) } } // throws if BT is already off
        advertiser = null
        gattServer?.close()
        gattServer = null
        rsp = null
        central = null
        phone.reset()
        synchronized(sendQueue) { sendQueue.clear(); sending = false }
        main.post { cancelAllApprovals() }
        if (updateStatus) setStatus("Bluetooth is off. Turn it on to receive code requests.", Health.PROBLEM)
    }

    private fun startAdvertising() {
        val settings = AdvertiseSettings.Builder()
            .setAdvertiseMode(AdvertiseSettings.ADVERTISE_MODE_LOW_LATENCY)
            .setTxPowerLevel(AdvertiseSettings.ADVERTISE_TX_POWER_HIGH)
            .setConnectable(true)
            .setTimeout(0)
            .build()
        // Service UUID only: no name, no identity (PROTOCOL.md section 3).
        val data = AdvertiseData.Builder()
            .setIncludeDeviceName(false)
            .addServiceUuid(ParcelUuid(SERVICE_UUID))
            .build()
        advertiser?.startAdvertising(settings, data, advertiseCallback)
    }

    private val advertiseCallback = object : AdvertiseCallback() {
        override fun onStartSuccess(settingsInEffect: AdvertiseSettings) {
            UiLog.d("Advertising started")
            if (central == null) setStatus("Ready. Waiting for your computer.", Health.READY)
        }

        override fun onStartFailure(errorCode: Int) {
            // Already started is expected: we re-advertise on every connect and disconnect.
            if (errorCode == AdvertiseCallback.ADVERTISE_FAILED_ALREADY_STARTED) return
            UiLog.d("Advertising failed, code $errorCode")
            setStatus("Bluetooth advertising failed (code $errorCode).", Health.PROBLEM)
        }
    }

    private val serverCallback = object : BluetoothGattServerCallback() {
        override fun onServiceAdded(status: Int, service: BluetoothGattService) {
            UiLog.d("Service added (status $status)")
            if (status == BluetoothGatt.GATT_SUCCESS) startAdvertising()
        }

        override fun onConnectionStateChange(device: BluetoothDevice, status: Int, newState: Int) {
            if (newState == BluetoothProfile.STATE_CONNECTED) {
                central = device
                UiLog.d("CONNECTED ${device.address} (gatt status $status)")
                // Connecting ends (legacy) advertising. Keep advertising anyway, so a half-dead
                // link (see dropLink) can never hide the phone from the computer's next attempt.
                startAdvertising()
            } else {
                UiLog.d("DISCONNECTED ${device.address} (gatt status $status; 8=timeout, 19=peer terminated, 22=local host terminated, 133=error)")
                central = null
                phone.reset()
                setStatus("Ready. Waiting for your computer.", Health.READY)
                synchronized(sendQueue) { sendQueue.clear(); sending = false }
                main.post { cancelAllApprovals() }
                startAdvertising() // some stacks stop advertising on connect
            }
        }

        override fun onMtuChanged(device: BluetoothDevice, mtu: Int) {
            UiLog.d("MTU = $mtu")
            phone.setMtu(mtu.toUInt())
        }

        override fun onDescriptorWriteRequest(
            device: BluetoothDevice, requestId: Int, descriptor: BluetoothGattDescriptor,
            preparedWrite: Boolean, responseNeeded: Boolean, offset: Int, value: ByteArray,
        ) {
            if (responseNeeded) {
                gattServer?.sendResponse(device, requestId, BluetoothGatt.GATT_SUCCESS, offset, value)
            }
            // The computer subscribes at the start of every session. If the previous session never
            // got a DISCONNECTED (Windows can reuse the link, e.g. right after pairing), start fresh
            // now; otherwise the new handshake is read against the old session's keys, fails, and
            // the computer only gets through after a timeout and retry.
            val hadSession = phone.isReady()
            central = device
            phone.reset()
            synchronized(sendQueue) { sendQueue.clear(); sending = false }
            if (hadSession) main.post { cancelAllApprovals() }
            UiLog.d("RSP notifications subscribed (new session)")
        }

        override fun onCharacteristicWriteRequest(
            device: BluetoothDevice, requestId: Int, ch: BluetoothGattCharacteristic,
            preparedWrite: Boolean, responseNeeded: Boolean, offset: Int, value: ByteArray,
        ) {
            val ok = ch.uuid == REQ_UUID && !preparedWrite && offset == 0
            if (responseNeeded) {
                gattServer?.sendResponse(
                    device, requestId,
                    if (ok) BluetoothGatt.GATT_SUCCESS else BluetoothGatt.GATT_WRITE_NOT_PERMITTED,
                    offset, null,
                )
            }
            if (ok) {
                // Whoever writes is the computer we talk to, even on a link we had given up on.
                if (central != device) central = device
                process(phone.onPacket(value))
            }
        }

        override fun onNotificationSent(device: BluetoothDevice, status: Int) {
            synchronized(sendQueue) { sending = false }
            pump()
        }
    }

    // ---- engine <-> BLE ------------------------------------------------------------------

    private fun process(out: Output) {
        out.send.forEach { enqueue(it) }
        out.events.forEach { onEvent(it) }
    }

    private fun onEvent(e: PhoneEvent) {
        when (e) {
            is PhoneEvent.SessionOpened -> {
                UiLog.d("Noise session opened")
                setStatus("Connected to your computer.", Health.CONNECTED)
            }
            is PhoneEvent.Hello -> UiLog.d("hello from helper ${e.app}")
            is PhoneEvent.UnknownHelperRejected -> UiLog.d("unknown helper rejected (silent)")
            is PhoneEvent.Unpaired -> {
                Vault.removeHelper(this, e.helper)
                UiLog.d("laptop ${Vault.fingerprint(e.helper)} unpaired and removed")
                dropLink()
            }
            is PhoneEvent.Paired -> {
                // Persist first: the engine already trusts this key for the rest of this process.
                Vault.addHelper(this, e.helper)
                main.removeCallbacks(pairingTimeout)
                UiLog.d("PAIRED with laptop ${Vault.fingerprint(e.helper)} (the laptop prints the same)")
            }
            is PhoneEvent.PairingAttemptFailed -> UiLog.d("pairing attempt failed; ${e.remaining} attempt(s) left")
            is PhoneEvent.PairingClosed -> {
                main.removeCallbacks(pairingTimeout)
                UiLog.d("pairing closed: ${e.reason}")
            }
            is PhoneEvent.ChannelError -> {
                UiLog.d("channel error: ${e.reason}; dropping connection")
                dropLink()
            }
            is PhoneEvent.ApprovalRequested -> {
                val id = e.id.toLong()
                UiLog.d("get_code #$id for ${e.origin}")
                main.post {
                    requestedAt[id] = SystemClock.elapsedRealtime()
                    e.icon?.let { requestIcons[id] = it }
                    if (runCatching { Accounts.all(this).isEmpty() }.getOrDefault(false)) {
                        // Nothing to approve: answer now, and point the user at adding an account.
                        deny(id, DenyReason.NO_MATCH)
                        showNoAccountsNotification()
                        return@post
                    }
                    showApprovalNotification(id, e.origin, e.username)
                    main.postDelayed({ if (requestedAt.containsKey(id)) deny(id, DenyReason.TIMEOUT) }, APPROVAL_TIMEOUT_MS)
                }
            }
        }
    }

    private fun enqueue(packet: ByteArray) {
        synchronized(sendQueue) { sendQueue.add(packet) }
        pump()
    }

    /** One notification in flight at a time; the next goes out from onNotificationSent. */
    private fun pump() {
        val server = gattServer ?: return
        val dev = central ?: return
        val ch = rsp ?: return
        val packet: ByteArray
        synchronized(sendQueue) {
            if (sending || sendQueue.isEmpty()) return
            packet = sendQueue.removeFirst()
            sending = true
        }
        val ok = if (Build.VERSION.SDK_INT >= 33) {
            server.notifyCharacteristicChanged(dev, ch, false, packet) == BluetoothStatusCodes.SUCCESS
        } else {
            @Suppress("DEPRECATION")
            run { ch.value = packet; server.notifyCharacteristicChanged(dev, ch, false) }
        }
        if (!ok) {
            synchronized(sendQueue) { sending = false }
            UiLog.d("notify failed")
        }
    }

    /**
     * End the current session ourselves. cancelConnection() often never produces a DISCONNECTED
     * callback for a connection the computer opened, so don't wait for one: forget the link now and
     * keep advertising, or the phone stays invisible and every later attempt fails.
     */
    private fun dropLink() {
        central?.let { gattServer?.cancelConnection(it) }
        central = null
        phone.reset()
        synchronized(sendQueue) { sendQueue.clear(); sending = false }
        main.post { cancelAllApprovals() }
        setStatus("Ready. Waiting for your computer.", Health.READY)
        startAdvertising()
    }

    // ---- pairing -------------------------------------------------------------------------

    private val pairingTimeout = Runnable {
        phone.cancelPairing()
        UiLog.d("pairing window expired (120 s); QR code is now useless")
    }

    /**
     * The user scanned a QR code and confirmed. Opens pairing mode for 120 s, accepting exactly one
     * handshake with that code's secret. Returns an error message, or null on success.
     */
    fun beginPairing(uri: String): String? {
        return try {
            phone.beginPairing(uri) // throws on a bad code, before anything is dropped
            dropLink() // pairing replaces any current session (pairing mode survives the reset)
            main.removeCallbacks(pairingTimeout)
            main.postDelayed(pairingTimeout, PAIRING_WINDOW_MS)
            UiLog.d("PAIRING MODE open for 120 s: the computer connects by itself within a few seconds")
            null
        } catch (e: Exception) {
            UiLog.d("could not start pairing: ${e.message}")
            e.message ?: "invalid pairing code"
        }
    }

    /** Re-read the paired list from the Vault (after "forget" in the UI). Also drops the session. */
    fun reloadPairedHelpers() {
        phone.setPairedHelpers(Vault.pairedHelpers(this))
        dropLink()
        UiLog.d("paired list reloaded: ${Vault.pairedHelpers(this).size} laptop(s)")
    }

    fun cancelPairing() {
        main.removeCallbacks(pairingTimeout)
        phone.cancelPairing()
        UiLog.d("pairing cancelled")
    }

    // ---- approval ------------------------------------------------------------------------

    private fun notifId(id: Long) = (REQUEST_NOTIF_BASE + id).toInt()

    private fun showApprovalNotification(id: Long, origin: String, username: String?) {
        val site = android.net.Uri.parse(origin).host ?: origin
        val intent = Intent(this, ApproveActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP)
            .putExtra(EXTRA_ID, id)
            .putExtra(EXTRA_ORIGIN, origin)
            .putExtra(EXTRA_USERNAME, username)
        val pi = PendingIntent.getActivity(
            this, notifId(id), intent, PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        // The action button and the body tap both just open the same activity: a broadcast
        // receiver is not allowed to show BiometricPrompt.
        val action = Notification.Action.Builder(
            Icon.createWithResource(this, R.drawable.ic_stat_otp), "Approve", pi,
        ).build()
        val nm = getSystemService(NotificationManager::class.java)
        val n = Notification.Builder(this, CH_APPROVAL)
            .setSmallIcon(R.drawable.ic_stat_otp)
            .setContentTitle("Sign-in code for $site")
            .setContentText("Tap to approve with your fingerprint.")
            .setVisibility(Notification.VISIBILITY_PUBLIC)
            .setContentIntent(pi)
            .addAction(action)
            .setFullScreenIntent(pi, true) // experiment: probably ignored for non-call/alarm apps
            .setAutoCancel(true)
            .setTimeoutAfter(APPROVAL_TIMEOUT_MS)
            .build()
        nm.notify(notifId(id), n)
        wakeScreen()
        // The app is on screen: open the approval right away (the notification stays as a fallback).
        // Otherwise Android decides: full-screen when locked, a heads-up notification when in use.
        if (App.inForeground) {
            UiLog.d("app is open: showing the approval directly")
            startActivity(intent)
        }
        val fsi = if (Build.VERSION.SDK_INT >= 34) nm.canUseFullScreenIntent().toString() else "n/a (<14)"
        UiLog.d("notification posted; canUseFullScreenIntent=$fsi")
    }

    /**
     * Screen off: turn it on for a few seconds so the request shows on the lock screen (the approval
     * screen keeps it on from there). Without this, on Samsung's Always On Display a tap on the
     * notification only previews it, and the phone needs a double tap to wake first.
     */
    private fun wakeScreen() {
        val pm = getSystemService(android.os.PowerManager::class.java)
        if (pm.isInteractive) return
        @Suppress("DEPRECATION") // still the only way for a normal app to switch the screen on
        pm.newWakeLock(
            android.os.PowerManager.SCREEN_BRIGHT_WAKE_LOCK or android.os.PowerManager.ACQUIRE_CAUSES_WAKEUP,
            "otp_from_phone:code-request",
        ).acquire(5_000)
    }

    private fun cancelAllApprovals() {
        val nm = getSystemService(NotificationManager::class.java)
        requestedAt.keys.forEach { nm.cancel(notifId(it)) }
        requestedAt.clear()
        requestIcons.clear()
    }

    /**
     * Called by ApproveActivity once BiometricPrompt opened the account's secret (this copies it;
     * the caller wipes its own). The code is computed at release time; with under 2 s left in the
     * period it waits for the next one, so the code isn't stale on arrival.
     */
    /** Keep the icon that came with request `id` as `site`'s icon (called when it is approved). */
    fun keepIcon(id: Long, site: String) {
        requestIcons.remove(id)?.let { Icons.save(this, site, it) }
    }

    fun approve(id: Long, secret: ByteArray, account: Account, multipleOnSite: Boolean) {
        val s = secret.copyOf()
        val periodMs = account.period * 1000L
        val left = periodMs - System.currentTimeMillis() % periodMs
        val wait = if (left < MIN_VALIDITY_MS) left + 50 else 0L
        main.postDelayed({
            try {
                val t0 = requestedAt.remove(id)
                getSystemService(NotificationManager::class.java).cancel(notifId(id))
                val code = totpCode(
                    s, account.algorithm, account.digits.toUInt(), account.period.toUInt(),
                    System.currentTimeMillis().toULong(),
                )
                process(phone.approve(id.toULong(), code.code, code.validUntilMs, account.label, multipleOnSite))
                val dt = t0?.let { SystemClock.elapsedRealtime() - it }
                UiLog.d("code released for #$id: ${account.label} (${dt} ms after request)")
            } catch (e: Exception) {
                UiLog.d("approve #$id failed: ${e.message}")
            } finally {
                s.fill(0)
            }
        }, wait)
    }

    private fun showNoAccountsNotification() {
        val open = PendingIntent.getActivity(
            this, NO_ACCOUNTS_NOTIF, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE,
        )
        val n = Notification.Builder(this, CH_APPROVAL)
            .setSmallIcon(R.drawable.ic_stat_otp)
            .setContentTitle("No accounts on this phone yet")
            .setContentText("Tap to add one: scan the site's two-factor QR code.")
            .setContentIntent(open)
            .setAutoCancel(true)
            .build()
        getSystemService(NotificationManager::class.java).notify(NO_ACCOUNTS_NOTIF, n)
    }

    /** Declined, biometric failed/cancelled, locked out, or 60 s timeout. */
    fun deny(id: Long, reason: DenyReason) {
        main.post {
            requestIcons.remove(id)
            if (requestedAt.remove(id) == null) return@post
            getSystemService(NotificationManager::class.java).cancel(notifId(id))
            try {
                process(phone.deny(id.toULong(), reason))
                UiLog.d("denied #$id ($reason)")
            } catch (e: Exception) {
                UiLog.d("deny #$id failed: ${e.message}")
            }
        }
    }
}
