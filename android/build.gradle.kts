plugins {
    id("com.android.application") version "8.5.2" apply false
}

// 构建产物统一放到仓库根 target/android（与 Rust 的 target/ 合并管理，cargo clean 可一并清理）：
// 根工程 → target/android/root，app → target/android/app（APK 在 app/outputs/apk/...）。
allprojects {
    val moduleDir = if (path == ":") "root" else name
    layout.buildDirectory.set(rootDir.resolve("../target/android/$moduleDir"))
}
