# QR Transfer 原生接收器（android-native）

CameraX + Google ML Kit（bundled QR 扫码）+ Rust 协议解析（JNI）的原生 Android 接收器。
网页 / WebView 版在手机上经常识别不到二维码，这个版本用 Android 相机栈 + ML Kit 解码，
把 `barcode.rawBytes`（二进制安全）交给 `crates/ct-android`，协议解析与 CLI / 网页发送端
完全一致。

- 包名：`com.qrtransfer.nativeapp`，应用名：QR Transfer 原生接收器
- minSdk 24 / targetSdk 34 / compileSdk 34，Gradle 8.7 + AGP 8.5.2 + Kotlin 1.9.24
- 纯 Kotlin + 原生 View + Handler/Executor（无 Compose、无协程）

## 目录

| 路径 | 说明 |
| --- | --- |
| `app/src/main/java/com/qrtransfer/nativeapp/MainActivity.kt` | 相机、扫码、文件保存/分享、音频播放、界面 |
| `app/src/main/java/com/qrtransfer/nativeapp/NativeReceiver.kt` | JNI 声明（`System.loadLibrary("ct_android")`） |
| `app/src/main/jniLibs/` | **构建产物**，由 cargo-ndk 生成，已 gitignore |
| `../crates/ct-android/` | Rust cdylib：JNI 导出、句柄管理、panic 保护 |

## 本地构建

需要 JDK 17、Android SDK（platform 34 / build-tools 34.0.0 / NDK 26.1.10909125）与
`cargo-ndk`：

```bash
rustup target add aarch64-linux-android armv7-linux-androideabi
cargo install cargo-ndk --locked

export ANDROID_NDK_HOME="$ANDROID_HOME/ndk/26.1.10909125"
cargo ndk -t arm64-v8a -t armeabi-v7a \
  -o android-native/app/src/main/jniLibs \
  build --release -p ct-android

gradle -p android-native assembleDebug
```

产物：`android-native/app/build/outputs/apk/debug/app-debug.apk`。

CI（`.github/workflows/android-native.yml`）每次 push 到 main 都会构建并发布到
`apk-native-latest` release。

## 使用

1. 安装 APK，允许相机权限。
2. 「文件」标签：发送端播放文件二维码，接收完成后点「分享接收到的文件」。
3. 「音频」标签：发送端切到音频模式，接收端用 AudioTrack 实时播放语音。
