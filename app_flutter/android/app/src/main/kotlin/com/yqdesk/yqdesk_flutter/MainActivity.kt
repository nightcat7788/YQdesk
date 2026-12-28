package com.yqdesk.yqdesk_flutter

import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodChannel

class MainActivity : FlutterActivity() {
    private var mediaEngine: YqAndroidMediaEngine? = null

    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)
        val engine = YqAndroidMediaEngine(this, flutterEngine.renderer)
        mediaEngine = engine
        MethodChannel(
            flutterEngine.dartExecutor.binaryMessenger,
            "com.yqdesk/video_texture",
        ).setMethodCallHandler(engine)
    }

    override fun onDestroy() {
        mediaEngine?.disposeMedia()
        mediaEngine = null
        super.onDestroy()
    }
}
