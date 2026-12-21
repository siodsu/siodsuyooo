package org.example.myproxy

/**
 * JNI bindings to `libmyproxy_android.so`. The corresponding Rust functions are
 * `Java_org_example_myproxy_NativeBridge_native*` in `android-jni`.
 *
 * Declared as a Kotlin `object` so callers use `NativeBridge.native*`; the
 * compiled class is `org.example.myproxy.NativeBridge`, matching the JNI symbol
 * names exported by Rust. (A file-level `@file:JvmName("NativeBridge")` only
 * renames the JVM facade for top-level functions — Kotlin code cannot refer to
 * it as `NativeBridge`, which is why calls previously failed to resolve.)
 */
object NativeBridge {
    external fun nativeInit(filesDir: String): Int
    external fun nativeConnect(nodeId: Int): Int
    external fun nativeDisconnect(): Int
    external fun nativeSwitchNode(nodeId: Int): Int
    external fun nativeUpdateSubscription(url: String): Int
    external fun nativeSetScenario(json: String): Int
    external fun nativeSetEmulation(mode: Int, customUa: String): Int
    external fun nativeStatus(): String?
    external fun nativeStartTvPair(): String?
    external fun nativeTvSend(
        ip: String,
        port: Int,
        token: String,
        payload: String,
        deviceName: String,
    ): Int
    external fun nativeSetTunFd(fd: Int): Int
    external fun nativeShutdown(): Int
}

/** Client emulation modes, matching the Rust `EmulationMode` mapping. */
object Emulation {
    const val NATIVE = 0
    const val HAPP = 1
    const val V2RAYTUN = 2
    const val HIDDIFY = 3
    const val CUSTOM = 4
}
