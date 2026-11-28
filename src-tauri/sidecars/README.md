# ffmpeg sidecars（fork 自管）

离线下载把 HLS 转封装为 MP4 时需要 `ffmpeg`（`-c copy -bsf:a aac_adtstoasc -movflags +faststart`，不重编码）。

## Android 打包方式（方案一：`libffmpeg.so` + `jniLibs`）

将静态编译的 Android `ffmpeg` 二进制改名为 `libffmpeg.so` 并放到：

```text
src-tauri/sidecars/android/arm64-v8a/libffmpeg.so
```

构建脚本 `scripts/patch-android-splash.mjs` 会自动：
1. 在 `AndroidManifest.xml` 中写入 `android:extractNativeLibs="true"`；
2. 将 `src-tauri/sidecars/android/<abi>/libffmpeg.so` 复制到 `src-tauri/gen/android/app/src/main/jniLibs/<abi>/libffmpeg.so`。

运行时 `src-tauri/src/downloads/remux.rs` 通过 `/proc/self/maps` 自动定位 `nativeLibraryDir` 下的 `libffmpeg.so` 并直接调用。

## 桌面端查找顺序

1. 可执行文件同目录 / `sidecars/` 下的平台二进制
2. 本目录（开发时）
3. 系统 `PATH` 中的 `ffmpeg`

未找到 `ffmpeg` 时回退到内置纯 Rust 转封装（`ts2mp4`）。勿将大体积二进制提交到上游仓库。
