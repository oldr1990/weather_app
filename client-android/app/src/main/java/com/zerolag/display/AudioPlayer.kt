package com.zerolag.display

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.os.Process
import android.util.Log
import java.util.concurrent.ArrayBlockingQueue

/**
 * Ultra-low-latency raw PCM audio player (48 kHz, 16-bit LE stereo) using Android's
 * AudioTrack `PERFORMANCE_MODE_LOW_LATENCY` FastTrack path on Snapdragon 8 Gen 2.
 *
 * Zero jitter buffer: uses the exact hardware minimum buffer size and drops stale chunks
 * if backpressured so audio never drifts behind video.
 */
class AudioPlayer {
    private val queue = ArrayBlockingQueue<ByteArray>(MAX_QUEUED_CHUNKS)
    private val trackLock = Any()

    @Volatile
    private var running = false
    private var workerThread: Thread? = null
    private var audioTrack: AudioTrack? = null

    fun start() {
        if (running) return
        running = true
        workerThread = Thread({
            Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
            while (running) {
                val pcm = try {
                    queue.take()
                } catch (_: InterruptedException) {
                    break
                }
                writePcm(pcm)
            }
        }, "ZeroLagAudio").apply {
            isDaemon = true
            start()
        }
    }

    fun onAudioPcm(data: ByteArray, length: Int) {
        if (!running || length <= 0) return
        val copy = data.copyOf(length)
        // Drop oldest chunk if backpressured so latency stays pinned near zero
        if (!queue.offer(copy)) {
            queue.poll()
            queue.offer(copy)
        }
    }

    fun resetSession() {
        queue.clear()
        synchronized(trackLock) {
            val track = audioTrack ?: return
            try {
                if (track.playState == AudioTrack.PLAYSTATE_PLAYING) {
                    track.pause()
                }
                track.flush()
            } catch (_: Exception) {
            }
        }
    }

    fun release() {
        running = false
        queue.clear()
        workerThread?.interrupt()
        workerThread = null
        synchronized(trackLock) {
            val track = audioTrack
            audioTrack = null
            if (track != null) {
                try {
                    track.stop()
                } catch (_: Exception) {
                }
                try {
                    track.release()
                } catch (_: Exception) {
                }
            }
        }
    }

    private fun writePcm(pcm: ByteArray) {
        synchronized(trackLock) {
            val track = ensureTrackLocked() ?: return
            try {
                if (track.playState != AudioTrack.PLAYSTATE_PLAYING) {
                    track.play()
                }
                track.write(pcm, 0, pcm.size, AudioTrack.WRITE_BLOCKING)
            } catch (e: Exception) {
                Log.w(TAG, "AudioTrack write error: ${e.message}")
            }
        }
    }

    private fun ensureTrackLocked(): AudioTrack? {
        audioTrack?.let { return it }

        val minBuf = AudioTrack.getMinBufferSize(
            SAMPLE_RATE,
            AudioFormat.CHANNEL_OUT_STEREO,
            AudioFormat.ENCODING_PCM_16BIT
        )
        if (minBuf <= 0) {
            Log.e(TAG, "Invalid AudioTrack minBufferSize: $minBuf")
            return null
        }

        return try {
            val attrs = AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_GAME)
                .setContentType(AudioAttributes.CONTENT_TYPE_UNKNOWN)
                .build()

            val format = AudioFormat.Builder()
                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                .setSampleRate(SAMPLE_RATE)
                .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
                .build()

            val track = AudioTrack.Builder()
                .setAudioAttributes(attrs)
                .setAudioFormat(format)
                .setTransferMode(AudioTrack.MODE_STREAM)
                .setBufferSizeInBytes(minBuf)
                .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
                .build()

            Log.i(TAG, "AudioTrack initialized (48kHz stereo PCM, low-latency, minBuf=${minBuf}B)")
            audioTrack = track
            track
        } catch (e: Exception) {
            Log.e(TAG, "Failed to initialize AudioTrack: ${e.message}", e)
            null
        }
    }

    companion object {
        private const val TAG = "ZeroLagAudio"
        private const val SAMPLE_RATE = 48_000
        private const val MAX_QUEUED_CHUNKS = 3
    }
}
