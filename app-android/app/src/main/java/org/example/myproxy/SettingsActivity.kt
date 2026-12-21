package org.example.myproxy

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.Bundle
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.Message
import android.os.Messenger
import androidx.appcompat.app.AppCompatActivity
import android.widget.ArrayAdapter
import android.widget.Button
import android.widget.CheckBox
import android.widget.EditText
import android.widget.Spinner
import android.widget.Toast

/**
 * Settings UI, grouped into three sections (v2RayTun style):
 *  1. Подключение и сеть (TUN/прокси, порты, bypass, DNS, IPv6, AllowInsecure, Mux)
 *  2. Сценарии и автовыбор (PreferOnly / Exclude, Watchdog, автопереключение)
 *  3. Подписки и эмуляция (автообновление, URL, Happ/v2RayTun/Native, поддержка)
 */
class SettingsActivity : AppCompatActivity() {

    private var serviceMessenger: Messenger? = null
    private val replyMessenger = Messenger(ReplyHandler(Looper.getMainLooper()))

    private val prefs by lazy { getSharedPreferences("myproxy", Context.MODE_PRIVATE) }

    private val connection = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName?, service: IBinder?) {
            serviceMessenger = Messenger(service)
        }
        override fun onServiceDisconnected(name: ComponentName?) {
            serviceMessenger = null
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_settings)

        val emulation = findViewById<Spinner>(R.id.spinner_emulation)
        emulation.adapter = ArrayAdapter(
            this, android.R.layout.simple_spinner_dropdown_item,
            arrayOf("Native", "Happ", "v2RayTun", "Hiddify", "Свой"),
        )

        findViewById<Button>(R.id.button_apply_scenario).setOnClickListener { applyScenario() }
        findViewById<Button>(R.id.button_apply_emulation).setOnClickListener { applyEmulation() }
        findViewById<Button>(R.id.button_update_sub).setOnClickListener { updateSubscription() }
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

    private fun applyScenario() {
        val autoMode = when (findViewById<Spinner>(R.id.spinner_auto).selectedItemPosition) {
            1 -> "prefer_only"
            2 -> "exclude"
            else -> "off"
        }
        val whitelist = Control.splitList(findViewById<EditText>(R.id.edit_whitelist).text.toString())
        val excluded = Control.splitList(findViewById<EditText>(R.id.edit_excluded).text.toString())
        val maxPing = findViewById<EditText>(R.id.edit_max_ping).text.toString().trim().toIntOrNull()
        val json = when (autoMode) {
            "prefer_only" -> Control.scenarioJson("prefer_only", whitelist = whitelist, maxPingMs = maxPing)
            "exclude" -> Control.scenarioJson("exclude", excludedLocations = excluded, maxPingMs = maxPing)
            else -> Control.scenarioJson("off")
        }
        send(Control.MSG_SET_SCENARIO, Control.KEY_JSON to json)
        Toast.makeText(this, "Сценарий применён", Toast.LENGTH_SHORT).show()
    }

    private fun applyEmulation() {
        val (mode, customUa) = when (findViewById<Spinner>(R.id.spinner_emulation).selectedItemPosition) {
            0 -> Emulation.NATIVE to ""
            1 -> Emulation.HAPP to ""
            2 -> Emulation.V2RAYTUN to ""
            3 -> Emulation.HIDDIFY to ""
            else -> Emulation.CUSTOM to findViewById<EditText>(R.id.edit_custom_ua).text.toString()
        }
        send(Control.MSG_SET_EMULATION, Control.KEY_MODE to mode, Control.KEY_UA to customUa)
        Toast.makeText(this, "Эмуляция применена", Toast.LENGTH_SHORT).show()
    }

    private fun updateSubscription() {
        val url = findViewById<EditText>(R.id.edit_subscription).text.toString().trim()
        if (url.isEmpty()) {
            Toast.makeText(this, "Укажите URL подписки", Toast.LENGTH_SHORT).show()
            return
        }
        prefs.edit().putString("subscription_url", url).apply()
        send(Control.MSG_UPDATE_SUB, Control.KEY_URL to url)
        Toast.makeText(this, "Подписка обновляется…", Toast.LENGTH_SHORT).show()
    }

    override fun onStart() {
        super.onStart()
        bindService(Intent(this, MyProxyVpnService::class.java), connection, Context.BIND_AUTO_CREATE)
    }

    override fun onStop() {
        super.onStop()
        if (serviceMessenger != null) unbindService(connection)
    }

    private inner class ReplyHandler(looper: Looper) : Handler(looper) {}
}
