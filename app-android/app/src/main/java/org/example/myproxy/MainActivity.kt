package org.example.myproxy

import android.animation.ValueAnimator
import android.content.ClipboardManager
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
import android.view.View
import android.view.animation.DecelerateInterpolator
import android.view.animation.OvershootInterpolator
import android.widget.Button
import android.widget.ImageButton
import android.widget.ProgressBar
import android.widget.TextView
import android.widget.Toast
import androidx.appcompat.app.AppCompatActivity
import org.json.JSONObject

/**
 * Phone UI (main process). Glassmorphism home screen: subscription card,
 * central power button with an animated emerald halo, server capsule and a
 * 3-item bottom navigation. Talks to the `:vpn` service process over a
 * [Messenger].
 */
class MainActivity : AppCompatActivity() {

    private var serviceMessenger: Messenger? = null
    private val bound get() = serviceMessenger != null

    private val replyMessenger = Messenger(ReplyHandler(Looper.getMainLooper()))

    private var selectedNodeId: Int? = null
    private var nodes: List<JSONObject> = emptyList()
    private var status: JSONObject? = null
    private var haloAnimator: ValueAnimator? = null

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
        bindService(Intent(this, MyProxyVpnService::class.java), connection, Context.BIND_AUTO_CREATE)
        handleDeepLink(intent)
    }

    override fun onStop() {
        super.onStop()
        if (bound) unbindService(connection)
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_main)

        findViewById<ImageButton>(R.id.button_connect).setOnClickListener {
            animatePress(it)
            if (isConnected()) {
                send(Control.MSG_DISCONNECT)
            } else {
                selectedNodeId?.let { id -> send(Control.MSG_CONNECT, Control.KEY_NODE_ID to id) }
                    ?: showToast("Сначала добавьте подписку")
            }
        }

        findViewById<Button>(R.id.button_paste).setOnClickListener { pasteSubscription() }
        findViewById<ImageButton>(R.id.button_refresh).setOnClickListener { refreshSubscription() }
        findViewById<ImageButton>(R.id.button_qr).setOnClickListener { scanTvQr() }
        findViewById<Button>(R.id.button_server).setOnClickListener { showServerDialog() }

        findViewById<View>(R.id.nav_home).setOnClickListener { /* already home */ }
        findViewById<View>(R.id.nav_servers).setOnClickListener { showServerDialog() }
        findViewById<View>(R.id.nav_settings).setOnClickListener {
            startActivity(Intent(this, SettingsActivity::class.java))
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

    private fun parseTvTarget(uri: String): TvTarget? {
        return try {
            val parsed = Uri.parse(uri)
            val token = parsed.getQueryParameter("token") ?: return null
            TvTarget(parsed.host ?: return null, parsed.port, token)
        } catch (_: Exception) {
            null
        }
    }

    private fun send(what: Int, vararg extras: Pair<String, Any>) {
        val messenger = serviceMessenger ?: return
        val data = Bundle().apply {
            extras.forEach { (key, value) ->
                when (value) {
                    is Int -> putInt(key, value)
                    is String -> putString(key, value)
                }
            }
        }
        messenger.send(Message.obtain(null, what).apply {
            this.data = data
            replyTo = replyMessenger
        })
    }

    private fun requestStatus() = send(Control.MSG_STATUS)

    private fun isConnected(): Boolean =
        status?.optString("phase") in setOf("connected", "connecting")

    private fun pasteSubscription() {
        val text = readClipboard()?.trim()
        if (text.isNullOrEmpty()) {
            showToast("Буфер обмена пуст")
            return
        }
        getSharedPreferences("myproxy", Context.MODE_PRIVATE)
            .edit().putString("subscription_url", text).apply()
        send(Control.MSG_UPDATE_SUB, Control.KEY_URL to text)
    }

    private fun refreshSubscription() {
        val url = prefsString("subscription_url", "")
        if (url.isBlank()) {
            showToast("Сначала укажите подписку в настройках")
            return
        }
        send(Control.MSG_UPDATE_SUB, Control.KEY_URL to url)
    }

    private fun readClipboard(): String? {
        val manager = getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager ?: return null
        val clip = manager.primaryClip ?: return null
        if (clip.itemCount == 0) return null
        return clip.getItemAt(0).coerceToText(this).toString()
    }

    private fun showServerDialog() {
        if (nodes.isEmpty()) {
            showToast("Серверов пока нет")
            return
        }
        val labels = nodes.map { "#${it.optInt("id")} ${it.optString("name")} · ${it.optString("protocol")}" }
        android.app.AlertDialog.Builder(this)
            .setTitle(R.string.server_location)
            .setItems(labels.toTypedArray()) { _, which ->
                val nodeId = nodes.getOrNull(which)?.optInt("id") ?: return@setItems
                selectedNodeId = nodeId
                send(Control.MSG_SWITCH, Control.KEY_NODE_ID to nodeId)
                updateServerCapsule()
            }
            .show()
    }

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
        val total = userinfo?.optLong("total") ?: 0
        val used = (userinfo?.optLong("upload") ?: 0) + (userinfo?.optLong("download") ?: 0)
        val connected = isConnected()

        findViewById<TextView>(R.id.text_profile).text =
            profile?.optString("title") ?: getString(R.string.no_profile)

        findViewById<ProgressBar>(R.id.progress_traffic).also { bar ->
            if (total > 0) {
                bar.visibility = View.VISIBLE
                bar.max = 1000
                bar.progress = ((used.toDouble() / total) * 1000).toInt().coerceIn(0, 1000)
            } else {
                bar.visibility = View.GONE
            }
        }
        findViewById<TextView>(R.id.text_traffic).text =
            if (total > 0) "Осталось ${formatBytes((total - used).coerceAtLeast(0))}"
            else "Без лимита · ${formatBytes(used)}"

        val array = status.optJSONArray("nodes")
        nodes = buildList {
            if (array != null) for (i in 0 until array.length()) add(array.getJSONObject(i))
        }
        if (selectedNodeId == null || nodes.none { it.optInt("id") == selectedNodeId }) {
            selectedNodeId = status.optInt("node_id").takeIf { it > 0 } ?: nodes.firstOrNull()?.optInt("id")
        }
        updateServerCapsule()

        val statusView = findViewById<TextView>(R.id.text_status)
        statusView.text = if (connected) getString(R.string.status_protected) else getString(R.string.disconnected)
        statusView.setTextColor(
            if (connected) android.graphics.Color.parseColor("#34D399")
            else android.graphics.Color.parseColor("#8A9AAA"),
        )
        statusView.animate().alpha(0f).setDuration(120)
            .setInterpolator(DecelerateInterpolator())
            .withEndAction { statusView.animate().alpha(1f).setDuration(260).start() }
            .start()

        updateHalo(connected)
        val power = findViewById<ImageButton>(R.id.button_connect)
        power.setColorFilter(android.graphics.Color.parseColor(if (connected) "#34D399" else "#E9F0F6"))
    }

    private fun updateServerCapsule() {
        val text = nodes.firstOrNull { it.optInt("id") == selectedNodeId }
            ?.let { "#${it.optInt("id")} ${it.optString("name")} · ${it.optString("protocol")} ›" }
            ?: getString(R.string.auto_capsule) + " ›"
        findViewById<Button>(R.id.button_server).text = text
    }

    private fun updateHalo(connected: Boolean) {
        haloAnimator?.cancel()
        val halo = findViewById<View>(R.id.view_halo)
        if (!connected) {
            halo.animate().alpha(0f).setDuration(400).setInterpolator(DecelerateInterpolator()).start()
            return
        }
        val animator = ValueAnimator.ofFloat(0.25f, 1f, 0.25f)
        animator.duration = 1600
        animator.repeatCount = ValueAnimator.INFINITE
        animator.addUpdateListener { halo.alpha = it.animatedValue as Float }
        animator.start()
        haloAnimator = animator
    }

    private fun animatePress(view: View) {
        view.animate().scaleX(0.92f).scaleY(0.92f).setDuration(90).withEndAction {
            view.animate().scaleX(1f).scaleY(1f).setDuration(280)
                .setInterpolator(OvershootInterpolator(2f)).start()
        }.start()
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
        Toast.makeText(this, text, Toast.LENGTH_SHORT).show()

    private data class TvTarget(val ip: String, val port: Int, val token: String)
}
