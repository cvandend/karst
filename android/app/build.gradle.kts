plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.compose)
}

android {
    namespace = "net.zorglub.karst"
    compileSdk = 37

    defaultConfig {
        applicationId = "net.zorglub.karst"
        minSdk = 28
        targetSdk = 36
        versionCode = 29
        versionName = "0.9.0"
        // Where computers are looked for that were paired before pairing codes named their
        // relay. Empty for everyone else: set karst.legacyRelay in ~/.gradle/gradle.properties.
        buildConfigField("String", "LEGACY_RELAY", "\"${providers.gradleProperty("karst.legacyRelay").orNull ?: ""}\"")
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            // Signed with this computer's debug key until there is a release key.
            signingConfig = signingConfigs.getByName("debug")
            // Phones only. -Pemu adds x86_64, to try the release build in the emulator.
            ndk { abiFilters += if (project.hasProperty("emu")) listOf("arm64-v8a", "x86_64") else listOf("arm64-v8a") }
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    buildFeatures {
        compose = true
        buildConfig = true
    }
}

dependencies {
    implementation(libs.androidx.core)
    implementation(libs.androidx.activity.compose)
    implementation(platform(libs.compose.bom))
    implementation(libs.compose.ui)
    implementation(libs.compose.foundation)
    implementation(libs.compose.material3)
    implementation(libs.compose.material.icons)
    implementation(libs.okhttp)
    implementation(libs.webrtc)
    implementation(libs.zxing)
    implementation(libs.androidx.biometric)
}
