package com.qrtransfer.nativeapp

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Color
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.Size
import android.view.View
import android.view.WindowManager
import android.widget.Button
import android.widget.TextView
import androidx.activity.ComponentActivity
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.camera.core.Preview
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import com.google.mlkit.vision.barcode.BarcodeScanner
import com.google.mlkit.vision.barcode.BarcodeScannerOptions
import com.google.mlkit.vision.barcode.BarcodeScanning
import com.google.mlkit.vision.barcode.common.Barcode
import com.google.mlkit.vision.common.InputImage
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors

/**
 * Native receiver: CameraX preview + Google ML Kit QR decoding, with the transfer
 * protocol itself running in Rust over JNI (see [NativeReceiver]).
 *
 * Why a native app instead of the WebView/browser receiver: the in-browser QR decoders
 * (quirc/rqrr through wasm) often fail on real phone camera frames, while the Android
 * camera stack plus ML Kit's bundled scanner handles low light, angle and motion far
 * better. ML Kit hands us `barcode.rawBytes`, which is binary safe, so the exact bytes
 * the sender encoded reach the Rust receiver unchanged.
 *
 * Everything here is plain Views / Handler / Executor: no Compose, no coroutines.
 */
class MainActivity : ComponentActivity() {
    private lateinit var previewView: PreviewView
    private lateinit var tabFile: Button
    private lateinit var tabAudio: Button
    private lateinit var titleText: TextView
    private lateinit var scanText: TextView
    private lateinit var detailText: TextView
    private lateinit var shareButton: Button
    private lateinit var restartButton: Button

    private lateinit var cameraExecutor: ExecutorService
    private var scanner: BarcodeScanner? = null

    private val handler = Handler(Looper.getMainLooper())

    /** Native receiver handles (0 = allocation failed); one per mode. */
    private var fileHandle = 0L
    private var audioHandle = 0L

    private var mode = MODE_FILE

    @Volatile
    private var analysisFrames = 0L

    @Volatile
    private var frameSpec = ""

    private var codesTotal = 0L
    private var lastCodeBytes = 0
    private var analysisFps = 0.0
    private var codeRate = 0.0
    private var lastStatsFrames = 0L
    private var lastStatsCodes = 0L

    /** Latest JSON status documents returned by the native receivers. */
    private var fileStatus: JSONObject? = null
    private var audioStatus: JSONObject? = null
    private var audioInfo: JSONObject? = null

    private var savedFile: File? = null
    private var saveError: String? = null
    private var audioError: String? = null

    // Audio playback state (16 bit mono PCM).
    private var audioTrack: AudioTrack? = null
    private var audioTrackRate = 0
    private var audioRate = 8000
    private var audioChunkMs = 0
    private var audioWrittenSamples = 0L

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        enterFullscreen()
        setContentView(R.layout.activity_main)

        previewView = findViewById(R.id.preview_view)
        tabFile = findViewById(R.id.tab_file)
        tabAudio = findViewById(R.id.tab_audio)
        titleText = findViewById(R.id.title_text)
        scanText = findViewById(R.id.scan_text)
        detailText = findViewById(R.id.detail_text)
        shareButton = findViewById(R.id.share_button)
        restartButton = findViewById(R.id.restart_button)

        cameraExecutor = Executors.newSingleThreadExecutor()
        scanner = try {
            BarcodeScanning.getClient(
                BarcodeScannerOptions.Builder()
                    .setBarcodeFormats(Barcode.FORMAT_QR_CODE)
                    .build()
            )
        } catch (err: Exception) {
            audioError = "ML Kit 初始化失败: ${err.message}"
            null
        }

        fileHandle = NativeReceiver.nativeNewFile()
        audioHandle = NativeReceiver.nativeNewAudio()

        tabFile.setOnClickListener { setMode(MODE_FILE) }
        tabAudio.setOnClickListener { setMode(MODE_AUDIO) }
        shareButton.setOnClickListener { shareSavedFile() }
        restartButton.setOnClickListener { resetReceivers() }

        setMode(MODE_FILE)
        handler.post(statsTick)

        if (hasCameraPermission()) {
            startCamera()
        } else {
            titleText.text = "需要相机权限"
            scanText.text = "正在请求相机权限…"
            ActivityCompat.requestPermissions(this, arrayOf(Manifest.permission.CAMERA), REQUEST_CAMERA)
        }
    }

    override fun onResume() {
        super.onResume()
        enterFullscreen()
        handler.post(audioTick)
        if (mode == MODE_AUDIO) {
            discardAudioBacklog()
            audioTrack?.play()
        }
    }

    override fun onPause() {
        super.onPause()
        handler.removeCallbacks(audioTick)
        audioTrack?.pause()
    }

    override fun onDestroy() {
        handler.removeCallbacksAndMessages(null)
        try {
            scanner?.close()
        } catch (_: Exception) {
            // Closing an already closed scanner is not interesting.
        }
        scanner = null
        audioTrack?.release()
        audioTrack = null
        audioTrackRate = 0
        if (this::cameraExecutor.isInitialized) cameraExecutor.shutdown()
        NativeReceiver.nativeFree(fileHandle)
        fileHandle = 0
        NativeReceiver.nativeFree(audioHandle)
        audioHandle = 0
        super.onDestroy()
    }

    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<String>,
        grantResults: IntArray
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode != REQUEST_CAMERA) return
        if (grantResults.isNotEmpty() && grantResults[0] == PackageManager.PERMISSION_GRANTED) {
            startCamera()
        } else {
            titleText.text = "没有相机权限"
            scanText.text = "请在系统设置中允许本应用使用相机，然后重新打开应用。"
        }
    }

    // ------------------------------------------------------------------
    // Camera + ML Kit
    // ------------------------------------------------------------------

    private fun hasCameraPermission(): Boolean =
        ContextCompat.checkSelfPermission(this, Manifest.permission.CAMERA) ==
            PackageManager.PERMISSION_GRANTED

    @Suppress("DEPRECATION")
    private fun enterFullscreen() {
        window.decorView.systemUiVisibility = (
            View.SYSTEM_UI_FLAG_LAYOUT_STABLE
                or View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION
                or View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                or View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                or View.SYSTEM_UI_FLAG_FULLSCREEN
                or View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
            )
    }

    private fun startCamera() {
        val providerFuture = ProcessCameraProvider.getInstance(this)
        providerFuture.addListener({
            try {
                val provider = providerFuture.get()

                val preview = Preview.Builder().build()
                preview.setSurfaceProvider(previewView.surfaceProvider)

                val analysis = ImageAnalysis.Builder()
                    .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
                    .setTargetResolution(Size(1920, 1080))
                    .setOutputImageFormat(ImageAnalysis.OUTPUT_IMAGE_FORMAT_YUV_420_888)
                    .build()
                analysis.setAnalyzer(cameraExecutor) { imageProxy -> analyzeFrame(imageProxy) }

                provider.unbindAll()
                provider.bindToLifecycle(
                    this,
                    CameraSelector.DEFAULT_BACK_CAMERA,
                    preview,
                    analysis
                )
                titleText.text = "扫描中…"
                scanText.text = "相机已启动，正在分析取景画面…"
            } catch (err: Exception) {
                titleText.text = "相机启动失败"
                scanText.text = err.message ?: err.javaClass.simpleName
            }
        }, ContextCompat.getMainExecutor(this))
    }

    /** Runs on the CameraX analysis executor; must always close the proxy. */
    private fun analyzeFrame(imageProxy: ImageProxy) {
        val mediaImage = imageProxy.image
        if (mediaImage == null) {
            imageProxy.close()
            return
        }
        val currentScanner = scanner
        if (currentScanner == null) {
            imageProxy.close()
            return
        }
        analysisFrames += 1
        frameSpec = "${imageProxy.width}x${imageProxy.height}"
        val input = InputImage.fromMediaImage(mediaImage, imageProxy.imageInfo.rotationDegrees)
        currentScanner.process(input)
            .addOnSuccessListener { barcodes -> onBarcodes(barcodes) }
            .addOnFailureListener {
                // A single frame ML Kit could not process is normal (focus/light); the
                // next analysis frame simply tries again.
            }
            .addOnCompleteListener { imageProxy.close() }
    }

    /** Called on the main thread once ML Kit decoded the QR codes of one frame. */
    private fun onBarcodes(barcodes: List<Barcode>) {
        var accepted = 0
        for (barcode in barcodes) {
            if (barcode.format != Barcode.FORMAT_QR_CODE) continue
            val payload = barcode.rawBytes ?: continue
            if (payload.isEmpty()) continue
            accepted += 1
            lastCodeBytes = payload.size

            // Feed both receivers so switching tabs never loses progress. The Rust side
            // cheaply ignores frames that belong to the other profile.
            fileStatus = parseStatus(NativeReceiver.nativeFeedFile(fileHandle, payload)) ?: fileStatus
            val previousAudioState = audioStatus?.optString("state")
            audioStatus = parseStatus(NativeReceiver.nativeFeedAudio(audioHandle, payload)) ?: audioStatus
            val currentAudioState = audioStatus?.optString("state")
            if (currentAudioState == "descriptor" && previousAudioState != "descriptor") {
                applyAudioDescriptor(audioStatus)
            }

            if (fileStatus?.optString("state") == "done" && savedFile == null) {
                saveCompletedFile()
            }
        }
        if (accepted > 0) codesTotal += accepted
    }

    private fun applyAudioDescriptor(status: JSONObject?) {
        if (status == null) return
        audioRate = status.optInt("rate", audioRate).takeIf { it > 0 } ?: audioRate
        audioChunkMs = status.optInt("chunk_ms", audioChunkMs).takeIf { it > 0 } ?: audioChunkMs
        ensureAudioTrack(audioRate)
    }

    // ------------------------------------------------------------------
    // Audio playback
    // ------------------------------------------------------------------

    /**
     * Runs every 50 ms: drains decoded PCM from Rust and writes it into the [AudioTrack].
     *
     * When the audio tab is not active the PCM is drained and dropped, which keeps the
     * native queue small and makes switching tabs start with live audio. `take_pcm` and
     * `take_info` are always called as a pair, as required by the native API.
     */
    private val audioTick = object : Runnable {
        override fun run() {
            try {
                pumpAudio()
            } catch (err: Exception) {
                audioError = err.message ?: err.javaClass.simpleName
            }
            handler.postDelayed(this, 50)
        }
    }

    private fun pumpAudio() {
        val pcm = NativeReceiver.nativeTakePcm(audioHandle)
        val info = parseStatus(NativeReceiver.nativeTakeAudioInfo(audioHandle))
        if (info != null) {
            audioInfo = info
            audioRate = info.optInt("rate", audioRate).takeIf { it > 0 } ?: audioRate
            audioChunkMs = info.optInt("chunk_ms", audioChunkMs).takeIf { it > 0 } ?: audioChunkMs
        }
        if (pcm == null || pcm.isEmpty()) return
        if (mode != MODE_AUDIO) return

        val track = ensureAudioTrack(audioRate) ?: return
        val chunks: JSONArray = info?.optJSONArray("chunks") ?: JSONArray()
        var cursor = 0
        for (index in 0 until chunks.length()) {
            val chunk = chunks.optJSONObject(index) ?: continue
            val samples = chunk.optInt("n", 0)
            if (samples <= 0) {
                // Lost chunk: leave a `chunk_ms` silence hole on the timeline.
                val silenceSamples = audioChunkMs * audioRate / 1000
                if (silenceSamples > 0) {
                    val silence = ShortArray(silenceSamples)
                    val written = track.write(silence, 0, silenceSamples)
                    if (written > 0) audioWrittenSamples += written
                }
            } else {
                val available = pcm.size - cursor
                if (available <= 0) break
                val count = minOf(samples, available)
                val written = track.write(pcm, cursor, count)
                if (written > 0) audioWrittenSamples += written
                cursor += count
            }
        }
    }

    private fun ensureAudioTrack(rate: Int): AudioTrack? {
        val wanted = if (rate > 0) rate else audioRate
        val existing = audioTrack
        if (existing != null && audioTrackRate == wanted) return existing
        existing?.release()
        audioTrack = null
        audioTrackRate = 0

        val minBuffer = AudioTrack.getMinBufferSize(
            wanted,
            AudioFormat.CHANNEL_OUT_MONO,
            AudioFormat.ENCODING_PCM_16BIT
        )
        // 8 s ring buffer: one decoded chunk is ~1.3 s, so writes never block long.
        val bufferBytes = maxOf(minBuffer.coerceAtLeast(0) * 2, wanted * 2 * 8)
        val created = try {
            AudioTrack.Builder()
                .setAudioAttributes(
                    AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_MEDIA)
                        .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                        .build()
                )
                .setAudioFormat(
                    AudioFormat.Builder()
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .setSampleRate(wanted)
                        .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                        .build()
                )
                .setTransferMode(AudioTrack.MODE_STREAM)
                .setBufferSizeInBytes(bufferBytes)
                .build()
        } catch (err: Exception) {
            audioError = "AudioTrack 创建失败: ${err.message}"
            null
        }
        if (created == null) return null
        try {
            created.play()
            if (mode != MODE_AUDIO) created.pause()
        } catch (err: Exception) {
            audioError = "AudioTrack 启动失败: ${err.message}"
        }
        audioTrack = created
        audioTrackRate = wanted
        return created
    }

    /** Drop whatever the decoder buffered while we were not listening. */
    private fun discardAudioBacklog() {
        NativeReceiver.nativeTakePcm(audioHandle)
        NativeReceiver.nativeTakeAudioInfo(audioHandle)
    }

    // ------------------------------------------------------------------
    // File save + share
    // ------------------------------------------------------------------

    private fun saveCompletedFile() {
        if (savedFile != null) return
        val bytes = NativeReceiver.nativeTakeFile(fileHandle) ?: return
        val advertised = NativeReceiver.nativeFileName(fileHandle) ?: "received.bin"
        val name = sanitizeFileName(advertised)
        val dir = getExternalFilesDir(null) ?: filesDir
        val target = uniqueFile(dir, name)
        try {
            dir.mkdirs()
            target.writeBytes(bytes)
            savedFile = target
            saveError = null
        } catch (err: Exception) {
            saveError = err.message ?: err.javaClass.simpleName
        }
    }

    private fun sanitizeFileName(raw: String): String {
        val base = raw.replace('\\', '/').substringAfterLast('/').trim()
        val cleaned = base.map { ch ->
            if (ch.isLetterOrDigit() || ch == '.' || ch == '-' || ch == '_' || ch == ' ') ch else '_'
        }.joinToString("")
        val trimmed = cleaned.trim('.', ' ')
        return if (trimmed.isEmpty()) "received.bin" else trimmed.take(120)
    }

    private fun uniqueFile(dir: File, name: String): File {
        var candidate = File(dir, name)
        if (!candidate.exists()) return candidate
        val dot = name.lastIndexOf('.')
        val stem = if (dot > 0) name.substring(0, dot) else name
        val extension = if (dot > 0) name.substring(dot) else ""
        var index = 1
        while (candidate.exists()) {
            candidate = File(dir, "$stem-$index$extension")
            index += 1
        }
        return candidate
    }

    private fun shareSavedFile() {
        val file = savedFile ?: return
        val uri = try {
            FileProvider.getUriForFile(this, "$packageName.fileprovider", file)
        } catch (err: Exception) {
            saveError = "无法分享: ${err.message}"
            return
        }
        val intent = Intent(Intent.ACTION_SEND).apply {
            type = guessMimeType(file.name)
            putExtra(Intent.EXTRA_STREAM, uri)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        startActivity(Intent.createChooser(intent, "分享接收到的文件"))
    }

    private fun guessMimeType(name: String): String = when (name.substringAfterLast('.', "").lowercase()) {
        "jpg", "jpeg" -> "image/jpeg"
        "png" -> "image/png"
        "gif" -> "image/gif"
        "pdf" -> "application/pdf"
        "txt" -> "text/plain"
        "mp3" -> "audio/mpeg"
        "wav" -> "audio/wav"
        "mp4" -> "video/mp4"
        "zip" -> "application/zip"
        else -> "application/octet-stream"
    }

    // ------------------------------------------------------------------
    // Mode switching / reset / UI rendering
    // ------------------------------------------------------------------

    private fun setMode(newMode: Int) {
        mode = newMode
        val active = Color.parseColor("#2EE6A8")
        val transparent = Color.TRANSPARENT
        val dark = Color.parseColor("#0B0F14")
        if (newMode == MODE_AUDIO) {
            tabAudio.setBackgroundColor(active)
            tabAudio.setTextColor(dark)
            tabFile.setBackgroundColor(transparent)
            tabFile.setTextColor(Color.WHITE)
            discardAudioBacklog()
            ensureAudioTrack(audioRate)?.play()
        } else {
            tabFile.setBackgroundColor(active)
            tabFile.setTextColor(dark)
            tabAudio.setBackgroundColor(transparent)
            tabAudio.setTextColor(Color.WHITE)
            audioTrack?.pause()
        }
        refreshDetail()
    }

    private fun resetReceivers() {
        NativeReceiver.nativeFree(fileHandle)
        fileHandle = NativeReceiver.nativeNewFile()
        NativeReceiver.nativeFree(audioHandle)
        audioHandle = NativeReceiver.nativeNewAudio()
        fileStatus = null
        audioStatus = null
        audioInfo = null
        savedFile = null
        saveError = null
        audioError = null
        audioWrittenSamples = 0
        audioTrack?.release()
        audioTrack = null
        audioTrackRate = 0
        refreshDetail()
    }

    private val statsTick = object : Runnable {
        override fun run() {
            val frames = analysisFrames
            val codes = codesTotal
            analysisFps = (frames - lastStatsFrames).toDouble()
            codeRate = (codes - lastStatsCodes).toDouble()
            lastStatsFrames = frames
            lastStatsCodes = codes
            scanText.text = "取景 %s · 分析 %.1f fps · 识别 %.1f 码/秒 · 累计 %d 码 · 最近一码 %d 字节"
                .format(frameSpec.ifEmpty { "?" }, analysisFps, codeRate, codes, lastCodeBytes)
            refreshDetail()
            handler.postDelayed(this, 1000)
        }
    }

    private fun refreshDetail() {
        val builder = StringBuilder()
        if (mode == MODE_AUDIO) {
            appendAudioDetails(builder)
        } else {
            appendFileDetails(builder)
        }
        detailText.text = builder.toString()

        shareButton.visibility = if (savedFile != null) View.VISIBLE else View.GONE
        titleText.text = when {
            savedFile != null -> "文件已接收"
            mode == MODE_AUDIO && audioInfo?.optBoolean("has_descriptor") == true -> "音频播放中"
            mode == MODE_AUDIO -> "等待码流…"
            else -> "扫描中…"
        }
    }

    private fun appendFileDetails(builder: StringBuilder) {
        builder.append("【文件模式】")
        builder.append(if (savedFile != null) "已完成\n" else "接收中\n")
        val status = fileStatus
        if (status == null) {
            builder.append("等待二维码…请让发送端选择文件并播放。\n")
        } else {
            val received = status.optInt("received")
            val needed = status.optInt("needed")
            builder.append("进度: ").append(received).append(" / ").append(needed).append(" 块")
            if (needed > 0) {
                builder.append("（").append((100.0 * received / needed).toInt()).append("%）")
            }
            builder.append('\n')
            builder.append("识别码: ").append(status.optInt("total_codes"))
                .append(" · 忽略: ").append(status.optInt("total_ignored"))
                .append(" · 会话: ").append(status.optInt("session")).append('\n')
            val file = status.optJSONObject("file")
            if (file != null) {
                builder.append("文件: ").append(file.optString("name"))
                    .append(" (").append(file.optLong("size")).append(" 字节)\n")
            }
            val error = status.optString("error", "")
            if (error.isNotEmpty()) builder.append("协议错误: ").append(error).append('\n')
        }
        savedFile?.let { builder.append("已保存: ").append(it.absolutePath).append('\n') }
        saveError?.let { builder.append("保存失败: ").append(it).append('\n') }
    }

    private fun appendAudioDetails(builder: StringBuilder) {
        builder.append("【音频模式】")
        val hasDescriptor = audioInfo?.optBoolean("has_descriptor") == true
        builder.append(if (hasDescriptor) "播放中\n" else "等待音频描述符…\n")
        if (!hasDescriptor) {
            builder.append("请让发送端切到「音频」标签并播放语音。\n")
        }
        builder.append("采样率: ").append(audioRate).append(" Hz · 块长: ").append(audioChunkMs).append(" ms\n")
        val stats = audioStatus?.optJSONObject("stats")
        if (stats != null) {
            builder.append("块成功: ").append(stats.optInt("chunks_ok"))
                .append(" · 丢块: ").append(stats.optInt("chunks_missed"))
                .append(" · CRC 失败: ").append(stats.optInt("chunks_crc_fail")).append('\n')
            builder.append("缓冲块: ").append(stats.optInt("buffered_chunks"))
                .append(" · 待播块: ").append(stats.optInt("queued_chunks"))
                .append(" · 识别码: ").append(stats.optInt("codes")).append('\n')
        }
        val track = audioTrack
        if (track != null && audioTrackRate > 0) {
            val played = track.playbackHeadPosition.toLong()
            builder.append("已播放: ").append("%.1f".format(played / audioTrackRate.toDouble())).append(" 秒")
                .append(" · 写入样本: ").append(audioWrittenSamples).append('\n')
        }
        audioError?.let { builder.append("音频错误: ").append(it).append('\n') }
    }

    private fun parseStatus(raw: String?): JSONObject? {
        if (raw == null) return null
        return try {
            JSONObject(raw)
        } catch (_: Exception) {
            null
        }
    }

    companion object {
        private const val MODE_FILE = 0
        private const val MODE_AUDIO = 1
        private const val REQUEST_CAMERA = 1001
    }
}
