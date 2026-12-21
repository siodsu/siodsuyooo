package org.example.myproxy

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.net.Uri
import android.os.Bundle
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.Message
import android.os.Messenger
import androidx.appcompat.app.AppCompatActivity
import org.json.JSONArray
import org.json.JSONObject

/**
 * Phone UI (main process). Minimalist: a big connect button, a subscription
 * card, a server picker and three settings sections (connection / scenarios /
 * subscriptions). Talks to the `:vpn` service process over a [Messenger].
 */
class MainActivity : AppCompatActivity() {

    private var serviceMessenger: Messenger? = null
    private val bound get() = serviceMessenger != null

    private val replyMessenger = Messenger(ReplyHandler(Looper.getMainLooper()))

    private var selectedNodeId: Int? = null
    private var nodes: List<JSONObject> = emptyList()
    private var status: JSONObject? = null

    private val connection = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName?, service: IBinder?) {
            serviceMessenger = Messenger(service)
            requestStatus()
        }
        override fun onServiceDisconnected(name: ComponentName?) {
            serviceMessenger = null
        }
    }

    override fun onStart() {
        super.onStart()
        bindService(
            Intent(this, MyProxyVpnService::class.java),
            connection,
            Context.BIND_AUTO_CREATE,
        )
        handleDeepLink(intent)
    }

    override fun onStop() {
        super.onStop()
        if (bound) unbindService(connection)
    }

    override fun onCreate(savedInstanceState: android.os.Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_main)

        findViewById<android.widget.Button>(R.id.button_connect).setOnClickListener {
            if (isConnected()) {
                send(Control.MSG_DISCONNECT)
            } else {
                selectedNodeId?.let { send(Control.MSG_CONNECT, Control.KEY_NODE_ID to it) }
                    ?: showToast("Сначала добавьте подписку")
            }
        }

        findViewById<android.widget.Button>(R.id.button_settings).setOnClickListener {
            startActivity(Intent(this, SettingsActivity::class.java))
        }

        findViewById<android.widget.Button>(R.id.button_qr).setOnClickListener {
            scanTvQr()
        }
    }

    private fun handleDeepLink(intent: Intent?) {
        val uri: Uri = intent?.data ?: return
        if (uri.scheme != "myproxy") return
        val url = uri.getQueryParameter("url") ?: return
        when (uri.host) {
            "import", "connect" -> send(Control.MSG_UPDATE_SUB, Control.KEY_URL to url)
        }
    }

    private fun scanTvQr() {
        com.google.zxing.integration.android.IntentIntegrator(this)
            .setDesiredBarcodeFormats(com.google.zxing.integration.android.IntentIntegrator.QR_CODE)
            .setPrompt("Отсканируйте QR-код на ТВ")
            .initiateScan()
    }

    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        val result = com.google.zxing.integration.android.IntentIntegrator.parseActivityResult(
            requestCode, resultCode, data,
        )
        if (result != null && result.contents != null) {
            onTvQr(result.contents)
        } else {
            super.onActivityResult(requestCode, resultCode, data)
        }
    }

    private fun onTvQr(contents: String) {
        val target = parseTvTarget(contents)
        if (target == null) {
            showToast("Это не QR-код сопряжения MyProxy")
            return
        }
        // Send the locally configured subscription to the TV.
        val subscription = prefsString("subscription_url", "")
        if (subscription.isBlank()) {
            showToast("Сначала задайте подписку в настройках")
            return
        }
        send(
            Control.MSG_TV_SEND,
            Control.KEY_IP to target.ip,
            Control.KEY_PORT to target.port,
            Control.KEY_TOKEN to target.token,
            Control.KEY_PAYLOAD to subscription,
            Control.KEY_DEVICE to "phone",
        )
    }

    private fun parseTvTarget(uri: String): TvTarget? = try {
        val parsed = Uri.parse(uri)
        val token = parsed.getQueryParameter("token") ?: return null
        TvTarget(parsed.host ?: return null, parsed.port, token)
    } catch (_: Exception) {
        null
    }

    private fun send(what: Int, vararg extras: Pair<String, Any>) {
        val messenger = serviceMessenger ?: return
        val data = Bundle().apply { extras.forEach { (key, value) -> when (value) {
            is Int -> putInt(key, value)
            is String -> putString(key, value)
        } } }
        messenger.send(Message.obtain(null, what).apply {
            this.data = data
            replyTo = replyMessenger
        })
    }

    private fun requestStatus() = send(Control.MSG_STATUS)

    private fun isConnected(): Boolean =
        status?.optString("phase") in setOf("connected", "connecting")

    private inner class ReplyHandler(looper: Looper) : Handler(looper) {
        override fun handleMessage(msg: Message) {
            val json = msg.data.getString(Control.KEY_STATUS) ?: return
            if (msg.what == Control.MSG_STATUS) applyStatus(JSONObject(json))
        }
    }

    private fun applyStatus(status: JSONObject) {
        this.status = status
        val profile = status.optJSONObject("profile")
        val userinfo = profile?.optJSONObject("userinfo")

        findViewById<android.widget.TextView>(R.id.text_profile).text =
            profile?.optString("title") ?: getString(R.string.no_profile)
        findViewById<android.widget.ProgressBar>(R.id.progress_traffic).also { bar ->
            val total = userinfo?.optLong("total") ?: 0
            val used = (userinfo?.optLong("upload") ?: 0) + (userinfo?.optLong("download") ?: 0)
            if (total > 0) {
                bar.visibility = android.view.View.VISIBLE
                bar.max = 1000
                bar.progress = ((used.toDouble() / total) * 1000).toInt().coerceIn(0, 1000)
            } else {
                bar.visibility = android.view.View.GONE
            }
        }
        findViewById<android.widget.TextView>(R.id.text_traffic).text =
            "Осталось ${formatBytes(userinfo?.optLong("total") ?: 0 - (userinfo?.optLong("upload") ?: 0) - (userinfo?.optLong("download") ?: 0))}"

        val array = status.optJSONArray("nodes")
        nodes = buildList {
            if (array != null) for (i in 0 until array.length()) add(array.getJSONObject(i))
        }
        selectedNodeId = status.optInt("node_id").takeIf { it > 0 } ?: nodes.firstOrNull()?.optInt("id")

        val spinner = findViewById<android.widget.Spinner>(R.id.spinner_server)
        val names = nodes.map { "#${it.optInt("id")} ${it.optString("name")} · ${it.optString("protocol")}" }
        spinner.adapter = android.widget.ArrayAdapter(this, android.R.layout.simple_spinner_dropdown_item, names)
        val currentIndex = nodes.indexOfFirst { it.optInt("id") == selectedNodeId }.coerceAtLeast(0)
        spinner.setSelection(currentIndex)

        findViewById<android.widget.TextView>(R.id.text_status).text =
            phaseLabel(status.optString("phase"))
        findViewById<android.widget.Button>(R.id.button_connect).text =
            if (isConnected()) "Отключить" else "Подключить"
    }

    private fun phaseLabel(phase: String): String = when (phase) {
        "connected" -> "Подключено"
        "connecting" -> "Подключение…"
        "disconnecting" -> "Отключение…"
        "failed" -> "Ошибка"
        else -> "Отключено"
    }

    private fun formatBytes(bytes: Long): String {
        if (bytes < 1024) return "$bytes B"
        if (bytes < 1024 * 1024) return "%.1f KiB".format(bytes / 1024.0)
        if (bytes < 1024L * 1024 * 1024) return "%.1f MiB".format(bytes / 1024.0 / 1024)
        return "%.2f GiB".format(bytes / 1024.0 / 1024 / 1024)
    }

    private fun prefsString(key: String, default: String): String =
        getSharedPreferences("myproxy", Context.MODE_PRIVATE).getString(key, default) ?: default

    private fun showToast(text: String) =
        android.widget.Toast.makeText(this, text, android.widget.Toast.LENGTH_SHORT).show()

    private data class TvTarget(val ip: String, val port: Int, val token: String)
}
