package com.zerolag.display

import android.media.MediaFormat
import java.nio.ByteBuffer
import java.nio.ByteOrder

/**
 * Binary wire protocol constants and helpers strictly matching `architecture_spec.md`.
 * All multi-byte integers are Big-Endian (Network Byte Order).
 */
object Protocol {
    const val SOCKET_NAME = "usbmirror"

    // Host -> Client
    const val PACKET_VIDEO_NAL: Byte = 0x01
    const val PACKET_CODEC_CONFIG: Byte = 0x02
    const val PACKET_AUDIO_PCM: Byte = 0x03

    // Client -> Host (fixed 17-byte packet)
    const val PACKET_TOUCH_INPUT: Byte = 0x10
    const val TOUCH_PACKET_SIZE = 17

    const val ACTION_DOWN: Byte = 0
    const val ACTION_MOVE: Byte = 1
    const val ACTION_UP: Byte = 2
    const val ACTION_HOVER: Byte = 3

    const val TOOL_FINGER: Byte = 1
    const val TOOL_STYLUS: Byte = 2

    /**
     * Detects `video/avc` (H.264) vs `video/hevc` (H.265) from raw Annex-B codec config NAL units.
     * H.264 SPS = nal_type 7 (header & 0x1F), PPS = 8.
     * HEVC VPS = nal_type 32 ((header >> 1) & 0x3F), SPS = 33, PPS = 34.
     */
    fun detectMimeFromAnnexB(data: ByteArray, length: Int): String {
        var i = 0
        while (i + 4 < length) {
            val scLen = when {
                data[i] == 0.toByte() && data[i + 1] == 0.toByte() &&
                    data[i + 2] == 0.toByte() && data[i + 3] == 1.toByte() -> 4
                data[i] == 0.toByte() && data[i + 1] == 0.toByte() &&
                    data[i + 2] == 1.toByte() -> 3
                else -> 0
            }
            if (scLen > 0) {
                val nalHeader = data[i + scLen].toInt() and 0xFF
                val hevcType = (nalHeader ushr 1) and 0x3F
                if (hevcType == 32 || hevcType == 33 || hevcType == 34) {
                    return MediaFormat.MIMETYPE_VIDEO_HEVC
                }
                val avcType = nalHeader and 0x1F
                if (avcType == 7 || avcType == 8) {
                    return MediaFormat.MIMETYPE_VIDEO_AVC
                }
                i += scLen + 1
            } else {
                i++
            }
        }
        return MediaFormat.MIMETYPE_VIDEO_AVC
    }

    /**
     * Encodes a 17-byte Big-Endian Touch / S Pen input packet.
     */
    fun encodeTouchPacket(
        action: Byte,
        toolType: Byte,
        pointerId: Int,
        normX: Float,
        normY: Float,
        pressure: Float
    ): ByteArray {
        val buf = ByteBuffer.allocate(TOUCH_PACKET_SIZE).order(ByteOrder.BIG_ENDIAN)
        buf.put(PACKET_TOUCH_INPUT)
        buf.put(action)
        buf.put(toolType)
        buf.putShort((pointerId and 0xFFFF).toShort())
        buf.putFloat(normX.coerceIn(0f, 1f))
        buf.putFloat(normY.coerceIn(0f, 1f))
        buf.putFloat(pressure.coerceIn(0f, 1f))
        return buf.array()
    }
}
