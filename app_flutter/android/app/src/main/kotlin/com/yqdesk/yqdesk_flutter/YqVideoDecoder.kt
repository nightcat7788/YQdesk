package com.yqdesk.yqdesk_flutter

import android.graphics.SurfaceTexture
import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Build
import android.os.Handler
import android.view.Surface

/** One decoder per stream generation and output size. Only the worker touches MediaCodec. */
internal class YqVideoDecoder(
    private val worker: Handler,
    private val texture: SurfaceTexture,
    private val surface: Surface,
    val format: Format,
    onFirstFrame: () -> Unit,
) : MediaCodec.Callback() {
    data class Format(val mime: String, val width: Int, val height: Int, val generation: Long)

    @Volatile
    var cancelled = false
        private set

    private var codec: MediaCodec? = null
    private val queue = YqVideoQueue(::submit, onFirstFrame)
    private val stalled = Runnable { if (queue.waiting) release() }
    private var deadlineArmed = false

    fun push(packet: YqVideoQueue.Packet) {
        val posted = worker.post {
            if (cancelled) {
                packet.reply(false)
                return@post
            }
            try {
                queue.offer(packet)
                if (codec == null) start()
                // A stuck codec must not hold all three Dart requests indefinitely.
                // There is no polling once a normal packet has been submitted.
                updateDeadline()
            } catch (_: Exception) {
                release()
            }
        }
        if (!posted) packet.reply(false)
    }

    fun cancel() {
        cancelled = true
        worker.post { release() }
    }

    private fun start() {
        check(surface.isValid)
        texture.setDefaultBufferSize(format.width, format.height)
        val settings = MediaFormat.createVideoFormat(format.mime, format.width, format.height)
        val maxInputBytes = (format.width.toLong() * format.height.toLong())
            .coerceIn(512L * 1024L, 8L * 1024L * 1024L)
            .toInt()
        settings.setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, maxInputBytes)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            settings.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
        }
        val decoder = MediaCodec.createDecoderByType(format.mime)
        codec = decoder // also clean up a partially configured codec
        decoder.setCallback(this, worker)
        decoder.configure(settings, surface, null, 0)
        decoder.start()
    }

    private fun submit(index: Int, packet: YqVideoQueue.Packet) {
        val current = checkNotNull(codec)
        val buffer = checkNotNull(current.getInputBuffer(index))
        buffer.clear()
        if (packet.data.size > buffer.remaining()) {
            // Return buffer empty instead of crashing/restarting the decoder in a loop.
            current.queueInputBuffer(index, 0, 0, packet.ptsUs, 0)
            return
        }
        buffer.put(packet.data)
        val flags = if (packet.keyframe) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
        current.queueInputBuffer(index, 0, packet.data.size, packet.ptsUs, flags)
    }

    override fun onInputBufferAvailable(codec: MediaCodec, index: Int) {
        if (codec !== this.codec || cancelled) return
        try {
            queue.inputAvailable(index)
            updateDeadline(inputProgress = true)
        } catch (_: Exception) {
            release()
        }
    }

    override fun onOutputBufferAvailable(codec: MediaCodec, index: Int, info: MediaCodec.BufferInfo) {
        if (codec !== this.codec) return
        try {
            val picture = info.size > 0 && (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) == 0
            val valid = surface.isValid
            queue.outputAvailable(picture && valid && !cancelled) { render ->
                codec.releaseOutputBuffer(index, render)
            }
            if (!valid) release() else updateDeadline()
        } catch (_: Exception) {
            release()
        }
    }

    override fun onOutputFormatChanged(codec: MediaCodec, format: MediaFormat) = Unit

    override fun onError(codec: MediaCodec, error: MediaCodec.CodecException) {
        if (codec === this.codec) release()
    }

    private fun updateDeadline(inputProgress: Boolean = false) {
        if (deadlineArmed && (!queue.waiting || inputProgress)) {
            worker.removeCallbacks(stalled)
            deadlineArmed = false
        }
        if (!deadlineArmed && queue.waiting) {
            deadlineArmed = worker.postDelayed(stalled, 3000)
        }
    }

    private fun release() {
        cancelled = true
        worker.removeCallbacks(stalled)
        val current = codec
        codec = null
        queue.close()
        if (current != null) {
            runCatching { current.stop() }
            runCatching { current.release() }
        }
    }
}
