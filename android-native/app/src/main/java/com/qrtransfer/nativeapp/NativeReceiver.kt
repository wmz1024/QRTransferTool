package com.qrtransfer.nativeapp

/**
 * JNI bridge to the Rust transfer protocol (`crates/ct-android`).
 *
 * The native library is loaded once from `jniLibs/.../libct_android.so`. All methods are
 * declared on this Kotlin `object`, so their JNI names are
 * `Java_com_qrtransfer_nativeapp_NativeReceiver_<method>`; the Rust side implements
 * exactly those symbols.
 *
 * Handles are opaque `long` values (0 means "allocation failed"). Each native call is
 * panic-protected in Rust and never throws into the JVM:
 *
 *  * `nativeFeedFile` / `nativeFeedAudio` return a JSON status document (or
 *    `{"error":"..."}`),
 *  * `nativeTakeFile` returns the reconstructed file bytes exactly once,
 *  * `nativeTakePcm` returns 16 bit mono samples in playback order,
 *  * `nativeTakeAudioInfo` returns the chunk metadata that pairs with the last
 *    `nativeTakePcm` call.
 *
 * Everything is called from the UI thread: ML Kit's task callbacks and the audio
 * playback `Handler` both run there, which keeps the native handles single-threaded.
 */
object NativeReceiver {
    init {
        System.loadLibrary("ct_android")
    }

    external fun nativeNewFile(): Long

    external fun nativeNewAudio(): Long

    external fun nativeFeedFile(handle: Long, payload: ByteArray): String?

    external fun nativeFeedAudio(handle: Long, payload: ByteArray): String?

    external fun nativeTakeFile(handle: Long): ByteArray?

    external fun nativeFileName(handle: Long): String?

    external fun nativeTakePcm(handle: Long): ShortArray?

    external fun nativeTakeAudioInfo(handle: Long): String?

    external fun nativeFree(handle: Long)
}
