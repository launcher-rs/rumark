import java.util.Properties

plugins {
    id("com.android.application")
}

val keystorePropsFile = rootProject.file("keystore.properties")
val cargoManifest = rootProject.file("../Cargo.toml").readText()
val appVersion = Regex("(?m)^version = \"([^\"]+)\"")
    .find(cargoManifest)
    ?.groupValues
    ?.get(1)
    ?: error("Could not read package version from Cargo.toml")
val versionParts = appVersion.substringBefore('-').split('.').map(String::toInt)
require(versionParts.size == 3) { "Expected semantic version in Cargo.toml: $appVersion" }
val appVersionCode = versionParts[0] * 1_000_000 + versionParts[1] * 1_000 + versionParts[2]
val keystoreProps = Properties()
if (keystorePropsFile.exists()) {
    keystorePropsFile.inputStream().use { keystoreProps.load(it) }
}
val hasReleaseKey = keystoreProps.containsKey("storeFile")

android {
    namespace = "com.example.rumark"
    compileSdk = 34

    defaultConfig {
        applicationId = "com.example.rumark"
        minSdk = 26
        targetSdk = 34
        versionCode = appVersionCode
        versionName = appVersion
        // 桌面名称走 placeholder：release 用原名，debug 加「Debug」后缀便于区分。
        manifestPlaceholders["appLabel"] = "Rumark"

        ndk {
            abiFilters += listOf("arm64-v8a")
        }
    }

    signingConfigs {
        create("release") {
            if (hasReleaseKey) {
                storeFile = rootProject.file(keystoreProps.getProperty("storeFile"))
                storePassword = keystoreProps.getProperty("storePassword")
                keyAlias = keystoreProps.getProperty("keyAlias")
                keyPassword = keystoreProps.getProperty("keyPassword")
            }
        }
    }

    buildTypes {
        debug {
            applicationIdSuffix = ".debug"
            manifestPlaceholders["appLabel"] = "Debug Rumark"
        }
        release {
            signingConfig = signingConfigs.getByName(
                if (hasReleaseKey) "release" else "debug"
            )
            isMinifyEnabled = false
            isShrinkResources = false
        }
    }

    sourceSets {
        getByName("main") {
            // cargo-ndk 输出的 .so 也统一放在仓库根 target/android 下。
            jniLibs.srcDirs("../../target/android/jniLibs")
        }
    }
}

// AndroidX 依赖链同时带入 kotlin-stdlib 1.8.22 与旧的 jdk7/jdk8 1.6.21，
// 1.8 起 jdk7/jdk8 类已并入 kotlin-stdlib，不统一会在 dex 阶段 Duplicate class。
configurations.all {
    resolutionStrategy {
        force("org.jetbrains.kotlin:kotlin-stdlib-jdk7:1.8.22")
        force("org.jetbrains.kotlin:kotlin-stdlib-jdk8:1.8.22")
    }
}

dependencies {
    // 框架胶水 Java 所需依赖：
    // core（FileProvider 等）、fragment + biometric（RgpuiAuthActivity）、
    // media（RgpuiMediaSession 媒体通知与按键）
    implementation("androidx.core:core:1.13.1")
    implementation("androidx.fragment:fragment:1.5.4")
    implementation("androidx.biometric:biometric:1.1.0")
    implementation("androidx.media:media:1.7.0")
}
