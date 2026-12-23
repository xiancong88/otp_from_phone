plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "com.otpfromphone.bluetooth"
    compileSdk = 35
    defaultConfig {
        applicationId = "com.otpfromphone.bluetooth"
        minSdk = 29
        targetSdk = 35
        versionCode = 3
        versionName = "0.4"
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }
    // libotp_from_phone_ffi.so is produced by build-rust.sh into src/main/jniLibs/<abi>/
}

dependencies {
    implementation("androidx.appcompat:appcompat:1.7.0")
    implementation("androidx.biometric:biometric:1.1.0")
    // Material 3 components, dynamic colour, edge-to-edge.
    implementation("com.google.android.material:material:1.12.0")
    implementation("androidx.activity:activity-ktx:1.9.3")
    // QR scanning without bundling a camera stack (uses Google Play services; no camera permission).
    implementation("com.google.android.gms:play-services-code-scanner:16.1.0")
    // Optional tips (TipJar.kt). Talks to the Play Store app on the phone; adds no tracking.
    implementation("com.android.billingclient:billing:8.0.0")
    // Required by the UniFFI-generated Kotlin bindings.
    implementation("net.java.dev.jna:jna:5.14.0@aar")
}
