import javax.inject.Inject
import org.gradle.process.ExecOperations

plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.compose)
}

android {
    namespace = "app.pinnace.host"
    compileSdk {
        version = release(37) {
            minorApiLevel = 2
        }
    }
    // Strips the host's executable along with the other native libraries.
    ndkVersion = "30.0.16248370"

    defaultConfig {
        applicationId = "app.pinnace.host"
        // The screen capture mirrors the display with a hidden API from Android 14.
        minSdk = 34
        targetSdk = 37
        versionCode = 1
        // The host tells clients its crate's version, so the app shows the same one.
        versionName = Regex("(?m)^version = \"(.+)\"").find(file("../core/Cargo.toml").readText())!!.groupValues[1]
        ndk {
            abiFilters += "arm64-v8a"
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    buildFeatures {
        compose = true
    }

    // The system extracts the host to the native library directory, where both the app and the shell may run it.
    packaging {
        jniLibs {
            useLegacyPackaging = true
        }
    }
}

/**
 * Builds the host in core/ with cargo-ndk, always optimized as it carries the stream (`quick` in a debug build, which
 * links at once; see ../../.cargo/config.toml), and puts it among the app's native libraries as libpinnace.so: an
 * executable under a library's name, so the system extracts it with the app.
 * Cargo knows what changed, so the task always runs.
 */
abstract class CargoBuild : DefaultTask() {
    @get:Internal
    abstract val crate: DirectoryProperty

    @get:Internal
    abstract val ndk: DirectoryProperty

    /** The lowest API level the app runs on: cargo-ndk links for 21 by default, which has no getifaddrs. */
    @get:Input
    abstract val apiLevel: Property<Int>

    @get:Input
    abstract val profile: Property<String>

    @get:OutputDirectory
    abstract val jniLibs: DirectoryProperty

    @get:Inject
    abstract val exec: ExecOperations

    init {
        outputs.upToDateWhen { false }
    }

    @TaskAction
    fun build() {
        // Android Studio's daemon may not have rustup's directory on its PATH.
        val cargo = File(System.getProperty("user.home"), ".cargo/bin")
        exec.exec {
            workingDir = crate.get().asFile
            environment("PATH", "${cargo.path}:${System.getenv("PATH")}")
            environment("ANDROID_NDK_HOME", ndk.get().asFile.path)
            environment("CARGO_NDK_PLATFORM", apiLevel.get().toString())
            commandLine("cargo", "ndk", "-t", "arm64-v8a", "build", "--profile", profile.get())
        }
        crate.file("target/aarch64-linux-android/${profile.get()}/pinnace-android").get().asFile
            .copyTo(jniLibs.file("arm64-v8a/libpinnace.so").get().asFile, overwrite = true)
    }
}

androidComponents {
    onVariants { variant ->
        val cargo = tasks.register<CargoBuild>("cargoBuild${variant.name.replaceFirstChar { it.uppercase() }}") {
            crate = rootProject.layout.projectDirectory.dir("core")
            ndk = androidComponents.sdkComponents.ndkDirectory
            apiLevel = variant.minSdk.apiLevel
            profile = if (variant.buildType == "release") "release" else "quick"
        }
        variant.sources.jniLibs?.addGeneratedSourceDirectory(cargo, CargoBuild::jniLibs)
    }
}

dependencies {
    implementation(project(":platform"))
    implementation(platform(libs.androidx.compose.bom))
    implementation(libs.androidx.activity.compose)
    implementation(libs.androidx.compose.material3)
    implementation(libs.androidx.lifecycle.runtime.compose)
    implementation(libs.kotlinx.coroutines.android)
}
