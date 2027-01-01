package com.yqdesk.yqdesk_flutter

import android.app.Activity
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.media.MediaFormat
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.view.Surface
import android.view.View
import io.flutter.plugin.common.MethodCall
import io.flutter.plugin.common.MethodChannel
import io.flutter.view.TextureRegistry
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Android hardware video decoder (MediaCodec -> SurfaceTexture -> Flutter Texture)
 * and low-latency AudioTrack PCM player speaking the same `com.yqdesk/video_texture`
 * MethodChannel contract as the Windows DXGI runner.
 */
class YqAndroidMediaEngine(
    private val activity: Activity,
    private val textureRegistry: TextureRegistry,
    private val channel: MethodChannel,
) : MethodChannel.MethodCallHandler {

    private var textureEntry: TextureRegistry.SurfaceTextureEntry? = null
    private var outputSurface: Surface? = null
    private val main = Handler(Looper.getMainLooper())
    private val videoThread = HandlerThread("YQdesk-video").apply { start() }
    private val worker = Handler(videoThread.looper)
    private var decoder: YqVideoDecoder? = null
    private var generation = 0L

    private var audioTrack: AudioTrack? = null
    private var audioSampleRate: Int = 0
    private var audioChannels: Int = 0

    override fun onMethodCall(call: MethodCall, result: MethodChannel.Result) {
        when (call.method) {
            // The native runtime stores this installation's device identity here.
            "getDataDirectory" -> result.success(activity.noBackupFilesDir.resolve("YQdesk").absolutePath)
            "ensureTexture" -> result.success(ensureTexture())
            "disposeTexture" -> {
                disposeMedia()
                result.success(null)
            }
            "resetAndroidVideo" -> {
                val args = call.arguments as? Map<*, *>
                val next = (args?.get("generation") as? Number ?: call.arguments as? Number)?.toLong()
                if (next == null || next >= generation) {
                    generation = next ?: generation + 1
                    releaseDecoder()
                }
                result.success(null)
            }
            "pushVideoFrame" -> {
                val args = call.arguments as? Map<*, *>
                if (args == null) {
                    result.success(false)
                    return
                }
                val codecId = (args["codec"] as? Number)?.toInt() ?: 0
                val keyframe = args["keyframe"] as? Boolean ?: false
                val width = (args["width"] as? Number)?.toInt() ?: 1280
                val height = (args["height"] as? Number)?.toInt() ?: 720
                val ptsUs = (args["ptsUs"] as? Number)?.toLong() ?: 0L
                val data = args["data"] as? ByteArray
                val epoch = (args["generation"] as? Number)?.toLong()
                if (data == null || data.isEmpty() || width <= 0 || height <= 0 ||
                    (epoch != null && epoch < generation)
                ) {
                    result.success(false)
                    return
                }
                if (epoch != null) generation = epoch
                val mime = when (codecId) {
                    1 -> MediaFormat.MIMETYPE_VIDEO_HEVC
                    2 -> "video/av01"
                    else -> MediaFormat.MIMETYPE_VIDEO_AVC
                }
                val format = YqVideoDecoder.Format(mime, width, height, generation)
                val target = ensureDecoder(format)
                target.push(YqVideoQueue.Packet(keyframe, ptsUs, data, epoch == null) { rendered ->
                    main.post { result.success(rendered && isCurrent(target)) }
                })
            }
            "pushAudioPcm" -> {
                val args = call.arguments as? Map<*, *>
                val rate = (args?.get("sampleRate") as? Number)?.toInt() ?: 48000
                val channels = (args?.get("channels") as? Number)?.toInt() ?: 2
                val pcm = args?.get("pcm") as? ByteArray
                if (pcm != null && pcm.isNotEmpty()) {
                    playAudioPcm(rate, channels, pcm)
                }
                result.success(true)
            }
            "setFullscreen", "setBorderless" -> {
                val enabled = call.arguments == true
                setImmersiveMode(enabled)
                result.success(enabled)
            }
            "setCursorLocked" -> result.success(false)
            "pickFiles" -> result.success(emptyList<String>())
            else -> result.notImplemented()
        }
    }

    private fun ensureTexture(): Long {
        val existing = textureEntry
        if (existing != null) {
            return existing.id()
        }
        val entry = textureRegistry.createSurfaceTexture()
        try {
            outputSurface = Surface(entry.surfaceTexture())
        } catch (error: RuntimeException) {
            entry.release()
            throw error
        }
        textureEntry = entry
        return entry.id()
    }

    private fun isCurrent(target: YqVideoDecoder): Boolean =
        decoder === target && !target.cancelled && target.format.generation == generation

    private fun ensureDecoder(format: YqVideoDecoder.Format): YqVideoDecoder {
        val old = decoder
        if (old != null && !old.cancelled && old.format == format && outputSurface?.isValid == true) {
            return old
        }
        releaseDecoder()
        // A single IDR may arrive before the widget asks for its texture ID.
        ensureTexture()
        val texture = checkNotNull(textureEntry).surfaceTexture()
        val surface = checkNotNull(outputSurface)
        if (!surface.isValid) {
            worker.post { surface.release() }
            outputSurface = Surface(texture)
        }
        lateinit var next: YqVideoDecoder
        next = YqVideoDecoder(
            worker,
            texture,
            checkNotNull(outputSurface),
            format,
        ) {
            main.post {
                if (isCurrent(next)) {
                    channel.invokeMethod("onAndroidFrameReady", mapOf("generation" to format.generation))
                }
            }
        }
        decoder = next
        return next
    }

    private fun playAudioPcm(sampleRate: Int, channels: Int, pcm: ByteArray) {
        if (sampleRate !in 4000..192000) return
        if (audioTrack == null || audioSampleRate != sampleRate || audioChannels != channels) {
            releaseAudioTrack()
            audioTrack = try {
                val chMask = if (channels <= 1) AudioFormat.CHANNEL_OUT_MONO else AudioFormat.CHANNEL_OUT_STEREO
                val rawMinBuf = AudioTrack.getMinBufferSize(sampleRate, chMask, AudioFormat.ENCODING_PCM_16BIT)
                if (rawMinBuf <= 0) {
                    null
                } else {
                    val minBuf = rawMinBuf.coerceAtLeast(3840)
                    val attrs = AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_MEDIA)
                        .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION)
                        .build()
                    val fmt = AudioFormat.Builder()
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .setSampleRate(sampleRate)
                        .setChannelMask(chMask)
                        .build()
                    val builder = AudioTrack.Builder()
                        .setAudioAttributes(attrs)
                        .setAudioFormat(fmt)
                        .setBufferSizeInBytes(minBuf * 2)
                        .setTransferMode(AudioTrack.MODE_STREAM)
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                        builder.setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
                    }
                    builder.build().also { it.play() }
                }
            } catch (_: Throwable) {
                null
            }
            audioSampleRate = sampleRate
            audioChannels = channels
        }
        try {
            audioTrack?.write(pcm, 0, pcm.size, AudioTrack.WRITE_NON_BLOCKING)
        } catch (_: Throwable) {
            releaseAudioTrack()
        }
    }

    @Suppress("DEPRECATION")
    private fun setImmersiveMode(enabled: Boolean) {
        activity.runOnUiThread {
            val decor = activity.window?.decorView ?: return@runOnUiThread
            decor.systemUiVisibility = if (enabled) {
                (View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                    or View.SYSTEM_UI_FLAG_FULLSCREEN
                    or View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                    or View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                    or View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION)
            } else {
                View.SYSTEM_UI_FLAG_VISIBLE
            }
        }
    }

    private fun releaseDecoder() {
        decoder?.cancel()
        decoder = null
    }

    private fun releaseAudioTrack() {
        audioTrack?.let {
            try { it.stop() } catch (_: Throwable) {}
            try { it.release() } catch (_: Throwable) {}
        }
        audioTrack = null
        audioSampleRate = 0
        audioChannels = 0
    }

    private inner class MediaDisposal(
        val surfaceReleased: CountDownLatch,
        private val entry: TextureRegistry.SurfaceTextureEntry?,
    ) {
        private val textureReleased = AtomicBoolean(false)

        fun releaseTexture() {
            if (textureReleased.compareAndSet(false, true)) entry?.release()
        }
    }

    private fun disposeMedia(): MediaDisposal {
        releaseDecoder()
        releaseAudioTrack()
        val surface = outputSurface
        val entry = textureEntry
        outputSurface = null
        textureEntry = null
        val done = CountDownLatch(1)
        val disposal = MediaDisposal(done, entry)
        // cancel() queues codec retirement first. The worker releases only
        // MediaCodec and Surface; Flutter texture unregister stays on main.
        val posted = worker.post {
            try {
                surface?.release()
            } finally {
                done.countDown()
                main.post { disposal.releaseTexture() }
            }
        }
        if (!posted) {
            try {
                surface?.release()
            } finally {
                done.countDown()
                main.post { disposal.releaseTexture() }
            }
        }
        return disposal
    }

    fun close() {
        val disposal = disposeMedia()
        try {
            // Wait only for the worker. Waiting for the main-posted texture
            // release itself would deadlock Activity teardown on the main thread.
            disposal.surfaceReleased.await(3, TimeUnit.SECONDS)
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
        }
        disposal.releaseTexture()
        videoThread.quitSafely()
    }
}
