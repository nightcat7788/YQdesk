package com.yqdesk.yqdesk_flutter

import android.app.Activity
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Build
import android.view.Surface
import android.view.View
import io.flutter.plugin.common.MethodCall
import io.flutter.plugin.common.MethodChannel
import io.flutter.view.TextureRegistry

/**
 * Android hardware video decoder (MediaCodec -> SurfaceTexture -> Flutter Texture)
 * and low-latency AudioTrack PCM player speaking the same `com.yqdesk/video_texture`
 * MethodChannel contract as the Windows DXGI runner.
 */
class YqAndroidMediaEngine(
    private val activity: Activity,
    private val textureRegistry: TextureRegistry,
) : MethodChannel.MethodCallHandler {

    private var textureEntry: TextureRegistry.SurfaceTextureEntry? = null
    private var outputSurface: Surface? = null
    private var decoder: MediaCodec? = null
    private var configuredMime: String? = null
    private var configuredWidth: Int = 0
    private var configuredHeight: Int = 0
    private val bufferInfo = MediaCodec.BufferInfo()

    private var audioTrack: AudioTrack? = null
    private var audioSampleRate: Int = 0
    private var audioChannels: Int = 0

    override fun onMethodCall(call: MethodCall, result: MethodChannel.Result) {
        when (call.method) {
            "ensureTexture" -> result.success(ensureTexture())
            "disposeTexture" -> {
                disposeMedia()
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
                if (data == null || data.isEmpty()) {
                    result.success(false)
                    return
                }
                result.success(decodeVideoFrame(codecId, keyframe, width, height, ptsUs, data))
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
        textureEntry = entry
        outputSurface = Surface(entry.surfaceTexture())
        return entry.id()
    }

    private fun ensureDecoder(mime: String, width: Int, height: Int): MediaCodec? {
        val surface = outputSurface ?: return null
        if (decoder != null &&
            configuredMime == mime &&
            configuredWidth == width &&
            configuredHeight == height
        ) {
            return decoder
        }
        releaseDecoder()
        return try {
            textureEntry?.surfaceTexture()?.setDefaultBufferSize(width.coerceAtLeast(16), height.coerceAtLeast(16))
            val format = MediaFormat.createVideoFormat(mime, width.coerceAtLeast(16), height.coerceAtLeast(16))
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                format.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            }
            val mc = MediaCodec.createDecoderByType(mime)
            mc.configure(format, surface, null, 0)
            mc.start()
            decoder = mc
            configuredMime = mime
            configuredWidth = width
            configuredHeight = height
            mc
        } catch (_: Throwable) {
            releaseDecoder()
            null
        }
    }

    private fun decodeVideoFrame(
        codecId: Int,
        keyframe: Boolean,
        width: Int,
        height: Int,
        ptsUs: Long,
        data: ByteArray,
    ): Boolean {
        val mime = when (codecId) {
            1 -> MediaFormat.MIMETYPE_VIDEO_HEVC
            2 -> "video/av01"
            else -> MediaFormat.MIMETYPE_VIDEO_AVC
        }
        val mc = ensureDecoder(mime, width, height) ?: return false
        return try {
            val inIdx = mc.dequeueInputBuffer(8_000L)
            if (inIdx >= 0) {
                val buf = mc.getInputBuffer(inIdx)
                if (buf != null && buf.capacity() >= data.size) {
                    buf.clear()
                    buf.put(data)
                    val flags = if (keyframe) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
                    mc.queueInputBuffer(inIdx, 0, data.size, ptsUs, flags)
                }
            }
            var outIdx = mc.dequeueOutputBuffer(bufferInfo, 0L)
            while (outIdx >= 0) {
                mc.releaseOutputBuffer(outIdx, true)
                outIdx = mc.dequeueOutputBuffer(bufferInfo, 0L)
            }
            true
        } catch (_: Throwable) {
            releaseDecoder()
            false
        }
    }

    private fun playAudioPcm(sampleRate: Int, channels: Int, pcm: ByteArray) {
        if (audioTrack == null || audioSampleRate != sampleRate || audioChannels != channels) {
            releaseAudioTrack()
            val chMask = if (channels <= 1) AudioFormat.CHANNEL_OUT_MONO else AudioFormat.CHANNEL_OUT_STEREO
            val minBuf = AudioTrack.getMinBufferSize(sampleRate, chMask, AudioFormat.ENCODING_PCM_16BIT)
                .coerceAtLeast(3840)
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
            audioTrack = try {
                builder.build().also { it.play() }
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
        decoder?.let {
            try { it.stop() } catch (_: Throwable) {}
            try { it.release() } catch (_: Throwable) {}
        }
        decoder = null
        configuredMime = null
        configuredWidth = 0
        configuredHeight = 0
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

    fun disposeMedia() {
        releaseDecoder()
        releaseAudioTrack()
        outputSurface?.release()
        outputSurface = null
        textureEntry?.release()
        textureEntry = null
    }
}
