package com.localcast.tv

import android.app.AlertDialog
import android.app.UiModeManager
import android.content.Context
import android.content.res.Configuration
import android.hardware.input.InputManager
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.os.Build
import android.os.Bundle
import android.os.CombinedVibration
import android.os.VibrationEffect
import android.util.DisplayMetrics
import android.view.GestureDetector
import android.view.Gravity
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.WindowManager
import android.widget.Button
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import androidx.appcompat.app.AppCompatActivity
import java.net.Inet4Address
import java.net.NetworkInterface
import java.security.MessageDigest
import java.security.SecureRandom
import kotlin.math.abs

private enum class ScaleMode { FIT, FILL, STRETCH }

private class PadSlot(val padId: Int, val deviceId: Int) {
    var buttons: Int = 0
    var lx: Int = 0
    var ly: Int = 0
    var rx: Int = 0
    var ry: Int = 0
    var lt: Int = 0
    var rt: Int = 0
    var hatWasActive: Boolean = false
}

class MainActivity : AppCompatActivity(), SurfaceHolder.Callback, StreamCallbacks {

    private lateinit var rootContainer: FrameLayout
    private lateinit var videoSurface: SurfaceView
    private lateinit var idleOverlay: ScrollView
    private lateinit var hudOverlay: LinearLayout
    private lateinit var hudPrimaryText: TextView
    private lateinit var hudSecondaryText: TextView
    private lateinit var quickMenuOverlay: LinearLayout
    private lateinit var menuScaleBtn: Button
    private lateinit var menuAudioMinusBtn: Button
    private lateinit var menuAudioDelayText: TextView
    private lateinit var menuAudioPlusBtn: Button
    private lateinit var menuHudBtn: Button
    private lateinit var menuStopBtn: Button
    private lateinit var statusText: TextView
    private lateinit var lastErrorText: TextView
    private lateinit var deviceNameText: TextView
    private lateinit var ipAddressText: TextView
    private lateinit var pinCodeText: TextView
    private lateinit var renameDeviceBtn: Button
    private lateinit var pinToggleBtn: Button
    private lateinit var pinClearTrustedBtn: Button

    private var discoveryService: DiscoveryService? = null
    private var streamReceiver: StreamReceiver? = null
    private lateinit var touchGestureDetector: GestureDetector
    private var networkCallback: ConnectivityManager.NetworkCallback? = null

    @Volatile
    private var currentSurface: Surface? = null
    @Volatile
    private var isStreaming: Boolean = false
    @Volatile
    private var hudVisible: Boolean = false
    @Volatile
    private var quickMenuVisible: Boolean = false

    @Volatile
    private var scaleMode: ScaleMode = ScaleMode.FIT
    @Volatile
    private var lastVideoWidth: Int = 1920
    @Volatile
    private var lastVideoHeight: Int = 1080
    @Volatile
    private var audioDelayMs: Int = 0
    @Volatile
    private var deviceDisplayName: String = ""
    private var renameDialog: AlertDialog? = null
    private val settingsLock = Any()

    // Optional PIN pairing state (OFF by default)
    @Volatile
    private var pinEnabled: Boolean = false
    @Volatile
    private var currentPin: String = "0000"
    private val trustedTokens = mutableMapOf<String, String>()
    private val pinRandom = SecureRandom()
    private var failedPinAttempts: Int = 0
    private var pinLockoutUntilMs: Long = 0L

    // Up to 4 simultaneous Bluetooth gamepads mapped by InputDevice.id -> padId (0..3)
    private val padSlots = LinkedHashMap<Int, PadSlot>()
    @Volatile
    private var activeGamepadCount: Int = 0

    // Relative mouse tracking for connected USB/BT mice
    @Volatile
    private var lastMouseX: Float = Float.NaN
    @Volatile
    private var lastMouseY: Float = Float.NaN
    @Volatile
    private var lastMouseButtons: Int = 0
    private var mouseRemX: Float = 0f
    private var mouseRemY: Float = 0f
    private var scrollRemV: Float = 0f
    private var scrollRemH: Float = 0f

    private val inputDeviceListener = object : InputManager.InputDeviceListener {
        override fun onInputDeviceAdded(deviceId: Int) {}
        override fun onInputDeviceChanged(deviceId: Int) {}
        override fun onInputDeviceRemoved(deviceId: Int) {
            val removed = synchronized(padSlots) {
                padSlots.remove(deviceId).also { activeGamepadCount = padSlots.size }
            }
            if (removed != null && isStreaming) {
                streamReceiver?.sendGamepadInput(
                    encodeGamepadPayload(0, 0, 0, 0, 0, 0, 0, removed.padId)
                )
            }
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_main)
        (getSystemService(Context.INPUT_SERVICE) as? InputManager)
            ?.registerInputDeviceListener(inputDeviceListener, null)

        rootContainer = findViewById(R.id.rootContainer)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            rootContainer.setOnCapturedPointerListener { _, event ->
                if (isStreaming && event != null && !quickMenuVisible) {
                    handleMouseEvent(event, captured = true)
                    true
                } else {
                    false
                }
            }
        }
        videoSurface = findViewById(R.id.videoSurface)
        idleOverlay = findViewById(R.id.idleOverlay)
        hudOverlay = findViewById(R.id.hudOverlay)
        hudPrimaryText = findViewById(R.id.hudPrimaryText)
        hudSecondaryText = findViewById(R.id.hudSecondaryText)
        quickMenuOverlay = findViewById(R.id.quickMenuOverlay)
        menuScaleBtn = findViewById(R.id.menuScaleBtn)
        menuAudioMinusBtn = findViewById(R.id.menuAudioMinusBtn)
        menuAudioDelayText = findViewById(R.id.menuAudioDelayText)
        menuAudioPlusBtn = findViewById(R.id.menuAudioPlusBtn)
        menuHudBtn = findViewById(R.id.menuHudBtn)
        menuStopBtn = findViewById(R.id.menuStopBtn)
        statusText = findViewById(R.id.statusText)
        lastErrorText = findViewById(R.id.lastErrorText)
        deviceNameText = findViewById(R.id.deviceNameText)
        ipAddressText = findViewById(R.id.ipAddressText)
        pinCodeText = findViewById(R.id.pinCodeText)
        renameDeviceBtn = findViewById(R.id.renameDeviceBtn)
        pinToggleBtn = findViewById(R.id.pinToggleBtn)
        pinClearTrustedBtn = findViewById(R.id.pinClearTrustedBtn)

        videoSurface.holder.addCallback(this)

        loadSettings()
        updatePinUi()
        updateQuickMenuUi()

        renameDeviceBtn.setOnClickListener { showRenameDialog() }

        pinToggleBtn.setOnClickListener {
            pinEnabled = !pinEnabled
            if (pinEnabled) {
                currentPin = generateFourDigitPin()
            }
            saveSettings()
            updatePinUi()
        }

        pinClearTrustedBtn.setOnClickListener {
            synchronized(trustedTokens) {
                trustedTokens.clear()
                failedPinAttempts = 0
                pinLockoutUntilMs = 0L
            }
            currentPin = generateFourDigitPin()
            saveSettings()
            updatePinUi()
        }

        menuScaleBtn.setOnClickListener {
            cycleScaleMode()
        }
        menuAudioMinusBtn.setOnClickListener {
            adjustAudioDelay(-10)
        }
        menuAudioPlusBtn.setOnClickListener {
            adjustAudioDelay(10)
        }
        menuHudBtn.setOnClickListener {
            hudVisible = !hudVisible
            hudOverlay.visibility = if (hudVisible) View.VISIBLE else View.GONE
        }
        menuStopBtn.setOnClickListener {
            streamReceiver?.stopCurrentSession()
        }

        // Touch gestures for Android tablets & phones (single tap = quick menu, double tap = cycle scale)
        touchGestureDetector = GestureDetector(this, object : GestureDetector.SimpleOnGestureListener() {
            override fun onSingleTapConfirmed(e: MotionEvent): Boolean {
                if (isStreaming) {
                    toggleQuickMenu()
                    return true
                }
                return false
            }

            override fun onDoubleTap(e: MotionEvent): Boolean {
                if (isStreaming) {
                    cycleScaleMode()
                    return true
                }
                return false
            }
        })

        val localIp = getLocalIpv4Address() ?: getString(R.string.no_network)
        deviceNameText.text = deviceDisplayName
        ipAddressText.text = "$localIp:${Protocol.STREAM_PORT}"

        val (width, height) = getPhysicalScreenSize()

        discoveryService = DiscoveryService(
            context = this,
            deviceNameProvider = { deviceDisplayName },
            screenWidth = width,
            screenHeight = height,
            isPinRequiredProvider = { pinEnabled }
        ).also { it.start() }

        streamReceiver = StreamReceiver(this, this).also {
            it.setAudioDelayMs(audioDelayMs)
            it.start()
        }
        registerNetworkCallback()
    }

    private fun refreshDisplayedIp() {
        val localIp = getLocalIpv4Address() ?: getString(R.string.no_network)
        ipAddressText.text = "$localIp:${Protocol.STREAM_PORT}"
    }

    private fun registerNetworkCallback() {
        try {
            val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return
            val cb = object : ConnectivityManager.NetworkCallback() {
                override fun onAvailable(network: Network) = runOnUiThread { refreshDisplayedIp() }
                override fun onLost(network: Network) = runOnUiThread { refreshDisplayedIp() }
                override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) =
                    runOnUiThread { refreshDisplayedIp() }
            }
            val req = NetworkRequest.Builder()
                .addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
                .build()
            cm.registerNetworkCallback(req, cb)
            networkCallback = cb
        } catch (_: Exception) {}
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        if (isStreaming) {
            videoSurface.post { applyVideoAspectRatio(lastVideoWidth, lastVideoHeight) }
        }
    }

    override fun onDestroy() {
        super.onDestroy()
        networkCallback?.let { cb ->
            try {
                (getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager)
                    ?.unregisterNetworkCallback(cb)
            } catch (_: Exception) {}
        }
        networkCallback = null
        (getSystemService(Context.INPUT_SERVICE) as? InputManager)
            ?.unregisterInputDeviceListener(inputDeviceListener)
        renameDialog?.dismiss()
        renameDialog = null
        streamReceiver?.stop()
        discoveryService?.stop()
    }

    private fun defaultDeviceName(): String {
        val uiModeMgr = getSystemService(Context.UI_MODE_SERVICE) as? UiModeManager
        val isTv = uiModeMgr?.currentModeType == Configuration.UI_MODE_TYPE_TELEVISION
        val prefix = if (isTv) "Android TV" else "Android"
        return "$prefix (${Build.MODEL})"
    }

    private fun showRenameDialog() {
        val input = EditText(this).apply {
            setText(deviceDisplayName)
            setSelection(text.length)
            isSingleLine = true
        }
        renameDialog?.dismiss()
        renameDialog = AlertDialog.Builder(this)
            .setTitle(R.string.rename_dialog_title)
            .setView(input)
            .setPositiveButton(R.string.rename_save) { _, _ ->
                val updated = input.text.toString().trim().take(48)
                deviceDisplayName = if (updated.isNotEmpty()) updated else defaultDeviceName()
                deviceNameText.text = deviceDisplayName
                saveSettings()
            }
            .setNegativeButton(R.string.rename_cancel, null)
            .show()
    }

    private fun toggleQuickMenu() {
        quickMenuVisible = !quickMenuVisible
        quickMenuOverlay.visibility = if (quickMenuVisible) View.VISIBLE else View.GONE
        if (quickMenuVisible) {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                try { rootContainer.releasePointerCapture() } catch (_: Exception) {}
            }
            updateQuickMenuUi()
            menuScaleBtn.requestFocus()
        }
    }

    private fun cycleScaleMode() {
        scaleMode = when (scaleMode) {
            ScaleMode.FIT -> ScaleMode.FILL
            ScaleMode.FILL -> ScaleMode.STRETCH
            ScaleMode.STRETCH -> ScaleMode.FIT
        }
        saveSettings()
        updateQuickMenuUi()
        applyVideoAspectRatio(lastVideoWidth, lastVideoHeight)
    }

    private fun adjustAudioDelay(deltaMs: Int) {
        audioDelayMs = (audioDelayMs + deltaMs).coerceIn(-150, 150)
        streamReceiver?.setAudioDelayMs(audioDelayMs)
        saveSettings()
        updateQuickMenuUi()
    }

    private fun updateQuickMenuUi() {
        menuScaleBtn.text = when (scaleMode) {
            ScaleMode.FIT -> getString(R.string.scale_fit)
            ScaleMode.FILL -> getString(R.string.scale_fill)
            ScaleMode.STRETCH -> getString(R.string.scale_stretch)
        }
        val sign = if (audioDelayMs > 0) "+" else ""
        menuAudioDelayText.text = "A/V: ${sign}${audioDelayMs}ms"
    }

    // --- Settings & Optional PIN Pairing Storage ---
    private fun generateFourDigitPin(): String =
        String.format(java.util.Locale.US, "%04d", 1000 + pinRandom.nextInt(9000))

    private fun loadSettings() {
        val prefs = getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        pinEnabled = prefs.getBoolean(KEY_PIN_ENABLED, false)
        currentPin = prefs.getString(KEY_PIN_CODE, null) ?: generateFourDigitPin()
        val savedName = prefs.getString(KEY_DEVICE_NAME, null)?.trim()
        deviceDisplayName = if (!savedName.isNullOrEmpty()) savedName else defaultDeviceName()
        audioDelayMs = prefs.getInt(KEY_AUDIO_DELAY_MS, 0).coerceIn(-150, 150)
        scaleMode = when (prefs.getString(KEY_SCALE_MODE, "FIT")) {
            "FILL" -> ScaleMode.FILL
            "STRETCH" -> ScaleMode.STRETCH
            else -> ScaleMode.FIT
        }
        val savedTrusted = prefs.getStringSet(KEY_TRUSTED_SENDERS, emptySet()) ?: emptySet()
        synchronized(trustedTokens) {
            trustedTokens.clear()
            for (entry in savedTrusted) {
                val sep = entry.indexOf(':')
                if (sep > 0 && sep < entry.length - 1) {
                    val id = entry.substring(0, sep)
                    val tok = entry.substring(sep + 1)
                    if (tok.length >= 32) {
                        trustedTokens[id] = tok
                    }
                }
            }
        }
    }

    private fun saveSettings() {
        synchronized(settingsLock) {
            val prefs = getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            val trustedCopy = synchronized(trustedTokens) {
                trustedTokens.entries.mapTo(HashSet()) { "${it.key}:${it.value}" }
            }
            prefs.edit()
                .putBoolean(KEY_PIN_ENABLED, pinEnabled)
                .putString(KEY_PIN_CODE, currentPin)
                .putString(KEY_DEVICE_NAME, deviceDisplayName)
                .putInt(KEY_AUDIO_DELAY_MS, audioDelayMs)
                .putString(KEY_SCALE_MODE, scaleMode.name)
                .putStringSet(KEY_TRUSTED_SENDERS, trustedCopy)
                .apply()
        }
    }

    private fun updatePinUi() {
        if (pinEnabled) {
            pinToggleBtn.text = getString(R.string.pin_toggle_on)
            pinCodeText.text = getString(R.string.pin_code_format, currentPin)
            pinCodeText.visibility = View.VISIBLE
            pinClearTrustedBtn.visibility = View.VISIBLE
        } else {
            pinToggleBtn.text = getString(R.string.pin_toggle_off)
            pinCodeText.visibility = View.GONE
            pinClearTrustedBtn.visibility = View.GONE
        }
    }

    override fun getReceiverDeviceId(): String = discoveryService?.deviceId ?: ""

    override fun isPinEnabled(): Boolean = pinEnabled

    override fun verifyAuthProof(
        senderId: String,
        shared: ByteArray,
        clientPk: ByteArray,
        serverPk: ByteArray,
        clientNonce: ByteArray,
        serverNonce: ByteArray,
        proof: ByteArray
    ): AuthVerifyResult {
        if (!pinEnabled) return AuthVerifyResult(ok = true, secret = ByteArray(0))
        val now = android.os.SystemClock.elapsedRealtime()
        synchronized(trustedTokens) {
            if (now < pinLockoutUntilMs) {
                return AuthVerifyResult(ok = false, lockedOut = true)
            }
            if (senderId.isNotEmpty()) {
                val storedTok = trustedTokens[senderId]
                if (storedTok != null) {
                    val expected = Crypto.computeAuthProof(
                        shared, clientPk, serverPk, clientNonce, serverNonce, storedTok.toByteArray(Charsets.UTF_8)
                    )
                    if (MessageDigest.isEqual(expected, proof)) {
                        failedPinAttempts = 0
                        return AuthVerifyResult(ok = true, secret = storedTok.toByteArray(Charsets.UTF_8))
                    }
                }
            }
            val pinBytes = currentPin.toByteArray(Charsets.UTF_8)
            val expectedPinProof = Crypto.computeAuthProof(
                shared, clientPk, serverPk, clientNonce, serverNonce, pinBytes
            )
            if (MessageDigest.isEqual(expectedPinProof, proof)) {
                failedPinAttempts = 0
                var newTok: String? = null
                if (senderId.isNotEmpty()) {
                    newTok = Crypto.encodeHex(Crypto.generateRandomBytes(32))
                    trustedTokens[senderId] = newTok
                    saveSettings()
                }
                return AuthVerifyResult(ok = true, secret = pinBytes, newPairTokenHex = newTok)
            }
            failedPinAttempts++
            if (failedPinAttempts >= 5) {
                pinLockoutUntilMs = now + 30_000L
                failedPinAttempts = 0
                return AuthVerifyResult(ok = false, lockedOut = true)
            }
            return AuthVerifyResult(ok = false)
        }
    }

    // --- Multi-Gamepad (up to 4), Rumble, Mouse & Keyboard Input ---
    private fun isGamepadDevice(device: InputDevice?): Boolean {
        if (device == null) return false
        val src = device.sources
        return (src and InputDevice.SOURCE_GAMEPAD) == InputDevice.SOURCE_GAMEPAD ||
            (src and InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK
    }

    private fun isMouseDevice(device: InputDevice?): Boolean {
        if (device == null) return false
        val src = device.sources
        return (src and InputDevice.SOURCE_MOUSE) == InputDevice.SOURCE_MOUSE
    }

    private fun isPhysicalKeyboard(device: InputDevice?): Boolean {
        if (device == null || isGamepadDevice(device)) return false
        return device.keyboardType == InputDevice.KEYBOARD_TYPE_ALPHABETIC
    }

    private fun getOrAssignPadSlot(deviceId: Int): PadSlot {
        synchronized(padSlots) {
            padSlots[deviceId]?.let { return it }
            val usedIds = padSlots.values.map { it.padId }.toSet()
            val freeId = (0 until 4).firstOrNull { it !in usedIds } ?: 0
            val slot = PadSlot(padId = freeId, deviceId = deviceId)
            padSlots[deviceId] = slot
            activeGamepadCount = padSlots.size
            return slot
        }
    }

    private fun mapGamepadKeyBit(keyCode: Int): Int = when (keyCode) {
        KeyEvent.KEYCODE_BUTTON_A -> Protocol.GP_BTN_A
        KeyEvent.KEYCODE_BUTTON_B -> Protocol.GP_BTN_B
        KeyEvent.KEYCODE_BUTTON_X -> Protocol.GP_BTN_X
        KeyEvent.KEYCODE_BUTTON_Y -> Protocol.GP_BTN_Y
        KeyEvent.KEYCODE_BUTTON_L1 -> Protocol.GP_BTN_LB
        KeyEvent.KEYCODE_BUTTON_R1 -> Protocol.GP_BTN_RB
        KeyEvent.KEYCODE_BUTTON_SELECT -> Protocol.GP_BTN_BACK
        KeyEvent.KEYCODE_BUTTON_START -> Protocol.GP_BTN_START
        KeyEvent.KEYCODE_BUTTON_MODE -> Protocol.GP_BTN_GUIDE
        KeyEvent.KEYCODE_BUTTON_THUMBL -> Protocol.GP_BTN_LS
        KeyEvent.KEYCODE_BUTTON_THUMBR -> Protocol.GP_BTN_RS
        KeyEvent.KEYCODE_DPAD_UP -> Protocol.GP_DPAD_UP
        KeyEvent.KEYCODE_DPAD_DOWN -> Protocol.GP_DPAD_DOWN
        KeyEvent.KEYCODE_DPAD_LEFT -> Protocol.GP_DPAD_LEFT
        KeyEvent.KEYCODE_DPAD_RIGHT -> Protocol.GP_DPAD_RIGHT
        else -> 0
    }

    private fun dispatchGamepadPacket(slot: PadSlot) {
        val payload = encodeGamepadPayload(
            slot.buttons, slot.lx, slot.ly, slot.rx, slot.ry, slot.lt, slot.rt, slot.padId
        )
        streamReceiver?.sendGamepadInput(payload)
    }

    override fun onRumble(padId: Int, strong: Int, weak: Int, durationMs: Int) {
        val deviceId = synchronized(padSlots) {
            padSlots.values.firstOrNull { it.padId == padId }?.deviceId
        } ?: return
        val device = InputDevice.getDevice(deviceId) ?: return
        val dur = if (durationMs <= 0) 200L else durationMs.toLong().coerceIn(20L, 4000L)
        val ampStrong = ((strong * 255) / 65535).coerceIn(0, 255)
        val ampWeak = ((weak * 255) / 65535).coerceIn(0, 255)
        val ampMax = maxOf(ampStrong, ampWeak)

        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                val vm = device.vibratorManager
                if (ampMax == 0) {
                    vm.cancel()
                } else {
                    val ids = vm.vibratorIds
                    if (ids.size >= 2) {
                        val builder = CombinedVibration.startParallel()
                        if (ampStrong > 0) {
                            builder.addVibrator(ids[0], VibrationEffect.createOneShot(dur, ampStrong))
                        }
                        if (ampWeak > 0) {
                            builder.addVibrator(ids[1], VibrationEffect.createOneShot(dur, ampWeak))
                        }
                        vm.vibrate(builder.combine())
                    } else {
                        vm.vibrate(CombinedVibration.createParallel(VibrationEffect.createOneShot(dur, ampMax)))
                    }
                }
            } else {
                @Suppress("DEPRECATION")
                val vib = device.vibrator
                if (vib.hasVibrator()) {
                    if (ampMax == 0) {
                        vib.cancel()
                    } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                        vib.vibrate(VibrationEffect.createOneShot(dur, ampMax))
                    } else {
                        @Suppress("DEPRECATION")
                        vib.vibrate(dur)
                    }
                }
            }
        } catch (_: Exception) {}
    }

    override fun onTouchEvent(event: MotionEvent?): Boolean {
        if (isStreaming && event != null) {
            if (isMouseDevice(event.device)) {
                handleMouseEvent(event)
                return true
            }
            if (touchGestureDetector.onTouchEvent(event)) {
                return true
            }
        }
        return super.onTouchEvent(event)
    }

    private fun handleMouseEvent(event: MotionEvent, captured: Boolean = false) {
        if (event.actionMasked == MotionEvent.ACTION_HOVER_EXIT) {
            lastMouseX = Float.NaN
            lastMouseY = Float.NaN
            mouseRemX = 0f
            mouseRemY = 0f
            return
        }
        if (captured) {
            mouseRemX += event.x
            mouseRemY += event.y
        } else {
            val x = event.x
            val y = event.y
            if (!lastMouseX.isNaN() && !lastMouseY.isNaN()) {
                mouseRemX += (x - lastMouseX)
                mouseRemY += (y - lastMouseY)
            }
            lastMouseX = x
            lastMouseY = y
        }
        val dx = mouseRemX.toInt()
        val dy = mouseRemY.toInt()
        if (dx != 0 || dy != 0) {
            mouseRemX -= dx
            mouseRemY -= dy
            streamReceiver?.sendRemoteInput(encodeMouseMovePayload(dx, dy))
        }

        val curButtons = event.buttonState
        val diff = curButtons xor lastMouseButtons
        if (diff != 0) {
            if ((diff and MotionEvent.BUTTON_PRIMARY) != 0) {
                streamReceiver?.sendRemoteInput(
                    encodeMouseButtonPayload(1, (curButtons and MotionEvent.BUTTON_PRIMARY) != 0)
                )
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
                    !quickMenuVisible &&
                    !captured &&
                    (curButtons and MotionEvent.BUTTON_PRIMARY) != 0
                ) {
                    try {
                        rootContainer.requestPointerCapture()
                    } catch (_: Exception) {}
                }
            }
            if ((diff and MotionEvent.BUTTON_SECONDARY) != 0) {
                streamReceiver?.sendRemoteInput(
                    encodeMouseButtonPayload(2, (curButtons and MotionEvent.BUTTON_SECONDARY) != 0)
                )
            }
            if ((diff and MotionEvent.BUTTON_TERTIARY) != 0) {
                streamReceiver?.sendRemoteInput(
                    encodeMouseButtonPayload(3, (curButtons and MotionEvent.BUTTON_TERTIARY) != 0)
                )
            }
            lastMouseButtons = curButtons
        }

        if (event.actionMasked == MotionEvent.ACTION_SCROLL) {
            scrollRemV += event.getAxisValue(MotionEvent.AXIS_VSCROLL)
            scrollRemH += event.getAxisValue(MotionEvent.AXIS_HSCROLL)
            val vScroll = scrollRemV.toInt()
            val hScroll = scrollRemH.toInt()
            if (vScroll != 0 || hScroll != 0) {
                scrollRemV -= vScroll
                scrollRemH -= hScroll
                streamReceiver?.sendRemoteInput(encodeMouseScrollPayload(vScroll, hScroll))
            }
        }
    }

    override fun onKeyDown(keyCode: Int, event: KeyEvent?): Boolean {
        if (isStreaming) {
            if (event != null && isGamepadDevice(event.device)) {
                val slot = getOrAssignPadSlot(event.deviceId)
                val bit = mapGamepadKeyBit(keyCode)
                if (bit != 0) {
                    if ((slot.buttons and bit) == 0) {
                        slot.buttons = slot.buttons or bit
                        dispatchGamepadPacket(slot)
                    }
                    return true
                }
                val hasAnalogL = event.device.getMotionRange(MotionEvent.AXIS_LTRIGGER) != null ||
                    event.device.getMotionRange(MotionEvent.AXIS_BRAKE) != null
                val hasAnalogR = event.device.getMotionRange(MotionEvent.AXIS_RTRIGGER) != null ||
                    event.device.getMotionRange(MotionEvent.AXIS_GAS) != null
                if (keyCode == KeyEvent.KEYCODE_BUTTON_L2 && !hasAnalogL) {
                    slot.lt = 255
                    dispatchGamepadPacket(slot)
                    return true
                }
                if (keyCode == KeyEvent.KEYCODE_BUTTON_R2 && !hasAnalogR) {
                    slot.rt = 255
                    dispatchGamepadPacket(slot)
                    return true
                }
            }

            // Forward physical USB/Bluetooth keyboard keys to PC unless quick menu is open
            if (!quickMenuVisible && event != null && isPhysicalKeyboard(event.device)) {
                val linuxKc = mapAndroidKeyToLinuxEvdev(keyCode)
                if (linuxKc > 0) {
                    streamReceiver?.sendRemoteInput(encodeKeyEventPayload(linuxKc, true))
                    return true
                }
            }

            // TV remote controls while streaming
            if (keyCode == KeyEvent.KEYCODE_BACK) {
                if (quickMenuVisible) {
                    toggleQuickMenu()
                } else {
                    streamReceiver?.stopCurrentSession()
                }
                return true
            }
            if (keyCode == KeyEvent.KEYCODE_MENU) {
                toggleQuickMenu()
                return true
            }
            if (!quickMenuVisible && (
                    keyCode == KeyEvent.KEYCODE_DPAD_CENTER ||
                        keyCode == KeyEvent.KEYCODE_ENTER ||
                        keyCode == KeyEvent.KEYCODE_INFO
                    )
            ) {
                hudVisible = !hudVisible
                hudOverlay.visibility = if (hudVisible) View.VISIBLE else View.GONE
                return true
            }
        }
        return super.onKeyDown(keyCode, event)
    }

    override fun onKeyUp(keyCode: Int, event: KeyEvent?): Boolean {
        if (isStreaming && event != null) {
            if (isGamepadDevice(event.device)) {
                val slot = getOrAssignPadSlot(event.deviceId)
                val bit = mapGamepadKeyBit(keyCode)
                if (bit != 0) {
                    if ((slot.buttons and bit) != 0) {
                        slot.buttons = slot.buttons and bit.inv()
                        dispatchGamepadPacket(slot)
                    }
                    return true
                }
                val hasAnalogL = event.device.getMotionRange(MotionEvent.AXIS_LTRIGGER) != null ||
                    event.device.getMotionRange(MotionEvent.AXIS_BRAKE) != null
                val hasAnalogR = event.device.getMotionRange(MotionEvent.AXIS_RTRIGGER) != null ||
                    event.device.getMotionRange(MotionEvent.AXIS_GAS) != null
                if (keyCode == KeyEvent.KEYCODE_BUTTON_L2 && !hasAnalogL) {
                    slot.lt = 0
                    dispatchGamepadPacket(slot)
                    return true
                }
                if (keyCode == KeyEvent.KEYCODE_BUTTON_R2 && !hasAnalogR) {
                    slot.rt = 0
                    dispatchGamepadPacket(slot)
                    return true
                }
            }
            if (isPhysicalKeyboard(event.device)) {
                val linuxKc = mapAndroidKeyToLinuxEvdev(keyCode)
                if (linuxKc > 0) {
                    streamReceiver?.sendRemoteInput(encodeKeyEventPayload(linuxKc, false))
                    return !quickMenuVisible
                }
            }
        }
        return super.onKeyUp(keyCode, event)
    }

    private fun stickToI16(raw: Float): Int {
        val v = if (abs(raw) < 0.04f) 0f else raw.coerceIn(-1f, 1f)
        return (v * 32767f).toInt().coerceIn(-32768, 32767)
    }

    private fun triggerToU8(raw: Float): Int {
        val v = raw.coerceIn(0f, 1f)
        return (v * 255f).toInt().coerceIn(0, 255)
    }

    override fun onGenericMotionEvent(event: MotionEvent?): Boolean {
        if (isStreaming && event != null) {
            if (isMouseDevice(event.device)) {
                handleMouseEvent(event)
                return true
            }
            if (isGamepadDevice(event.device) && event.action == MotionEvent.ACTION_MOVE) {
                val slot = getOrAssignPadSlot(event.deviceId)
                val newLx = stickToI16(event.getAxisValue(MotionEvent.AXIS_X))
                val newLy = stickToI16(event.getAxisValue(MotionEvent.AXIS_Y))

                // Support both standard AXIS_Z/AXIS_RZ and alternate AXIS_RX/AXIS_RY controllers
                val zRaw = event.getAxisValue(MotionEvent.AXIS_Z)
                val rzRaw = event.getAxisValue(MotionEvent.AXIS_RZ)
                val rxAlt = event.getAxisValue(MotionEvent.AXIS_RX)
                val ryAlt = event.getAxisValue(MotionEvent.AXIS_RY)
                val hasZ = event.device.getMotionRange(MotionEvent.AXIS_Z) != null
                val rawRx = if (hasZ || abs(zRaw) > abs(rxAlt)) zRaw else rxAlt
                val rawRy = if (hasZ || abs(rzRaw) > abs(ryAlt)) rzRaw else ryAlt
                val newRx = stickToI16(rawRx)
                val newRy = stickToI16(rawRy)

                val ltRaw = maxOf(
                    event.getAxisValue(MotionEvent.AXIS_LTRIGGER),
                    event.getAxisValue(MotionEvent.AXIS_BRAKE)
                )
                val rtRaw = maxOf(
                    event.getAxisValue(MotionEvent.AXIS_RTRIGGER),
                    event.getAxisValue(MotionEvent.AXIS_GAS)
                )
                val newLt = triggerToU8(ltRaw)
                val newRt = triggerToU8(rtRaw)

                val hatX = event.getAxisValue(MotionEvent.AXIS_HAT_X)
                val hatY = event.getAxisValue(MotionEvent.AXIS_HAT_Y)
                var newBtns = slot.buttons
                val hatActive = abs(hatX) > 0.5f || abs(hatY) > 0.5f || slot.hatWasActive
                if (hatActive) {
                    newBtns = newBtns and (
                        Protocol.GP_DPAD_UP or Protocol.GP_DPAD_DOWN or
                            Protocol.GP_DPAD_LEFT or Protocol.GP_DPAD_RIGHT
                        ).inv()
                    if (hatX < -0.5f) newBtns = newBtns or Protocol.GP_DPAD_LEFT
                    if (hatX > 0.5f) newBtns = newBtns or Protocol.GP_DPAD_RIGHT
                    if (hatY < -0.5f) newBtns = newBtns or Protocol.GP_DPAD_UP
                    if (hatY > 0.5f) newBtns = newBtns or Protocol.GP_DPAD_DOWN
                    slot.hatWasActive = abs(hatX) > 0.5f || abs(hatY) > 0.5f
                }

                if (newBtns != slot.buttons || newLx != slot.lx || newLy != slot.ly ||
                    newRx != slot.rx || newRy != slot.ry || newLt != slot.lt || newRt != slot.rt
                ) {
                    slot.buttons = newBtns
                    slot.lx = newLx
                    slot.ly = newLy
                    slot.rx = newRx
                    slot.ry = newRy
                    slot.lt = newLt
                    slot.rt = newRt
                    dispatchGamepadPacket(slot)
                }
                return true
            }
        }
        return super.onGenericMotionEvent(event)
    }

    // --- SurfaceHolder.Callback ---
    override fun surfaceCreated(holder: SurfaceHolder) {
        currentSurface = holder.surface
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
        currentSurface = holder.surface
    }

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        currentSurface = null
        if (isStreaming) {
            streamReceiver?.stopCurrentSession()
        }
    }

    // --- StreamCallbacks ---
    override fun onStreamStarted(senderName: String, width: Int, height: Int) {
        isStreaming = true
        quickMenuVisible = false
        lastVideoWidth = width
        lastVideoHeight = height
        lastMouseX = Float.NaN
        lastMouseY = Float.NaN
        lastMouseButtons = 0
        mouseRemX = 0f
        mouseRemY = 0f
        scrollRemV = 0f
        scrollRemH = 0f
        synchronized(padSlots) {
            padSlots.clear()
            activeGamepadCount = 0
        }
        discoveryService?.stop()
        runOnUiThread {
            if (isDestroyed || isFinishing) return@runOnUiThread
            window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            lastErrorText.visibility = View.GONE
            applyVideoAspectRatio(width, height)
            videoSurface.visibility = View.VISIBLE
            idleOverlay.visibility = View.GONE
            quickMenuOverlay.visibility = View.GONE
            hudOverlay.visibility = if (hudVisible) View.VISIBLE else View.GONE
        }
    }

    override fun onHudStats(primaryLine: String, secondaryLine: String) {
        val pads = activeGamepadCount
        val suffix = when {
            pads > 1 -> "  •  ${pads}x Gamepad"
            pads == 1 -> "  •  Gamepad"
            else -> ""
        }
        runOnUiThread {
            if (isStreaming) {
                hudPrimaryText.text = primaryLine
                hudSecondaryText.text = secondaryLine + suffix
            }
        }
    }

    private fun applyVideoAspectRatio(videoWidth: Int, videoHeight: Int) {
        if (videoWidth <= 0 || videoHeight <= 0) return
        val parent = videoSurface.parent as? View ?: return
        val containerW = parent.width
        val containerH = parent.height
        if (containerW <= 0 || containerH <= 0) return

        val (targetW, targetH) = when (scaleMode) {
            ScaleMode.STRETCH -> Pair(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT
            )
            ScaleMode.FILL -> {
                val videoAspect = videoWidth.toFloat() / videoHeight.toFloat()
                val containerAspect = containerW.toFloat() / containerH.toFloat()
                if (videoAspect > containerAspect) {
                    Pair((containerH * videoAspect).toInt().coerceAtLeast(containerW), containerH)
                } else {
                    Pair(containerW, (containerW / videoAspect).toInt().coerceAtLeast(containerH))
                }
            }
            ScaleMode.FIT -> {
                val videoAspect = videoWidth.toFloat() / videoHeight.toFloat()
                val containerAspect = containerW.toFloat() / containerH.toFloat()
                if (abs(videoAspect - containerAspect) < 0.02f) {
                    Pair(FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT)
                } else if (videoAspect > containerAspect) {
                    Pair(containerW, (containerW / videoAspect).toInt().coerceAtLeast(1))
                } else {
                    Pair((containerH * videoAspect).toInt().coerceAtLeast(1), containerH)
                }
            }
        }

        val lp = FrameLayout.LayoutParams(targetW, targetH, Gravity.CENTER)
        videoSurface.layoutParams = lp
    }

    override fun onStreamStopped(reason: String, isError: Boolean) {
        isStreaming = false
        quickMenuVisible = false
        synchronized(padSlots) {
            padSlots.clear()
            activeGamepadCount = 0
        }
        if (isDestroyed || isFinishing) {
            return
        }
        discoveryService?.start()
        val showErr = isError && reason.isNotBlank()
        runOnUiThread {
            if (isDestroyed || isFinishing) return@runOnUiThread
            window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                try { rootContainer.releasePointerCapture() } catch (_: Exception) {}
            }
            hudOverlay.visibility = View.GONE
            quickMenuOverlay.visibility = View.GONE
            idleOverlay.visibility = View.VISIBLE
            videoSurface.visibility = View.INVISIBLE
            statusText.text = getString(R.string.waiting_title)
            if (showErr) {
                lastErrorText.text = reason
                lastErrorText.visibility = View.VISIBLE
            } else {
                lastErrorText.visibility = View.GONE
            }
            deviceNameText.text = deviceDisplayName
            ipAddressText.text = "${getLocalIpv4Address() ?: getString(R.string.no_network)}:${Protocol.STREAM_PORT}"
            updatePinUi()
        }
    }

    override fun getSurface(): Surface? = currentSurface

    override fun getDisplayRefreshRate(): Float {
        try {
            val activeDisplay = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                display
            } else {
                @Suppress("DEPRECATION")
                windowManager.defaultDisplay
            }
            val hz = activeDisplay?.refreshRate ?: 60f
            if (hz in 23.9f..240f) return hz
        } catch (_: Exception) {}
        return 60f
    }

    private fun getPhysicalScreenSize(): Pair<Int, Int> {
        try {
            val activeDisplay = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                display
            } else {
                @Suppress("DEPRECATION")
                windowManager.defaultDisplay
            }
            val mode = activeDisplay?.mode
            if (mode != null && mode.physicalWidth > 0 && mode.physicalHeight > 0) {
                val w = maxOf(mode.physicalWidth, mode.physicalHeight)
                val h = minOf(mode.physicalWidth, mode.physicalHeight)
                return Pair(w, h)
            }
        } catch (_: Exception) {}

        val metrics = DisplayMetrics()
        @Suppress("DEPRECATION")
        windowManager.defaultDisplay.getRealMetrics(metrics)
        return Pair(
            maxOf(metrics.widthPixels, metrics.heightPixels),
            minOf(metrics.widthPixels, metrics.heightPixels)
        )
    }

    private fun getLocalIpv4Address(): String? {
        try {
            val interfaces = NetworkInterface.getNetworkInterfaces() ?: return null
            var fallback: String? = null
            for (ni in interfaces) {
                if (!ni.isUp || ni.isLoopback) continue
                val name = ni.name.lowercase()
                val isVirtual = name.startsWith("tun") || name.startsWith("tap") ||
                    name.startsWith("wg") || name.startsWith("ppp") ||
                    name.startsWith("rmnet") || name.startsWith("dummy")
                val isPreferred = name.startsWith("eth") || name.startsWith("en") ||
                    name.startsWith("wlan") || name.startsWith("wl")
                for (addr in ni.inetAddresses) {
                    if (!addr.isLoopbackAddress && addr is Inet4Address) {
                        val ip = addr.hostAddress ?: continue
                        if (ip.startsWith("169.254.")) continue
                        if (isPreferred) return ip
                        if (!isVirtual && fallback == null) fallback = ip
                    }
                }
            }
            if (fallback != null) return fallback
        } catch (_: Exception) {}
        return null
    }

    private fun mapAndroidKeyToLinuxEvdev(keyCode: Int): Int = when (keyCode) {
        KeyEvent.KEYCODE_ESCAPE -> 1
        KeyEvent.KEYCODE_1 -> 2
        KeyEvent.KEYCODE_2 -> 3
        KeyEvent.KEYCODE_3 -> 4
        KeyEvent.KEYCODE_4 -> 5
        KeyEvent.KEYCODE_5 -> 6
        KeyEvent.KEYCODE_6 -> 7
        KeyEvent.KEYCODE_7 -> 8
        KeyEvent.KEYCODE_8 -> 9
        KeyEvent.KEYCODE_9 -> 10
        KeyEvent.KEYCODE_0 -> 11
        KeyEvent.KEYCODE_MINUS -> 12
        KeyEvent.KEYCODE_EQUALS -> 13
        KeyEvent.KEYCODE_DEL -> 14
        KeyEvent.KEYCODE_TAB -> 15
        KeyEvent.KEYCODE_Q -> 16
        KeyEvent.KEYCODE_W -> 17
        KeyEvent.KEYCODE_E -> 18
        KeyEvent.KEYCODE_R -> 19
        KeyEvent.KEYCODE_T -> 20
        KeyEvent.KEYCODE_Y -> 21
        KeyEvent.KEYCODE_U -> 22
        KeyEvent.KEYCODE_I -> 23
        KeyEvent.KEYCODE_O -> 24
        KeyEvent.KEYCODE_P -> 25
        KeyEvent.KEYCODE_LEFT_BRACKET -> 26
        KeyEvent.KEYCODE_RIGHT_BRACKET -> 27
        KeyEvent.KEYCODE_ENTER -> 28
        KeyEvent.KEYCODE_CTRL_LEFT -> 29
        KeyEvent.KEYCODE_A -> 30
        KeyEvent.KEYCODE_S -> 31
        KeyEvent.KEYCODE_D -> 32
        KeyEvent.KEYCODE_F -> 33
        KeyEvent.KEYCODE_G -> 34
        KeyEvent.KEYCODE_H -> 35
        KeyEvent.KEYCODE_J -> 36
        KeyEvent.KEYCODE_K -> 37
        KeyEvent.KEYCODE_L -> 38
        KeyEvent.KEYCODE_SEMICOLON -> 39
        KeyEvent.KEYCODE_APOSTROPHE -> 40
        KeyEvent.KEYCODE_GRAVE -> 41
        KeyEvent.KEYCODE_SHIFT_LEFT -> 42
        KeyEvent.KEYCODE_BACKSLASH -> 43
        KeyEvent.KEYCODE_Z -> 44
        KeyEvent.KEYCODE_X -> 45
        KeyEvent.KEYCODE_C -> 46
        KeyEvent.KEYCODE_V -> 47
        KeyEvent.KEYCODE_B -> 48
        KeyEvent.KEYCODE_N -> 49
        KeyEvent.KEYCODE_M -> 50
        KeyEvent.KEYCODE_COMMA -> 51
        KeyEvent.KEYCODE_PERIOD -> 52
        KeyEvent.KEYCODE_SLASH -> 53
        KeyEvent.KEYCODE_SHIFT_RIGHT -> 54
        KeyEvent.KEYCODE_ALT_LEFT -> 56
        KeyEvent.KEYCODE_SPACE -> 57
        KeyEvent.KEYCODE_CAPS_LOCK -> 58
        KeyEvent.KEYCODE_F1 -> 59
        KeyEvent.KEYCODE_F2 -> 60
        KeyEvent.KEYCODE_F3 -> 61
        KeyEvent.KEYCODE_F4 -> 62
        KeyEvent.KEYCODE_F5 -> 63
        KeyEvent.KEYCODE_F6 -> 64
        KeyEvent.KEYCODE_F7 -> 65
        KeyEvent.KEYCODE_F8 -> 66
        KeyEvent.KEYCODE_F9 -> 67
        KeyEvent.KEYCODE_F10 -> 68
        KeyEvent.KEYCODE_F11 -> 87
        KeyEvent.KEYCODE_F12 -> 88
        KeyEvent.KEYCODE_CTRL_RIGHT -> 97
        KeyEvent.KEYCODE_ALT_RIGHT -> 100
        KeyEvent.KEYCODE_MOVE_HOME -> 102
        KeyEvent.KEYCODE_DPAD_UP -> 103
        KeyEvent.KEYCODE_PAGE_UP -> 104
        KeyEvent.KEYCODE_DPAD_LEFT -> 105
        KeyEvent.KEYCODE_DPAD_RIGHT -> 106
        KeyEvent.KEYCODE_MOVE_END -> 107
        KeyEvent.KEYCODE_DPAD_DOWN -> 108
        KeyEvent.KEYCODE_PAGE_DOWN -> 109
        KeyEvent.KEYCODE_INSERT -> 110
        KeyEvent.KEYCODE_FORWARD_DEL -> 111
        KeyEvent.KEYCODE_META_LEFT -> 125
        else -> 0
    }

    companion object {
        private const val PREFS_NAME = "localcast"
        private const val KEY_PIN_ENABLED = "pin_enabled"
        private const val KEY_PIN_CODE = "pin_code"
        private const val KEY_TRUSTED_SENDERS = "trusted_senders"
        private const val KEY_DEVICE_NAME = "device_name"
        private const val KEY_AUDIO_DELAY_MS = "audio_delay_ms"
        private const val KEY_SCALE_MODE = "scale_mode"
    }
}
