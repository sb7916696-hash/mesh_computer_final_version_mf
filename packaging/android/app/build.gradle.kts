// Mesh-Compute Android donor module (source only).
//
// NOT BUILT ON THIS HOST. There is no Android SDK, no NDK and no Gradle wrapper
// in this tree, so nothing here has been compiled. See README.md for the exact
// missing pieces and what to verify first when a machine with an SDK picks it
// up.
//
// No heavyweight dependencies on purpose. There is no OkHttp, Retrofit, gRPC or
// QUIC library: the transport decision (QUIC via Cronet/quinn bindings, or gRPC
// over the existing .proto) is still open, and adding a client now would lock in
// an answer before the core has one. Readiness is behind ReadinessSink so the
// transport can be added as one class later.

plugins {
    id("com.android.application") version "8.7.3"
    id("org.jetbrains.kotlin.android") version "2.0.21"
}

android {
    namespace = "ai.mesh.agent"
    compileSdk = 35

    defaultConfig {
        applicationId = "ai.mesh.agent"
        minSdk = 26
        targetSdk = 35
        versionCode = 1
        // Matches the workspace version in Cargo.toml. Do not bump this on its
        // own: the agent binary and this donor module are one product.
        versionName = "0.1.0"
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }

    buildFeatures {
        buildConfig = false
    }
}

dependencies {
    // Coroutines are the only dependency: the 30 second sampling loop and the
    // structured cancellation in onDestroy are Kotlin-native. No networking
    // library is present, by design.
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.8.1")
}
