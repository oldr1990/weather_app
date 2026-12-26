package com.zerolag.display

import android.os.Process
import java.io.OutputStream
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.atomic.AtomicReference

/**
 * Zero-buffering touch & S Pen packet writer.
 * Runs on an urgent-priority background thread so the UI thread never blocks on socket I/O,
 * flushing every 17-byte packet immediately without batching.
 */
class TouchInputSender {
    private val outputStreamRef = AtomicReference<OutputStream?>(null)
    private val queue = ArrayBlockingQueue<ByteArray>(256)

    @Volatile
    private var running = false
    private var workerThread: Thread? = null

    fun start() {
        if (running) return
        running = true
        workerThread = Thread({
            Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_DISPLAY)
            while (running) {
                val packet = try {
                    queue.take()
                } catch (_: InterruptedException) {
                    break
                }
                val out = outputStreamRef.get() ?: continue
                try {
                    out.write(packet)
                    out.flush()
                } catch (_: Exception) {
                    outputStreamRef.compareAndSet(out, null)
                }
            }
        }, "TouchInputSender").apply {
            isDaemon = true
            start()
        }
    }

    fun attachOutput(out: OutputStream?) {
        queue.clear()
        outputStreamRef.set(out)
    }

    fun send(
        action: Byte,
        toolType: Byte,
        pointerId: Int,
        normX: Float,
        normY: Float,
        pressure: Float
    ) {
        if (outputStreamRef.get() == null) return
        val packet = Protocol.encodeTouchPacket(action, toolType, pointerId, normX, normY, pressure)
        // Drop oldest only if backpressured (never block UI thread or build input lag)
        if (!queue.offer(packet)) {
            queue.poll()
            queue.offer(packet)
        }
    }

    fun stop() {
        running = false
        outputStreamRef.set(null)
        queue.clear()
        workerThread?.interrupt()
        workerThread = null
    }
}
