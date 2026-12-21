# app-android

Universal Android client (phone + Android TV, `armeabi-v7a` API 19 and
`arm64-v8a`) built on top of the `core`, `engine`, `ipc` and `android-jni`
workspace crates.

## Architecture

* **UI process** (`MainActivity`, `SettingsActivity`, `TvActivity`) — classic
  Kotlin + XML Views, no Jetpack Compose. Unloadable from memory when
  backgrounded.
* **`:vpn` process** (`MyProxyVpnService`) — hosts the Rust daemon, the TUN
  tunnel from `VpnService`, the Watchdog, native notifications and the
  `tv_pair` HTTP receiver. Declared `FOREGROUND_SERVICE_SPECIAL_USE` for
  Android 14+; background RAM stays within 15 MB (the Rust runtime uses 2
  worker threads).

The two processes communicate through an Android `Messenger` (`Control.kt`),
which forwards to the JNI bridge in `android-jni/src/lib.rs`.

## Root certificates (Android 4.4–7.1)

The Rust engine bundles **ISRG Root X1** and **DigiCert** roots via
`webpki-roots`, so all HTTPS subscription traffic is already trusted on
Android 4.4–7.1 without relying on the system store. To extend the Java
network stack (API 24+) with the same roots, place the PEM files in
`app/src/main/res/raw/` (`isrg_root_x1.pem`, `digicert_global_root_g2.pem`)
and reference them from `res/xml/network_security_config.xml`.

## Building the native library

```sh
# github flavor (full build)
./android-jni/build-android.sh

# F-Droid flavor (binary self-update compiled out via --features fdroid)
FLAVOR=fdroid ./android-jni/build-android.sh
```

`build-android.sh` uses `cargo-ndk` (Android NDK, `ANDROID_NDK_HOME`) with
`-P 19` and produces `libmyproxy_android.so` for `armeabi-v7a` (API 19) and
`arm64-v8a`, copying them directly into `app/src/main/jniLibs/`. The Gradle
`cargoBuild` task invokes it and packages the `.so` into the APK; the `fdroid`
product flavor sets `FLAVOR=fdroid` (`--features fdroid`).

## F-Droid

`fastlane/metadata/android/` contains store metadata. The `fdroid` Gradle
flavor and the `fdroid` Cargo feature keep the binary self-update disabled.
