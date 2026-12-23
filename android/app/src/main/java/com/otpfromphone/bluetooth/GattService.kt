package com.otpfromphone.bluetooth

import android.annotation.SuppressLint
import android.app.AlarmManager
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
 * Several centrals can be connected at once: other paired computers, and anyone in range. Each has
 * its own [Link] and its own session in the engine, so none can disturb another's.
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
        /** After a computer's connection ends, stay quick to find for this long (see [advertiseMode]). */
        const val EXPECT_BACK_MS = 120_000L

        @Volatile var instance: GattService? = null
    }

    private val main = Handler(Looper.getMainLooper())
    private lateinit var phone: Phone
    private var gattServer: BluetoothGattServer? = null
    private var advertiser: BluetoothLeAdvertiser? = null
    private var rsp: BluetoothGattCharacteristic? = null

    /** One central's connection, and what is waiting to be sent to it. */
    private class Link(val device: BluetoothDevice) {
        val queue = ArrayDeque<ByteArray>()
        var sending = false
    }

    /** By Bluetooth address, which is also the engine's name for the connection. Its lock guards every link. */
    private val links = HashMap<String, Link>()

    /** Requests waiting for the user, and when they came in. Main thread only, like [requestIcons]. */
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
        getSystemService(AlarmManager::class.java).cancel(advertiseLess)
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
        advertisingMode = null
        gattServer?.close()
        gattServer = null
        rsp = null
        val open = synchronized(links) { links.keys.toList().also { links.clear() } }
        open.forEach { conn -> engine { phone.disconnected(conn) } }
        if (updateStatus) setStatus("Bluetooth is off. Turn it on to receive code requests.", Health.PROBLEM)
    }

    /** A computer may be about to (re)connect until then, by SystemClock.elapsedRealtime(). */
    @Volatile private var expectUntil = 0L
    /** The mode advertising was last started in, or null. */
    private var advertisingMode: Int? = null
    /** Computers connected at the last [showLinkStatus]. */
    @Volatile private var connected = 0
    private val advertiseLess = AlarmManager.OnAlarmListener { startAdvertising() }

    /**
     * How often to call out. The phone does this all day, mostly with no computer near, so by default
     * it is as rarely as Android offers, once a second: that still gets it found within a few seconds.
     * More often only while someone is likely waiting for it.
     */
    private fun advertiseMode() = when {
        phone.isPairing() -> AdvertiseSettings.ADVERTISE_MODE_LOW_LATENCY // 10 a second
        phone.connectedCount() == 0u && SystemClock.elapsedRealtime() < expectUntil ->
            AdvertiseSettings.ADVERTISE_MODE_BALANCED // 4 a second
        else -> AdvertiseSettings.ADVERTISE_MODE_LOW_POWER // 1 a second
    }

    /** A computer is likely to connect soon (one just lost its connection, or Bluetooth came on). */
    private fun expectComputer() {
        expectUntil = SystemClock.elapsedRealtime() + EXPECT_BACK_MS
        // Back to calling out rarely after that. An alarm, as timers stand still while the phone sleeps.
        getSystemService(AlarmManager::class.java)
            .set(AlarmManager.ELAPSED_REALTIME_WAKEUP, expectUntil, "otp_from_phone:advertise-less", advertiseLess, main)
    }

    /** Advertise, in the mode that fits now. Call whenever that may have changed; harmless to repeat. */
    @Synchronized
    private fun startAdvertising() {
        val advertiser = advertiser ?: return // Bluetooth is off
        val mode = advertiseMode()
        val settings = AdvertiseSettings.Builder()
            .setAdvertiseMode(mode)
            .setTxPowerLevel(AdvertiseSettings.ADVERTISE_TX_POWER_HIGH)
            .setConnectable(true)
            .setTimeout(0)
            .build()
        // Service UUID only: no name, no identity (PROTOCOL.md section 3).
        val data = AdvertiseData.Builder()
            .setIncludeDeviceName(false)
            .addServiceUuid(ParcelUuid(SERVICE_UUID))
            .build()
        // Both throw while Bluetooth is being switched off; btReceiver deals with that in a moment.
        runCatching {
            if (advertisingMode != null && advertisingMode != mode) advertiser.stopAdvertising(advertiseCallback)
            advertisingMode = mode
            advertiser.startAdvertising(settings, data, advertiseCallback)
        }.onFailure { UiLog.d("could not advertise: ${it.message}") }
    }

    private val advertiseCallback = object : AdvertiseCallback() {
        override fun onStartSuccess(settingsInEffect: AdvertiseSettings) {
            UiLog.d("Advertising started")
            showLinkStatus()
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
            if (status != BluetoothGatt.GATT_SUCCESS) return
            expectComputer()
            startAdvertising()
        }

        override fun onConnectionStateChange(device: BluetoothDevice, status: Int, newState: Int) {
            val conn = device.address
            // Either way, what we knew about this address belongs to an earlier connection.
            synchronized(links) { links.remove(conn) }
            engine { phone.disconnected(conn) }
            if (newState == BluetoothProfile.STATE_CONNECTED) {
                UiLog.d("CONNECTED $conn (gatt status $status)")
            } else {
                UiLog.d("DISCONNECTED $conn (gatt status $status; 8=timeout, 19=peer terminated, 22=local host terminated, 133=error)")
            }
            showLinkStatus()
            // Connecting ends (legacy) advertising. Keep advertising anyway: another computer may
            // want to connect, and a half-dead link (see dropLink) must not hide the phone.
            startAdvertising()
        }

        override fun onMtuChanged(device: BluetoothDevice, mtu: Int) {
            UiLog.d("MTU = $mtu")
            engine { phone.setMtu(device.address, mtu.toUInt()) }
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
            val conn = device.address
            synchronized(links) { links[conn] = Link(device) }
            engine { phone.restart(conn) }
            showLinkStatus()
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
                // Answer whoever writes, even on a link we had given up on.
                val conn = device.address
                synchronized(links) { links.getOrPut(conn) { Link(device) } }
                engine { phone.onPacket(conn, value) }
            }
        }

        override fun onNotificationSent(device: BluetoothDevice, status: Int) {
            synchronized(links) {
                links[device.address]?.let { it.sending = false; pump(it) }
            }
        }
    }

    // ---- engine <-> BLE ------------------------------------------------------------------

    /**
     * Make one engine call and act on its output. Queued under the lock the call was made in, so
     * packets leave in the order they were encrypted: the channel accepts no other.
     */
    private fun engine(call: () -> Output) {
        val out = synchronized(links) {
            call().also { o -> links[o.conn]?.let { it.queue.addAll(o.send); pump(it) } }
        }
        out.events.forEach { onEvent(out.conn, it) }
    }

    private fun onEvent(conn: String, e: PhoneEvent) {
        when (e) {
            is PhoneEvent.SessionOpened -> {
                UiLog.d("Noise session opened with ${Vault.fingerprint(e.helper)}")
                showLinkStatus()
                startAdvertising() // connected: less often will do
            }
            is PhoneEvent.Hello -> UiLog.d("hello from helper ${e.app}")
            is PhoneEvent.UnknownHelperRejected -> UiLog.d("unknown helper rejected (silent)")
            is PhoneEvent.Unpaired -> {
                Vault.removeHelper(this, e.helper)
                UiLog.d("laptop ${Vault.fingerprint(e.helper)} unpaired and removed")
                dropLink(conn)
            }
            is PhoneEvent.Paired -> {
                // Persist first: the engine already trusts this key for the rest of this process.
                Vault.addHelper(this, e.helper)
                main.removeCallbacks(pairingTimeout)
                startAdvertising()
                UiLog.d("PAIRED with laptop ${Vault.fingerprint(e.helper)} (the laptop prints the same)")
            }
            is PhoneEvent.PairingAttemptFailed -> UiLog.d("pairing attempt failed; ${e.remaining} attempt(s) left")
            is PhoneEvent.PairingClosed -> {
                main.removeCallbacks(pairingTimeout)
                startAdvertising()
                UiLog.d("pairing closed: ${e.reason}")
            }
            is PhoneEvent.ChannelError -> {
                UiLog.d("channel error: ${e.reason}; dropping connection")
                dropLink(conn)
            }
            is PhoneEvent.RequestCancelled -> main.post {
                UiLog.d("get_code #${e.id} cancelled: the computer gave it up, or its connection is gone")
                closeRequest(e.id.toLong())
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
                    main.postDelayed({ deny(id, DenyReason.TIMEOUT) }, APPROVAL_TIMEOUT_MS)
                }
            }
        }
    }

    /** One notification in flight at a time per link; the next goes out from onNotificationSent. Call with [links] locked. */
    private fun pump(link: Link) {
        val server = gattServer ?: return
        val ch = rsp ?: return
        if (link.sending) return
        val packet = link.queue.pollFirst() ?: return
        link.sending = true
        val ok = if (Build.VERSION.SDK_INT >= 33) {
            server.notifyCharacteristicChanged(link.device, ch, false, packet) == BluetoothStatusCodes.SUCCESS
        } else {
            @Suppress("DEPRECATION")
            run { ch.value = packet; server.notifyCharacteristicChanged(link.device, ch, false) }
        }
        if (!ok) {
            link.sending = false
            UiLog.d("notify failed")
        }
    }

    private fun showLinkStatus() {
        if (gattServer == null) return // Bluetooth is off, and the status says so
        val n = phone.connectedCount().toInt()
        if (n < connected) expectComputer() // one of ours was lost; not for every stranger passing by
        connected = n
        when (n) {
            0 -> setStatus("Ready. Waiting for your computer.", Health.READY)
            1 -> setStatus("Connected to your computer.", Health.CONNECTED)
            else -> setStatus("Connected to $n computers.", Health.CONNECTED)
        }
    }

    /**
     * End one connection ourselves. cancelConnection() often never produces a DISCONNECTED callback
     * for a connection the computer opened, so don't wait for one: forget the session now and keep
     * advertising, or the phone stays invisible and every later attempt fails.
     */
    private fun dropLink(conn: String) {
        synchronized(links) { links.remove(conn) }?.let { gattServer?.cancelConnection(it.device) }
        engine { phone.restart(conn) } // not disconnected(): if the computer stays on, its MTU still holds
        showLinkStatus()
        startAdvertising()
    }

    private fun dropAllLinks() = synchronized(links) { links.keys.toList() }.forEach { dropLink(it) }

    // ---- pairing -------------------------------------------------------------------------

    private val pairingTimeout = Runnable {
        phone.cancelPairing()
        startAdvertising()
        UiLog.d("pairing window expired (120 s); QR code is now useless")
    }

    /**
     * The user scanned a QR code and confirmed. Opens pairing mode for 120 s, accepting exactly one
     * handshake with that code's secret. Returns an error message, or null on success.
     */
    fun beginPairing(uri: String): String? {
        return try {
            engine { phone.beginPairing(uri) } // throws on a bad code, before anything is dropped
            dropAllLinks() // pairing replaces every current session (pairing mode survives this)
            startAdvertising()
            main.removeCallbacks(pairingTimeout)
            main.postDelayed(pairingTimeout, PAIRING_WINDOW_MS)
            UiLog.d("PAIRING MODE open for 120 s: the computer connects by itself within a few seconds")
            null
        } catch (e: Exception) {
            UiLog.d("could not start pairing: ${e.message}")
            e.message ?: "invalid pairing code"
        }
    }

    /** Re-read the paired list from the Vault (after "forget" in the UI). Also drops the sessions. */
    fun reloadPairedHelpers() {
        engine { phone.setPairedHelpers(Vault.pairedHelpers(this)) }
        dropAllLinks()
        UiLog.d("paired list reloaded: ${Vault.pairedHelpers(this).size} laptop(s)")
    }

    fun cancelPairing() {
        main.removeCallbacks(pairingTimeout)
        phone.cancelPairing()
        startAdvertising()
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

    /** Request `id` still waits for the user. Main thread. */
    fun isWaiting(id: Long) = requestedAt.containsKey(id)

    /** Request `id` is over (answered, expired, or its connection is gone): take down everything that shows it. */
    private fun closeRequest(id: Long) {
        requestedAt.remove(id)
        requestIcons.remove(id)
        getSystemService(NotificationManager::class.java).cancel(notifId(id))
        ApproveActivity.close(id)
    }

    /**
     * Called by ApproveActivity once the user approved request `id` and the account's secret is open
     * (this copies it; the caller wipes its own). False, sending nothing, if the request is over.
     *
     * The code is computed at release time; with under 2 s left in the period it waits for the next
     * one, so the code isn't stale on arrival.
     */
    fun approve(id: Long, site: String, secret: ByteArray, account: Account, multipleOnSite: Boolean): Boolean {
        val t0 = requestedAt[id] ?: return false
        requestIcons[id]?.let { Icons.save(this, site, it) }
        closeRequest(id) // answered from here on: the 60 s timeout no longer applies
        val s = secret.copyOf()
        val periodMs = account.period * 1000L
        val left = periodMs - System.currentTimeMillis() % periodMs
        val wait = if (left < MIN_VALIDITY_MS) left + 50 else 0L
        main.postDelayed({
            try {
                val code = totpCode(
                    s, account.algorithm, account.digits.toUInt(), account.period.toUInt(),
                    System.currentTimeMillis().toULong(),
                )
                engine { phone.approve(id.toULong(), code.code, code.validUntilMs, account.label, multipleOnSite) }
                UiLog.d("code released for #$id: ${account.label} (${SystemClock.elapsedRealtime() - t0} ms after request)")
            } catch (e: Exception) {
                UiLog.d("approve #$id failed: ${e.message}")
            } finally {
                s.fill(0)
            }
        }, wait)
        return true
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
            if (!isWaiting(id)) return@post
            closeRequest(id)
            try {
                engine { phone.deny(id.toULong(), reason) }
                UiLog.d("denied #$id ($reason)")
            } catch (e: Exception) {
                UiLog.d("deny #$id failed: ${e.message}")
            }
        }
    }
}
