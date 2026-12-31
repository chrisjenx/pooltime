plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.compose)
    alias(libs.plugins.kotlin.compose)
}

// Remote push is optional (docs/push.md): with your Firebase project's google-services.json next
// to this file the Google services plugin configures Firebase at build time; without it the app
// still builds, and can take the Firebase identifiers from the fleet server at run time.
if (file("google-services.json").exists()) {
    apply(plugin = libs.plugins.google.services.get().pluginId)
}

// The app's version is the release it is built from (the workspace's Cargo.toml, which release-please
// writes), with the commit: builds between two releases share the number. A `+` marks uncommitted changes.
val appRelease: String = providers.fileContents(layout.projectDirectory.file("../../../Cargo.toml")).asText.get()
    .let { Regex("""(?m)^version = "(\d+\.\d+\.\d+)"""").find(it)?.groupValues?.get(1) ?: error("no version in Cargo.toml") }
// Outside a checkout git says nothing: the release alone.
fun git(vararg args: String): String = providers.exec {
    commandLine("git", *args)
    isIgnoreExitValue = true
}.standardOutput.asText.get().trim()
val commit: String = git("rev-parse", "--short=7", "HEAD").let {
    if (it.isEmpty() || git("status", "--porcelain", "--untracked-files=no").isEmpty()) it else "$it+"
}

android {
    namespace = "dev.pooltime.app"
    compileSdk {
        version = release(libs.versions.compileSdk.get().toInt()) {
            minorApiLevel = libs.versions.compileSdkMinor.get().toInt()
        }
    }
    defaultConfig {
        applicationId = "dev.pooltime.app"
        minSdk = libs.versions.minSdk.get().toInt()
        targetSdk = libs.versions.targetSdk.get().toInt()
        // 1.86.0 is 1086000: Android installs only the same or a higher one over the app.
        versionCode = appRelease.split('.').map(String::toInt).let { (major, minor, patch) -> major * 1_000_000 + minor * 1_000 + patch }
        versionName = if (commit.isEmpty()) appRelease else "$appRelease ($commit)"
    }
    buildTypes {
        // What a release of pooltime carries (release.yml): shrunk, for 64-bit ARM phones, and unsigned
        // here; the release job signs it with the app's own key (packaging/android/sign-apk.sh).
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            ndk { abiFilters += "arm64-v8a" }
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

kotlin {
    jvmToolchain(21)
}

dependencies {
    implementation(project(":ui"))
    implementation(libs.androidx.activity.compose)
    implementation(libs.androidx.lifecycle.process)
    implementation(project.dependencies.platform(libs.koin.bom))
    implementation(libs.koin.android)
    implementation(project.dependencies.platform(libs.firebase.bom))
    implementation(libs.firebase.messaging)
    constraints {
        // Libraries bring an older Guava with a security advisory (GHSA-xxph-c9ww-hj94).
        implementation(libs.guava)
    }
}
