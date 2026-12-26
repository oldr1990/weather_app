package com.zerolag.display

import android.annotation.SuppressLint
import android.app.Activity
import android.graphics.Color
import android.os.Bundle
import android.view.Gravity
import android.view.MotionEvent
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.WindowManager
import android.widget.FrameLayout
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat

/**
 * Zero-UI fullscreen external display surface for Samsung Galaxy Tab S9 (2560x1600 @ 120Hz).
 *
 * - Pure black canvas with zero buttons, menus, or overlays.
 * - Hardware-backed SurfaceView (never TextureView) for direct overlay composition.
 * - Requests 120Hz display refresh rate via preferredDisplayModeId + Surface.setFrameRate.
 * - Auto-scales 16:10 resolutions edge-to-edge and letterboxes non-16:10 accurately.
 * - Forwards multi-touch finger + S Pen stylus (with pressure & hover) immediately over USB.
 */
class MainActivity : Activity(), SurfaceHolder.Callback {

    private lateinit var rootContainer: FrameLayout
    private lateinit var surfaceView: SurfaceView

    private lateinit var touchSender: TouchInputSender
    private lateinit var decoder: VideoDecoder
    private lateinit var audioPlayer: AudioPlayer
    private lateinit var usbServer: UsbMirrorServer

    private var videoWidth = 2560
    private var videoHeight = 1600

    @SuppressLint("ClickableViewAccessibility")
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        configureFullscreenAndRefreshRate()

        rootContainer = FrameLayout(this).apply {
            setBackgroundColor(Color.BLACK)
        }

        surfaceView = SurfaceView(this).apply {
            holder.addCallback(this@MainActivity)
            setOnTouchListener { view, event -> handleTouchEvent(view.width, view.height, event) }
            setOnHoverListener { view, event -> handleHoverEvent(view.width, view.height, event) }
        }

        rootContainer.addView(
            surfaceView,
            FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT,
                Gravity.CENTER
            )
        )
        rootContainer.addOnLayoutChangeListener { _, _, _, _, _, _, _, _, _ ->
            updateSurfaceAspectRatio()
        }

        setContentView(rootContainer)

        touchSender = TouchInputSender().apply { start() }
        audioPlayer = AudioPlayer().apply { start() }
        decoder = VideoDecoder { w, h ->
            runOnUiThread {
                if (videoWidth != w || videoHeight != h) {
                    videoWidth = w
                    videoHeight = h
                    updateSurfaceAspectRatio()
                }
            }
        }
        usbServer = UsbMirrorServer(decoder, audioPlayer, touchSender).apply { start() }
    }

    override fun onResume() {
        super.onResume()
        hideSystemBars()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) {
            hideSystemBars()
        }
    }

    override fun onDestroy() {
        usbServer.stop()
        decoder.release()
        audioPlayer.release()
        touchSender.stop()
        super.onDestroy()
    }

    override fun surfaceCreated(holder: SurfaceHolder) {
        val surface = holder.surface
        if (surface != null && surface.isValid) {
            surface.setFrameRate(
                120f,
                Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE,
                Surface.CHANGE_FRAME_RATE_ONLY_IF_SEAMLESS
            )
            decoder.setSurface(surface)
        }
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
        val surface = holder.surface
        if (surface != null && surface.isValid) {
            surface.setFrameRate(
                120f,
                Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE,
                Surface.CHANGE_FRAME_RATE_ONLY_IF_SEAMLESS
            )
            decoder.setSurface(surface)
        }
    }

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        decoder.setSurface(null)
    }

    private fun configureFullscreenAndRefreshRate() {
        WindowCompat.setDecorFitsSystemWindows(window, false)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)

        val attrs = window.attributes
        attrs.layoutInDisplayCutoutMode =
            WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES

        // Request highest refresh rate (120Hz on Galaxy Tab S9) at native display resolution
        val activeDisplay = display
        if (activeDisplay != null) {
            val currentMode = activeDisplay.mode
            val bestMode = activeDisplay.supportedModes
                .filter {
                    it.physicalWidth == currentMode.physicalWidth &&
                        it.physicalHeight == currentMode.physicalHeight
                }
                .maxByOrNull { it.refreshRate }
            if (bestMode != null) {
                attrs.preferredDisplayModeId = bestMode.modeId
            }
        }
        window.attributes = attrs
        hideSystemBars()
    }

    private fun hideSystemBars() {
        val controller = WindowInsetsControllerCompat(window, window.decorView)
        controller.systemBarsBehavior =
            WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        controller.hide(WindowInsetsCompat.Type.systemBars())
    }

    private fun updateSurfaceAspectRatio() {
        val containerW = rootContainer.width
        val containerH = rootContainer.height
        if (containerW <= 0 || containerH <= 0 || videoWidth <= 0 || videoHeight <= 0) return

        val containerAspect = containerW.toFloat() / containerH.toFloat()
        val videoAspect = videoWidth.toFloat() / videoHeight.toFloat()

        val targetW: Int
        val targetH: Int
        if (kotlin.math.abs(containerAspect - videoAspect) < 0.005f) {
            // Exact match (e.g., 16:10 on Galaxy Tab S9 2560x1600) -> edge-to-edge full screen
            targetW = containerW
            targetH = containerH
        } else if (videoAspect > containerAspect) {
            targetW = containerW
            targetH = (containerW / videoAspect).toInt().coerceAtLeast(1)
        } else {
            targetH = containerH
            targetW = (containerH * videoAspect).toInt().coerceAtLeast(1)
        }

        val lp = surfaceView.layoutParams as FrameLayout.LayoutParams
        if (lp.width != targetW || lp.height != targetH) {
            lp.width = targetW
            lp.height = targetH
            lp.gravity = Gravity.CENTER
            surfaceView.layoutParams = lp
        }
    }

    private fun handleTouchEvent(viewWidth: Int, viewHeight: Int, event: MotionEvent): Boolean {
        if (viewWidth <= 0 || viewHeight <= 0) return true

        val invW = 1f / viewWidth.toFloat()
        val invH = 1f / viewHeight.toFloat()

        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN,
            MotionEvent.ACTION_POINTER_DOWN -> {
                val idx = event.actionIndex
                touchSender.send(
                    action = Protocol.ACTION_DOWN,
                    toolType = mapToolType(event.getToolType(idx)),
                    pointerId = event.getPointerId(idx),
                    normX = event.getX(idx) * invW,
                    normY = event.getY(idx) * invH,
                    pressure = event.getPressure(idx)
                )
            }

            MotionEvent.ACTION_MOVE -> {
                for (i in 0 until event.pointerCount) {
                    touchSender.send(
                        action = Protocol.ACTION_MOVE,
                        toolType = mapToolType(event.getToolType(i)),
                        pointerId = event.getPointerId(i),
                        normX = event.getX(i) * invW,
                        normY = event.getY(i) * invH,
                        pressure = event.getPressure(i)
                    )
                }
            }

            MotionEvent.ACTION_UP,
            MotionEvent.ACTION_POINTER_UP -> {
                val idx = event.actionIndex
                touchSender.send(
                    action = Protocol.ACTION_UP,
                    toolType = mapToolType(event.getToolType(idx)),
                    pointerId = event.getPointerId(idx),
                    normX = event.getX(idx) * invW,
                    normY = event.getY(idx) * invH,
                    pressure = 0f
                )
            }

            MotionEvent.ACTION_CANCEL -> {
                for (i in 0 until event.pointerCount) {
                    touchSender.send(
                        action = Protocol.ACTION_UP,
                        toolType = mapToolType(event.getToolType(i)),
                        pointerId = event.getPointerId(i),
                        normX = event.getX(i) * invW,
                        normY = event.getY(i) * invH,
                        pressure = 0f
                    )
                }
            }
        }
        return true
    }

    private fun handleHoverEvent(viewWidth: Int, viewHeight: Int, event: MotionEvent): Boolean {
        if (viewWidth <= 0 || viewHeight <= 0) return false
        if (event.pointerCount <= 0) return false

        when (event.actionMasked) {
            MotionEvent.ACTION_HOVER_ENTER,
            MotionEvent.ACTION_HOVER_MOVE -> {
                val tool = mapToolType(event.getToolType(0))
                if (tool == Protocol.TOOL_STYLUS) {
                    touchSender.send(
                        action = Protocol.ACTION_HOVER,
                        toolType = Protocol.TOOL_STYLUS,
                        pointerId = event.getPointerId(0),
                        normX = event.getX(0) / viewWidth.toFloat(),
                        normY = event.getY(0) / viewHeight.toFloat(),
                        pressure = 0f
                    )
                    return true
                }
            }
        }
        return false
    }

    private fun mapToolType(androidToolType: Int): Byte {
        return when (androidToolType) {
            MotionEvent.TOOL_TYPE_STYLUS,
            MotionEvent.TOOL_TYPE_ERASER -> Protocol.TOOL_STYLUS
            else -> Protocol.TOOL_FINGER
        }
    }
}
