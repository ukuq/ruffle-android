package rs.ruffle

import android.annotation.SuppressLint
import android.app.AlertDialog
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.Typeface
import android.media.AudioManager
import android.net.Uri
import android.os.Build
import android.os.Build.VERSION_CODES
import android.os.Bundle
import android.os.Debug
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.text.InputType
import android.text.TextUtils
import android.util.Log
import android.util.TypedValue
import android.view.KeyEvent
import android.view.Menu
import android.view.MenuItem
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.view.Window
import android.view.WindowManager
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.ExtractedText
import android.view.inputmethod.ExtractedTextRequest
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import android.webkit.ConsoleMessage
import android.webkit.JavascriptInterface
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.PopupMenu
import android.widget.TextView
import androidx.constraintlayout.widget.ConstraintLayout
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import com.google.androidgamesdk.GameActivity
import java.io.File
import java.io.PrintWriter
import java.io.StringWriter
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import java.util.concurrent.Executors
import java.util.concurrent.ScheduledExecutorService
import java.util.concurrent.ScheduledFuture
import java.util.concurrent.TimeUnit
import kotlin.system.exitProcess

class PlayerActivity : GameActivity() {
    private enum class RenderBackend(val key: String, val label: String) {
        AUTO("auto", "自动"),
        VULKAN("vulkan", "Vulkan"),
        OPENGL("opengl", "OpenGL ES"),
        WEBVIEW("webview", "WebView")
    }

    private enum class RenderScale(val key: String, val label: String, val value: Float) {
        NATIVE("1.0", "100%", 1.0f),
        BALANCED("0.75", "75%", 0.75f),
        PERFORMANCE("0.5", "50%", 0.5f)
    }

    @Suppress("unused")
    // Used by Rust
    private val traceOutput: String?
        get() {
            return intent.getStringExtra("traceOutput")
        }

    @Suppress("unused")
    // Used by Rust
    private val swfUri: String?
        get() {
            return intent.getStringExtra(EXTRA_SWF_URI) ?: intent.dataString
        }

    private var loc = IntArray(2)

    @Suppress("unused")
    // Handle of an EventLoopProxy over in rust-land
    private val eventLoopHandle: Long = 0

    @Suppress("unused")
    // Used by Rust
    private val locInWindow: IntArray
        get() {
            mSurfaceView.getLocationInWindow(loc)
            return loc
        }

    @Suppress("unused")
    // Used by Rust
    private val surfaceWidth: Int
        get() = mSurfaceView.width

    @Suppress("unused")
    // Used by Rust
    private val surfaceHeight: Int
        get() = mSurfaceView.height

    private external fun keydown(keyTag: String)
    private external fun keyup(keyTag: String)
    private external fun commitText(text: String)
    private external fun deleteBackward(repeatCount: Int)
    private external fun requestContextMenu()
    private external fun runContextMenuCallback(index: Int)
    private external fun clearContextMenu()
    private external fun externalInterfaceCallback(name: String, payload: String)
    private external fun setHoverClickMode(enabled: Boolean)

    private lateinit var ruffleInputView: RuffleInputView
    private lateinit var diagnosticOverlay: LinearLayout
    private lateinit var runtimeMetricsView: TextView
    private lateinit var fpsView: TextView
    private lateinit var serverMetricsView: TextView
    private lateinit var versionView: TextView
    private lateinit var renderBackendButton: TextView
    private lateinit var renderScaleButton: TextView
    private lateinit var hoverClickButton: TextView
    private lateinit var hideControlsButton: TextView
    private lateinit var noMovieBackgroundView: View
    private val hideableControls = mutableListOf<View>()
    private var webLoginDialog: AlertDialog? = null
    private var webLoginView: WebView? = null
    private var webRendererView: WebView? = null
    private var webRendererPageUrl: String? = null
    private var imeWasVisible = false
    private var consumeImeDismissTouch = false
    private var hoverClickModeEnabled = false
    private var controlsHidden = false
    private var activeRenderBackend: RenderBackend? = null
    private var activeRenderScale: RenderScale? = null
    private var activityResumed = false
    private val mainHandler = Handler(Looper.getMainLooper())
    private var runtimeMetricsExecutor: ScheduledExecutorService? = null
    private var runtimeMetricsTask: ScheduledFuture<*>? = null
    private val runtimeMemoryInfo = Debug.MemoryInfo()
    private var lastRuntimeMetricsRealtimeMs = 0L
    private var lastRuntimeMetricsCpuMs = 0L
    private var lastRuntimeMetricsText: String? = null
    private val audioManager: AudioManager by lazy {
        getSystemService(Context.AUDIO_SERVICE) as AudioManager
    }

    private fun dp(value: Int): Int = TypedValue.applyDimension(
        TypedValue.COMPLEX_UNIT_DIP,
        value.toFloat(),
        resources.displayMetrics
    ).toInt()

    private fun currentRenderBackend(): RenderBackend {
        activeRenderBackend?.let { return it }
        val key = getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .getString(KEY_RENDER_BACKEND, RenderBackend.VULKAN.key)
        return (RenderBackend.entries.firstOrNull { it.key == key } ?: RenderBackend.VULKAN)
            .also { activeRenderBackend = it }
    }

    private fun currentRenderScale(): RenderScale {
        if (currentRenderBackend().forcesNativeRenderScale()) {
            return RenderScale.NATIVE
        }
        activeRenderScale?.let { return it }
        val key = getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .getString(KEY_RENDER_SCALE, RenderScale.NATIVE.key)
        return (RenderScale.entries.firstOrNull { it.key == key } ?: RenderScale.NATIVE)
            .also { activeRenderScale = it }
    }

    private fun availableRenderScales(): List<RenderScale> =
        if (currentRenderBackend().forcesNativeRenderScale()) {
            listOf(RenderScale.NATIVE)
        } else {
            RenderScale.entries
        }

    private fun RenderBackend.forcesNativeRenderScale(): Boolean =
        this == RenderBackend.OPENGL || this == RenderBackend.WEBVIEW

    private fun currentControlsHidden(): Boolean =
        getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .getBoolean(KEY_CONTROLS_HIDDEN, false)

    @Suppress("unused")
    // Used by Rust
    private fun getRenderBackend(): String = currentRenderBackend().key

    @Suppress("unused")
    // Used by Rust
    private fun getRenderScale(): Float = currentRenderScale().value

    @Suppress("unused")
    // Used by Rust
    private fun showContextMenu(items: Array<String>) {
        runOnUiThread {
            val popup = PopupMenu(this, findViewById(R.id.button_cm))
            val menu = popup.menu
            if (Build.VERSION.SDK_INT >= VERSION_CODES.P) {
                menu.setGroupDividerEnabled(true)
            }
            var group = 1
            for (i in items.indices) {
                val elements = items[i].split(' ', limit = 4)
                val enabled = elements[0].toBoolean()
                val separatorBefore = elements[1].toBoolean()
                val checked = elements[2].toBoolean()
                val caption = elements[3]
                if (separatorBefore) group += 1
                val item = menu.add(group, i, Menu.NONE, caption)
                item.setEnabled(enabled)
                if (checked) {
                    item.setCheckable(true)
                    item.setChecked(true)
                }
            }
            val exitItemId: Int = items.size
            menu.add(group, exitItemId, Menu.NONE, "Exit")
            popup.setOnMenuItemClickListener { item: MenuItem ->
                if (item.itemId == exitItemId) {
                    confirmExit()
                } else {
                    runContextMenuCallback(item.itemId)
                }
                true
            }
            popup.setOnDismissListener { clearContextMenu() }
            popup.show()
        }
    }

    @Suppress("unused")
    // Used by Rust
    private fun getAndroidDataStorageDir(): String {
        val storageDirPath = "${filesDir.absolutePath}/ruffle/shared_objects"
        val storageDir = File(storageDirPath)
        if (!storageDir.exists()) {
            storageDir.mkdirs()
        }
        return storageDirPath
    }

    @Suppress("unused")
    // Used by Rust
    private fun getAndroidAppDataDir(): String {
        val appDataRoot = getExternalFilesDir(null)?.parentFile ?: filesDir
        if (!appDataRoot.exists()) {
            appDataRoot.mkdirs()
        }
        return appDataRoot.absolutePath
    }

    private var loadFailureShown = false

    @Suppress("unused")
    // Used by Rust
    private fun showLoadFailureAndExit(message: String) {
        runOnUiThread {
            if (loadFailureShown || isFinishing) {
                return@runOnUiThread
            }
            loadFailureShown = true
            AlertDialog.Builder(this)
                .setTitle("\u6e38\u620f\u52a0\u8f7d\u5931\u8d25")
                .setMessage(message)
                .setPositiveButton("\u9000\u51fa") { _, _ -> exitApplication() }
                .setOnCancelListener { exitApplication() }
                .show()
        }
    }

    @Suppress("unused")
    // Used by Rust
    private fun showLoadFailure(message: String) {
        runOnUiThread {
            if (isFinishing || isDestroyed) {
                return@runOnUiThread
            }
            AlertDialog.Builder(this)
                .setTitle("\u52a0\u8f7d\u5931\u8d25")
                .setMessage(message)
                .setPositiveButton("\u786e\u5b9a", null)
                .show()
        }
    }

    @Suppress("unused")
    // Used by Rust
    private fun setNoMovieBackgroundVisible(visible: Boolean) {
        runOnUiThread {
            if (!::noMovieBackgroundView.isInitialized) {
                return@runOnUiThread
            }
            noMovieBackgroundView.visibility = if (visible) View.VISIBLE else View.GONE
        }
    }

    @Suppress("unused")
    // Used by Rust
    private fun showWebRenderer(pageUrl: String) {
        runOnUiThread {
            webRendererPageUrl = pageUrl
            loadWebRenderer(pageUrl)
        }
    }

    @Suppress("unused")
    // Used by Rust
    private fun openWebLogin(url: String) {
        runOnUiThread {
            if (isFinishing || isDestroyed) {
                return@runOnUiThread
            }
            showWebLogin(url)
        }
    }

    @Suppress("unused")
    // Used by Rust
    private fun handleExternalInterfaceCall(name: String, args: String, url: String?) {
        Log.i("ruffle", "ExternalInterface.call name=$name args=$args url=$url")
        if (!url.isNullOrBlank()) {
            openWebLogin(url)
        }
    }

    @SuppressLint("SetJavaScriptEnabled")
    private fun showWebLogin(url: String) {
        dismissWebLoginDialog()

        val webView = WebView(this).apply {
            settings.javaScriptEnabled = true
            settings.domStorageEnabled = true
            settings.cacheMode = WebSettings.LOAD_DEFAULT
            if (Build.VERSION.SDK_INT >= VERSION_CODES.LOLLIPOP) {
                settings.mixedContentMode = WebSettings.MIXED_CONTENT_COMPATIBILITY_MODE
            }
            addJavascriptInterface(WebLoginBridge(), "RuffleAndroid")
            webViewClient = object : WebViewClient() {
                override fun shouldOverrideUrlLoading(
                    view: WebView,
                    request: WebResourceRequest
                ): Boolean {
                    Log.i("ruffle", "Web login URL: ${request.url}")
                    return false
                }

                @Suppress("DEPRECATION")
                override fun shouldOverrideUrlLoading(view: WebView, url: String): Boolean {
                    Log.i("ruffle", "Web login URL: $url")
                    return false
                }

                override fun onPageFinished(view: WebView, url: String) {
                    super.onPageFinished(view, url)
                    view.evaluateJavascript(webLoginBridgeScript(), null)
                }
            }
        }

        val container = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            addView(
                webView,
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    resources.displayMetrics.heightPixels - dp(96)
                )
            )
        }

        webLoginView = webView
        webLoginDialog = AlertDialog.Builder(this)
            .setTitle("\u767b\u5f55")
            .setView(container)
            .setNegativeButton("\u5173\u95ed", null)
            .create()
            .apply {
                setOnDismissListener {
                    destroyWebView(webLoginView, "RuffleAndroid")
                    webLoginView = null
                    webLoginDialog = null
                }
                show()
            }

        webView.loadUrl(url)
    }

    private fun webLoginBridgeScript(): String =
        """
        (function() {
            if (window.__ruffleAndroidBridgeInstalled) {
                return;
            }
            window.__ruffleAndroidBridgeInstalled = true;
            function toPayload(value) {
                if (typeof value === 'string') {
                    return value;
                }
                try {
                    return JSON.stringify(value);
                } catch (error) {
                    return String(value);
                }
            }
            function send(name, payload) {
                if (window.RuffleAndroid && window.RuffleAndroid.postMessage) {
                    window.RuffleAndroid.postMessage(String(name), toPayload(payload));
                }
            }
            window.ruffleAndroidCallback = send;
            window.SeerAndroidCallback = send;
            window.TaomeeAndroidCallback = send;
            window.external = window.external || {};
            if (!window.external.call) {
                window.external.call = send;
            }
        })();
        """.trimIndent()

    private inner class WebLoginBridge {
        @JavascriptInterface
        fun postMessage(name: String, payload: String?) {
            val safePayload = payload ?: ""
            Log.i("ruffle", "Web login callback name=$name payload=$safePayload")
            externalInterfaceCallback(name, safePayload)
        }

        @JavascriptInterface
        fun close() {
            runOnUiThread {
                webLoginDialog?.dismiss()
            }
        }
    }

    @SuppressLint("SetJavaScriptEnabled")
    private fun createWebRendererView(): WebView = WebView(this).apply {
        id = View.generateViewId()
        contentDescription = "Ruffle WebView Player"
        setBackgroundColor(Color.BLACK)
        isFocusable = true
        isFocusableInTouchMode = true
        settings.javaScriptEnabled = true
        settings.domStorageEnabled = true
        settings.cacheMode = WebSettings.LOAD_DEFAULT
        settings.mediaPlaybackRequiresUserGesture = false
        settings.allowFileAccess = false
        settings.allowContentAccess = true
        if (Build.VERSION.SDK_INT >= VERSION_CODES.LOLLIPOP) {
            settings.mixedContentMode = WebSettings.MIXED_CONTENT_COMPATIBILITY_MODE
        }
        addJavascriptInterface(WebRendererBridge(), "RuffleAndroid")
        webChromeClient = object : WebChromeClient() {
            override fun onConsoleMessage(consoleMessage: ConsoleMessage): Boolean {
                Log.i(
                    "ruffle-webview",
                    "${consoleMessage.message()} " +
                        "(${consoleMessage.sourceId()}:${consoleMessage.lineNumber()})"
                )
                return true
            }
        }
        webViewClient = object : WebViewClient() {
            override fun shouldOverrideUrlLoading(
                view: WebView,
                request: WebResourceRequest
            ): Boolean {
                Log.i("ruffle-webview", "Navigating: ${request.url}")
                return false
            }

            @Suppress("DEPRECATION")
            override fun shouldOverrideUrlLoading(view: WebView, url: String): Boolean {
                Log.i("ruffle-webview", "Navigating: $url")
                return false
            }

            override fun onPageFinished(view: WebView, url: String) {
                super.onPageFinished(view, url)
                updateWebRendererClickMode()
            }
        }
    }

    private fun loadWebRenderer(pageUrl: String) {
        val webView = webRendererView ?: return
        if (currentRenderBackend() != RenderBackend.WEBVIEW) {
            return
        }
        Log.i("ruffle", "Loading WebView renderer: $pageUrl")
        webView.loadUrl(pageUrl)
        webView.requestFocus()
        updateWebRendererClickMode()
    }

    private fun updateWebRendererClickMode() {
        val enabled = if (hoverClickModeEnabled) "true" else "false"
        webRendererView?.evaluateJavascript(
            "window.setRuffleAndroidClickDisabled && " +
                "window.setRuffleAndroidClickDisabled($enabled);",
            null
        )
    }

    private inner class WebRendererBridge {
        @JavascriptInterface
        fun postMessage(name: String, payload: String?) {
            Log.i("ruffle-webview", "ExternalInterface name=$name payload=${payload ?: ""}")
        }

        @JavascriptInterface
        fun log(message: String) {
            Log.i("ruffle-webview", message)
        }

        @JavascriptInterface
        fun showLoadFailure(message: String) {
            this@PlayerActivity.showLoadFailure(message)
        }
    }

    private fun dismissWebLoginDialog() {
        val dialog = webLoginDialog
        webLoginDialog = null
        val view = webLoginView
        webLoginView = null
        dialog?.setOnDismissListener(null)
        dialog?.dismiss()
        destroyWebView(view, "RuffleAndroid")
    }

    private fun destroyWebView(webView: WebView?, jsInterfaceName: String) {
        if (webView == null) {
            return
        }
        webView.stopLoading()
        webView.removeJavascriptInterface(jsInterfaceName)
        (webView.parent as? ViewGroup)?.removeView(webView)
        webView.destroy()
    }

    override fun onCreateSurfaceView() {
        val inflater = layoutInflater

        @SuppressLint("InflateParams")
        val layout = inflater.inflate(R.layout.keyboard, null) as ConstraintLayout

        contentViewId = View.generateViewId()
        layout.id = contentViewId
        setContentView(layout)
        hideableControls.clear()
        controlsHidden = currentControlsHidden()
        mSurfaceView = InputEnabledSurfaceView(this)
        ruffleInputView = RuffleInputView(this)

        mSurfaceView.contentDescription = "Ruffle Player"
        mSurfaceView.isFocusable = true
        mSurfaceView.isFocusableInTouchMode = true
        mSurfaceView.setOnTouchListener { _, event ->
            if (event.actionMasked == MotionEvent.ACTION_DOWN && imeWasVisible) {
                consumeImeDismissTouch = true
                hideVirtualKeyboardDeferred()
                true
            } else if (consumeImeDismissTouch) {
                if (
                    event.actionMasked == MotionEvent.ACTION_UP ||
                    event.actionMasked == MotionEvent.ACTION_CANCEL
                ) {
                    consumeImeDismissTouch = false
                }
                true
            } else {
                false
            }
        }

        val placeholder = findViewById<View>(R.id.placeholder)
        val pars = placeholder.layoutParams as ConstraintLayout.LayoutParams
        val parent = placeholder.parent as ViewGroup
        val index = parent.indexOfChild(placeholder)
        parent.removeView(placeholder)
        parent.addView(mSurfaceView, index)
        mSurfaceView.setLayoutParams(pars)
        if (currentRenderBackend() == RenderBackend.WEBVIEW) {
            mSurfaceView.visibility = View.INVISIBLE
            mSurfaceView.isFocusable = false
            mSurfaceView.isFocusableInTouchMode = false
            webRendererView = createWebRendererView().also { webView ->
                parent.addView(webView, index + 1)
                webView.layoutParams = ConstraintLayout.LayoutParams(pars)
                webRendererPageUrl?.let { loadWebRenderer(it) }
            }
        }
        layout.addView(
            ruffleInputView,
            ConstraintLayout.LayoutParams(1, 1).apply {
                startToStart = ConstraintLayout.LayoutParams.PARENT_ID
                bottomToBottom = ConstraintLayout.LayoutParams.PARENT_ID
            }
        )
        noMovieBackgroundView = View(this).apply {
            setBackgroundColor(Color.BLACK)
            visibility = View.GONE
            isClickable = false
            isFocusable = false
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        }
        layout.addView(
            noMovieBackgroundView,
            ConstraintLayout.LayoutParams(
                ConstraintLayout.LayoutParams.MATCH_PARENT,
                ConstraintLayout.LayoutParams.MATCH_PARENT
            ).apply {
                startToStart = ConstraintLayout.LayoutParams.PARENT_ID
                endToEnd = ConstraintLayout.LayoutParams.PARENT_ID
                topToTop = ConstraintLayout.LayoutParams.PARENT_ID
                bottomToBottom = ConstraintLayout.LayoutParams.PARENT_ID
            }
        )
        diagnosticOverlay = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            isClickable = false
            isFocusable = false
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        }
        runtimeMetricsView = overlayTextView("MEM PSS:0M Java:0M\nNative:0M GFX:0M CPU:0%")
            .apply { minWidth = dp(220) }
        fpsView = overlayTextView("FPS:0")
        serverMetricsView = TextView(this).apply {
            text = "hit:0\nexpired:0\nfetch:0\ncached:0\nchecked:0"
            setTextColor(Color.WHITE)
            setBackgroundColor(Color.TRANSPARENT)
            typeface = Typeface.MONOSPACE
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 11f)
            includeFontPadding = false
            setPadding(0, 0, 0, 0)
            isClickable = false
            isFocusable = false
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        }
        versionView = overlayTextView("v${appVersionName()}")
        diagnosticOverlay.addView(runtimeMetricsView)
        diagnosticOverlay.addView(fpsView)
        diagnosticOverlay.addView(serverMetricsView)
        diagnosticOverlay.addView(versionView)
        updateRuntimeMetricsPolling()
        layout.addView(
            diagnosticOverlay,
            ConstraintLayout.LayoutParams(
                ConstraintLayout.LayoutParams.WRAP_CONTENT,
                ConstraintLayout.LayoutParams.WRAP_CONTENT
            ).apply {
                startToStart = ConstraintLayout.LayoutParams.PARENT_ID
                bottomToBottom = ConstraintLayout.LayoutParams.PARENT_ID
                marginStart = dp(8)
                bottomMargin = dp(8)
            }
        )
        hideableControls.add(diagnosticOverlay)
        val customMovieButton = TextView(this).apply {
            id = View.generateViewId()
            text = "\u64ad\u653e\u81ea\u5b9a\u4e49"
            setTextColor(Color.WHITE)
            setBackgroundColor(Color.TRANSPARENT)
            typeface = Typeface.DEFAULT_BOLD
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 11f)
            includeFontPadding = false
            setPadding(dp(8), dp(5), dp(8), dp(5))
            isClickable = true
            isFocusable = false
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
            setOnClickListener { showCustomMovieDialog() }
        }
        hideableControls.add(customMovieButton)
        layout.addView(
            customMovieButton,
            ConstraintLayout.LayoutParams(
                ConstraintLayout.LayoutParams.WRAP_CONTENT,
                ConstraintLayout.LayoutParams.WRAP_CONTENT
            ).apply {
                startToStart = ConstraintLayout.LayoutParams.PARENT_ID
                topToTop = ConstraintLayout.LayoutParams.PARENT_ID
                marginStart = dp(8)
                topMargin = dp(8)
            }
        )
        renderBackendButton = TextView(this).apply {
            id = View.generateViewId()
            text = renderBackendButtonText(currentRenderBackend())
            setTextColor(Color.WHITE)
            setBackgroundColor(Color.TRANSPARENT)
            typeface = Typeface.DEFAULT_BOLD
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 11f)
            includeFontPadding = false
            setPadding(dp(8), dp(5), dp(8), dp(5))
            isClickable = true
            isFocusable = false
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
            setOnClickListener { showRenderBackendMenu() }
        }
        hideableControls.add(renderBackendButton)
        layout.addView(
            renderBackendButton,
            ConstraintLayout.LayoutParams(
                ConstraintLayout.LayoutParams.WRAP_CONTENT,
                ConstraintLayout.LayoutParams.WRAP_CONTENT
            ).apply {
                startToStart = ConstraintLayout.LayoutParams.PARENT_ID
                topToBottom = customMovieButton.id
                marginStart = dp(8)
                topMargin = dp(6)
            }
        )
        renderScaleButton = TextView(this).apply {
            id = View.generateViewId()
            text = renderScaleButtonText(currentRenderScale())
            setTextColor(Color.WHITE)
            setBackgroundColor(Color.TRANSPARENT)
            typeface = Typeface.DEFAULT_BOLD
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 11f)
            includeFontPadding = false
            setPadding(dp(8), dp(5), dp(8), dp(5))
            isClickable = true
            isFocusable = false
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
            setOnClickListener { showRenderScaleMenu() }
        }
        hideableControls.add(renderScaleButton)
        layout.addView(
            renderScaleButton,
            ConstraintLayout.LayoutParams(
                ConstraintLayout.LayoutParams.WRAP_CONTENT,
                ConstraintLayout.LayoutParams.WRAP_CONTENT
            ).apply {
                startToStart = ConstraintLayout.LayoutParams.PARENT_ID
                topToBottom = renderBackendButton.id
                marginStart = dp(8)
                topMargin = dp(6)
            }
        )
        addTopActionButtons(layout)
        addHoverClickButton(layout)
        addHealthNotice(layout)
        val keys = gatherAllDescendantsOfType<Button>(
            layout.getViewById(R.id.keyboard),
            Button::class.java
        )
        for (b in keys) {
            b.setOnTouchListener { view: View, motionEvent: MotionEvent ->
                val tag = view.tag as String
                when (motionEvent.actionMasked) {
                    MotionEvent.ACTION_DOWN -> keydown(tag)
                    MotionEvent.ACTION_UP -> {
                        keyup(tag)
                        view.performClick()
                    }
                    MotionEvent.ACTION_CANCEL -> keyup(tag)
                }
                false
            }
        }
        layout.findViewById<View>(R.id.button_kb).setOnClickListener {
            val keyboard = layout.getViewById(R.id.keyboard)
            if (keyboard.visibility == View.VISIBLE) {
                keyboard.visibility = View.GONE
            } else {
                keyboard.visibility = View.VISIBLE
            }
        }
        layout.findViewById<View>(R.id.button_cm)
            .setOnClickListener { requestContextMenu() }
        hideableControls.add(layout.findViewById(R.id.keyboard))
        hideableControls.add(layout.findViewById(R.id.toolbar))
        updateOverlayVisibility(resources.configuration)
        layout.requestLayout()
        mSurfaceView.requestFocus()
        mSurfaceView.holder.addCallback(this)
        ViewCompat.setOnApplyWindowInsetsListener(mSurfaceView, this)
        ViewCompat.setOnApplyWindowInsetsListener(layout) { _, insets ->
            applyImeInsets(insets)
            insets
        }
        ViewCompat.requestApplyInsets(layout)
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        updateOverlayVisibility(newConfig)
    }

    private fun updateOverlayVisibility(config: Configuration) {
        val keyboard = findViewById<View>(R.id.keyboard) ?: return
        val toolbar = findViewById<View>(R.id.toolbar) ?: return
        val isLandscape = config.orientation == Configuration.ORIENTATION_LANDSCAPE
        val visibility = if (isLandscape) View.GONE else View.VISIBLE
        if (controlsHidden) {
            keyboard.visibility = View.GONE
            toolbar.visibility = View.GONE
        } else {
            keyboard.visibility = visibility
            toolbar.visibility = visibility
        }
        applyControlsVisibility(animate = false)
    }

    private fun toggleControlsHidden() {
        controlsHidden = !controlsHidden
        getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .edit()
            .putBoolean(KEY_CONTROLS_HIDDEN, controlsHidden)
            .apply()
        updateHideControlsButton()
        applyControlsVisibility(animate = true)
        updateRuntimeMetricsPolling()
    }

    private fun updateHideControlsButton() {
        if (!::hideControlsButton.isInitialized) {
            return
        }
        hideControlsButton.text = if (controlsHidden) "显示" else "隐藏"
        hideControlsButton.setBackgroundColor(
            if (controlsHidden) {
                0x55FFFFFF
            } else {
                Color.TRANSPARENT
            }
        )
    }

    private fun applyControlsVisibility(animate: Boolean) {
        hideableControls.forEach { view ->
            val targetVisibility = targetControlVisibility(view)
            view.animate().cancel()
            if (!animate) {
                view.alpha = if (targetVisibility == View.VISIBLE) 1f else 0f
                view.visibility = targetVisibility
                return@forEach
            }
            if (targetVisibility == View.VISIBLE) {
                view.visibility = View.VISIBLE
                view.alpha = 0f
                view.animate()
                    .alpha(1f)
                    .setDuration(CONTROLS_ANIMATION_MS)
                    .start()
            } else {
                view.animate()
                    .alpha(0f)
                    .setDuration(CONTROLS_ANIMATION_MS)
                    .withEndAction {
                        if (controlsHidden) {
                            view.visibility = View.GONE
                        }
                    }
                    .start()
            }
        }
    }

    private fun targetControlVisibility(view: View): Int {
        if (controlsHidden) {
            return View.GONE
        }
        return if (
            view.id == R.id.keyboard ||
            view.id == R.id.toolbar
        ) {
            if (resources.configuration.orientation == Configuration.ORIENTATION_LANDSCAPE) {
                View.GONE
            } else {
                View.VISIBLE
            }
        } else {
            View.VISIBLE
        }
    }

    private fun renderBackendButtonText(backend: RenderBackend): String = "GPU:${backend.label}"

    private fun renderScaleButtonText(scale: RenderScale): String = "分辨率:${scale.label}"

    private fun showCustomMovieDialog() {
        val recentUrls = recentCustomMovieUrls()
        val input = EditText(this).apply {
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI
            setSingleLine(true)
            hint = "https://example.com/movie.swf"
        }
        val content = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            isFocusableInTouchMode = true
            setPadding(dp(2), 0, dp(2), 0)
            addView(
                input,
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT
                )
            )
        }
        if (recentUrls.isNotEmpty()) {
            content.addView(
                TextView(this).apply {
                    text = "\u6700\u8fd1\u4f7f\u7528"
                    setTextColor(Color.DKGRAY)
                    setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f)
                    includeFontPadding = false
                    setPadding(0, dp(10), 0, dp(2))
                }
            )
            recentUrls.forEach { recentUrl ->
                content.addView(
                    TextView(this).apply {
                        text = recentUrl
                        setTextColor(Color.rgb(40, 80, 160))
                        setTextSize(TypedValue.COMPLEX_UNIT_SP, 13f)
                        includeFontPadding = false
                        setSingleLine(true)
                        ellipsize = TextUtils.TruncateAt.MIDDLE
                        setPadding(0, dp(6), 0, dp(6))
                        isClickable = true
                        isFocusable = false
                        setOnClickListener {
                            input.setText(recentUrl)
                            input.setSelection(input.text.length)
                        }
                    }
                )
            }
        }
        val dialog = AlertDialog.Builder(this)
            .setTitle("\u64ad\u653e\u81ea\u5b9a\u4e49")
            .setView(content)
            .setPositiveButton("\u6253\u5f00", null)
            .setNegativeButton("\u53d6\u6d88", null)
            .create()
        dialog.setOnShowListener {
            dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener {
                val url = normalizedCustomMovieUrl(input.text?.toString())
                if (url == null) {
                    input.error =
                        "\u8bf7\u8f93\u5165 http:// \u6216 https:// \u5f00\u5934\u7684 SWF URL"
                    return@setOnClickListener
                }
                rememberCustomMovieUrl(url)
                setNoMovieBackgroundVisible(true)
                restartWithMovieUrl(url)
                dialog.dismiss()
            }
            content.requestFocus()
            dialog.window?.setSoftInputMode(
                WindowManager.LayoutParams.SOFT_INPUT_STATE_ALWAYS_HIDDEN
            )
        }
        dialog.show()
    }

    private fun restartWithMovieUrl(url: String) {
        Log.i("ruffle", "Restarting with custom Flash movie: $url")
        startActivity(
            Intent(this, RestartActivity::class.java).apply {
                putExtra(RestartActivity.EXTRA_SWF_URI, url)
                addFlags(Intent.FLAG_ACTIVITY_NO_ANIMATION)
            }
        )
        finish()
    }

    private fun normalizedCustomMovieUrl(value: String?): String? {
        var url = value?.trim()?.takeIf { it.isNotEmpty() } ?: return null
        if (!url.contains("://")) {
            url = "https://$url"
        }
        val parsed = Uri.parse(url)
        val scheme = parsed.scheme?.lowercase(Locale.US) ?: return null
        if (scheme != "http" && scheme != "https") {
            return null
        }
        if (parsed.host.isNullOrBlank()) {
            return null
        }
        return url
    }

    private fun storedCustomMovieUrls(): List<String> =
        getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .getString(KEY_CUSTOM_MOVIE_URLS, null)
            ?.split('\n')
            ?.map { it.trim() }
            ?.filter { it.isNotEmpty() }
            ?.take(MAX_CUSTOM_MOVIE_URLS)
            ?: emptyList()

    private fun recentCustomMovieUrls(): List<String> =
        (storedCustomMovieUrls() + DEFAULT_CUSTOM_MOVIE_URLS)
            .distinct()
            .take(MAX_CUSTOM_MOVIE_URLS)

    private fun rememberCustomMovieUrl(url: String) {
        val urls = (listOf(url) + storedCustomMovieUrls().filter { it != url })
            .take(MAX_CUSTOM_MOVIE_URLS)
        getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .edit()
            .putString(KEY_CUSTOM_MOVIE_URLS, urls.joinToString("\n"))
            .apply()
    }

    private fun showRenderBackendMenu() {
        val current = currentRenderBackend()
        val popup = PopupMenu(this, renderBackendButton)
        RenderBackend.entries.forEachIndexed { index, backend ->
            val item = popup.menu.add(Menu.NONE, index, index, backend.label)
            item.isCheckable = true
            item.isChecked = backend == current
        }
        popup.setOnMenuItemClickListener { item ->
            val selected = RenderBackend.entries.getOrNull(item.itemId)
                ?: return@setOnMenuItemClickListener true
            if (selected != currentRenderBackend()) {
                confirmRenderBackendSwitch(selected)
            }
            true
        }
        popup.show()
    }

    private fun confirmRenderBackendSwitch(backend: RenderBackend) {
        AlertDialog.Builder(this)
            .setTitle("\u5207\u6362\u6e32\u67d3\u65b9\u5f0f")
            .setMessage(
                "\u5c06\u5207\u6362\u5230 ${backend.label} \u5e76\u91cd\u542f\u6e38\u620f\u3002" +
                    "\u5f53\u524d\u6e38\u620f\u753b\u9762\u4f1a\u91cd\u65b0\u52a0\u8f7d\u3002"
            )
            .setPositiveButton("\u5207\u6362\u5e76\u91cd\u542f") { _, _ ->
                getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
                    .edit()
                    .putString(KEY_RENDER_BACKEND, backend.key)
                    .commit()
                activeRenderBackend = backend
                renderBackendButton.text = renderBackendButtonText(backend)
                restartApplication()
            }
            .setNegativeButton("\u53d6\u6d88", null)
            .show()
    }

    private fun showRenderScaleMenu() {
        val current = currentRenderScale()
        val scales = availableRenderScales()
        val popup = PopupMenu(this, renderScaleButton)
        scales.forEachIndexed { index, scale ->
            val item = popup.menu.add(Menu.NONE, index, index, scale.label)
            item.isCheckable = true
            item.isChecked = scale == current
        }
        popup.setOnMenuItemClickListener { item ->
            val selected = scales.getOrNull(item.itemId)
                ?: return@setOnMenuItemClickListener true
            if (selected != currentRenderScale()) {
                confirmRenderScaleSwitch(selected)
            }
            true
        }
        popup.show()
    }

    private fun confirmRenderScaleSwitch(scale: RenderScale) {
        AlertDialog.Builder(this)
            .setTitle("切换分辨率")
            .setMessage("将切换到 ${scale.label} 并重启游戏。当前游戏画面会重新加载。")
            .setPositiveButton("切换并重启") { _, _ ->
                getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
                    .edit()
                    .putString(KEY_RENDER_SCALE, scale.key)
                    .commit()
                activeRenderScale = scale
                renderScaleButton.text = renderScaleButtonText(scale)
                restartApplication()
            }
            .setNegativeButton("取消", null)
            .show()
    }

    private fun confirmExit() {
        AlertDialog.Builder(this)
            .setTitle("退出游戏")
            .setMessage("确定要退出当前游戏吗？")
            .setPositiveButton("退出") { _, _ -> exitApplication() }
            .setNegativeButton("取消", null)
            .show()
    }

    private fun confirmRefresh() {
        AlertDialog.Builder(this)
            .setTitle("刷新游戏")
            .setMessage("确定要重新加载当前 Flash 吗？")
            .setPositiveButton("刷新") { _, _ -> restartApplication() }
            .setNegativeButton("取消", null)
            .show()
    }

    private fun exitApplication() {
        KeepAliveService.stop(this)
        finishAndRemoveTask()
        android.os.Process.killProcess(android.os.Process.myPid())
        exitProcess(0)
    }

    private fun restartApplication() {
        KeepAliveService.stop(this)
        val currentSwfUri = swfUri?.takeIf { it.isNotBlank() }
        startActivity(
            Intent(this, RestartActivity::class.java).apply {
                if (currentSwfUri != null) {
                    putExtra(RestartActivity.EXTRA_SWF_URI, currentSwfUri)
                }
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
        )
        finishAndRemoveTask()
        mainHandler.postDelayed({
            android.os.Process.killProcess(android.os.Process.myPid())
            exitProcess(0)
        }, 120L)
    }

    @Suppress("unused")
    // Used by Rust
    private fun updateServerMetrics(text: String) {
        if (controlsHidden) {
            return
        }
        runOnUiThread {
            if (!::serverMetricsView.isInitialized || serverMetricsView.text == text) {
                return@runOnUiThread
            }
            serverMetricsView.text = text
        }
    }

    @Suppress("unused")
    // Used by Rust
    private fun updateFps(text: String) {
        if (controlsHidden) {
            return
        }
        runOnUiThread {
            if (!::fpsView.isInitialized || fpsView.text == text) {
                return@runOnUiThread
            }
            fpsView.text = text
        }
    }

    @Suppress("unused")
    // Used by Rust
    private fun showVirtualKeyboard() {
        runOnUiThread {
            if (!::ruffleInputView.isInitialized) {
                return@runOnUiThread
            }
            Log.i("ruffle", "Showing virtual keyboard")
            window.setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE)
            ruffleInputView.isFocusable = true
            ruffleInputView.isFocusableInTouchMode = true
            ruffleInputView.requestFocus()
            WindowInsetsControllerCompat(window, ruffleInputView)
                .show(WindowInsetsCompat.Type.ime())
            val imm = getSystemService(Context.INPUT_METHOD_SERVICE) as InputMethodManager
            imm.restartInput(ruffleInputView)
            imm.showSoftInput(ruffleInputView, InputMethodManager.SHOW_IMPLICIT)
        }
    }

    @Suppress("unused")
    // Used by Rust
    private fun hideVirtualKeyboard() {
        runOnUiThread {
            if (!::ruffleInputView.isInitialized) {
                return@runOnUiThread
            }
            Log.i("ruffle", "Hiding virtual keyboard")
            val imm = getSystemService(Context.INPUT_METHOD_SERVICE) as InputMethodManager
            imm.hideSoftInputFromWindow(ruffleInputView.windowToken, 0)
            WindowInsetsControllerCompat(window, ruffleInputView)
                .hide(WindowInsetsCompat.Type.ime())
            imeWasVisible = false
            releaseVirtualKeyboardFocus()
        }
    }

    private fun applyImeInsets(insets: WindowInsetsCompat) {
        val imeVisible = insets.isVisible(WindowInsetsCompat.Type.ime())
        if (imeVisible) {
            imeWasVisible = true
        } else if (imeWasVisible) {
            imeWasVisible = false
            releaseVirtualKeyboardFocus()
        }
        val imeBottom = insets.getInsets(WindowInsetsCompat.Type.ime()).bottom
        val bottomMargin = if (imeVisible) imeBottom else 0
        val params = mSurfaceView.layoutParams as? ConstraintLayout.LayoutParams ?: return
        if (params.bottomMargin != bottomMargin) {
            params.bottomMargin = bottomMargin
            mSurfaceView.layoutParams = params
        }
        updateServerMetricsBottomMargin(bottomMargin)
    }

    private fun releaseVirtualKeyboardFocus() {
        if (!::ruffleInputView.isInitialized) {
            return
        }
        ruffleInputView.clearFocus()
        ruffleInputView.isFocusable = false
        ruffleInputView.isFocusableInTouchMode = false
        requestRenderFocusIfReady()
    }

    private fun updateServerMetricsBottomMargin(bottomInset: Int) {
        if (!::diagnosticOverlay.isInitialized) {
            return
        }
        val params = diagnosticOverlay.layoutParams as? ConstraintLayout.LayoutParams ?: return
        val bottomMargin = dp(8) + bottomInset
        if (params.bottomMargin != bottomMargin) {
            params.bottomMargin = bottomMargin
            diagnosticOverlay.layoutParams = params
        }
    }

    private fun updateRuntimeMetricsPolling() {
        if (activityResumed && !controlsHidden && ::runtimeMetricsView.isInitialized) {
            startRuntimeMetricsOverlay()
        } else {
            stopRuntimeMetricsOverlay()
        }
    }

    private fun startRuntimeMetricsOverlay() {
        if (runtimeMetricsTask != null) {
            return
        }
        lastRuntimeMetricsRealtimeMs = 0L
        lastRuntimeMetricsCpuMs = 0L
        val executor = runtimeMetricsExecutor ?: Executors.newSingleThreadScheduledExecutor { r ->
            Thread(r, "ruffle-metrics").apply { isDaemon = true }
        }.also { runtimeMetricsExecutor = it }
        runtimeMetricsTask = executor.scheduleWithFixedDelay(
            { sampleRuntimeMetrics() },
            0L,
            RUNTIME_METRICS_INTERVAL_MS,
            TimeUnit.MILLISECONDS
        )
    }

    private fun stopRuntimeMetricsOverlay() {
        runtimeMetricsTask?.cancel(false)
        runtimeMetricsTask = null
    }

    private fun sampleRuntimeMetrics() {
        val nowMs = SystemClock.elapsedRealtime()
        val cpuMs = android.os.Process.getElapsedCpuTime()
        val cpuPercent = if (lastRuntimeMetricsRealtimeMs > 0L) {
            val elapsedMs = (nowMs - lastRuntimeMetricsRealtimeMs).coerceAtLeast(1L)
            val usedCpuMs = (cpuMs - lastRuntimeMetricsCpuMs).coerceAtLeast(0L)
            usedCpuMs.toDouble() * 100.0 / elapsedMs.toDouble()
        } else {
            0.0
        }
        lastRuntimeMetricsRealtimeMs = nowMs
        lastRuntimeMetricsCpuMs = cpuMs

        Debug.getMemoryInfo(runtimeMemoryInfo)
        val runtime = Runtime.getRuntime()
        val javaHeapBytes = runtime.totalMemory() - runtime.freeMemory()
        val nativeHeapBytes = Debug.getNativeHeapAllocatedSize()
        val graphicsBytes = runtimeMemoryInfo.getMemoryStat("summary.graphics")
            ?.toLongOrNull()
            ?.toDouble()
            ?.times(1024.0)
            ?: 0.0

        val formatted = String.format(
            Locale.US,
            "MEM PSS:%s Java:%s\nNative:%s GFX:%s CPU:%.0f%%",
            formatMiB(runtimeMemoryInfo.totalPss * 1024.0),
            formatMiB(javaHeapBytes.toDouble()),
            formatMiB(nativeHeapBytes.toDouble()),
            formatMiB(graphicsBytes),
            cpuPercent
        )
        if (formatted == lastRuntimeMetricsText) {
            return
        }
        lastRuntimeMetricsText = formatted
        mainHandler.post {
            if (!isDestroyed && ::runtimeMetricsView.isInitialized && !controlsHidden) {
                runtimeMetricsView.text = formatted
            }
        }
    }

    private fun formatMiB(bytes: Double): String {
        val mib = bytes / (1024.0 * 1024.0)
        return if (mib >= 100.0) {
            String.format(Locale.US, "%.0fM", mib)
        } else {
            String.format(Locale.US, "%.1fM", mib)
        }
    }

    private fun overlayTextView(initialText: String): TextView = TextView(this).apply {
        text = initialText
        setTextColor(Color.WHITE)
        setBackgroundColor(Color.TRANSPARENT)
        typeface = Typeface.MONOSPACE
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 11f)
        includeFontPadding = false
        setPadding(0, 0, 0, 0)
        isClickable = false
        isFocusable = false
        importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
    }

    @Suppress("DEPRECATION")
    private fun appVersionName(): String {
        val packageInfo = if (Build.VERSION.SDK_INT >= VERSION_CODES.TIRAMISU) {
            packageManager.getPackageInfo(packageName, PackageManager.PackageInfoFlags.of(0))
        } else {
            packageManager.getPackageInfo(packageName, 0)
        }
        return packageInfo.versionName ?: "unknown"
    }

    private fun actionButton(label: String, onClick: () -> Unit): TextView = TextView(this).apply {
        text = label
        setTextColor(Color.WHITE)
        setBackgroundColor(Color.TRANSPARENT)
        typeface = Typeface.DEFAULT_BOLD
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f)
        includeFontPadding = false
        setPadding(dp(10), dp(6), dp(10), dp(6))
        isClickable = true
        isFocusable = false
        setOnClickListener { onClick() }
    }

    private fun addTopActionButtons(layout: ConstraintLayout) {
        val container = LinearLayout(this).apply {
            id = View.generateViewId()
            orientation = LinearLayout.VERTICAL
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        }
        val refreshButton = actionButton("刷新") { confirmRefresh() }
        hideableControls.add(refreshButton)
        container.addView(refreshButton)
        val exitButton = actionButton("退出") { confirmExit() }
        hideableControls.add(exitButton)
        container.addView(
            exitButton,
            LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
            ).apply {
                topMargin = dp(8)
            }
        )
        hideControlsButton = actionButton("隐藏") { toggleControlsHidden() }
        updateHideControlsButton()
        container.addView(
            hideControlsButton,
            LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
            ).apply {
                topMargin = dp(8)
            }
        )
        layout.addView(
            container,
            ConstraintLayout.LayoutParams(
                ConstraintLayout.LayoutParams.WRAP_CONTENT,
                ConstraintLayout.LayoutParams.WRAP_CONTENT
            ).apply {
                endToEnd = ConstraintLayout.LayoutParams.PARENT_ID
                topToTop = ConstraintLayout.LayoutParams.PARENT_ID
                marginEnd = dp(8)
                topMargin = dp(8)
            }
        )
    }

    private fun addHoverClickButton(layout: ConstraintLayout) {
        hoverClickButton = TextView(this).apply {
            id = View.generateViewId()
            text = "\u7981\u7528\u70b9\u51fb"
            setTextColor(Color.WHITE)
            typeface = Typeface.DEFAULT_BOLD
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f)
            includeFontPadding = false
            setPadding(dp(10), dp(6), dp(10), dp(6))
            isClickable = true
            isFocusable = false
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
            setOnClickListener {
                hoverClickModeEnabled = !hoverClickModeEnabled
                setHoverClickMode(hoverClickModeEnabled)
                updateWebRendererClickMode()
                updateHoverClickButton()
            }
        }
        updateHoverClickButton()
        layout.addView(
            hoverClickButton,
            ConstraintLayout.LayoutParams(
                ConstraintLayout.LayoutParams.WRAP_CONTENT,
                ConstraintLayout.LayoutParams.WRAP_CONTENT
            ).apply {
                startToStart = ConstraintLayout.LayoutParams.PARENT_ID
                topToBottom = renderScaleButton.id
                marginStart = dp(8)
                topMargin = dp(34)
            }
        )
    }

    private fun updateHoverClickButton() {
        if (!::hoverClickButton.isInitialized) {
            return
        }
        val background = if (hoverClickModeEnabled) {
            0x55FF6B6B
        } else {
            Color.TRANSPARENT
        }
        hoverClickButton.setBackgroundColor(background)
    }

    private fun addHealthNotice(layout: ConstraintLayout) {
        val notice = LinearLayout(this).apply {
            id = View.generateViewId()
            orientation = LinearLayout.VERTICAL
            gravity = android.view.Gravity.CENTER
            setBackgroundColor(Color.BLACK)
            isClickable = true
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        }
        val declaration = TextView(this).apply {
            text = "抵制不良游戏，拒绝盗版游戏。\n注意自我保护，谨防受骗上当。\n适度游戏益脑，沉迷游戏伤身。\n合理安排时间，享受健康生活。"
            setTextColor(Color.WHITE)
            gravity = android.view.Gravity.CENTER
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 18f)
            includeFontPadding = false
        }
        val title = TextView(this).apply {
            text = "阿卡迪亚：传说 （by改服项目组）"
            setTextColor(Color.WHITE)
            gravity = android.view.Gravity.CENTER
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 16f)
            includeFontPadding = false
            setPadding(0, dp(18), 0, 0)
        }
        notice.addView(declaration)
        notice.addView(title)
        layout.addView(
            notice,
            ConstraintLayout.LayoutParams(
                ConstraintLayout.LayoutParams.MATCH_PARENT,
                ConstraintLayout.LayoutParams.MATCH_PARENT
            ).apply {
                startToStart = ConstraintLayout.LayoutParams.PARENT_ID
                endToEnd = ConstraintLayout.LayoutParams.PARENT_ID
                topToTop = ConstraintLayout.LayoutParams.PARENT_ID
                bottomToBottom = ConstraintLayout.LayoutParams.PARENT_ID
            }
        )
        notice.bringToFront()
        mainHandler.postDelayed({
            if (!isDestroyed) {
                layout.removeView(notice)
                requestRenderFocusIfReady()
            }
        }, HEALTH_NOTICE_MS)
    }

    private fun sendVirtualKey(tag: String) {
        keydown(tag)
        keyup(tag)
    }

    private fun sendBackspace(repeatCount: Int) {
        val safeRepeatCount = when {
            repeatCount <= 0 -> 1
            repeatCount <= MAX_IME_DELETE_REPEAT -> repeatCount
            else -> {
                Log.w("ruffle", "Ignoring oversized IME delete request: $repeatCount")
                1
            }
        }
        deleteBackward(safeRepeatCount)
    }

    private fun commitImeText(text: CharSequence?) {
        val value = text?.toString() ?: return
        if (value.isEmpty()) {
            return
        }

        val typed = value.filter { it != '\n' && it != '\r' }
        if (typed.isNotEmpty()) {
            commitText(typed)
        }
    }

    private fun hideVirtualKeyboardDeferred() {
        mainHandler.post {
            if (!isFinishing && !isDestroyed) {
                hideVirtualKeyboard()
            }
        }
    }

    private inner class RuffleInputView(context: Context) : View(context) {
        init {
            alpha = 0f
            isFocusable = false
            isFocusableInTouchMode = false
        }

        override fun onCheckIsTextEditor(): Boolean = true

        override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection {
            outAttrs.inputType =
                InputType.TYPE_CLASS_TEXT or
                InputType.TYPE_TEXT_FLAG_MULTI_LINE or
                InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
            outAttrs.imeOptions =
                EditorInfo.IME_ACTION_DONE or
                EditorInfo.IME_FLAG_NO_EXTRACT_UI or
                EditorInfo.IME_FLAG_NO_FULLSCREEN

            return object : BaseInputConnection(this, false) {
                private val shadowText = StringBuilder()

                private fun appendShadow(text: CharSequence?) {
                    val value = text?.toString() ?: return
                    val typed = value.filter { it != '\n' && it != '\r' }
                    if (typed.isEmpty()) {
                        return
                    }
                    shadowText.append(typed)
                    if (shadowText.length > MAX_IME_SHADOW_CHARS) {
                        shadowText.delete(0, shadowText.length - MAX_IME_SHADOW_CHARS)
                    }
                }

                private fun deleteShadow(beforeLength: Int) {
                    if (shadowText.isEmpty()) {
                        return
                    }
                    val count = beforeLength
                        .coerceAtLeast(1)
                        .coerceAtMost(shadowText.length)
                    shadowText.delete(shadowText.length - count, shadowText.length)
                }

                override fun commitText(text: CharSequence?, newCursorPosition: Int): Boolean {
                    commitImeText(text)
                    appendShadow(text)
                    return true
                }

                override fun setComposingText(
                    text: CharSequence?,
                    newCursorPosition: Int
                ): Boolean = true

                override fun finishComposingText(): Boolean = true

                override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
                    sendBackspace(beforeLength)
                    deleteShadow(beforeLength)
                    return true
                }

                override fun deleteSurroundingTextInCodePoints(
                    beforeLength: Int,
                    afterLength: Int
                ): Boolean = deleteSurroundingText(beforeLength, afterLength)

                override fun sendKeyEvent(event: KeyEvent): Boolean {
                    when (event.keyCode) {
                        KeyEvent.KEYCODE_DEL -> {
                            if (event.action == KeyEvent.ACTION_DOWN) {
                                sendBackspace(1)
                                deleteShadow(1)
                            }
                            return true
                        }
                        KeyEvent.KEYCODE_ENTER -> {
                            if (event.action == KeyEvent.ACTION_DOWN) {
                                hideVirtualKeyboardDeferred()
                            }
                            return true
                        }
                    }
                    if (event.action == KeyEvent.ACTION_DOWN) {
                        val unicodeChar = event.unicodeChar
                        if (unicodeChar > 0) {
                            val text = unicodeChar.toChar().toString()
                            commitImeText(text)
                            appendShadow(text)
                            return true
                        }
                    }
                    return true
                }

                override fun performEditorAction(actionCode: Int): Boolean {
                    hideVirtualKeyboardDeferred()
                    return true
                }

                override fun getTextBeforeCursor(length: Int, flags: Int): CharSequence {
                    if (length <= 0) {
                        return ""
                    }
                    if (shadowText.isEmpty()) {
                        return IME_DELETE_SENTINEL
                    }
                    val start = (shadowText.length - length.coerceAtLeast(0)).coerceAtLeast(0)
                    return shadowText.substring(start, shadowText.length)
                }

                override fun getTextAfterCursor(length: Int, flags: Int): CharSequence = ""

                override fun getSelectedText(flags: Int): CharSequence? = null

                override fun setSelection(start: Int, end: Int): Boolean = true

                override fun getExtractedText(
                    request: ExtractedTextRequest?,
                    flags: Int
                ): ExtractedText {
                    val text = if (shadowText.isEmpty()) {
                        IME_DELETE_SENTINEL
                    } else {
                        shadowText.toString()
                    }
                    return ExtractedText().apply {
                        this.text = text
                        startOffset = 0
                        partialStartOffset = -1
                        partialEndOffset = -1
                        selectionStart = text.length
                        selectionEnd = text.length
                    }
                }
            }
        }
    }

    private fun hideSystemUI() {
        // This will put the game behind any cutouts and waterfalls on devices which have
        // them, so the corresponding insets will be non-zero.
        if (Build.VERSION.SDK_INT >= VERSION_CODES.R) {
            window.attributes.layoutInDisplayCutoutMode =
                WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS
        }
        // From API 30 onwards, this is the recommended way to hide the system UI, rather than
        // using View.setSystemUiVisibility.
        val decorView = window.decorView
        val controller = WindowInsetsControllerCompat(
            window,
            decorView
        )
        controller.hide(WindowInsetsCompat.Type.systemBars())
        controller.hide(WindowInsetsCompat.Type.displayCutout())
        controller.systemBarsBehavior =
            WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        nativeInit { message ->
            Log.e("ruffle", "Handling panic: $message")
            getSharedPreferences(CRASH_PREFS_NAME, Context.MODE_PRIVATE)
                .edit()
                .putString(KEY_PENDING_CRASH, message)
                .commit()
            startActivity(
                Intent(this, PanicActivity::class.java).apply {
                    putExtra("message", message)
                }
            )
        }
        installCrashLogger()
        volumeControlStream = AudioManager.STREAM_MUSIC
        // When true, the app will fit inside any system UI windows.
        // When false, we render behind any system UI windows.
        requestWindowFeature(Window.FEATURE_NO_TITLE)
        WindowCompat.setDecorFitsSystemWindows(window, false)
        hideSystemUI()
        // You can set IME fields here or in native code using GameActivity_setImeEditorInfoFields.
        // We set the fields in native_engine.cpp.
        // super.setImeEditorInfoFields(InputType.TYPE_CLASS_TEXT,
        //     IME_ACTION_NONE, IME_FLAG_NO_FULLSCREEN );
        supportActionBar?.hide()
        super.onCreate(savedInstanceState)
        KeepAliveService.start(this)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
    }

    override fun onResume() {
        super.onResume()
        activityResumed = true
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        webRendererView?.onResume()
        updateRuntimeMetricsPolling()
        requestRenderFocusIfReady()
    }

    override fun onPause() {
        activityResumed = false
        stopRuntimeMetricsOverlay()
        webRendererView?.onPause()
        window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        super.onPause()
    }

    override fun onDestroy() {
        stopRuntimeMetricsOverlay()
        runtimeMetricsExecutor?.shutdownNow()
        runtimeMetricsExecutor = null
        mainHandler.removeCallbacksAndMessages(null)
        dismissWebLoginDialog()
        destroyWebView(webRendererView, "RuffleAndroid")
        webRendererView = null
        if (isFinishing) {
            KeepAliveService.stop(this)
        }
        super.onDestroy()
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        val direction = when (event.keyCode) {
            KeyEvent.KEYCODE_VOLUME_UP -> AudioManager.ADJUST_RAISE
            KeyEvent.KEYCODE_VOLUME_DOWN -> AudioManager.ADJUST_LOWER
            else -> null
        }
        if (direction != null) {
            if (event.action == KeyEvent.ACTION_DOWN) {
                audioManager.adjustStreamVolume(
                    AudioManager.STREAM_MUSIC,
                    direction,
                    AudioManager.FLAG_SHOW_UI
                )
            }
            return true
        }
        if (shouldDispatchHardwareKeyToRuffle() && dispatchHardwareKeyToRuffle(event)) {
            return true
        }
        return super.dispatchKeyEvent(event)
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) {
            requestRenderFocusIfReady()
        }
    }

    private fun shouldDispatchHardwareKeyToRuffle(): Boolean {
        if (
            mSurfaceView == null ||
            webLoginDialog?.isShowing == true ||
            currentRenderBackend() == RenderBackend.WEBVIEW
        ) {
            return false
        }
        return currentFocus !is EditText
    }

    private fun requestRenderFocusIfReady() {
        if (currentRenderBackend() == RenderBackend.WEBVIEW) {
            webRendererView?.requestFocus()
        } else {
            mSurfaceView?.requestFocus()
        }
    }

    private fun dispatchHardwareKeyToRuffle(event: KeyEvent): Boolean {
        val keyTag = hardwareKeyTag(event.keyCode) ?: return false
        when (event.action) {
            KeyEvent.ACTION_DOWN -> keydown(keyTag)
            KeyEvent.ACTION_UP -> keyup(keyTag)
            else -> return false
        }
        return true
    }

    private fun hardwareKeyTag(keyCode: Int): String? = when (keyCode) {
        KeyEvent.KEYCODE_A -> "A"
        KeyEvent.KEYCODE_B -> "B"
        KeyEvent.KEYCODE_C -> "C"
        KeyEvent.KEYCODE_D -> "D"
        KeyEvent.KEYCODE_E -> "E"
        KeyEvent.KEYCODE_F -> "F"
        KeyEvent.KEYCODE_G -> "G"
        KeyEvent.KEYCODE_H -> "H"
        KeyEvent.KEYCODE_I -> "I"
        KeyEvent.KEYCODE_J -> "J"
        KeyEvent.KEYCODE_K -> "K"
        KeyEvent.KEYCODE_L -> "L"
        KeyEvent.KEYCODE_M -> "M"
        KeyEvent.KEYCODE_N -> "N"
        KeyEvent.KEYCODE_O -> "O"
        KeyEvent.KEYCODE_P -> "P"
        KeyEvent.KEYCODE_Q -> "Q"
        KeyEvent.KEYCODE_R -> "R"
        KeyEvent.KEYCODE_S -> "S"
        KeyEvent.KEYCODE_T -> "T"
        KeyEvent.KEYCODE_U -> "U"
        KeyEvent.KEYCODE_V -> "V"
        KeyEvent.KEYCODE_W -> "W"
        KeyEvent.KEYCODE_X -> "X"
        KeyEvent.KEYCODE_Y -> "Y"
        KeyEvent.KEYCODE_Z -> "Z"
        KeyEvent.KEYCODE_0 -> "0"
        KeyEvent.KEYCODE_1 -> "1"
        KeyEvent.KEYCODE_2 -> "2"
        KeyEvent.KEYCODE_3 -> "3"
        KeyEvent.KEYCODE_4 -> "4"
        KeyEvent.KEYCODE_5 -> "5"
        KeyEvent.KEYCODE_6 -> "6"
        KeyEvent.KEYCODE_7 -> "7"
        KeyEvent.KEYCODE_8 -> "8"
        KeyEvent.KEYCODE_9 -> "9"
        KeyEvent.KEYCODE_DPAD_UP -> "UP"
        KeyEvent.KEYCODE_DPAD_DOWN -> "DOWN"
        KeyEvent.KEYCODE_DPAD_LEFT -> "LEFT"
        KeyEvent.KEYCODE_DPAD_RIGHT -> "RIGHT"
        KeyEvent.KEYCODE_SPACE -> "SPACE"
        KeyEvent.KEYCODE_DEL -> "BACKSPACE"
        KeyEvent.KEYCODE_ENTER -> "ENTER"
        KeyEvent.KEYCODE_NUMPAD_ENTER -> "ENTER"
        KeyEvent.KEYCODE_ALT_LEFT -> "ALT"
        KeyEvent.KEYCODE_ALT_RIGHT -> "ALT"
        KeyEvent.KEYCODE_CTRL_LEFT -> "CTRL"
        KeyEvent.KEYCODE_CTRL_RIGHT -> "CTRL"
        else -> null
    }

    private fun installCrashLogger() {
        if (crashLoggerInstalled) {
            return
        }
        crashLoggerInstalled = true
        val appContext = applicationContext
        val previousHandler = Thread.getDefaultUncaughtExceptionHandler()
        Thread.setDefaultUncaughtExceptionHandler { thread, throwable ->
            writeCrashLog(
                appContext,
                "Java uncaught exception\n" +
                    "Thread: ${thread.name}\n\n" +
                    throwableStackTrace(throwable)
            )
            if (previousHandler != null) {
                previousHandler.uncaughtException(thread, throwable)
            } else {
                exitProcess(2)
            }
        }
    }

    // Used by Rust
    @Suppress("unused")
    val isGooglePlayGames: Boolean
        get() {
            val pm = packageManager
            return pm.hasSystemFeature("com.google.android.play.feature.HPE_EXPERIENCE")
        }

    companion object {
        private const val PREFS_NAME = "ruffle_settings"
        private const val KEY_RENDER_BACKEND = "render_backend"
        private const val KEY_RENDER_SCALE = "render_scale"
        private const val KEY_CONTROLS_HIDDEN = "controls_hidden"
        private const val KEY_CUSTOM_MOVIE_URLS = "custom_movie_urls"
        private const val EXTRA_SWF_URI = "swfUri"
        private const val CRASH_PREFS_NAME = "crash_logs"
        private const val KEY_PENDING_CRASH = "pending_native_panic"
        private const val HEALTH_NOTICE_MS = 1000L
        private const val RUNTIME_METRICS_INTERVAL_MS = 2000L

        private fun throwableStackTrace(throwable: Throwable): String {
            val writer = StringWriter()
            throwable.printStackTrace(PrintWriter(writer))
            return writer.toString()
        }

        private fun writeCrashLog(appContext: Context, message: String) {
            try {
                val appDataRoot = appContext.getExternalFilesDir(null)?.parentFile
                    ?: appContext.filesDir
                val dir = File(appDataRoot, "errorlog")
                if (!dir.exists()) {
                    dir.mkdirs()
                }
                val timestamp = SimpleDateFormat("yyyyMMdd-HHmmss-SSS", Locale.US).format(Date())
                File(dir, "crash-$timestamp.log").writeText(message, Charsets.UTF_8)
            } catch (error: Exception) {
                Log.e("ruffle", "Failed to write crash log", error)
            }
        }
        private const val CONTROLS_ANIMATION_MS = 180L
        private const val IME_DELETE_SENTINEL = "\u200b"
        private const val MAX_IME_DELETE_REPEAT = 8
        private const val MAX_IME_SHADOW_CHARS = 64
        private const val MAX_CUSTOM_MOVIE_URLS = 3
        private val DEFAULT_CUSTOM_MOVIE_URLS = listOf(
            "http://seer2.61.com/Client.swf",
            "https://seer.61.com/Client.swf"
        )
        private var crashLoggerInstalled = false

        init {
            // load the native activity
            System.loadLibrary("ruffle_android")
        }

        @JvmStatic
        private external fun nativeInit(crashCallback: CrashCallback)

        private fun <T> gatherAllDescendantsOfType(v: View, t: Class<*>): List<T> {
            val result: MutableList<T> = ArrayList()
            @Suppress("UNCHECKED_CAST")
            if (t.isInstance(v)) result.add(v as T)
            if (v is ViewGroup) {
                for (i in 0 until v.childCount) {
                    result.addAll(gatherAllDescendantsOfType(v.getChildAt(i), t))
                }
            }
            return result
        }
    }

    fun interface CrashCallback {
        fun onCrash(message: String)
    }
}
