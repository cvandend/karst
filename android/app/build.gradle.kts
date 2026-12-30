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
        versionCode = 71
        versionName = "0.19.3"
        // Where computers are looked for that were paired before pairing codes named their
        // relay. Empty for everyone else: set karst.legacyRelay in ~/.gradle/gradle.properties.
        buildConfigField("String", "LEGACY_RELAY", "\"${providers.gradleProperty("karst.legacyRelay").orNull ?: ""}\"")
    }

    // The release key lives outside the repository. Name it in ~/.gradle/gradle.properties:
    //   karst.keystore=/path/to/karst-release.jks        (PKCS12, key alias "karst")
    //   karst.keystorePassFile=/path/to/keystore.pass    (one line: the password)
    // Without these the release build is signed with this computer's debug key.
    val keystore = providers.gradleProperty("karst.keystore").orNull
    signingConfigs {
        if (keystore != null) {
            create("release") {
                val password = file(providers.gradleProperty("karst.keystorePassFile").get()).readText().trim()
                storeFile = file(keystore)
                storePassword = password
                keyAlias = "karst"
                keyPassword = password
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            signingConfig = signingConfigs.findByName("release") ?: signingConfigs.getByName("debug")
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
    implementation(libs.androidx.webkit)
}

// The terminal's page is the web client's: xterm.js and Karst's own keys around it.
val termAssets = tasks.register<Copy>("termAssets") {
    from("../../web") { include("xterm.js", "xterm.css", "xterm-fit.js", "term.js", "term.css") }
    into(layout.buildDirectory.dir("termAssets/term"))
}
android.sourceSets["main"].assets.srcDir("build/termAssets")
tasks.named("preBuild") { dependsOn(termAssets) }
