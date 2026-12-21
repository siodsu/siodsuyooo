package org.example.myproxy

import android.content.ClipboardManager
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
import android.view.View
import android.widget.Button
import android.widget.EditText
import android.widget.Spinner
import android.widget.Toast
import androidx.appcompat.app.AppCompatActivity
import androidx.appcompat.widget.SwitchCompat

/**
 * Settings UI in three glass tabs (Сеть / Автовыбор / Подписки), mirroring the
 * desktop app. Standard checkboxes are replaced by iOS-style toggles and a
 * segmented mode switch.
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

        setupTabs()
        setupModeSwitch()
        setupToggles()
        setupActions()
        selectTab(0)
    }

    // ------------------------------------------------------------------
    // Tabs (Сеть / Автовыбор / Подписки)
    // ------------------------------------------------------------------
    private fun setupTabs() {
        findViewById<Button>(R.id.tab_network).setOnClickListener { selectTab(0) }
        findViewById<Button>(R.id.tab_autoselect).setOnClickListener { selectTab(1) }
        findViewById<Button>(R.id.tab_subscriptions).setOnClickListener { selectTab(2) }
    }

    private fun selectTab(index: Int) {
        val tabs = listOf(
            findViewById<Button>(R.id.tab_network),
            findViewById<Button>(R.id.tab_autoselect),
            findViewById<Button>(R.id.tab_subscriptions),
        )
        val sections = listOf(
            findViewById<View>(R.id.section_network),
            findViewById<View>(R.id.section_autoselect),
            findViewById<View>(R.id.section_subscriptions),
        )
        for ((i, tab) in tabs.withIndex()) {
            val active = i == index
            tab.setBackgroundResource(if (active) R.drawable.accent_button else R.drawable.glass_button)
            tab.setTextColor(android.graphics.Color.parseColor(if (active) "#052016" else "#E9F0F6"))
        }
        for ((i, section) in sections.withIndex()) {
            section.visibility = if (i == index) View.VISIBLE else View.GONE
        }
    }

    // ------------------------------------------------------------------
    // Network: mode segmented switch
    // ------------------------------------------------------------------
    private fun setupModeSwitch() {
        val tun = prefs.getBoolean("work_mode_tun", false)
        applyModeStyle(tun)
        findViewById<Button>(R.id.button_mode_proxy).setOnClickListener {
            prefs.edit().putBoolean("work_mode_tun", false).apply()
            applyModeStyle(false)
        }
        findViewById<Button>(R.id.button_mode_tun).setOnClickListener {
            prefs.edit().putBoolean("work_mode_tun", true).apply()
            applyModeStyle(true)
        }
    }

    private fun applyModeStyle(tun: Boolean) {
        findViewById<Button>(R.id.button_mode_proxy).setBackgroundResource(
            if (tun) R.drawable.glass_button else R.drawable.accent_button,
        )
        findViewById<Button>(R.id.button_mode_proxy).setTextColor(
            android.graphics.Color.parseColor(if (tun) "#E9F0F6" else "#052016"),
        )
        findViewById<Button>(R.id.button_mode_tun).setBackgroundResource(
            if (tun) R.drawable.accent_button else R.drawable.glass_button,
        )
        findViewById<Button>(R.id.button_mode_tun).setTextColor(
            android.graphics.Color.parseColor(if (tun) "#052016" else "#E9F0F6"),
        )
    }

    // ------------------------------------------------------------------
    // Toggles
    // ------------------------------------------------------------------
    private fun setupToggles() {
        bindToggle(R.id.check_bypass_lan, "bypass_lan", true)
        bindToggle(R.id.check_bypass_rf, "bypass_rf", false)
        bindToggle(R.id.check_ipv6, "ipv6", false)
        bindToggle(R.id.check_allow_insecure, "allow_insecure", false)
        bindToggle(R.id.check_mux, "mux", false)
        bindToggle(R.id.switch_watchdog, "auto_switch", true)
    }

    private fun bindToggle(viewId: Int, key: String, default: Boolean) {
        val toggle = findViewById<SwitchCompat>(viewId)
        toggle.isChecked = prefs.getBoolean(key, default)
        toggle.setOnCheckedChangeListener { _, checked -> prefs.edit().putBoolean(key, checked).apply() }
    }

    // ------------------------------------------------------------------
    // Actions
    // ------------------------------------------------------------------
    private fun setupActions() {
        findViewById<Button>(R.id.button_apply_scenario).setOnClickListener { applyScenario() }
        findViewById<Button>(R.id.button_apply_emulation).setOnClickListener { applyEmulation() }
        findViewById<Button>(R.id.button_update_sub).setOnClickListener { updateSubscription() }
        findViewById<Button>(R.id.button_paste_sub).setOnClickListener { pasteIntoField() }

        findViewById<Spinner>(R.id.spinner_emulation).adapter = android.widget.ArrayAdapter(
            this, android.R.layout.simple_spinner_dropdown_item,
            arrayOf(
                getString(R.string.emulation_native),
                getString(R.string.emulation_happ),
                getString(R.string.emulation_v2raytun),
                getString(R.string.emulation_hiddify),
                getString(R.string.emulation_custom),
            ),
        )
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

    private fun pasteIntoField() {
        val manager = getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager ?: return
        val clip = manager.primaryClip ?: return
        if (clip.itemCount == 0) return
        val text = clip.getItemAt(0).coerceToText(this).toString().trim()
        if (text.isNotEmpty()) findViewById<EditText>(R.id.edit_subscription).setText(text)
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
