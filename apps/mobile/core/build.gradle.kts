import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    alias(libs.plugins.kotlin.multiplatform)
    alias(libs.plugins.android.kmp.library)
    alias(libs.plugins.kotlin.serialization)
    alias(libs.plugins.sqldelight)
}

kotlin {
    jvmToolchain(21)
    applyDefaultHierarchyTemplate()
    android {
        namespace = "dev.pooltime.core"
        compileSdk {
            version = release(libs.versions.compileSdk.get().toInt()) {
                minorApiLevel = libs.versions.compileSdkMinor.get().toInt()
            }
        }
        minSdk = libs.versions.minSdk.get().toInt()
        compilerOptions { jvmTarget.set(JvmTarget.JVM_17) }
        // android.util.Log does nothing there, rather than throw.
        withHostTest { isReturnDefaultValues = true }
    }
    iosArm64()
    iosSimulatorArm64()

    compilerOptions {
        freeCompilerArgs.add("-Xexpect-actual-classes")
        optIn.add("kotlin.time.ExperimentalTime")
        optIn.add("kotlin.io.encoding.ExperimentalEncodingApi")
    }

    sourceSets {
        commonMain {
            kotlin.srcDir(layout.buildDirectory.dir("generated/builtins/kotlin"))
        }
        commonMain.dependencies {
            api(libs.kotlinx.coroutines.core)
            api(libs.kotlinx.serialization.json)
            api(libs.ktor.client.core)
            api(project.dependencies.platform(libs.koin.bom))
            api(libs.koin.core)
            api(libs.koin.core.viewmodel)
            api(libs.lifecycle.viewmodel)
            implementation(libs.sqldelight.coroutines)
        }
        androidMain.dependencies {
            implementation(libs.ktor.client.okhttp)
            implementation(libs.okhttp)
            implementation(libs.kotlinx.coroutines.android)
            implementation(libs.koin.android)
            implementation(libs.sqldelight.android)
        }
        iosMain.dependencies {
            implementation(libs.ktor.client.darwin)
            implementation(libs.sqldelight.native)
        }
        getByName("androidHostTest").dependencies {
            implementation(libs.sqldelight.jvm)
        }
        commonTest {
            kotlin.srcDir(layout.buildDirectory.dir("generated/fixtures/kotlin"))
            dependencies {
                implementation(kotlin("test"))
                implementation(libs.kotlinx.coroutines.test)
                implementation(libs.ktor.client.mock)
            }
        }
    }
}

// The protocol fixtures are written by the Rust test `tests/it/mobile_fixtures.rs` from the real
// server types; this embeds them in a Kotlin object so every test target (JVM and iOS) reads them.
val embedFixtures by tasks.registering {
    val src = layout.projectDirectory.dir("src/commonTest/fixtures")
    val out = layout.buildDirectory.dir("generated/fixtures/kotlin")
    inputs.dir(src)
    outputs.dir(out)
    doLast {
        val dir = out.get().asFile.resolve("dev/pooltime/core/fixtures")
        dir.mkdirs()
        val files = src.asFile.listFiles().orEmpty().filter { it.isFile && !it.name.startsWith(".") }.sortedBy { it.name }
        val body = files.joinToString("\n") { f ->
            val name = f.name.split('_', '-', '.')
                .mapIndexed { i, w -> if (i == 0) w else w.replaceFirstChar(Char::uppercase) }
                .joinToString("")
            val text = f.readText().replace("\$", "\${'\$'}")
            "    const val $name: String = \"\"\"$text\"\"\""
        }
        dir.resolve("Fixtures.kt").writeText(
            "// Generated from src/commonTest/fixtures by :core:embedFixtures. Do not edit.\n" +
                "package dev.pooltime.core.fixtures\n\nobject Fixtures {\n$body\n}\n",
        )
    }
}

tasks.matching { it.name.startsWith("compile") && it.name.contains("Test") }.configureEach {
    dependsOn(embedFixtures)
}

// ContractTest and RequestsTest read them from the disk, the ones the app sends too: a change to any
// runs the tests again.
tasks.withType<Test>().configureEach {
    inputs.dir(layout.projectDirectory.dir("src/commonTest/fixtures"))
}

// Claude Code's built-in slash commands, as the terminal view knows them
// (`src/fleet/view/cc_commands.json`), for the composer's `/` completion.
val embedBuiltinCommands by tasks.registering {
    val src = layout.projectDirectory.file("../../../src/fleet/view/cc_commands.json")
    val out = layout.buildDirectory.dir("generated/builtins/kotlin")
    inputs.file(src)
    outputs.dir(out)
    doLast {
        val dir = out.get().asFile.resolve("dev/pooltime/core/generated")
        dir.mkdirs()
        val text = src.asFile.readText().replace("\$", "\${'\$'}")
        dir.resolve("BuiltinCommandsJson.kt").writeText(
            "// Generated from src/fleet/view/cc_commands.json by :core:embedBuiltinCommands. Do not edit.\n" +
                "package dev.pooltime.core.generated\n\ninternal const val BUILTIN_COMMANDS_JSON: String = \"\"\"$text\"\"\"\n",
        )
    }
}

tasks.matching { it.name.startsWith("compile") || it.name.contains("SourcesJar", ignoreCase = true) }.configureEach {
    dependsOn(embedBuiltinCommands)
}

// Conversations on the device (chat).
sqldelight {
    databases {
        create("PooltimeDb") {
            packageName.set("dev.pooltime.core.db")
        }
    }
}
