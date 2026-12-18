pluginManagement {
    repositories {
        // 国内镜像优先（可在 gradle.properties 设 rgpui.cnMirror=false 关闭），
        // 依赖下载慢多为访问 google()/mavenCentral() 太慢；镜像缺失的依赖会自动回退官方源。
        if (providers.gradleProperty("rgpui.cnMirror").orNull != "false") {
            maven { url = uri("https://maven.aliyun.com/repository/google") }
            maven { url = uri("https://maven.aliyun.com/repository/gradle-plugin") }
            maven { url = uri("https://maven.aliyun.com/repository/public") }
        }
        google()
        mavenCentral()
        gradlePluginPortal()
    }
}

dependencyResolutionManagement {
    repositoriesMode.set(RepositoriesMode.PREFER_SETTINGS)
    repositories {
        if (providers.gradleProperty("rgpui.cnMirror").orNull != "false") {
            maven { url = uri("https://maven.aliyun.com/repository/google") }
            maven { url = uri("https://maven.aliyun.com/repository/public") }
        }
        google()
        mavenCentral()
    }
}

rootProject.name = "rumark"
include(":app")
