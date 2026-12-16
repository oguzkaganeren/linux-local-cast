package com.localcast.tv

import android.os.Build
import android.os.Bundle
import android.util.DisplayMetrics
import android.view.Gravity
import android.view.KeyEvent
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import androidx.appcompat.app.AppCompatActivity
import java.net.Inet4Address
import java.net.NetworkInterface

class MainActivity : AppCompatActivity(), SurfaceHolder.Callback, StreamCallbacks {

    private lateinit var videoSurface: SurfaceView
    private lateinit var idleOverlay: LinearLayout
    private lateinit var statusText: TextView
    private lateinit var deviceNameText: TextView
    private lateinit var ipAddressText: TextView

    private var discoveryService: DiscoveryService? = null
    private var streamReceiver: StreamReceiver? = null
    @Volatile
    private var currentSurface: Surface? = null
    @Volatile
    private var isStreaming: Boolean = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        setContentView(R.layout.activity_main)

        videoSurface = findViewById(R.id.videoSurface)
        idleOverlay = findViewById(R.id.idleOverlay)
        statusText = findViewById(R.id.statusText)
        deviceNameText = findViewById(R.id.deviceNameText)
        ipAddressText = findViewById(R.id.ipAddressText)

        videoSurface.holder.addCallback(this)

        val tvName = "Android TV (${Build.MODEL})"
        val localIp = getLocalIpv4Address() ?: getString(R.string.no_network)
        deviceNameText.text = tvName
        ipAddressText.text = "$localIp:${Protocol.STREAM_PORT}"

        val (width, height) = getPhysicalScreenSize()

        discoveryService = DiscoveryService(this, tvName, width, height).also { it.start() }
        streamReceiver = StreamReceiver(this, this).also { it.start() }
    }

    override fun onDestroy() {
        super.onDestroy()
        streamReceiver?.stop()
        discoveryService?.stop()
    }

    override fun onKeyDown(keyCode: Int, event: KeyEvent?): Boolean {
        if (keyCode == KeyEvent.KEYCODE_BACK && isStreaming) {
            streamReceiver?.stopCurrentSession()
            return true
        }
        return super.onKeyDown(keyCode, event)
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
        runOnUiThread {
            applyVideoAspectRatio(width, height)
            videoSurface.visibility = View.VISIBLE
            idleOverlay.visibility = View.GONE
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

        val (targetW, targetH) = if (kotlin.math.abs(videoAspect - containerAspect) < 0.02f) {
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
        runOnUiThread {
            idleOverlay.visibility = View.VISIBLE
            videoSurface.visibility = View.INVISIBLE
            statusText.text = getString(R.string.waiting_title)
            ipAddressText.text = "${getLocalIpv4Address() ?: getString(R.string.no_network)}:${Protocol.STREAM_PORT}"
        }
    }

    override fun getSurface(): Surface? = currentSurface

    /**
     * Reads true physical panel resolution (e.g. 3840x2160 on 4K Android TVs)
     * instead of Android TV's 1080p UI viewport size.
     */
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
}
