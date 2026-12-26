package com.zerolag.display

import android.net.LocalServerSocket
import android.net.LocalSocket
import android.os.Process
import android.util.Log
import java.io.DataInputStream
import java.io.EOFException
import java.io.IOException

/**
 * High-priority USB socket listener bound to `LocalServerSocket("usbmirror")`.
 * Accepts incoming connections tunneled by `adb forward tcp:5555 localabstract:usbmirror`,
 * feeds video/config NAL packets directly into [VideoDecoder], and binds [TouchInputSender]
 * to the active socket output stream. Resets cleanly on disconnect and loops forever.
 */
class UsbMirrorServer(
    private val decoder: VideoDecoder,
    private val audioPlayer: AudioPlayer,
    private val touchSender: TouchInputSender
) {
    @Volatile
    private var running = false
    private var serverSocket: LocalServerSocket? = null
    private var activeClient: LocalSocket? = null
    private var listenerThread: Thread? = null

    fun start() {
        if (running) return
        running = true
        listenerThread = Thread({
            Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_DISPLAY)
            runServerLoop()
        }, "UsbMirrorServer").apply {
            isDaemon = true
            start()
        }
    }

    fun stop() {
        running = false
        try {
            activeClient?.close()
        } catch (_: Exception) {
        }
        activeClient = null
        try {
            serverSocket?.close()
        } catch (_: Exception) {
        }
        serverSocket = null
        listenerThread?.interrupt()
        listenerThread = null
    }

    private fun runServerLoop() {
        var packetBuf = ByteArray(1024 * 1024)

        while (running) {
            var server: LocalServerSocket? = null
            try {
                server = LocalServerSocket(Protocol.SOCKET_NAME)
                serverSocket = server
                Log.i(TAG, "Listening on localabstract:${Protocol.SOCKET_NAME}")

                while (running) {
                    val client = server.accept()
                    activeClient = client
                    Log.i(TAG, "USB host connected")

                    try {
                        touchSender.attachOutput(client.outputStream)
                        val input = DataInputStream(client.inputStream)

                        while (running) {
                            val payloadLen = input.readInt()
                            if (payloadLen <= 1 || payloadLen > MAX_PACKET_BYTES) {
                                Log.w(TAG, "Invalid payload length: $payloadLen; resetting connection")
                                break
                            }

                            val packetType = input.readByte()
                            val dataLen = payloadLen - 1
                            if (dataLen > packetBuf.size) {
                                packetBuf = ByteArray(dataLen)
                            }
                            input.readFully(packetBuf, 0, dataLen)

                            when (packetType) {
                                Protocol.PACKET_CODEC_CONFIG -> decoder.onCodecConfig(packetBuf, dataLen)
                                Protocol.PACKET_VIDEO_NAL -> decoder.onVideoFrame(packetBuf, dataLen)
                                Protocol.PACKET_AUDIO_PCM -> audioPlayer.onAudioPcm(packetBuf, dataLen)
                                else -> Log.w(TAG, "Ignoring unknown packet type: 0x${(packetType.toInt() and 0xFF).toString(16)}")
                            }
                        }
                    } catch (_: EOFException) {
                        Log.i(TAG, "USB host disconnected")
                    } catch (e: IOException) {
                        if (running) {
                            Log.i(TAG, "USB stream closed: ${e.message}")
                        }
                    } finally {
                        touchSender.attachOutput(null)
                        decoder.resetSession()
                        audioPlayer.resetSession()
                        try {
                            client.close()
                        } catch (_: Exception) {
                        }
                        activeClient = null
                    }
                }
            } catch (e: IOException) {
                if (running) {
                    Log.w(TAG, "LocalServerSocket error: ${e.message}; retrying")
                    try {
                        Thread.sleep(300)
                    } catch (_: InterruptedException) {
                        break
                    }
                }
            } finally {
                try {
                    server?.close()
                } catch (_: Exception) {
                }
                if (serverSocket === server) {
                    serverSocket = null
                }
            }
        }
    }

    companion object {
        private const val TAG = "ZeroLagUsbServer"
        private const val MAX_PACKET_BYTES = 16 * 1024 * 1024
    }
}
