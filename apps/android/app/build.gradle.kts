plugins {
  alias(libs.plugins.android.application)
}

android {
  namespace = "com.example.mesh_compute"
  compileSdk = 36
  defaultConfig {
    applicationId = "com.meshcompute.app"
    minSdk = 29
    targetSdk = 36
    versionCode = 1
    versionName = "1.0.0"
  }

  buildTypes {
    release {
      isMinifyEnabled = false
      proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
    }
  }
  compileOptions {
    sourceCompatibility = JavaVersion.VERSION_21
    targetCompatibility = JavaVersion.VERSION_21
  }
  buildFeatures {
    compose = false
    aidl = false
    buildConfig = false
    shaders = false
  }

  packaging {
    resources {
      excludes += "/META-INF/{AL2.0,LGPL2.1}"
    }
  }
}

// Match the toolchain to the JDK that is actually installed on the build
// machine. Pinning 17 here made Gradle demand a JDK 17 toolchain that does not
// exist, and foojay could not download one, so the build failed before javac
// ever ran.
kotlin {
  jvmToolchain(21)
}

dependencies {
  implementation(libs.androidx.core.ktx)
  implementation(libs.androidx.activity.compose)
  implementation("androidx.webkit:webkit:1.12.1")
}
