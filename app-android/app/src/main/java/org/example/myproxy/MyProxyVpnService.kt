package org.example.myproxy

import android.app.Notification
import android.content.Intent
import android.net.VpnService
import android.os.Bundle
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.Message
import android.os.Messenger

/**
 * Background VPN process (`:vpn`). Owns the native Rust daemon, the TUN tunnel,
 * the Watchdog, notifications and the `tv_pair` HTTP receiver.
 *
 * The UI process talks to it through a [Messenger] (see [Control]).
 */
class MyProxyVpnService : VpnService() {

    private var connected = false
    private val incomingMessenger = Messenger(IncomingHandler(Looper.getMainLooper()))

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        startForeground(1, NotificationHelper.foregroundNotification(this, "VPN готов к подключению"))
        if (!connected) {
            initNative()
            connected = true
        }
        return START_STICKY
    }

    private fun initNative() {
        val filesDir = filesDir.absolutePath
        NativeBridge.nativeInit(filesDir)
    }

    private fun establishTunnel(nodeId: Int): Boolean {
        val builder = Builder()
            .setSession(getString(R.string.app_name))
            .addAddress("10.233.0.1", 30)
            .addRoute("0.0.0.0", 0)
            .addDnsServer("1.1.1.1")
            .addDnsServer("9.9.9.9")
            .setMtu(1500)
        val descriptor = try {
            builder.establish()
        } catch (_: Exception) {
            return false
        } ?: return false

        NativeBridge.nativeSetTunFd(descriptor.fd)
        NativeBridge.nativeConnect(nodeId)

        startForeground(
            1,
            NotificationHelper.foregroundNotification(this, "Подключено · туннель активен"),
        )
        return true
    }

    private fun disconnectTunnel() {
        NativeBridge.nativeDisconnect()
        startForeground(
            1,
            NotificationHelper.foregroundNotification(this, "VPN готов к подключению"),
        )
    }

    override fun onBind(intent: Intent?): IBinder = incomingMessenger.binder

    override fun onDestroy() {
        NativeBridge.nativeShutdown()
        super.onDestroy()
    }

    private inner class IncomingHandler(looper: Looper) : Handler(looper) {
        override fun handleMessage(msg: Message) {
            val reply = Message.obtain(null, msg.what)
            val data = msg.data ?: Bundle()
            val status: String? = try {
                when (msg.what) {
                    Control.MSG_CONNECT -> {
                        establishTunnel(data.getInt(Control.KEY_NODE_ID, 0))
                        NativeBridge.nativeStatus()
                    }
                    Control.MSG_DISCONNECT -> { disconnectTunnel(); NativeBridge.nativeStatus() }
                    Control.MSG_SWITCH -> {
                        NativeBridge.nativeSwitchNode(data.getInt(Control.KEY_NODE_ID, 0))
                        NativeBridge.nativeStatus()
                    }
                    Control.MSG_UPDATE_SUB -> {
                        NativeBridge.nativeUpdateSubscription(data.getString(Control.KEY_URL) ?: "")
                        NativeBridge.nativeStatus()
                    }
                    Control.MSG_SET_SCENARIO -> {
                        NativeBridge.nativeSetScenario(data.getString(Control.KEY_JSON) ?: "")
                        NativeBridge.nativeStatus()
                    }
                    Control.MSG_SET_EMULATION -> {
                        NativeBridge.nativeSetEmulation(
                            data.getInt(Control.KEY_MODE, Emulation.NATIVE),
                            data.getString(Control.KEY_UA) ?: "",
                        )
                        NativeBridge.nativeStatus()
                    }
                    Control.MSG_STATUS -> NativeBridge.nativeStatus()
                    Control.MSG_START_TV_PAIR -> NativeBridge.nativeStartTvPair()
                    Control.MSG_TV_SEND -> {
                        val code = NativeBridge.nativeTvSend(
                            data.getString(Control.KEY_IP) ?: "",
                            data.getInt(Control.KEY_PORT, 0),
                            data.getString(Control.KEY_TOKEN) ?: "",
                            data.getString(Control.KEY_PAYLOAD) ?: "",
                            data.getString(Control.KEY_DEVICE) ?: "phone",
                        )
                        "{\"code\":$code}"
                    }
                    Control.MSG_SHUTDOWN -> { NativeBridge.nativeShutdown(); null }
                    else -> null
                }
            } catch (_: Throwable) {
                null
            }
            val out = Bundle().apply { if (status != null) putString(Control.KEY_STATUS, status) }
            reply.data = out
            msg.replyTo?.send(reply)
        }
    }
}
