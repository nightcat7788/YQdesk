package com.yqdesk.yqdesk_flutter

import java.util.ArrayDeque

/** Serial codec callbacks and compressed packets can arrive in either order. */
internal class YqVideoQueue(
    private val submit: (Int, Packet) -> Unit,
    private val onFirstFrame: () -> Unit,
) {
    class Packet(
        val keyframe: Boolean,
        val ptsUs: Long,
        val data: ByteArray,
        val legacy: Boolean,
        val reply: (Boolean) -> Unit,
    )

    private val inputs = ArrayDeque<Int>()
    private val packets = ArrayDeque<Packet>()
    private var firstLegacyReply: ((Boolean) -> Unit)? = null
    private var rendered = false
    private var closed = false

    val waiting get() = packets.isNotEmpty() || firstLegacyReply != null

    fun offer(packet: Packet) {
        // Dart has at most three requests in flight. Keep their original order.
        if (closed || packets.size >= 3) {
            packet.reply(false)
            return
        }
        packets.addLast(packet)
        drain()
    }

    fun inputAvailable(index: Int) {
        if (closed) return
        inputs.addLast(index)
        drain()
    }

    private fun drain() {
        while (inputs.isNotEmpty() && packets.isNotEmpty()) {
            val packet = packets.first
            // Keep the reply queued until the codec accepts the entire packet.
            submit(inputs.removeFirst(), packet)
            packets.removeFirst()
            if (packet.legacy && !rendered && firstLegacyReply == null) {
                // An older Flutter build only understands the method reply.
                firstLegacyReply = packet.reply
            } else {
                packet.reply(rendered)
            }
        }
    }

    fun outputAvailable(renderable: Boolean, release: (Boolean) -> Unit) {
        if (closed) return // stop/release already reclaimed the codec's buffers
        release(renderable)
        if (!renderable || rendered) return
        rendered = true
        firstLegacyReply?.invoke(true)
        firstLegacyReply = null
        onFirstFrame()
    }

    fun close() {
        closed = true
        inputs.clear()
        while (packets.isNotEmpty()) packets.removeFirst().reply(false)
        firstLegacyReply?.invoke(false)
        firstLegacyReply = null
    }
}
