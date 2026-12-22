import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    kotlin("multiplatform") version "2.4.21"
    id("com.android.kotlin.multiplatform.library") version "9.5.3"
    `maven-publish`
}

group = providers.gradleProperty("stackCoreGroup").get()
version = providers.gradleProperty("stackCoreVersion").get()

// Written by build/gen-kotlin.sh. Both targets compile the same file, so an app
// module that depends on `stack-core` from commonMain sees one API.
val uniffiSources = layout.projectDirectory.dir("src/generated/kotlin")
val jniLibs = layout.projectDirectory.dir("src/androidMain/jniLibs")
val desktopNatives = layout.projectDirectory.dir("src/jvmMain/resources")
val jnaVersion = "5.19.1"

kotlin {
    android {
        namespace = "io.github.r1b2ns.stackcore"
        compileSdk = 36
        minSdk = 26
        compilerOptions { jvmTarget = JvmTarget.JVM_17 }
        optimization {
            consumerKeepRules.apply {
                publish = true
                file("consumer-rules.pro")
            }
        }
    }
    jvm {
        compilerOptions { jvmTarget = JvmTarget.JVM_17 }
    }
    compilerOptions {
        // The generated wrapper is full of them.
        freeCompilerArgs.add("-Xwarning-level=UNUSED_EXPRESSION:disabled")
    }

    sourceSets {
        commonMain.dependencies {
            api("org.jetbrains.kotlinx:kotlinx-coroutines-core:1.11.0")
        }
        androidMain {
            kotlin.srcDir(uniffiSources)
            dependencies {
                // The AAR brings libjnidispatch.so for each ABI.
                implementation("net.java.dev.jna:jna:$jnaVersion@aar")
            }
        }
        jvmMain {
            kotlin.srcDir(uniffiSources)
            dependencies {
                // The jar brings the desktop natives of JNA.
                implementation("net.java.dev.jna:jna:$jnaVersion")
            }
        }
        jvmTest.dependencies {
            implementation(kotlin("test"))
        }
    }
}

tasks.withType<Test>().configureEach {
    testLogging { events("passed", "skipped", "failed") }
}

// A missing native builds a fine-looking artifact that crashes on its first
// call, so publishing checks for them.
val checkNatives = tasks.register("checkNatives") {
    val expected = listOf("arm64-v8a", "armeabi-v7a", "x86_64")
        .map { jniLibs.file("$it/libstack_core.so").asFile }
    val desktop = desktopNatives.asFile
    doLast {
        val missing = expected.filterNot { it.isFile }
        check(missing.isEmpty()) { "Run build/build-android-uniffi.sh; missing: $missing" }
        check(desktop.walkTopDown().any { it.isFile }) { "Run build/build-jvm-uniffi.sh: no native in $desktop" }
    }
}
tasks.withType<AbstractPublishToMaven>().configureEach { dependsOn(checkNatives) }

publishing {
    repositories {
        maven {
            name = "local"
            // <core repository>/build/maven, gitignored.
            url = uri(layout.projectDirectory.dir("../../build/maven"))
        }
    }
    publications.withType<MavenPublication>().configureEach {
        pom {
            name = "stack-core"
            description = "Kotlin bindings (UniFFI) of the StackConnect Rust core"
            url = "https://github.com/r1b2ns/stack-connect-core"
            licenses {
                license {
                    name = "MIT"
                    url = "https://opensource.org/license/mit"
                }
            }
        }
    }
}
