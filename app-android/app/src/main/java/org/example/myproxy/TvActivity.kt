package org.example.myproxy

import android.os.Bundle
import androidx.leanback.app.GuidedStepSupportFragment
import androidx.leanback.app.BrowseSupportFragment
import android.view.View
import android.widget.ImageView
import android.widget.TextView
import org.json.JSONObject

/**
 * Android TV UI (LEANBACK_LAUNCHER): a large pairing QR on the main screen and
 * a quick scenario selector. Navigation works with the D-pad; buttons use the
 * default focus highlight.
 */
class TvActivity : androidx.fragment.app.FragmentActivity() {

    private var paired = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_tv)

        NativeBridge.nativeInit(filesDir.absolutePath)

        findViewById<View>(R.id.button_pair).setOnClickListener { startPairing() }
        findViewById<View>(R.id.button_auto).setOnClickListener {
            NativeBridge.nativeSetScenario(Control.scenarioJson("prefer_only"))
        }
        findViewById<View>(R.id.button_connect).setOnClickListener {
            val status = NativeBridge.nativeStatus()
            val nodeId = JSONObject(status ?: "{}").optInt("node_id", 0)
            if (nodeId > 0) NativeBridge.nativeConnect(nodeId)
        }
    }

    private fun startPairing() {
        val json = NativeBridge.nativeStartTvPair() ?: return
        val obj = JSONObject(json)
        // ResponsePayload::TvPairingStarted serializes with `data` payload.
        val data = if (obj.has("data")) obj.getJSONObject("data") else obj
        val token = data.optString("code")
        val qrPayload = data.optString("qr_payload")
        val payload = if (qrPayload.isNotEmpty()) qrPayload else
            "http://${data.optString("local_ip")}:${data.optInt("port")}/tv?token=$token"

        findViewById<ImageView>(R.id.image_qr).setImageBitmap(
            QrCodeRenderer.toBitmap(payload, 640),
        )
        findViewById<TextView>(R.id.text_code).text = "Код: $token"
        paired = true
    }
}

/** Placeholder so the `leanback` dependency import above stays meaningful. */
class TvGuidedFragment : GuidedStepSupportFragment() {}
class TvBrowseFragment : BrowseSupportFragment() {}
