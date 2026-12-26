package com.zerolag.display

import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Process
import android.util.Log
import android.view.Surface
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Zero-buffering hardware MediaCodec decoder bound directly to SurfaceView's Surface.
 *
 * Hard constraints enforced:
 * - Hardware-accelerated decoder selection (prefers Snapdragon low-latency codec when available).
 * - `MediaFormat.KEY_LOW_LATENCY = 1` and `MediaFormat.KEY_PRIORITY = 0` (realtime).
 * - `VIDEO_SCALING_MODE_SCALE_TO_FIT`.
 * - Seamless mid-stream reconfiguration whenever a new `0x02` SPS/PPS packet arrives.
 * - Dedicated urgent output drain thread renders immediately and drops stale frames if a newer
 *   decoded frame is already queued.
 */
class VideoDecoder(
    private val onVideoSizeChanged: (width: Int, height: Int) -> Unit
) {
    private val lock = Any()

    @Volatile
    private var surface: Surface? = null

    private var codec: MediaCodec? = null
    private var currentMime: String = MediaFormat.MIMETYPE_VIDEO_AVC
    private var lastConfig: ByteArray? = null
    private var drainRunning = AtomicBoolean(false)
    private var drainThread: Thread? = null
    private var ptsUs: Long = 0L

    fun setSurface(newSurface: Surface?) {
        val pendingConfig: ByteArray?
        synchronized(lock) {
            if (surface === newSurface) return
            surface = newSurface
            if (newSurface == null) {
                releaseCodecLocked()
                return
            }
            pendingConfig = lastConfig
        }
        // If codec config already arrived before the Surface became ready, start decoding immediately
        if (pendingConfig != null) {
            onCodecConfig(pendingConfig, pendingConfig.size)
        }
    }

    /**
     * Handles a `0x02` Codec Config packet (Annex-B SPS/PPS or VPS/SPS/PPS).
     * Dynamically reconfigures MediaCodec on resolution/codec changes without dropping the USB socket.
     */
    fun onCodecConfig(data: ByteArray, length: Int) {
        val configCopy = data.copyOf(length)
        val mime = Protocol.detectMimeFromAnnexB(configCopy, length)

        synchronized(lock) {
            val activeSurface = surface
            val configChanged = lastConfig == null || !lastConfig!!.contentEquals(configCopy) || mime != currentMime
            lastConfig = configCopy
            currentMime = mime

            if (activeSurface == null || !activeSurface.isValid) {
                return
            }

            if (codec == null || configChanged) {
                Log.i(TAG, "Configuring hardware MediaCodec ($mime, config=${length}B)")
                reconfigureCodecLocked(activeSurface, mime, configCopy)
            } else {
                queueInputLocked(configCopy, length, MediaCodec.BUFFER_FLAG_CODEC_CONFIG)
            }
        }
    }

    /**
     * Feeds a `0x01` Video NAL frame directly into MediaCodec with zero buffering.
     */
    fun onVideoFrame(data: ByteArray, length: Int) {
        synchronized(lock) {
            val activeSurface = surface ?: return
            if (!activeSurface.isValid) return

            if (codec == null) {
                val cfg = lastConfig
                val mime = if (cfg != null) {
                    Protocol.detectMimeFromAnnexB(cfg, cfg.size)
                } else {
                    Protocol.detectMimeFromAnnexB(data, length)
                }
                reconfigureCodecLocked(activeSurface, mime, cfg)
            }

            queueInputLocked(data, length, 0)
        }
    }

    /**
     * Resets the decoder cleanly when the USB host disconnects so the next session starts fresh.
     */
    fun resetSession() {
        synchronized(lock) {
            releaseCodecLocked()
            lastConfig = null
            ptsUs = 0L
        }
    }

    fun release() {
        synchronized(lock) {
            surface = null
            releaseCodecLocked()
            lastConfig = null
        }
    }

    private fun reconfigureCodecLocked(targetSurface: Surface, mime: String, configBytes: ByteArray?) {
        releaseCodecLocked()

        try {
            val decoder = createLowLatencyHardwareDecoder(mime)
            val format = MediaFormat.createVideoFormat(mime, DEFAULT_WIDTH, DEFAULT_HEIGHT).apply {
                setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                setInteger(MediaFormat.KEY_PRIORITY, 0) // 0 = realtime priority
                setInteger(MediaFormat.KEY_OPERATING_RATE, 120)
                setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, MAX_INPUT_BYTES)
                if (configBytes != null && configBytes.isNotEmpty()) {
                    setByteBuffer("csd-0", java.nio.ByteBuffer.wrap(configBytes))
                }
            }

            decoder.configure(format, targetSurface, null, 0)
            decoder.setVideoScalingMode(MediaCodec.VIDEO_SCALING_MODE_SCALE_TO_FIT)
            decoder.start()

            codec = decoder
            ptsUs = 0L

            if (configBytes != null && configBytes.isNotEmpty()) {
                queueInputLocked(configBytes, configBytes.size, MediaCodec.BUFFER_FLAG_CODEC_CONFIG)
            }

            startDrainThreadLocked(decoder)
        } catch (e: Exception) {
            Log.e(TAG, "Failed to configure hardware MediaCodec ($mime): ${e.message}", e)
            releaseCodecLocked()
        }
    }

    private fun queueInputLocked(data: ByteArray, length: Int, flags: Int) {
        val decoder = codec ?: return
        try {
            val inputIndex = decoder.dequeueInputBuffer(INPUT_TIMEOUT_US)
            if (inputIndex >= 0) {
                val inputBuffer = decoder.getInputBuffer(inputIndex) ?: return
                inputBuffer.clear()
                if (length > inputBuffer.capacity()) {
                    Log.w(TAG, "NAL frame ($length B) exceeds input buffer (${inputBuffer.capacity()} B); dropping")
                    decoder.queueInputBuffer(inputIndex, 0, 0, 0L, 0)
                    return
                }
                inputBuffer.put(data, 0, length)
                val timestamp = if ((flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0) {
                    0L
                } else {
                    ptsUs += FRAME_STEP_US
                    ptsUs
                }
                decoder.queueInputBuffer(inputIndex, 0, length, timestamp, flags)
            }
        } catch (e: IllegalStateException) {
            Log.w(TAG, "MediaCodec input state reset: ${e.message}")
            releaseCodecLocked()
        }
    }

    private fun startDrainThreadLocked(decoder: MediaCodec) {
        drainRunning.set(true)
        val thread = Thread({
            Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_DISPLAY)
            val info = MediaCodec.BufferInfo()
            val peekInfo = MediaCodec.BufferInfo()

            while (drainRunning.get()) {
                try {
                    val outIndex = decoder.dequeueOutputBuffer(info, OUTPUT_TIMEOUT_US)
                    when {
                        outIndex >= 0 -> {
                            // Drop stale decoded frames if a newer output buffer is already ready
                            var latestIndex = outIndex
                            while (drainRunning.get()) {
                                val nextIndex = decoder.dequeueOutputBuffer(peekInfo, 0L)
                                if (nextIndex >= 0) {
                                    decoder.releaseOutputBuffer(latestIndex, false)
                                    latestIndex = nextIndex
                                } else {
                                    if (nextIndex == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                                        handleOutputFormatChanged(decoder.outputFormat)
                                    }
                                    break
                                }
                            }
                            decoder.releaseOutputBuffer(latestIndex, true)
                        }

                        outIndex == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED -> {
                            handleOutputFormatChanged(decoder.outputFormat)
                        }

                        outIndex == MediaCodec.INFO_TRY_AGAIN_LATER -> {
                            // Normal idle poll
                        }
                    }
                } catch (_: IllegalStateException) {
                    break
                } catch (e: Exception) {
                    Log.w(TAG, "Output drain error: ${e.message}")
                    break
                }
            }
        }, "MediaCodecDrain").apply {
            isDaemon = true
            start()
        }
        drainThread = thread
    }

    private fun handleOutputFormatChanged(format: MediaFormat) {
        val width = if (format.containsKey("crop-right") && format.containsKey("crop-left")) {
            format.getInteger("crop-right") - format.getInteger("crop-left") + 1
        } else if (format.containsKey(MediaFormat.KEY_WIDTH)) {
            format.getInteger(MediaFormat.KEY_WIDTH)
        } else {
            return
        }

        val height = if (format.containsKey("crop-bottom") && format.containsKey("crop-top")) {
            format.getInteger("crop-bottom") - format.getInteger("crop-top") + 1
        } else if (format.containsKey(MediaFormat.KEY_HEIGHT)) {
            format.getInteger(MediaFormat.KEY_HEIGHT)
        } else {
            return
        }

        if (width > 0 && height > 0) {
            Log.i(TAG, "Output video format changed -> ${width}x${height}")
            onVideoSizeChanged(width, height)
        }
    }

    private fun releaseCodecLocked() {
        drainRunning.set(false)
        val decoder = codec
        codec = null
        val thread = drainThread
        drainThread = null

        if (decoder != null) {
            try {
                decoder.stop()
            } catch (_: Exception) {
            }
            try {
                decoder.release()
            } catch (_: Exception) {
            }
        }
        if (thread != null && thread !== Thread.currentThread()) {
            try {
                thread.join(150)
            } catch (_: InterruptedException) {
            }
        }
    }

    private fun createLowLatencyHardwareDecoder(mime: String): MediaCodec {
        val list = MediaCodecList(MediaCodecList.REGULAR_CODECS)
        var bestHwCodec: String? = null

        for (info in list.codecInfos) {
            if (info.isEncoder || !info.isHardwareAccelerated) continue
            if (!info.supportedTypes.any { it.equals(mime, ignoreCase = true) }) continue

            val caps = try {
                info.getCapabilitiesForType(mime)
            } catch (_: Exception) {
                continue
            }

            if (caps.isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency)) {
                Log.i(TAG, "Selected low-latency hardware decoder: ${info.name}")
                return MediaCodec.createByCodecName(info.name)
            }
            if (bestHwCodec == null) {
                bestHwCodec = info.name
            }
        }

        if (bestHwCodec != null) {
            Log.i(TAG, "Selected hardware decoder: $bestHwCodec")
            return MediaCodec.createByCodecName(bestHwCodec)
        }
        return MediaCodec.createDecoderByType(mime)
    }

    companion object {
        private const val TAG = "ZeroLagDecoder"
        private const val DEFAULT_WIDTH = 2560
        private const val DEFAULT_HEIGHT = 1600
        private const val MAX_INPUT_BYTES = 4 * 1024 * 1024
        private const val INPUT_TIMEOUT_US = 10_000L
        private const val OUTPUT_TIMEOUT_US = 5_000L
        private const val FRAME_STEP_US = 8_333L // ~120 Hz pacing metadata (rendered immediately)
    }
}
