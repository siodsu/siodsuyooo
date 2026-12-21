package org.example.myproxy

import android.app.Application

/**
 * Loads the native library once for the whole process. Both the UI process and
 * the `:vpn` process have their own `Application` instance, so the library is
 * loaded in each.
 */
class App : Application() {
    override fun onCreate() {
        super.onCreate()
        try {
            System.loadLibrary("myproxy_android")
        } catch (_: UnsatisfiedLinkError) {
            // Fails on emulators/unsupported ABIs; the UI degrades gracefully.
        }
    }
}
