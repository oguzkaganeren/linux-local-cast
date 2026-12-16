package com.localcast.tv

import android.content.Context
import android.os.Build
import android.os.Bundle
import android.util.DisplayMetrics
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
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import androidx.appcompat.app.AppCompatActivity
import java.net.Inet4Address
import java.net.NetworkInterface
import kotlin.math.abs
import kotlin.random.Random

class MainActivity : AppCompatActivity(), SurfaceHolder.Callback, StreamCallbacks {

    private lateinit var videoSurface: SurfaceView
    private lateinit var idleOverlay: LinearLayout
    private lateinit var hudOverlay: LinearLayout
    private lateinit var hudPrimaryText: TextView
    private lateinit var hudSecondaryText: TextView
    private lateinit var statusText: TextView
    private lateinit var deviceNameText: TextView
    private lateinit var ipAddressText: TextView
    private lateinit var pinCodeText: TextView
    private lateinit var pinToggleBtn: Button
    private lateinit var pinClearTrustedBtn: Button

    private var discoveryService: DiscoveryService? = null
    private var streamReceiver: StreamReceiver? = null
    @Volatile
    private var currentSurface: Surface? = null
    @Volatile
    private var isStreaming: Boolean = false
    @Volatile
    private var hudVisible: Boolean = false

    // Optional PIN pairing state (OFF by default)
    @Volatile
    private var pinEnabled: Boolean = false
    @Volatile
    private var currentPin: String = "0000"
    private val trustedSenders = mutableSetOf<String>()

    // Live Bluetooth gamepad state forwarded to PC virtual Xbox 360 controller
    private var gpButtons: Int = 0
    private var gpLx: Int = 0
    private var gpLy: Int = 0
    private var gpRx: Int = 0
    private var gpRy: Int = 0
    private var gpLt: Int = 0
    private var gpRt: Int = 0
    @Volatile
    private var gamepadSeen: Boolean = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        setContentView(R.layout.activity_main)

        videoSurface = findViewById(R.id.videoSurface)
        idleOverlay = findViewById(R.id.idleOverlay)
        hudOverlay = findViewById(R.id.hudOverlay)
        hudPrimaryText = findViewById(R.id.hudPrimaryText)
        hudSecondaryText = findViewById(R.id.hudSecondaryText)
        statusText = findViewById(R.id.statusText)
        deviceNameText = findViewById(R.id.deviceNameText)
        ipAddressText = findViewById(R.id.ipAddressText)
        pinCodeText = findViewById(R.id.pinCodeText)
        pinToggleBtn = findViewById(R.id.pinToggleBtn)
        pinClearTrustedBtn = findViewById(R.id.pinClearTrustedBtn)

        videoSurface.holder.addCallback(this)

        loadPinSettings()
        updatePinUi()

        pinToggleBtn.setOnClickListener {
            pinEnabled = !pinEnabled
            if (pinEnabled) {
                currentPin = generateFourDigitPin()
            }
            savePinSettings()
            updatePinUi()
        }

        pinClearTrustedBtn.setOnClickListener {
            synchronized(trustedSenders) {
                trustedSenders.clear()
            }
            currentPin = generateFourDigitPin()
            savePinSettings()
            updatePinUi()
        }

        val tvName = "Android TV (${Build.MODEL})"
        val localIp = getLocalIpv4Address() ?: getString(R.string.no_network)
        deviceNameText.text = tvName
        ipAddressText.text = "$localIp:${Protocol.STREAM_PORT}"

        val (width, height) = getPhysicalScreenSize()

        discoveryService = DiscoveryService(
            context = this,
            deviceName = tvName,
            screenWidth = width,
            screenHeight = height,
            isPinRequiredProvider = { pinEnabled }
        ).also { it.start() }
        streamReceiver = StreamReceiver(this, this).also { it.start() }
    }

    override fun onDestroy() {
        super.onDestroy()
        streamReceiver?.stop()
        discoveryService?.stop()
    }

    // --- Optional PIN Pairing Storage ---
    private fun generateFourDigitPin(): String =
        String.format(java.util.Locale.US, "%04d", Random.nextInt(1000, 10000))

    private fun loadPinSettings() {
        val prefs = getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        pinEnabled = prefs.getBoolean(KEY_PIN_ENABLED, false)
        currentPin = prefs.getString(KEY_PIN_CODE, null) ?: generateFourDigitPin()
        val savedTrusted = prefs.getStringSet(KEY_TRUSTED_SENDERS, emptySet()) ?: emptySet()
        synchronized(trustedSenders) {
            trustedSenders.clear()
            trustedSenders.addAll(savedTrusted)
        }
    }

    private fun savePinSettings() {
        val prefs = getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        val trustedCopy = synchronized(trustedSenders) { HashSet(trustedSenders) }
        prefs.edit()
            .putBoolean(KEY_PIN_ENABLED, pinEnabled)
            .putString(KEY_PIN_CODE, currentPin)
            .putStringSet(KEY_TRUSTED_SENDERS, trustedCopy)
            .apply()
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

    override fun verifyPairing(senderId: String, pin: String): Boolean {
        if (!pinEnabled) return true
        synchronized(trustedSenders) {
            if (senderId.isNotEmpty() && trustedSenders.contains(senderId)) {
                return true
            }
            if (pin.isNotEmpty() && pin == currentPin) {
                if (senderId.isNotEmpty()) {
                    trustedSenders.add(senderId)
                    savePinSettings()
                }
                return true
            }
        }
        return false
    }

    // --- Remote & Bluetooth Gamepad Input ---
    private fun isGamepadDevice(device: InputDevice?): Boolean {
        if (device == null) return false
        val src = device.sources
        return (src and InputDevice.SOURCE_GAMEPAD) == InputDevice.SOURCE_GAMEPAD ||
            (src and InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK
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

    private fun dispatchGamepadPacket() {
        gamepadSeen = true
        val payload = encodeGamepadPayload(gpButtons, gpLx, gpLy, gpRx, gpRy, gpLt, gpRt)
        streamReceiver?.sendGamepadInput(payload)
    }

    override fun onKeyDown(keyCode: Int, event: KeyEvent?): Boolean {
        if (isStreaming) {
            if (event != null && isGamepadDevice(event.device)) {
                val bit = mapGamepadKeyBit(keyCode)
                if (bit != 0) {
                    if ((gpButtons and bit) == 0) {
                        gpButtons = gpButtons or bit
                        dispatchGamepadPacket()
                    }
                    return true
                }
                if (keyCode == KeyEvent.KEYCODE_BUTTON_L2) {
                    gpLt = 255
                    dispatchGamepadPacket()
                    return true
                }
                if (keyCode == KeyEvent.KEYCODE_BUTTON_R2) {
                    gpRt = 255
                    dispatchGamepadPacket()
                    return true
                }
            }

            // TV remote controls while streaming: BACK stops cast, OK/INFO/MENU toggles HUD
            if (keyCode == KeyEvent.KEYCODE_BACK) {
                streamReceiver?.stopCurrentSession()
                return true
            }
            if (keyCode == KeyEvent.KEYCODE_DPAD_CENTER ||
                keyCode == KeyEvent.KEYCODE_ENTER ||
                keyCode == KeyEvent.KEYCODE_INFO ||
                keyCode == KeyEvent.KEYCODE_MENU
            ) {
                hudVisible = !hudVisible
                hudOverlay.visibility = if (hudVisible) View.VISIBLE else View.GONE
                return true
            }
        }
        return super.onKeyDown(keyCode, event)
    }

    override fun onKeyUp(keyCode: Int, event: KeyEvent?): Boolean {
        if (isStreaming && event != null && isGamepadDevice(event.device)) {
            val bit = mapGamepadKeyBit(keyCode)
            if (bit != 0) {
                if ((gpButtons and bit) != 0) {
                    gpButtons = gpButtons and bit.inv()
                    dispatchGamepadPacket()
                }
                return true
            }
            if (keyCode == KeyEvent.KEYCODE_BUTTON_L2) {
                gpLt = 0
                dispatchGamepadPacket()
                return true
            }
            if (keyCode == KeyEvent.KEYCODE_BUTTON_R2) {
                gpRt = 0
                dispatchGamepadPacket()
                return true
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
        if (isStreaming && event != null && isGamepadDevice(event.device) &&
            event.action == MotionEvent.ACTION_MOVE
        ) {
            val newLx = stickToI16(event.getAxisValue(MotionEvent.AXIS_X))
            val newLy = stickToI16(event.getAxisValue(MotionEvent.AXIS_Y))
            val newRx = stickToI16(event.getAxisValue(MotionEvent.AXIS_Z))
            val newRy = stickToI16(event.getAxisValue(MotionEvent.AXIS_RZ))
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
            var newBtns = gpButtons and (
                Protocol.GP_DPAD_UP or Protocol.GP_DPAD_DOWN or
                    Protocol.GP_DPAD_LEFT or Protocol.GP_DPAD_RIGHT
                ).inv()
            if (hatX < -0.5f) newBtns = newBtns or Protocol.GP_DPAD_LEFT
            if (hatX > 0.5f) newBtns = newBtns or Protocol.GP_DPAD_RIGHT
            if (hatY < -0.5f) newBtns = newBtns or Protocol.GP_DPAD_UP
            if (hatY > 0.5f) newBtns = newBtns or Protocol.GP_DPAD_DOWN

            if (newBtns != gpButtons || newLx != gpLx || newLy != gpLy ||
                newRx != gpRx || newRy != gpRy || newLt != gpLt || newRt != gpRt
            ) {
                gpButtons = newBtns
                gpLx = newLx
                gpLy = newLy
                gpRx = newRx
                gpRy = newRy
                gpLt = newLt
                gpRt = newRt
                dispatchGamepadPacket()
            }
            return true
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
        gamepadSeen = false
        gpButtons = 0; gpLx = 0; gpLy = 0; gpRx = 0; gpRy = 0; gpLt = 0; gpRt = 0
        // Pause UDP broadcast/multicast discovery & release MulticastLock while streaming so
        // MediaTek/Android TV Wi-Fi drivers don't experience periodic beacon/multicast pauses.
        discoveryService?.stop()
        runOnUiThread {
            applyVideoAspectRatio(width, height)
            videoSurface.visibility = View.VISIBLE
            idleOverlay.visibility = View.GONE
            hudOverlay.visibility = if (hudVisible) View.VISIBLE else View.GONE
        }
    }

    override fun onHudStats(primaryLine: String, secondaryLine: String) {
        val suffix = if (gamepadSeen) "  •  Gamepad" else ""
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

        val videoAspect = videoWidth.toFloat() / videoHeight.toFloat()
        val containerAspect = containerW.toFloat() / containerH.toFloat()

        val (targetW, targetH) = if (abs(videoAspect - containerAspect) < 0.02f) {
            Pair(FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT)
        } else if (videoAspect > containerAspect) {
            Pair(containerW, (containerW / videoAspect).toInt().coerceAtLeast(1))
        } else {
            Pair((containerH * videoAspect).toInt().coerceAtLeast(1), containerH)
        }

        val lp = FrameLayout.LayoutParams(targetW, targetH, Gravity.CENTER)
        videoSurface.layoutParams = lp
    }

    override fun onStreamStopped(reason: String) {
        isStreaming = false
        gamepadSeen = false
        discoveryService?.start()
        runOnUiThread {
            hudOverlay.visibility = View.GONE
            idleOverlay.visibility = View.VISIBLE
            videoSurface.visibility = View.INVISIBLE
            statusText.text = getString(R.string.waiting_title)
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
            for (ni in interfaces) {
                if (!ni.isUp || ni.isLoopback) continue
                for (addr in ni.inetAddresses) {
                    if (!addr.isLoopbackAddress && addr is Inet4Address) {
                        val ip = addr.hostAddress
                        if (ip != null && !ip.startsWith("169.254.")) {
                            return ip
                        }
                    }
                }
            }
        } catch (_: Exception) {}
        return null
    }

    companion object {
        private const val PREFS_NAME = "localcast"
        private const val KEY_PIN_ENABLED = "pin_enabled"
        private const val KEY_PIN_CODE = "pin_code"
        private const val KEY_TRUSTED_SENDERS = "trusted_senders"
    }
}
