//! JNI bridge for the native Android receiver (`android-native/`).
//!
//! The Java/Kotlin class `com.qrtransfer.nativeapp.NativeReceiver` loads this library
//! through `System.loadLibrary("ct_android")`. CameraX + ML Kit decode the QR code in
//! Kotlin and hand the *already decoded* raw bytes over here; all transfer protocol
//! work (fountain/RaptorQ file decoding, Reed-Solomon audio streaming + IMA ADPCM) is
//! reused from [`ct_wasm::WasmReceiver`] / [`ct_wasm::WasmAudioReceiver`].
//!
//! Design notes:
//!
//! * A handle is a `jlong` holding a leaked `Box<Handle>` pointer (`Box::into_raw`).
//!   `0` is the null handle; `nativeFree` reclaims the box exactly once. Feeding the
//!   wrong receiver kind through an exported function returns an error JSON instead of
//!   touching memory of the other type.
//! * Every exported function is wrapped in [`std::panic::catch_unwind`]: a Rust panic
//!   must never unwind into the JVM (that aborts the process). Failures degrade to
//!   `null`, `0`, an empty array or `{"error":"..."}`.
//! * The protocol logic lives in plain Rust functions ([`new_file`], [`feed_file`],
//!   [`take_file`], ...) so `cargo test -p ct-android` exercises it on the host without
//!   a JVM or an Android device.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;

use ct_wasm::{WasmAudioReceiver, WasmReceiver};
use jni::objects::{JByteArray, JClass};
use jni::sys::{jbyteArray, jlong, jshortArray, jstring};
use jni::JNIEnv;
use serde_json::json;

/// One receiver per native handle; the enum keeps the two protocol roles apart.
enum Handle {
    File(WasmReceiver),
    Audio(WasmAudioReceiver),
}

/// JSON error payload shared with the Kotlin side (`{"error":"..."}`).
fn error_json(message: impl AsRef<str>) -> String {
    json!({ "error": message.as_ref() }).to_string()
}

/// Run `f`, converting a panic into `fallback` instead of letting it unwind into JNI.
fn guard<T>(f: impl FnOnce() -> T, fallback: T) -> T {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(value) => value,
        Err(_) => fallback,
    }
}

fn handle_ptr(handle: i64) -> Option<*mut Handle> {
    if handle == 0 {
        None
    } else {
        Some(handle as usize as *mut Handle)
    }
}

/// Borrow the file receiver behind `handle`, or `None` for a null / audio handle.
fn file_receiver(handle: i64) -> Option<&'static mut WasmReceiver> {
    let ptr = handle_ptr(handle)?;
    // SAFETY: non-null handles are only produced by `new_file`/`new_audio`, which leak
    // a `Box<Handle>` that `free` reclaims once. The Kotlin side never frees a handle
    // it keeps using.
    match unsafe { &mut *ptr } {
        Handle::File(receiver) => Some(receiver),
        Handle::Audio(_) => None,
    }
}

/// Borrow the audio receiver behind `handle`, or `None` for a null / file handle.
fn audio_receiver(handle: i64) -> Option<&'static mut WasmAudioReceiver> {
    let ptr = handle_ptr(handle)?;
    // SAFETY: see `file_receiver`.
    match unsafe { &mut *ptr } {
        Handle::Audio(receiver) => Some(receiver),
        Handle::File(_) => None,
    }
}

/// Allocate a file (`ct send --play` fountain) receiver and return its handle.
pub fn new_file() -> i64 {
    let handle = Box::into_raw(Box::new(Handle::File(WasmReceiver::new())));
    handle as i64
}

/// Allocate an audio (`ct stream`) receiver and return its handle.
pub fn new_audio() -> i64 {
    let handle = Box::into_raw(Box::new(Handle::Audio(WasmAudioReceiver::new())));
    handle as i64
}

/// Feed one QR payload (the bytes ML Kit reported) to the file receiver.
///
/// Returns the same JSON status document as `WasmReceiver::feed_payload`
/// (`{"state":"progress|done",...}`), or `{"error":"..."}` for a bad handle.
pub fn feed_file(handle: i64, payload: &[u8]) -> String {
    match file_receiver(handle) {
        Some(receiver) => receiver.feed_payload(payload),
        None => error_json("无效的文件接收器句柄"),
    }
}

/// Feed one QR payload to the audio receiver; JSON status is returned unchanged.
pub fn feed_audio(handle: i64, payload: &[u8]) -> String {
    match audio_receiver(handle) {
        Some(receiver) => receiver.feed_payload(payload),
        None => error_json("无效的音频接收器句柄"),
    }
}

/// Take the reconstructed file bytes; `None` until the transfer completed (or on a
/// bad handle). Only the first successful call returns data.
pub fn take_file(handle: i64) -> Option<Vec<u8>> {
    file_receiver(handle)?.take_file()
}

/// File name advertised by the sender; available once the transfer completed.
pub fn file_name(handle: i64) -> Option<String> {
    file_receiver(handle)?.filename()
}

/// Drain all decoded PCM (16 bit little-endian samples) in playback order.
pub fn take_pcm(handle: i64) -> Vec<i16> {
    match audio_receiver(handle) {
        Some(receiver) => receiver.take_pcm(),
        None => Vec::new(),
    }
}

/// Metadata for the PCM returned by the previous [`take_pcm`] call.
///
/// ```json
/// {"rate":8000,"chunk_ms":1270,"chunks":[{"i":12,"n":10160},{"i":14,"n":0}],"stats":{...}}
/// ```
///
/// `n == 0` marks a lost chunk: the player must leave a `chunk_ms` silence hole.
pub fn take_audio_info(handle: i64) -> String {
    match audio_receiver(handle) {
        Some(receiver) => receiver.take_info(),
        None => error_json("无效的音频接收器句柄"),
    }
}

/// Free the receiver behind `handle`. Returns `false` for the null handle; freeing a
/// handle twice is a caller bug (the pointer is dangling after this call).
pub fn free(handle: i64) -> bool {
    let Some(ptr) = handle_ptr(handle) else {
        return false;
    };
    // SAFETY: `ptr` was produced by `Box::into_raw` in `new_file`/`new_audio` and this
    // is the single matching `Box::from_raw` for it.
    unsafe { drop(Box::from_raw(ptr)) };
    true
}

/// Copy `text` into a Java string; `null` only if the JVM allocation fails.
fn into_jstring(env: &JNIEnv, text: &str) -> jstring {
    match env.new_string(text) {
        Ok(string) => string.into_raw(),
        Err(_) => ptr::null_mut(),
    }
}

/// Copy PCM samples into a Java `short[]`; `null` only if the JVM allocation fails.
fn into_jshort_array(env: &JNIEnv, samples: &[i16]) -> jshortArray {
    let Ok(length) = i32::try_from(samples.len()) else {
        return ptr::null_mut();
    };
    let Ok(array) = env.new_short_array(length) else {
        return ptr::null_mut();
    };
    if env.set_short_array_region(&array, 0, samples).is_err() {
        return ptr::null_mut();
    }
    array.into_raw()
}

// ---------------------------------------------------------------------------
// JNI entry points. Class: com.qrtransfer.nativeapp.NativeReceiver
// ---------------------------------------------------------------------------

#[no_mangle]
pub extern "system" fn Java_com_qrtransfer_nativeapp_NativeReceiver_nativeNewFile(
    _env: JNIEnv,
    _class: JClass,
) -> jlong {
    guard(new_file, 0)
}

#[no_mangle]
pub extern "system" fn Java_com_qrtransfer_nativeapp_NativeReceiver_nativeNewAudio(
    _env: JNIEnv,
    _class: JClass,
) -> jlong {
    guard(new_audio, 0)
}

#[no_mangle]
pub extern "system" fn Java_com_qrtransfer_nativeapp_NativeReceiver_nativeFeedFile(
    env: JNIEnv,
    _class: JClass,
    handle: jlong,
    payload: JByteArray,
) -> jstring {
    let status = guard(
        || match env.convert_byte_array(&payload) {
            Ok(bytes) => feed_file(handle, &bytes),
            Err(err) => error_json(format!("无法读取二维码字节: {err}")),
        },
        error_json("nativeFeedFile 内部错误"),
    );
    into_jstring(&env, &status)
}

#[no_mangle]
pub extern "system" fn Java_com_qrtransfer_nativeapp_NativeReceiver_nativeFeedAudio(
    env: JNIEnv,
    _class: JClass,
    handle: jlong,
    payload: JByteArray,
) -> jstring {
    let status = guard(
        || match env.convert_byte_array(&payload) {
            Ok(bytes) => feed_audio(handle, &bytes),
            Err(err) => error_json(format!("无法读取二维码字节: {err}")),
        },
        error_json("nativeFeedAudio 内部错误"),
    );
    into_jstring(&env, &status)
}

#[no_mangle]
pub extern "system" fn Java_com_qrtransfer_nativeapp_NativeReceiver_nativeTakeFile(
    env: JNIEnv,
    _class: JClass,
    handle: jlong,
) -> jbyteArray {
    match guard(|| take_file(handle), None) {
        Some(bytes) => match env.byte_array_from_slice(&bytes) {
            Ok(array) => array.into_raw(),
            Err(_) => ptr::null_mut(),
        },
        None => ptr::null_mut(),
    }
}

#[no_mangle]
pub extern "system" fn Java_com_qrtransfer_nativeapp_NativeReceiver_nativeFileName(
    env: JNIEnv,
    _class: JClass,
    handle: jlong,
) -> jstring {
    match guard(|| file_name(handle), None) {
        Some(name) => into_jstring(&env, &name),
        None => ptr::null_mut(),
    }
}

#[no_mangle]
pub extern "system" fn Java_com_qrtransfer_nativeapp_NativeReceiver_nativeTakePcm(
    env: JNIEnv,
    _class: JClass,
    handle: jlong,
) -> jshortArray {
    let samples = guard(|| take_pcm(handle), Vec::new());
    into_jshort_array(&env, &samples)
}

#[no_mangle]
pub extern "system" fn Java_com_qrtransfer_nativeapp_NativeReceiver_nativeTakeAudioInfo(
    env: JNIEnv,
    _class: JClass,
    handle: jlong,
) -> jstring {
    let info = guard(
        || take_audio_info(handle),
        error_json("nativeTakeAudioInfo 内部错误"),
    );
    into_jstring(&env, &info)
}

#[no_mangle]
pub extern "system" fn Java_com_qrtransfer_nativeapp_NativeReceiver_nativeFree(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
) {
    let _ = guard(|| free(handle), false);
}

// ---------------------------------------------------------------------------
// Tests run on the host (`cargo test -p ct-android`): they build real protocol
// frames with ct-proto/ct-stream and push them through the same plain functions the
// JNI wrappers call.
// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    /// Protocol frames for a bulk (fountain coded) file transfer, as ML Kit would
    /// hand them over one QR code at a time.
    fn bulk_frames(name: &str, content: &[u8]) -> Vec<Vec<u8>> {
        let container = ct_proto::seal(name, content, false);
        let encoder = ct_proto::BulkEncoder::new(&container, 128).expect("bulk encoder");
        encoder.frames().to_vec()
    }

    fn status(json: &str) -> Value {
        serde_json::from_str(json).expect("status is valid JSON")
    }

    #[test]
    fn file_handle_roundtrip() {
        let content = b"native receiver payload roundtrip ".repeat(20);
        let frames = bulk_frames("native.bin", &content);
        let handle = new_file();
        assert_ne!(handle, 0, "handle must not be null");

        let mut last = Value::Null;
        let mut completed = false;
        for frame in &frames {
            let current = status(&feed_file(handle, frame));
            if current["state"] == "done" {
                completed = true;
                last = current;
                break;
            }
            assert_eq!(current["state"], "progress");
            assert!(current["error"].is_null(), "unexpected error: {current}");
            last = current;
        }

        assert!(completed, "file transfer never completed: {last}");
        assert_eq!(last["file"]["name"], "native.bin");
        assert_eq!(last["file"]["size"], content.len() as u64);
        assert_eq!(file_name(handle).as_deref(), Some("native.bin"));

        // Feeding more frames while the completed file is still buffered is harmless.
        let again = status(&feed_file(handle, &frames[0]));
        assert_eq!(again["state"], "done");

        let bytes = take_file(handle).expect("decoded file");
        assert_eq!(bytes, content);
        assert!(take_file(handle).is_none(), "file is handed out once");

        assert!(free(handle));
    }

    #[test]
    fn audio_handle_roundtrip() {
        let rate = 8000u32;
        let pcm: Vec<i16> = (0..rate as usize)
            .map(|i| {
                (9000.0 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / rate as f32).sin()) as i16
            })
            .collect();
        let config = ct_stream::StreamConfig {
            sample_rate: rate,
            shards: 3,
            parity: 2,
            symbol_size: 512,
            fps: 10,
        };
        let encoder = ct_stream::StreamEncoder::new("tone.wav", &pcm, &config).expect("encoder");
        let handle = new_audio();
        assert_ne!(handle, 0, "handle must not be null");

        let mut descriptor = false;
        let mut chunks = 0usize;
        let mut samples = 0usize;
        for seq in 0..encoder.cycle_len() {
            let frame = encoder.frame(seq);
            let current = status(&feed_audio(handle, &frame));
            assert!(current["error"].is_null(), "unexpected error: {current}");
            if current["state"] == "descriptor" {
                descriptor = true;
                assert_eq!(current["rate"], rate);
                assert!(current["chunk_ms"].as_u64().unwrap_or(0) > 0);
            }

            // `take_pcm` and `take_info` are a pair; sample counts must agree.
            let decoded = take_pcm(handle);
            let info = status(&take_audio_info(handle));
            let records = info["chunks"].as_array().expect("chunks array");
            let info_samples: usize = records
                .iter()
                .map(|record| record["n"].as_u64().unwrap_or(0) as usize)
                .sum();
            assert_eq!(decoded.len(), info_samples);
            assert_eq!(info["rate"], rate);
            chunks += records.len();
            samples += decoded.len();
        }

        assert!(descriptor, "stream descriptor must be recognized");
        assert!(chunks > 0, "no audio chunk decoded");
        assert_eq!(samples, ct_stream::adpcm::encode(&pcm).len() * 2);

        // A drained receiver reports no new chunks.
        let drained = status(&take_audio_info(handle));
        assert!(drained["chunks"].as_array().unwrap().is_empty());
        assert!(take_pcm(handle).is_empty());

        assert!(free(handle));
    }

    #[test]
    fn wrong_handle_kind_is_rejected() {
        let audio = new_audio();
        let file = new_file();

        let file_error = status(&feed_file(audio, b"not a file frame"));
        assert!(file_error["error"].is_string());
        assert!(take_file(audio).is_none());
        assert!(file_name(audio).is_none());

        let audio_error = status(&feed_audio(file, b"not a stream frame"));
        assert!(audio_error["error"].is_string());
        assert!(status(&take_audio_info(file))["error"].is_string());

        assert!(free(audio));
        assert!(free(file));
    }

    #[test]
    fn null_handles_are_safe() {
        for result in [
            feed_file(0, b"x"),
            feed_audio(0, b"x"),
            take_audio_info(0),
        ] {
            assert!(status(&result)["error"].is_string());
        }
        assert!(take_file(0).is_none());
        assert!(file_name(0).is_none());
        assert!(take_pcm(0).is_empty());
        assert!(!free(0));
    }

    #[test]
    fn audio_ignores_foreign_payloads() {
        let handle = new_audio();
        let current = status(&feed_audio(handle, b"garbage payload"));
        assert_eq!(current["state"], "progress");
        assert_eq!(current["has_descriptor"], false);
        assert!(take_pcm(handle).is_empty());
        assert!(free(handle));
    }

    #[test]
    fn guard_converts_panics_into_fallbacks() {
        let value = guard::<i64>(|| panic!("a Rust panic must never unwind into the JVM"), 7);
        assert_eq!(value, 7);
        assert_eq!(guard(String::new, error_json("boom")), "");
        assert_eq!(
            guard(|| -> String { panic!("boom") }, json!({ "error": "boom" }).to_string()),
            json!({ "error": "boom" }).to_string()
        );
    }

    #[test]
    fn error_json_is_valid_json() {
        let parsed = status(&error_json("带引号 \" 和反斜杠 \\ 的错误"));
        assert_eq!(parsed["error"], "带引号 \" 和反斜杠 \\ 的错误");
    }
}
