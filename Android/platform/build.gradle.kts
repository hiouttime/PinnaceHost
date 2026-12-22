// The platform child: Java the host runs as the shell user, with app_process, from the app's APK. It reaches the
// system's hidden services by reflection, so it builds against the public SDK only.
plugins {
    // Already on the build's classpath with the app's plugin, so it takes no version.
    id("com.android.library")
}

android {
    namespace = "com.pinnace.platform"
    compileSdk {
        version = release(37) {
            minorApiLevel = 2
        }
    }

    defaultConfig {
        // The screen capture mirrors the display with a hidden API from Android 14.
        minSdk = 34
        consumerProguardFiles("consumer-rules.pro")
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}
