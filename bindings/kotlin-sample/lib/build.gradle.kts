// The coppa Kotlin sample: a JNA binding of coppa's C library, ModemPump and
// the deadline bench (COP-171). Desktop JVM build; the Android app in
// ../android includes this build.
plugins {
    kotlin("jvm") version "2.4.21"
    `java-library`
}

group = "io.github.hagaletechnologies.coppa"
version = "0.21.0"

repositories {
    mavenCentral()
}

val jnaVersion = "5.19.1"

dependencies {
    // JNA, used under its Apache-2.0 option. compileOnly: the desktop tests
    // take the JNA jar and the Android app takes jna@aar.
    compileOnly("net.java.dev.jna:jna:$jnaVersion")
    testImplementation("net.java.dev.jna:jna:$jnaVersion")
    testImplementation(kotlin("test"))
    testRuntimeOnly("org.junit.platform:junit-platform-launcher")
}

java {
    sourceCompatibility = JavaVersion.VERSION_17
    targetCompatibility = JavaVersion.VERSION_17
}

kotlin {
    compilerOptions {
        jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17)
    }
}

// <repo> is three levels up: bindings/kotlin-sample/lib.
val repoRoot: File = rootDir.resolve("../../..").canonicalFile

fun coppaLibDir(): String {
    (findProperty("coppaLibDir") as String?)?.let { return it }
    System.getenv("COPPA_LIB_DIR")?.let { return it }
    val release = repoRoot.resolve("target/release")
    if (release.resolve("libcoppa_ffi.so").isFile) return release.path
    return repoRoot.resolve("target/debug").path
}

tasks.test {
    useJUnitPlatform()
    testLogging {
        showStandardStreams = true
        events("passed", "skipped", "failed")
        exceptionFormat = org.gradle.api.tasks.testing.logging.TestExceptionFormat.FULL
    }
    systemProperty("jna.library.path", coppaLibDir())
    systemProperty("coppa.header", repoRoot.resolve("crates/coppa-ffi/coppa.h").path)
    systemProperty("coppa.bench", (findProperty("coppa.bench") as String?) ?: "false")
    systemProperty(
        "coppa.requireDeadline",
        (findProperty("coppa.requireDeadline") as String?) ?: "false",
    )
    // The bench and the stress tests print their results; never reuse an
    // earlier run's output for them.
    outputs.upToDateWhen { false }
}
