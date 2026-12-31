package com.yqdesk.yqdesk_flutter

import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodChannel

class MainActivity : FlutterActivity() {
    private var mediaEngine: YqAndroidMediaEngine? = null
    private var mediaChannel: MethodChannel? = null

    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)
        val channel = MethodChannel(
            flutterEngine.dartExecutor.binaryMessenger,
            "com.yqdesk/video_texture",
        )
        val engine = YqAndroidMediaEngine(this, flutterEngine.renderer, channel)
        mediaEngine = engine
        mediaChannel = channel
        channel.setMethodCallHandler(engine)
    }

    override fun cleanUpFlutterEngine(flutterEngine: FlutterEngine) {
        // Release the TextureRegistry entry before Flutter detaches its JNI.
        mediaChannel?.setMethodCallHandler(null)
        mediaChannel = null
        mediaEngine?.close()
        mediaEngine = null
        super.cleanUpFlutterEngine(flutterEngine)
    }
}
