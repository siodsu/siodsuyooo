plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

// Rust native library is built separately (see android-jni/build-android.sh).
// The Gradle task `cargoBuild` invokes it and copies libmyproxy_android.so
// into jniLibs so it is packaged into the APK.

val flavors = listOf("github", "fdroid")

android {
    namespace = "org.example.myproxy"
    compileSdk = 35
    buildToolsVersion = "35.0.0"

    defaultConfig {
        applicationId = "org.example.myproxy"
        // Android 5.0 (API 21) .. Android 17 (API 37, when available).
        // NDK r27+ sysroots start at API 21, so this covers Android 5.0+ devices.
        minSdk = 21
        targetSdk = 35
        versionCode = 1
        versionName = "0.1.0"
        ndk {
            abiFilters += listOf("armeabi-v7a", "arm64-v8a")
        }
    }

    flavorDimensions += "channel"
    productFlavors {
        create("github") {
            dimension = "channel"
            buildConfigField("boolean", "FDROID_BUILD", "false")
        }
        create("fdroid") {
            dimension = "channel"
            buildConfigField("boolean", "FDROID_BUILD", "true")
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
        }
    }

    buildFeatures {
        buildConfig = true
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions {
        jvmTarget = "17"
    }

    sourceSets {
        getByName("main") {
            jniLibs.srcDirs("src/main/jniLibs")
        }
    }
}

dependencies {
    implementation("androidx.core:core-ktx:1.13.1")
    implementation("androidx.appcompat:appcompat:1.7.0")
    implementation("androidx.leanback:leanback:1.0.0")
    implementation("com.google.android.material:material:1.12.0")
    // Lightweight QR scanning (ZXing) for the phone "send subscription to TV" flow.
    implementation("com.journeyapps:zxing-android-embedded:4.3.0")
    // QR generation for the TV pairing screen.
    implementation("com.google.zxing:core:3.5.3")
}

// ---------------------------------------------------------------------------
// Rust build integration.
//
// The `fdroid` flavor passes `--features fdroid` to Cargo (binary self-update
// is compiled out; only rules/subscription updates remain).
// ---------------------------------------------------------------------------
val cargoTask = tasks.register<Exec>("cargoBuild") {
    workingDir = rootProject.file("..")
    doFirst {
        val flavor = project.findProperty("flavor") as? String ?: "github"
        environment("FLAVOR", flavor)
    }
    commandLine("bash", "android-jni/build-android.sh")
}

tasks.named("preBuild").configure { dependsOn(cargoTask) }
