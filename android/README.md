# Android 接收端 APK

把仓库根目录的 `web/receiver.html`（网页接收页）打包进一个原生 WebView，成为一个可以直接
安装的 Android App。这样手机上不需要打开浏览器 / GitHub Pages：摄像头权限由 App 自己授予。

## 结构

```
android/
├── settings.gradle          # 单模块 Gradle 工程
├── build.gradle             # AGP 8.5.2
├── gradle.properties        # AndroidX + JVM 内存
└── app/
    ├── build.gradle         # compileSdk 34 / minSdk 24 / targetSdk 34，copyWeb 任务
    └── src/main/
        ├── AndroidManifest.xml
        ├── java/com/qrtransfer/receiver/MainActivity.java
        └── res/…
```

### 为什么不直接用 file://

`navigator.mediaDevices.getUserMedia()` 只在**安全上下文**里存在。`file://` 和 `http://`
都不是安全上下文，所以接收页会直接报"当前环境不支持摄像头"。App 用 androidx.webkit 的
`WebViewAssetLoader` 把 APK 内的 `assets/` 映射到默认安全域：

```
https://appassets.androidplatform.net/assets/web/receiver.html
```

这是 https origin，`getUserMedia` 可用，而且完全离线。

### 摄像头与声音

* `AndroidManifest.xml` 声明 `android.permission.CAMERA`；`MainActivity` 启动时用
  `requestPermissions` 提前申请运行时权限。
* WebView 自身还会走一遍 `WebChromeClient.onPermissionRequest`；App 对
  `RESOURCE_VIDEO_CAPTURE` 调 `request.grant(...)`，页面无需再弹浏览器权限框。
* `setMediaPlaybackRequiresUserGesture(false)`，避免 Web Audio 在无手势时被静音；
  页面本身仍然保留「启用声音」按钮。

### WebView 资源来源

Gradle 任务 `copyWeb` 在每次构建前把仓库根的 `web/` 复制到
`app/src/main/assets/web/`（`preBuild.dependsOn(copyWeb)`）。`web/pkg` 是 wasm-bindgen
的产物、默认被 `.gitignore` 忽略，所以构建前必须先跑 wasm 构建：

```powershell
# Windows（仓库根目录）
powershell -ExecutionPolicy Bypass -File scripts/build-wasm.ps1
```

`copyWeb` 在 `web/pkg/ct_wasm.js` 不存在时会直接失败并提示，而不是悄悄打出一个没有解码器的 APK。

## 本地构建

需要 JDK 17、Android SDK（platform 34 + build-tools 34.0.0）、Gradle 8.7。

```powershell
# 1. 生成 web/pkg（wasm-bindgen --target web）
powershell -ExecutionPolicy Bypass -File scripts/build-wasm.ps1

# 2. 构建 debug APK
gradle -p android assembleDebug

# 产物
android\app\build\outputs\apk\debug\app-debug.apk
```

CI 里没有用 Gradle wrapper（仓库不提交二进制），而是
`gradle/actions/setup-gradle@v4` 固定 Gradle 8.7 后直接运行 `gradle`；本地同样指定 8.7 即可。

## CI 与下载

`.github/workflows/android.yml` 在 push 到 `main`（`android/**`、`web/**`、`crates/**`
等路径变化）或手动触发时：

1. 构建 wasm（`cargo build -p ct-wasm --target wasm32-unknown-unknown` + `wasm-bindgen`）
2. 安装 Android SDK 34 与 build-tools 34.0.0
3. `gradle -p android assembleDebug`
4. 上传 artifact `qrtransfer-receiver-apk`
5. 在 tag `apk-latest` 上创建/更新 Release 并附上 `app-debug.apk`

下载地址：

```
https://github.com/wmz1024/QRTransferTool/releases/download/apk-latest/app-debug.apk
```

APK 使用 debug keystore 签名，仅供直接安装测试（不是上架包）。开启「未知来源」安装即可。

## 未在真机验证的部分

CI 只能证明**编译通过 + APK 产出**，以下需要在 Android 手机上人工确认：

- 摄像头运行时权限弹窗与 `onPermissionRequest` 授权路径；
- 设备 WebView 版本（`getUserMedia` 需要 Chromium 60+，ES module + wasm 同理）；
- 音频是否真的出声（`setMediaPlaybackRequiresUserGesture(false)` 与 AudioContext 手势）；
- 屏幕常亮、横竖屏旋转不重建。
