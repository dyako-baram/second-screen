package dev.secondscreen.client

import android.annotation.SuppressLint
import android.app.Activity
import android.app.AlertDialog
import android.content.pm.ActivityInfo
import android.content.res.Configuration
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.util.Log
import android.view.MotionEvent
import android.view.ScaleGestureDetector
import android.view.Gravity
import android.view.GestureDetector
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.WindowManager
import android.net.wifi.WifiManager
import android.os.Build
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.TextView
import android.text.InputFilter
import android.text.InputType
import java.io.Closeable
import javax.net.ssl.SSLSocket
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.Executors
import java.util.concurrent.Executor
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.TimeUnit
import kotlin.math.PI
import kotlin.math.atan2
import kotlin.math.max

class MainActivity : Activity(), SurfaceHolder.Callback {
    private lateinit var rootView: FrameLayout
    private lateinit var surfaceView: SurfaceView
    private lateinit var tabletUi: TabletUi
    private val mainHandler = Handler(Looper.getMainLooper())
    private val executor = Executors.newFixedThreadPool(3)
    private lateinit var nsdManager: NsdManager
    private var discoveryListener: NsdManager.DiscoveryListener? = null
    private var serviceInfoCallback: NsdManager.ServiceInfoCallback? = null
    private var serviceInfoCallbackServiceName: String? = null
    private var multicastLock: WifiManager.MulticastLock? = null
    private var streamWifiLock: WifiManager.WifiLock? = null
    private val resolvingService = AtomicBoolean(false)
    @Volatile private var discoveredEndpoint: HostEndpoint? = null
    @Volatile private var directWifiWasDiscovered = false
    @Volatile private var reconnectAttempts = 0
    private var receiver: VideoReceiver? = null
    @Volatile private var clockProbe: ClockProbe? = null
    private var inputSender: InputSender? = null
    private var pairingDialog: AlertDialog? = null
    private var stableConnectionReset: Runnable? = null
    private var surface: Surface? = null
    private lateinit var scaleGestureDetector: ScaleGestureDetector
    private var viewScale = 1f
    private var viewRotationDegrees = 0f
    private var orientationLocked = false
    private var lockedDisplayRotation: Int? = null
    private var activityStarted = false
    private var lastTouchAngleDegrees: Float? = null
    private var activePointerId = MotionEvent.INVALID_POINTER_ID
    private var activePointerTool = 0
    private var stylusContactActive = false
    private val stylusTiltComponents = StylusTiltComponents()
    private val running = AtomicBoolean(false)
    private val pairingPromptVisible = AtomicBoolean(false)
    private val latestRenderDelayMs = AtomicLong(-1)
    private val latestInputWaitMs = AtomicLong(-1)
    private val latestDecodeDelayMs = AtomicLong(-1)
    private val latestSurfaceDelayMs = AtomicLong(-1)
    private val latestSendToReceiveMs = AtomicLong(-1)
    private val latestSendToRenderMs = AtomicLong(-1)
    private val latestRttMs = AtomicLong(-1)
    private val renderedFrames = AtomicLong(0)
    private val receivedPackets = AtomicLong(0)
    private val receivedVideoBytes = AtomicLong(0)
    private val droppedFrames = AtomicLong(0)
    private var lastFpsUpdateNs = System.nanoTime()
    private var lastFpsFrameCount = 0L
    private var lastReceiveFrameCount = 0L
    private var lastBitrateBytes = 0L
    private var lastBitrateUpdateNs = System.nanoTime()
    private var lastMetricsLogNs = 0L
    @Volatile private var renderFps = 0.0
    @Volatile private var receiveFps = 0.0
    @Volatile private var bitrateMbps = 0.0
    @Volatile private var decoderName = "not connected"
    @Volatile private var activeRefreshRate = 0f
    @Volatile private var videoWidth = 0
    @Volatile private var videoHeight = 0
    @Volatile private var timestampBasis = Protocol.TIMESTAMP_BASIS_PACKET_SEND
    @Volatile private var discoveryStartedAtNs = 0L
    private val automaticStart = Runnable { startSession() }
    private val serviceType = "_secondscreen._tcp."
    private val nsdCallbackExecutor = Executor { command -> mainHandler.post(command) }

    @SuppressLint("ClickableViewAccessibility")
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        tabletUi = TabletUi(
            context = this,
            onConnectionToggle = { if (running.get()) stopSession() else startSession() },
            onOrientationToggle = ::toggleOrientationLock,
            onResetView = ::resetViewTransform,
        )
        rootView = tabletUi.rootView
        surfaceView = tabletUi.surfaceView
        surfaceView.holder.addCallback(this)
        rootView.addOnLayoutChangeListener { _, _, _, _, _, _, _, _, _ ->
            if (videoWidth > 0 && videoHeight > 0) fitVideoSurface()
        }
        setContentView(rootView)
        tabletUi.setConnectionStatus(getString(R.string.status_searching_paired_host))
        tabletUi.setRunning(false)
        tabletUi.setOrientationLocked(false, orientationSystemManagedDescription())
        tabletUi.setStreaming(false)
        scaleGestureDetector = ScaleGestureDetector(this, object : ScaleGestureDetector.SimpleOnScaleGestureListener() {
            override fun onScale(detector: ScaleGestureDetector): Boolean {
                viewScale = (viewScale * detector.scaleFactor).coerceIn(1f, 4f)
                applyViewTransform()
                return true
            }
        })
        val tapGestureDetector = GestureDetector(this, object : GestureDetector.SimpleOnGestureListener() {
            override fun onSingleTapUp(event: MotionEvent): Boolean {
                val index = event.actionIndex.coerceAtLeast(0)
                if (event.pointerCount > index && event.getToolType(index) == MotionEvent.TOOL_TYPE_FINGER) {
                    surfaceView.performClick()
                }
                return false
            }
        })
        surfaceView.isClickable = true
        surfaceView.setOnClickListener { /* Pointer events already forward the click to the host. */ }
        surfaceView.setOnTouchListener { _, event ->
            tapGestureDetector.onTouchEvent(event)
            handleSurfaceTouch(event)
        }
        surfaceView.setOnHoverListener { _, event ->
            val index = event.actionIndex.coerceAtLeast(0)
            val stylusEvent = event.pointerCount > index && pointerTool(event, index) != 0
            val hoverAction = event.actionMasked == MotionEvent.ACTION_HOVER_MOVE ||
                event.actionMasked == MotionEvent.ACTION_HOVER_EXIT
            if (stylusEvent && hoverAction) {
                handleSurfaceTouch(event)
            } else {
                false
            }
        }
        surfaceView.setOnGenericMotionListener { _, event ->
            if (event.actionMasked == MotionEvent.ACTION_BUTTON_PRESS ||
                event.actionMasked == MotionEvent.ACTION_BUTTON_RELEASE
            ) {
                handleSurfaceTouch(event)
            } else {
                false
            }
        }
        nsdManager = getSystemService(NsdManager::class.java)
        window.decorView.post {
            requestHighestRefreshRate()
        }
    }

    private fun orientationSystemManagedDescription(): String? =
        if (Build.VERSION.SDK_INT >= 36 && resources.configuration.smallestScreenWidthDp >= 600) {
            getString(R.string.orientation_system_managed_description)
        } else {
            null
        }

    private fun toggleOrientationLock() {
        val nextLocked = !orientationLocked
        orientationLocked = nextLocked
        val display = currentDisplay()
        lockedDisplayRotation = if (nextLocked) display?.rotation else null
        if (orientationSystemManagedDescription() == null) {
            requestedOrientation = if (nextLocked) {
                ActivityInfo.SCREEN_ORIENTATION_LOCKED
            } else {
                ActivityInfo.SCREEN_ORIENTATION_FULL_SENSOR
            }
        }
        tabletUi.setOrientationLocked(nextLocked, orientationSystemManagedDescription())
        fitVideoSurface()
        applyViewTransform()
    }

    override fun onStart() {
        super.onStart()
        activityStarted = true
        beginHostDiscovery()
        mainHandler.removeCallbacks(statusRefresh)
        mainHandler.post(statusRefresh)
        if (surfaceView.holder.surface.isValid && !running.get()) {
            mainHandler.removeCallbacks(automaticStart)
            mainHandler.postDelayed(automaticStart, 500)
        }
    }

    override fun onStop() {
        activityStarted = false
        mainHandler.removeCallbacks(automaticStart)
        mainHandler.removeCallbacks(statusRefresh)
        pairingDialog?.dismiss()
        pairingDialog = null
        pairingPromptVisible.set(false)
        stopSession("Paused in background · resume to reconnect")
        endHostDiscovery()
        super.onStop()
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        requestHighestRefreshRate()
        fitVideoSurface()
        applyViewTransform()
    }

    @Suppress("DEPRECATION")
    private fun requestHighestRefreshRate() {
        val display = currentDisplay()
        val targetDisplay = display ?: return
        val mode = targetDisplay.supportedModes.maxByOrNull { it.refreshRate } ?: return
        val params = window.attributes
        params.preferredDisplayModeId = mode.modeId
        window.attributes = params
        activeRefreshRate = targetDisplay.refreshRate
    }

    @Suppress("DEPRECATION")
    private fun currentDisplay(): android.view.Display? =
        if (Build.VERSION.SDK_INT >= 30) this.display else windowManager.defaultDisplay

    private fun fitVideoSurface(width: Int = videoWidth, height: Int = videoHeight) {
        if (width <= 0 || height <= 0 || rootView.width <= 0 || rootView.height <= 0) return
        val aspect = width.toFloat() / height.toFloat()
        var fittedWidth = rootView.width
        var fittedHeight = (fittedWidth / aspect).toInt()
        if (fittedHeight > rootView.height) {
            fittedHeight = rootView.height
            fittedWidth = (fittedHeight * aspect).toInt()
        }
        val params = surfaceView.layoutParams as? FrameLayout.LayoutParams
            ?: FrameLayout.LayoutParams(fittedWidth, fittedHeight, Gravity.CENTER)
        if (params.width == fittedWidth && params.height == fittedHeight && params.gravity == Gravity.CENTER) {
            return
        }
        params.width = fittedWidth
        params.height = fittedHeight
        params.gravity = Gravity.CENTER
        surfaceView.layoutParams = params
    }

    private fun beginHostDiscovery() {
        if (discoveryListener != null) return
        val wifiManager = getSystemService(WifiManager::class.java)
        if (multicastLock == null) {
            multicastLock = wifiManager.createMulticastLock("SecondScreenNsd").apply {
                setReferenceCounted(false)
                acquire()
            }
        }
        discoveryStartedAtNs = System.nanoTime()
        val listener = object : NsdManager.DiscoveryListener {
            override fun onDiscoveryStarted(regType: String) {
                Log.i("SecondScreen", "Discovering $regType hosts")
            }

            override fun onServiceFound(serviceInfo: NsdServiceInfo) {
                if (!serviceInfo.serviceType.contains("_secondscreen._tcp")) return
                if (!resolvingService.compareAndSet(false, true)) return
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                    registerServiceInfoCallback(serviceInfo)
                } else {
                    resolveLegacyService(serviceInfo)
                }
            }

            override fun onServiceLost(serviceInfo: NsdServiceInfo) {
                clearDiscoveredHost(serviceInfo.serviceName)
                if (serviceInfoCallbackServiceName == serviceInfo.serviceName) {
                    serviceInfoCallback?.let(::unregisterServiceInfoCallback)
                    resolvingService.set(false)
                }
            }

            override fun onStartDiscoveryFailed(serviceType: String, errorCode: Int) {
                Log.e("SecondScreen", "mDNS discovery failed: $errorCode")
                discoveryListener = null
                try { nsdManager.stopServiceDiscovery(this) } catch (_: Exception) {}
                if (!running.get()) setStatus("Network discovery unavailable · ADB reverse fallback")
            }

            override fun onStopDiscoveryFailed(serviceType: String, errorCode: Int) {
                Log.e("SecondScreen", "Stopping mDNS discovery failed: $errorCode")
                try { nsdManager.stopServiceDiscovery(this) } catch (_: Exception) {}
            }

            override fun onDiscoveryStopped(serviceType: String) {
                Log.i("SecondScreen", "Stopped discovering $serviceType")
            }
        }
        discoveryListener = listener
        try {
            nsdManager.discoverServices(serviceType, NsdManager.PROTOCOL_DNS_SD, listener)
            setStatus("Searching for host · ADB reverse fallback")
        } catch (error: Exception) {
            discoveryListener = null
            Log.e("SecondScreen", "Could not start network discovery", error)
            setStatus("Network discovery unavailable · ADB reverse fallback")
        }
    }

    // Only called on Android 14+, where this SDK API is available.
    @SuppressLint("NewApi")
    private fun registerServiceInfoCallback(serviceInfo: NsdServiceInfo) {
        val callback = object : NsdManager.ServiceInfoCallback {
            override fun onServiceUpdated(updated: NsdServiceInfo) {
                val address = updated.hostAddresses
                    .firstOrNull { it is java.net.Inet4Address }
                    ?.hostAddress
                    ?: updated.hostAddresses.firstOrNull()?.hostAddress
                if (!acceptResolvedHost(updated, address)) {
                    resolvingService.set(false)
                    unregisterServiceInfoCallback(this)
                }
            }

            override fun onServiceLost() {
                clearDiscoveredHost(serviceInfo.serviceName)
                resolvingService.set(false)
                unregisterServiceInfoCallback(this)
            }

            override fun onServiceInfoCallbackRegistrationFailed(errorCode: Int) {
                Log.w("SecondScreen", "Host resolution failed: $errorCode")
                resolvingService.set(false)
                unregisterServiceInfoCallback(this)
            }

            override fun onServiceInfoCallbackUnregistered() {
                if (serviceInfoCallback === this) {
                    serviceInfoCallback = null
                    serviceInfoCallbackServiceName = null
                }
            }
        }
        serviceInfoCallback = callback
        serviceInfoCallbackServiceName = serviceInfo.serviceName
        try {
            nsdManager.registerServiceInfoCallback(serviceInfo, nsdCallbackExecutor, callback)
        } catch (error: Exception) {
            serviceInfoCallback = null
            serviceInfoCallbackServiceName = null
            resolvingService.set(false)
            Log.w("SecondScreen", "Could not resolve discovered host", error)
        }
    }

    @Suppress("DEPRECATION")
    private fun resolveLegacyService(serviceInfo: NsdServiceInfo) {
        nsdManager.resolveService(serviceInfo, object : NsdManager.ResolveListener {
            override fun onResolveFailed(serviceInfo: NsdServiceInfo, errorCode: Int) {
                resolvingService.set(false)
                Log.w("SecondScreen", "Host resolution failed: $errorCode")
            }

            override fun onServiceResolved(resolved: NsdServiceInfo) {
                resolvingService.set(false)
                if (!acceptResolvedHost(resolved, resolved.host?.hostAddress)) {
                    Log.w("SecondScreen", "Ignoring host with missing or invalid discovery data")
                }
            }
        })
    }

    private fun acceptResolvedHost(resolved: NsdServiceInfo, address: String?): Boolean {
        if (address == null) return false
        val attributes = resolved.attributes
        val hostProtocol = attributes["protocol"]
            ?.toString(Charsets.UTF_8)
            ?.toIntOrNull()
        if (hostProtocol != Protocol.CURRENT_VERSION) {
            Log.w("SecondScreen", "Ignoring incompatible host protocol $hostProtocol")
            return false
        }
        val clockPort = attributes["clock_port"]
            ?.toString(Charsets.UTF_8)
            ?.toIntOrNull()
        val videoPort = resolved.port
        val inputPort = attributes["input_port"]
            ?.toString(Charsets.UTF_8)
            ?.toIntOrNull()
        if (videoPort !in 1..65535 || clockPort == null || clockPort !in 1..65535 ||
            inputPort == null || inputPort !in 1..65535) {
            Log.w("SecondScreen", "Ignoring host with invalid service ports")
            return false
        }
        val endpoint = HostEndpoint(address, videoPort, clockPort, inputPort, resolved.serviceName)
        if (discoveredEndpoint == null) reconnectAttempts = 0
        discoveredEndpoint = endpoint
        directWifiWasDiscovered = true
        Log.i("SecondScreen", "Found ${resolved.serviceName} at $address:${resolved.port}")
        setStatus("Host found · ${resolved.serviceName}")
        if (!running.get()) mainHandler.removeCallbacks(automaticStart)
        if (!running.get() && surface?.isValid == true) startSession()
        return true
    }

    private fun clearDiscoveredHost(serviceName: String) {
        val current = discoveredEndpoint ?: return
        if (serviceName != current.serviceName) return
        discoveredEndpoint = null
        if (!running.get()) setStatus("Host left the network · searching")
    }

    private fun unregisterServiceInfoCallback(callback: NsdManager.ServiceInfoCallback) {
        if (serviceInfoCallback === callback) {
            serviceInfoCallback = null
            serviceInfoCallbackServiceName = null
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            try {
                nsdManager.unregisterServiceInfoCallback(callback)
            } catch (_: Exception) {}
        }
    }

    private fun endHostDiscovery() {
        val listener = discoveryListener
        discoveryListener = null
        if (listener != null) {
            try { nsdManager.stopServiceDiscovery(listener) } catch (_: Exception) {}
        }
        serviceInfoCallback?.let(::unregisterServiceInfoCallback)
        resolvingService.set(false)
        multicastLock?.let { lock ->
            if (lock.isHeld) lock.release()
        }
        multicastLock = null
    }

    private fun resetViewTransform() {
        viewScale = 1f
        viewRotationDegrees = 0f
        applyViewTransform()
    }

    private fun applyViewTransform() {
        surfaceView.pivotX = surfaceView.width / 2f
        surfaceView.pivotY = surfaceView.height / 2f
        surfaceView.scaleX = viewScale
        surfaceView.scaleY = viewScale
        surfaceView.rotation = viewRotationDegrees + orientationCompensationDegrees()
    }

    private fun orientationCompensationDegrees(): Float {
        val lockedRotation = lockedDisplayRotation ?: return 0f
        val display = currentDisplay()
        val currentRotation = display?.rotation ?: lockedRotation
        val quarterTurns = (currentRotation - lockedRotation + 4) % 4
        return -quarterTurns * 90f
    }

    private fun handleSurfaceTouch(event: MotionEvent): Boolean {
        if (stylusContactActive && event.actionMasked == MotionEvent.ACTION_POINTER_DOWN &&
            pointerTool(event, event.actionIndex) == 0) {
            // Ignore finger contacts while the S Pen is drawing to reject palm touches.
            return true
        }
        val eventHasStylus = (0 until event.pointerCount).any { pointerTool(event, it) != 0 }
        if (!eventHasStylus) scaleGestureDetector.onTouchEvent(event)
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                val index = event.actionIndex
                val tool = pointerTool(event, index)
                if (tool == 0 && stylusContactActive) return true
                activePointerId = event.getPointerId(index)
                activePointerTool = tool
                if (tool != 0) stylusContactActive = true
                sendPointerEvent(event, index, phase = 1, tool = tool)
            }
            MotionEvent.ACTION_POINTER_DOWN -> {
                val index = event.actionIndex
                val tool = pointerTool(event, index)
                if (tool != 0) {
                    if (activePointerId != MotionEvent.INVALID_POINTER_ID) {
                        val oldIndex = event.findPointerIndex(activePointerId)
                        if (oldIndex >= 0) sendPointerEvent(event, oldIndex, phase = 4, tool = activePointerTool)
                    }
                    activePointerId = event.getPointerId(index)
                    activePointerTool = tool
                    stylusContactActive = true
                    sendPointerEvent(event, index, phase = 1, tool = tool)
                } else if (activePointerId != MotionEvent.INVALID_POINTER_ID) {
                    val oldIndex = event.findPointerIndex(activePointerId)
                    if (oldIndex >= 0) sendPointerEvent(event, oldIndex, phase = 4, tool = activePointerTool)
                    activePointerId = MotionEvent.INVALID_POINTER_ID
                    if (activePointerTool != 0) stylusContactActive = false
                    lastTouchAngleDegrees = pointerPairAngle(event)
                }
            }
            MotionEvent.ACTION_MOVE -> {
                if (event.pointerCount >= 2 && !eventHasStylus) {
                    val angle = pointerPairAngle(event)
                    val previous = lastTouchAngleDegrees
                    if (angle != null && previous != null) {
                        val delta = ((angle - previous + 540f) % 360f) - 180f
                        viewRotationDegrees = (viewRotationDegrees + delta) % 360f
                        applyViewTransform()
                    }
                    lastTouchAngleDegrees = angle
                } else {
                    lastTouchAngleDegrees = null
                    val index = event.findPointerIndex(activePointerId)
                    if (index >= 0 && activePointerId != MotionEvent.INVALID_POINTER_ID) {
                        sendPointerEvent(event, index, phase = 2, tool = activePointerTool)
                    }
                }
            }
            MotionEvent.ACTION_POINTER_UP -> {
                lastTouchAngleDegrees = null
                val index = event.actionIndex
                if (event.getPointerId(index) == activePointerId) {
                    sendPointerEvent(event, index, phase = 3, tool = activePointerTool)
                    activePointerId = MotionEvent.INVALID_POINTER_ID
                    if (activePointerTool != 0) stylusContactActive = false
                }
            }
            MotionEvent.ACTION_UP -> {
                val index = event.actionIndex
                if (activePointerId != MotionEvent.INVALID_POINTER_ID) {
                    sendPointerEvent(event, index, phase = 3, tool = activePointerTool)
                }
                activePointerId = MotionEvent.INVALID_POINTER_ID
                stylusContactActive = false
                lastTouchAngleDegrees = null
            }
            MotionEvent.ACTION_CANCEL -> {
                val index = event.findPointerIndex(activePointerId)
                if (index >= 0) sendPointerEvent(event, index, phase = 4, tool = activePointerTool)
                activePointerId = MotionEvent.INVALID_POINTER_ID
                stylusContactActive = false
                lastTouchAngleDegrees = null
            }
            MotionEvent.ACTION_HOVER_MOVE -> {
                val index = event.actionIndex.coerceAtLeast(0)
                val tool = pointerTool(event, index)
                if (tool != 0) sendPointerEvent(event, index, phase = 0, tool = tool)
            }
            MotionEvent.ACTION_HOVER_EXIT -> {
                val index = event.actionIndex.coerceAtLeast(0)
                val tool = pointerTool(event, index)
                if (tool != 0) sendPointerEvent(event, index, phase = 5, tool = tool)
            }
            MotionEvent.ACTION_BUTTON_PRESS, MotionEvent.ACTION_BUTTON_RELEASE -> {
                val index = event.actionIndex.coerceAtLeast(0)
                val tool = pointerTool(event, index)
                if (tool != 0) sendPointerEvent(event, index, phase = 2, tool = tool)
            }
        }
        return true
    }

    private fun pointerPairAngle(event: MotionEvent): Float? {
        if (event.pointerCount < 2) return null
        val dx = event.getX(1) - event.getX(0)
        val dy = event.getY(1) - event.getY(0)
        return (atan2(dy, dx) * 180.0 / PI).toFloat()
    }

    private fun pointerTool(event: MotionEvent, pointerIndex: Int): Int = when (event.getToolType(pointerIndex)) {
        MotionEvent.TOOL_TYPE_STYLUS -> 1
        MotionEvent.TOOL_TYPE_ERASER -> 2
        else -> 0
    }

    private fun sendPointerEvent(event: MotionEvent, pointerIndex: Int, phase: Int, tool: Int) {
        val width = surfaceView.width.coerceAtLeast(1)
        val height = surfaceView.height.coerceAtLeast(1)
        val x = (event.getX(pointerIndex) / width).coerceIn(0f, 1f)
        val y = (event.getY(pointerIndex) / height).coerceIn(0f, 1f)
        val pressure = if (tool == 0) 1f else event.getPressure(pointerIndex).coerceIn(0f, 1f)
        val tilt = event.getAxisValue(MotionEvent.AXIS_TILT, pointerIndex).coerceIn(0f, (PI / 2).toFloat())
        val orientation = event.getAxisValue(MotionEvent.AXIS_ORIENTATION, pointerIndex)
        mapAndroidStylusTilt(tilt, orientation, stylusTiltComponents)
        val tiltX = stylusTiltComponents.x
        val tiltY = stylusTiltComponents.y
        var buttons = 0
        val tipContact = phase == 1 ||
            (phase == 2 && (event.actionMasked == MotionEvent.ACTION_MOVE ||
                (tool != 0 && stylusContactActive)))
        if (tipContact) buttons = buttons or 1
        if ((event.buttonState and MotionEvent.BUTTON_STYLUS_PRIMARY) != 0) buttons = buttons or (1 shl 1)
        if ((event.buttonState and MotionEvent.BUTTON_STYLUS_SECONDARY) != 0) buttons = buttons or (1 shl 2)
        if (tool == 2 && pressure > 0f) buttons = buttons or (1 shl 3)
        inputSender?.send(
            PointerInput(
                phase = phase,
                tool = tool,
                buttons = buttons,
                x = x,
                y = y,
                pressure = pressure,
                tiltX = tiltX,
                tiltY = tiltY,
                pointerId = event.getPointerId(pointerIndex),
                timestampNs = System.nanoTime(),
            ),
        )
    }

    override fun surfaceCreated(holder: SurfaceHolder) {
        surface = holder.surface
        Log.i("SecondScreen", "Surface created")
        mainHandler.removeCallbacks(automaticStart)
        mainHandler.postDelayed(automaticStart, 2_000)
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
        surface = holder.surface
        Log.i("SecondScreen", "Surface changed to ${width}x$height")
        fitVideoSurface()
        if (!running.get()) {
            mainHandler.removeCallbacks(automaticStart)
            mainHandler.postDelayed(automaticStart, 2_000)
        }
    }

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        Log.i("SecondScreen", "Surface destroyed")
        surface = null
        mainHandler.removeCallbacks(automaticStart)
        stopSession()
    }

    private fun startSession() {
        if (Looper.myLooper() != Looper.getMainLooper()) {
            mainHandler.post { startSession() }
            return
        }
        if (!activityStarted || isFinishing || isDestroyed) return
        if (discoveredEndpoint == null && discoveryListener != null &&
            (directWifiWasDiscovered || System.nanoTime() - discoveryStartedAtNs < 4_000_000_000L)) {
            setStatus("Searching for host on Wi-Fi…")
            mainHandler.removeCallbacks(automaticStart)
            mainHandler.postDelayed(automaticStart, 1_000)
            return
        }
        val activeSurface = surfaceView.holder.surface.takeIf { it.isValid }
        if (activeSurface == null || !activeSurface.isValid) {
            Log.i("SecondScreen", "Waiting for a valid surface before connecting")
            mainHandler.postDelayed(automaticStart, 500)
            setStatus("Waiting for display surface")
            return
        }
        if (!running.compareAndSet(false, true)) return
        acquireLowLatencyWifiLock()
        Log.i("SecondScreen", "Starting stream connection")
        surface = activeSurface
        latestRenderDelayMs.set(-1)
        latestInputWaitMs.set(-1)
        latestDecodeDelayMs.set(-1)
        latestSurfaceDelayMs.set(-1)
        latestSendToReceiveMs.set(-1)
        latestSendToRenderMs.set(-1)
        latestRttMs.set(-1)
        timestampBasis = Protocol.TIMESTAMP_BASIS_PACKET_SEND
        receivedPackets.set(0)
        renderedFrames.set(0)
        receivedVideoBytes.set(0)
        droppedFrames.set(0)
        lastFpsFrameCount = 0
        lastReceiveFrameCount = 0
        lastFpsUpdateNs = System.nanoTime()
        lastBitrateBytes = 0
        lastBitrateUpdateNs = lastFpsUpdateNs
        renderFps = 0.0
        receiveFps = 0.0
        bitrateMbps = 0.0
        tabletUi.setRunning(true)
        val endpoint = discoveredEndpoint ?: HostEndpoint("127.0.0.1", 24800, 24801, 24802, "ADB reverse")
        setStatus("Connecting to ${endpoint.host}:${endpoint.videoPort}")

        val video = VideoReceiver(activeSurface, endpoint)
        receiver = video
        stableConnectionReset?.let { mainHandler.removeCallbacks(it) }
        stableConnectionReset = Runnable {
            if (running.get() && receiver === video) reconnectAttempts = 0
        }.also { mainHandler.postDelayed(it, 10_000) }
        executor.execute {
            try {
                video.run()
            } catch (error: HostBusyException) {
                showHostBusy()
            } catch (error: PairingRequiredException) {
                requestPairing(error)
            } catch (error: Exception) {
                Log.e("SecondScreen", "Stream stopped", error)
                if (running.get()) {
                    mainHandler.post {
                        stopSession("Connection lost · ${error.message ?: error.javaClass.simpleName}")
                        scheduleReconnect()
                    }
                }
            }
        }

        val probe = ClockProbe(endpoint)
        clockProbe = probe
        executor.execute { probe.run() }

        val input = InputSender(endpoint)
        inputSender = input
        executor.execute {
            try {
                input.run()
            } catch (error: HostBusyException) {
                showHostBusy()
            } catch (error: PairingRequiredException) {
                requestPairing(error)
            } catch (error: Exception) {
                if (running.get()) {
                    Log.e("SecondScreen", "Host input connection stopped", error)
                    mainHandler.post {
                        if (running.get()) {
                            stopSession("Input connection lost · reconnecting")
                            scheduleReconnect()
                        }
                    }
                }
            }
        }
    }

    private fun stopSession() {
        stopSession("Disconnected")
    }

    private fun showHostBusy() {
        mainHandler.post {
            if (running.get()) stopSession("Host is connected to another tablet")
        }
    }

    private fun stopSession(status: String) {
        activePointerId = MotionEvent.INVALID_POINTER_ID
        activePointerTool = 0
        stylusContactActive = false
        lastTouchAngleDegrees = null
        if (!running.getAndSet(false)) return
        mainHandler.removeCallbacks(automaticStart)
        stableConnectionReset?.let { mainHandler.removeCallbacks(it) }
        stableConnectionReset = null
        receiver?.close()
        receiver = null
        clockProbe?.close()
        clockProbe = null
        inputSender?.close()
        inputSender = null
        releaseLowLatencyWifiLock()
        tabletUi.setRunning(false)
        tabletUi.setStreaming(false)
        videoWidth = 0
        videoHeight = 0
        decoderName = "not connected"
        latestRenderDelayMs.set(-1)
        latestSendToReceiveMs.set(-1)
        latestSendToRenderMs.set(-1)
        latestRttMs.set(-1)
        setStatus(status)
    }

    @SuppressLint("InlinedApi")
    private fun acquireLowLatencyWifiLock() {
        try {
            val wifiManager = getSystemService(WifiManager::class.java) ?: return
            val lock = streamWifiLock ?: wifiManager.createWifiLock(
                WifiManager.WIFI_MODE_FULL_LOW_LATENCY,
                "SecondScreenStream",
            ).apply {
                setReferenceCounted(false)
                streamWifiLock = this
            }
            if (!lock.isHeld) {
                lock.acquire()
                Log.i("SecondScreen", "Acquired foreground low-latency Wi-Fi lock")
            }
        } catch (error: SecurityException) {
            Log.w("SecondScreen", "Could not acquire low-latency Wi-Fi lock", error)
        }
    }

    private fun releaseLowLatencyWifiLock() {
        val lock = streamWifiLock ?: return
        try {
            if (lock.isHeld) {
                lock.release()
                Log.i("SecondScreen", "Released low-latency Wi-Fi lock")
            }
        } catch (error: RuntimeException) {
            Log.w("SecondScreen", "Could not release low-latency Wi-Fi lock", error)
        }
    }

    private fun scheduleReconnect() {
        if (isFinishing || surface?.isValid != true) return
        val missingDiscoveredHost = directWifiWasDiscovered && discoveredEndpoint == null
        val delayMs = if (missingDiscoveredHost) {
            1_000L
        } else {
            (1_000L shl reconnectAttempts.coerceAtMost(4)).coerceAtMost(16_000L)
        }
        reconnectAttempts = (reconnectAttempts + 1).coerceAtMost(4)
        setStatus(if (missingDiscoveredHost) "Searching for host to reconnect…" else "Reconnecting in ${delayMs / 1_000}s…")
        mainHandler.removeCallbacks(automaticStart)
        mainHandler.postDelayed(automaticStart, delayMs)
    }

    private fun setStatus(text: String) {
        if (Looper.myLooper() == Looper.getMainLooper()) tabletUi.setConnectionStatus(text)
        else mainHandler.post { tabletUi.setConnectionStatus(text) }
    }

    private fun requestPairing(error: PairingRequiredException) {
        if (!running.get() || !pairingPromptVisible.compareAndSet(false, true)) return
        mainHandler.post {
            if (!activityStarted || isFinishing || isDestroyed) {
                pairingPromptVisible.set(false)
                return@post
            }
            val codeInput = EditText(this).apply {
                hint = getString(R.string.ui_pairing_code_hint)
                inputType = InputType.TYPE_CLASS_NUMBER
                filters = arrayOf(
                    InputFilter.LengthFilter(12),
                    InputFilter { source, start, end, _, _, _ ->
                        if ((start until end).all { index -> source[index] in '0'..'9' }) null else ""
                    },
                )
                setSingleLine(true)
                textSize = 20f
                gravity = Gravity.CENTER
            }
            val message = buildString {
                append(getString(R.string.ui_pairing_instructions))
                if (error.identityChanged) append("\n\n${getString(R.string.ui_pairing_changed)}")
                append("\n\n")
                append(error.fingerprint)
            }
            val dialog = AlertDialog.Builder(this)
                .setTitle(R.string.ui_pairing_title)
                .setMessage(message)
                .setView(codeInput)
                .setNegativeButton(R.string.ui_action_cancel) { _, _ ->
                    pairingDialog = null
                    pairingPromptVisible.set(false)
                    stopSession("Pairing canceled")
                }
                .setPositiveButton(R.string.ui_action_pair, null)
                .create()
            pairingDialog = dialog
            dialog.setCanceledOnTouchOutside(false)
            dialog.setOnCancelListener {
                pairingDialog = null
                pairingPromptVisible.set(false)
                stopSession("Pairing canceled")
            }
            dialog.setOnShowListener {
                dialog.getButton(AlertDialog.BUTTON_POSITIVE)
                    .setTextColor(getColor(R.color.screen_accent))
                dialog.getButton(AlertDialog.BUTTON_NEGATIVE)
                    .setTextColor(getColor(R.color.screen_text_secondary))
                dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener {
                    val pairingCode = codeInput.text.toString()
                    if (!SecureHostConnection.isValidPairingCode(pairingCode)) {
                        codeInput.error = getString(R.string.ui_pairing_invalid_code)
                    } else {
                        try {
                            SecureHostConnection.trust(this, error.fingerprint, pairingCode)
                        } catch (storageError: Exception) {
                            Log.e("SecondScreen", "Could not securely save pairing information", storageError)
                            codeInput.error = getString(R.string.ui_pairing_storage_error)
                            return@setOnClickListener
                        }
                        pairingDialog = null
                        pairingPromptVisible.set(false)
                        dialog.dismiss()
                        stopSession("Host paired · reconnecting")
                        mainHandler.postDelayed({ startSession() }, 250)
                    }
                }
            }
            dialog.show()
        }
    }

    private val statusRefresh = object : Runnable {
        override fun run() {
            if (!activityStarted || isFinishing || isDestroyed) return
            if (!running.get()) {
                tabletUi.setStreaming(false)
                mainHandler.postDelayed(this, 500)
                return
            }
            val now = System.nanoTime()
            val elapsed = now - lastFpsUpdateNs
            if (elapsed >= 1_000_000_000L) {
                val frames = renderedFrames.get()
                renderFps = (frames - lastFpsFrameCount) * 1_000_000_000.0 / elapsed
                lastFpsFrameCount = frames
                val received = receivedPackets.get()
                receiveFps = (received - lastReceiveFrameCount) * 1_000_000_000.0 / elapsed
                lastReceiveFrameCount = received
                lastFpsUpdateNs = now
            }
            val bitrateElapsed = now - lastBitrateUpdateNs
            if (bitrateElapsed >= 500_000_000L) {
                val bytes = receivedVideoBytes.get()
                bitrateMbps = (bytes - lastBitrateBytes) * 8_000.0 / bitrateElapsed
                lastBitrateBytes = bytes
                lastBitrateUpdateNs = now
            }
            surfaceView.display?.let { activeRefreshRate = it.refreshRate }
            val unsynchronizedLabel = if (latestRttMs.get() >= 0) "clock uncertain" else "syncing"
            val network = latestSendToRenderMs.get().takeIf { it >= 0 }?.let { "${it}ms" } ?: unsynchronizedLabel
            val networkReceive = latestSendToReceiveMs.get().takeIf { it >= 0 }?.let { "${it}ms" } ?: unsynchronizedLabel
            val render = latestRenderDelayMs.get().takeIf { it >= 0 }?.let { "${it}ms" } ?: "—"
            val inputWait = latestInputWaitMs.get().takeIf { it >= 0 }?.let { "${it}ms" } ?: "—"
            val decode = latestDecodeDelayMs.get().takeIf { it >= 0 }?.let { "${it}ms" } ?: "—"
            val surfaceDelay = latestSurfaceDelayMs.get().takeIf { it >= 0 }?.let { "${it}ms" } ?: "—"
            val rtt = latestRttMs.get().takeIf { it >= 0 }?.let { "${it}ms" } ?: "—"
            val hostTimestampLabel = if (timestampBasis == Protocol.TIMESTAMP_BASIS_CAPTURE_CALLBACK) "capture" else "send"
            val receivedCount = receivedPackets.get()
            val droppedCount = droppedFrames.get()
            val sourceFrames = receivedCount + droppedCount
            val sourceDropPercent = if (sourceFrames > 0) droppedCount * 100.0 / sourceFrames else 0.0
            val metricsOverlay = getString(
                R.string.metrics_overlay,
                renderFps.toInt(),
                receiveFps.toInt(),
                activeRefreshRate.toInt(),
                bitrateMbps,
                droppedFrames.get(),
                sourceDropPercent,
                hostTimestampLabel,
                network,
                networkReceive,
                render,
                inputWait,
                decode,
                surfaceDelay,
                rtt,
                decoderName,
            )
            tabletUi.setStreaming(running.get() && videoWidth > 0)
            tabletUi.updateMetrics(
                renderedFps = renderFps.toInt(),
                receivedFps = receiveFps.toInt(),
                refreshRate = activeRefreshRate.toInt(),
                bitrateMbps = bitrateMbps,
                delay = latestSendToRenderMs.get().takeIf { it >= 0 }?.toString() ?: "—",
                details = "Received ${receiveFps.toInt()} fps · source drops $droppedCount " +
                    "(${String.format(java.util.Locale.ROOT, "%.3f", sourceDropPercent)}%)\n" +
                    "$hostTimestampLabel→receive $networkReceive · receive→render $render\n" +
                    "Input queue $inputWait · decode $decode · surface $surfaceDelay · RTT $rtt\n" +
                    decoderName,
            )
            if (running.get() && now - lastMetricsLogNs >= 2_000_000_000L) {
                Log.i(
                    "SecondScreenMetrics",
                    "$metricsOverlay · counters received=$receivedCount gaps=$droppedCount",
                )
                lastMetricsLogNs = now
            }
            mainHandler.postDelayed(this, 500)
        }
    }

    override fun onDestroy() {
        stopSession()
        endHostDiscovery()
        mainHandler.removeCallbacks(statusRefresh)
        executor.shutdownNow()
        super.onDestroy()
    }

    private inner class VideoReceiver(
        private val targetSurface: Surface,
        private val endpoint: HostEndpoint,
    ) : Closeable {
        @Volatile private var socket: SSLSocket? = null
        private val stopped = AtomicBoolean(false)
        private val frameHostTimes = ConcurrentHashMap<Long, FrameTiming>()
        private val availableInputBuffers = LinkedBlockingQueue<Int>()
        private var codec: MediaCodec? = null
        private var width = 1280
        private var height = 720
        private var fps = 60
        private var nextLocalPtsUs = 0L
        private var lastVideoSequence = -1L
        private val codecLifecycleLock = Any()
        private var decoderCallbackThread: HandlerThread? = null
        private var decoderCallbackHandler: Handler? = null

        private fun callbackHandler(): Handler = synchronized(codecLifecycleLock) {
            decoderCallbackHandler?.let { return@synchronized it }
            if (stopped.get()) throw IllegalStateException("Video receiver stopped during decoder setup")
            val thread = HandlerThread("SecondScreenDecoder", android.os.Process.THREAD_PRIORITY_DISPLAY)
                .apply { start() }
            decoderCallbackThread = thread
            Handler(thread.looper).also { decoderCallbackHandler = it }
        }

        private val codecCallback = object : MediaCodec.Callback() {
            override fun onInputBufferAvailable(codec: MediaCodec, index: Int) {
                if (!stopped.get()) availableInputBuffers.offer(index)
            }

            override fun onOutputBufferAvailable(codec: MediaCodec, index: Int, info: MediaCodec.BufferInfo) {
                synchronized(codecLifecycleLock) {
                    if (stopped.get() || this@VideoReceiver.codec !== codec) {
                        return@synchronized
                    }
                    val render = info.size > 0 && (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) == 0
                    if (render) {
                        val outputReadyAtNs = System.nanoTime()
                        frameHostTimes[info.presentationTimeUs]?.outputReadyAtNs = outputReadyAtNs
                        // The default overload schedules against the compressed frame's PTS.
                        // A current monotonic timestamp avoids carrying any stale media schedule.
                        codec.releaseOutputBuffer(index, outputReadyAtNs)
                    } else {
                        codec.releaseOutputBuffer(index, false)
                    }
                }
            }

            override fun onError(codec: MediaCodec, error: MediaCodec.CodecException) {
                if (stopped.get()) return
                Log.e("SecondScreen", "MediaCodec callback failed", error)
                try { socket?.close() } catch (_: Exception) {}
                mainHandler.post { setStatus("Decoder error · ${error.diagnosticInfo}") }
            }

            override fun onOutputFormatChanged(codec: MediaCodec, format: MediaFormat) = Unit
        }

        fun run() {
            val connected = SecureHostConnection.connect(this@MainActivity, endpoint.host, endpoint.videoPort)
            socket = connected
            if (stopped.get()) {
                connected.close()
                return
            }
            val input = connected.inputStream
            while (!stopped.get()) {
                val packet = Protocol.readPacket(input)
                val receivedAtNs = System.nanoTime()
                when (packet.type) {
                    Protocol.SESSION_CONFIG -> {
                        if (packet.payload.size != 16) {
                            throw IllegalStateException("Session configuration must contain exactly four integers")
                        }
                        val values = ByteBuffer.wrap(packet.payload).order(ByteOrder.BIG_ENDIAN)
                        val configuredWidth = values.int
                        val configuredHeight = values.int
                        val configuredFps = values.int
                        val configuredTimestampBasis = values.int
                        if (configuredWidth !in 2..8192 || configuredHeight !in 2..8192) {
                            throw IllegalStateException("Host sent unsupported video dimensions ${configuredWidth}x$configuredHeight")
                        }
                        if (configuredFps !in 1..240) {
                            throw IllegalStateException("Host sent unsupported frame rate $configuredFps")
                        }
                        if (configuredTimestampBasis !in Protocol.TIMESTAMP_BASIS_PACKET_SEND..Protocol.TIMESTAMP_BASIS_CAPTURE_CALLBACK) {
                            throw IllegalStateException("Unsupported timestamp basis $configuredTimestampBasis")
                        }
                        width = configuredWidth
                        height = configuredHeight
                        fps = configuredFps
                        timestampBasis = configuredTimestampBasis
                        videoWidth = width
                        videoHeight = height
                        mainHandler.post { fitVideoSurface(width, height) }
                        if (android.os.Build.VERSION.SDK_INT >= 30) {
                            targetSurface.setFrameRate(fps.toFloat(), Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE)
                        }
                        setStatus("Connected · ${width}×$height @ ${fps} fps")
                    }
                    Protocol.CODEC_CONFIG -> configureDecoder(packet.payload)
                    Protocol.VIDEO_FRAME -> {
                        if (packet.sequence < 0) {
                            throw IllegalStateException("Video sequence exceeds the Android client's supported range")
                        }
                        if (lastVideoSequence >= 0 && packet.sequence <= lastVideoSequence) {
                            throw IllegalStateException("Video sequence moved backwards or repeated")
                        }
                        if (lastVideoSequence < 0) {
                            if (packet.sequence > 0) droppedFrames.addAndGet(packet.sequence)
                        } else if (packet.sequence > lastVideoSequence + 1) {
                            droppedFrames.addAndGet(packet.sequence - lastVideoSequence - 1)
                            clockProbe?.requestKeyframe()
                        }
                        lastVideoSequence = packet.sequence
                        receivedVideoBytes.addAndGet(packet.payload.size.toLong())
                        receivedPackets.incrementAndGet()
                        queueFrame(packet, receivedAtNs)
                    }
                    else -> throw IllegalStateException("Unexpected video packet ${packet.type}")
                }
            }
        }

        @SuppressLint("InlinedApi")
        private fun configureDecoder(codecConfig: ByteArray) {
            if (codec != null) return
            val avcDecoders = MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos.filter { info ->
                !info.isEncoder && info.supportedTypes.any { it.equals("video/avc", ignoreCase = true) }
            }
            fun supportsStream(info: MediaCodecInfo): Boolean = try {
                val capabilities = info.getCapabilitiesForType("video/avc").videoCapabilities
                    ?: return false
                capabilities.areSizeAndRateSupported(width, height, fps.toDouble())
            } catch (_: IllegalArgumentException) {
                false
            }
            fun supportsLowLatency(info: MediaCodecInfo): Boolean =
                android.os.Build.VERSION.SDK_INT >= 30 && try {
                    info.getCapabilitiesForType("video/avc")
                        .isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency)
                } catch (_: IllegalArgumentException) {
                    false
                }
            val (sps, pps) = splitAvcCodecConfig(codecConfig)
            val candidates = avcDecoders
                .filter { supportsStream(it) }
                .sortedWith(
                    compareByDescending<MediaCodecInfo> { supportsLowLatency(it) }
                        .thenByDescending { it.isHardwareAccelerated },
                )
            if (candidates.isEmpty()) {
                throw IllegalStateException("No AVC decoder supports ${width}x${height} at $fps fps")
            }
            Log.i(
                "SecondScreen",
                "AVC decoder candidates: ${candidates.joinToString { codecInfo ->
                    "${codecInfo.name}[hardware=${codecInfo.isHardwareAccelerated},lowLatency=${supportsLowLatency(codecInfo)}]"
                }}",
            )

            var configuredDecoder: MediaCodec? = null
            var configuredName: String? = null
            var lowLatencyEnabled = false
            var lastConfigureError: Exception? = null
            for (candidate in candidates) {
                if (stopped.get()) return
                val candidateSupportsLowLatency = supportsLowLatency(candidate)
                val latencyModes = if (candidateSupportsLowLatency) listOf(true, false) else listOf(false)
                for (requestLowLatency in latencyModes) {
                    if (stopped.get()) return
                    var candidateCodec: MediaCodec? = null
                    try {
                        candidateCodec = MediaCodec.createByCodecName(candidate.name)
                        candidateCodec.setCallback(codecCallback, callbackHandler())
                        val format = MediaFormat.createVideoFormat("video/avc", width, height)
                        format.setByteBuffer("csd-0", sps.duplicate().apply { position(0) })
                        format.setByteBuffer("csd-1", pps.duplicate().apply { position(0) })
                        format.setInteger(MediaFormat.KEY_FRAME_RATE, fps)
                        format.setInteger(MediaFormat.KEY_PRIORITY, 0)
                        format.setFloat(MediaFormat.KEY_OPERATING_RATE, fps.toFloat())
                        if (requestLowLatency) format.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                        candidateCodec.configure(format, targetSurface, null, 0)
                        configuredDecoder = candidateCodec
                        configuredName = candidate.name
                        lowLatencyEnabled = requestLowLatency
                        break
                    } catch (error: Exception) {
                        lastConfigureError = error
                        try { candidateCodec?.release() } catch (_: Exception) {}
                    }
                }
                if (configuredDecoder != null) break
            }
            val decoder = configuredDecoder ?: throw IllegalStateException(
                "No AVC decoder could configure ${width}x${height} at $fps fps",
                lastConfigureError,
            )
            val decoderName = configuredName ?: throw IllegalStateException("AVC decoder was configured without a codec name")
            val installed = synchronized(codecLifecycleLock) {
                if (stopped.get()) {
                    false
                } else {
                    codec = decoder
                    startDecoder(decoder, decoderName, lowLatencyEnabled)
                    true
                }
            }
            if (!installed) {
                try { decoder.release() } catch (_: Exception) {}
            }
        }

        private fun startDecoder(decoder: MediaCodec, name: String, lowLatency: Boolean) {
            decoder.setOnFrameRenderedListener({ _, presentationTimeUs, renderTimeNs ->
                if (stopped.get()) return@setOnFrameRenderedListener
                renderedFrames.incrementAndGet()
                val timing = frameHostTimes.remove(presentationTimeUs)
                if (timing != null) {
                    latestRenderDelayMs.set(max(0L, (renderTimeNs - timing.receivedAtNs) / 1_000_000L))
                    latestInputWaitMs.set(max(0L, (timing.queuedAtNs - timing.receivedAtNs) / 1_000_000L))
                    val outputReadyAtNs = timing.outputReadyAtNs
                    if (outputReadyAtNs > 0L) {
                        latestDecodeDelayMs.set(max(0L, (outputReadyAtNs - timing.queuedAtNs) / 1_000_000L))
                        latestSurfaceDelayMs.set(max(0L, (renderTimeNs - outputReadyAtNs) / 1_000_000L))
                    }
                    val offsetNs = timing.clockOffsetAtReceiveNs
                    if (offsetNs != Long.MIN_VALUE) {
                        val sendToReceiveNs = timing.receivedAtNs + offsetNs - timing.hostEventNs
                        val sendToRenderNs = renderTimeNs + offsetNs - timing.hostEventNs
                        latestSendToReceiveMs.set(
                            sendToReceiveNs.takeIf { it >= 0 }?.div(1_000_000L) ?: -1L,
                        )
                        latestSendToRenderMs.set(
                            sendToRenderNs.takeIf { it >= 0 }?.div(1_000_000L) ?: -1L,
                        )
                    }
                }
            }, callbackHandler())
            decoder.start()
            decoderName = "$name${if (lowLatency) " · low latency" else ""}"
        }

        private fun splitAvcCodecConfig(data: ByteArray): Pair<ByteBuffer, ByteBuffer> {
            data class StartCode(val prefixStart: Int, val nalStart: Int)

            fun findStartCode(from: Int): StartCode? {
                var index = from
                while (index + 2 < data.size) {
                    if (data[index] == 0.toByte() && data[index + 1] == 0.toByte()) {
                        if (data[index + 2] == 1.toByte()) return StartCode(index, index + 3)
                        if (index + 3 < data.size && data[index + 2] == 0.toByte() &&
                            data[index + 3] == 1.toByte()
                        ) return StartCode(index, index + 4)
                    }
                    index++
                }
                return null
            }

            var prefix = findStartCode(0)
                ?: throw IllegalStateException("H.264 codec config has no Annex-B start code")
            var sps: ByteArray? = null
            var pps: ByteArray? = null
            while (prefix.nalStart < data.size) {
                val nextPrefix = findStartCode(prefix.nalStart)
                val nalEnd = nextPrefix?.prefixStart ?: data.size
                if (prefix.nalStart < nalEnd) {
                    when (data[prefix.nalStart].toInt() and 0x1f) {
                        7 -> if (sps == null) sps = data.copyOfRange(prefix.prefixStart, nalEnd)
                        8 -> if (pps == null) pps = data.copyOfRange(prefix.prefixStart, nalEnd)
                    }
                }
                prefix = nextPrefix ?: break
            }
            val sequenceParameterSet = sps
                ?: throw IllegalStateException("H.264 codec config is missing SPS")
            val pictureParameterSet = pps
                ?: throw IllegalStateException("H.264 codec config is missing PPS")
            return ByteBuffer.wrap(sequenceParameterSet) to ByteBuffer.wrap(pictureParameterSet)
        }

        private fun queueFrame(packet: Protocol.Packet, receivedAtNs: Long) {
            val decoder = codec ?: throw IllegalStateException("Video arrived before codec configuration")
            val inputIndex = availableInputBuffers.poll(2, TimeUnit.SECONDS)
                ?: throw IllegalStateException("Decoder stopped requesting input buffers")
            synchronized(codecLifecycleLock) {
                if (stopped.get() || codec !== decoder) return@synchronized
                val inputBuffer = decoder.getInputBuffer(inputIndex)
                    ?: throw IllegalStateException("Missing decoder input buffer")
                if (packet.payload.size > inputBuffer.capacity()) {
                    throw IllegalStateException("Frame exceeds decoder input buffer")
                }
                inputBuffer.clear()
                inputBuffer.put(packet.payload)
                val queuedAtNs = System.nanoTime()
                val ptsUs = max(nextLocalPtsUs, System.nanoTime() / 1_000L)
                nextLocalPtsUs = ptsUs + 1_000_000L / fps
                val clockOffsetAtReceiveNs = clockProbe?.hostClockOffsetNs?.get() ?: Long.MIN_VALUE
                frameHostTimes[ptsUs] = FrameTiming(
                    packet.timestampNs,
                    receivedAtNs,
                    queuedAtNs,
                    clockOffsetAtReceiveNs,
                )
                if (frameHostTimes.size > 240) frameHostTimes.clear()
                decoder.queueInputBuffer(inputIndex, 0, packet.payload.size, ptsUs, 0)
            }
        }

        override fun close() {
            if (!stopped.compareAndSet(false, true)) return
            try { socket?.close() } catch (_: Exception) {}
            val (decoder, callbackThread) = synchronized(codecLifecycleLock) {
                val activeDecoder = codec
                codec = null
                val thread = decoderCallbackThread
                decoderCallbackThread = null
                decoderCallbackHandler = null
                activeDecoder to thread
            }
            try { decoder?.stop() } catch (_: Exception) {}
            try { decoder?.release() } catch (_: Exception) {}
            callbackThread?.quitSafely()
            frameHostTimes.clear()
        }
    }

    private data class HostEndpoint(
        val host: String,
        val videoPort: Int,
        val clockPort: Int,
        val inputPort: Int,
        val serviceName: String,
    )

    private data class PointerInput(
        val phase: Int,
        val tool: Int,
        val buttons: Int,
        val x: Float,
        val y: Float,
        val pressure: Float,
        val tiltX: Float,
        val tiltY: Float,
        val pointerId: Int,
        val timestampNs: Long,
        val coalescibleMotion: Boolean = false,
    )

    private class FrameTiming(
        val hostEventNs: Long,
        val receivedAtNs: Long,
        val queuedAtNs: Long,
        val clockOffsetAtReceiveNs: Long,
    ) {
        @Volatile var outputReadyAtNs: Long = 0L
    }

    private inner class InputSender(private val endpoint: HostEndpoint) : Closeable {
        @Volatile private var socket: SSLSocket? = null
        private val stopped = AtomicBoolean(false)
        private val sequence = AtomicLong(0)
        private val queue = LinkedBlockingQueue<PointerInput>(128)
        private val outputLock = Any()
        private var lastQueuedTool: Int? = null
        private var lastQueuedButtons: Int? = null
        private var lastQueuedPointerId: Int? = null

        fun run() {
            val connected = SecureHostConnection.connect(this@MainActivity, endpoint.host, endpoint.inputPort)
            socket = connected
            if (stopped.get()) {
                connected.close()
                if (running.get()) throw IllegalStateException("Input sender stopped while connecting")
                return
            }
            Log.i("SecondScreen", "Host input connected to ${endpoint.host}:${endpoint.inputPort}")
            val output = connected.outputStream
            try {
                while (!stopped.get()) {
                    val event = queue.poll(1, TimeUnit.SECONDS) ?: continue
                    synchronized(outputLock) {
                        if (!stopped.get()) writeInput(output, event)
                    }
                }
            } finally {
                close()
            }
        }

        private fun writeInput(output: java.io.OutputStream, event: PointerInput) {
            val payload = ByteBuffer.allocate(32).order(ByteOrder.BIG_ENDIAN)
                .put(1.toByte())
                .put(event.tool.toByte())
                .put(event.phase.toByte())
                .put(0.toByte())
                .putInt(event.buttons)
                .putFloat(event.x)
                .putFloat(event.y)
                .putFloat(event.pressure)
                .putFloat(event.tiltX)
                .putFloat(event.tiltY)
                .putInt(event.pointerId)
                .array()
            Protocol.writePacket(
                output,
                Protocol.INPUT_EVENT,
                sequence.getAndIncrement(),
                event.timestampNs,
                payload,
            )
        }

        @Synchronized
        fun send(event: PointerInput) {
            if (stopped.get()) return
            val isMotionSample = event.phase == 0 || event.phase == 2
            val sameInputState = lastQueuedTool == event.tool &&
                lastQueuedButtons == event.buttons &&
                lastQueuedPointerId == event.pointerId
            val queuedEvent = event.copy(coalescibleMotion = isMotionSample && sameInputState)
            lastQueuedTool = event.tool
            lastQueuedButtons = event.buttons
            lastQueuedPointerId = event.pointerId

            if (queue.offer(queuedEvent)) return
            // Keep only input edges and the newest motion sample. In particular,
            // phase 2 can carry a barrel-button transition, and phase 5 ends pen
            // proximity, so neither phase alone makes an event safe to discard.
            queue.removeIf { it.coalescibleMotion }
            if (queue.offer(queuedEvent)) return
            if (!queuedEvent.coalescibleMotion) {
                // Reconnect instead of dropping a contact edge that could leave the
                // host with a stuck pointer or barrel button.
                Log.e("SecondScreen", "Input queue saturated; reconnecting to release host input state")
                close()
                val sender = this
                mainHandler.post {
                    if (running.get() && inputSender === sender) {
                        stopSession("Input queue saturated · reconnecting")
                        scheduleReconnect()
                    }
                }
            }
        }

        @Synchronized
        override fun close() {
            if (!stopped.compareAndSet(false, true)) return
            queue.clear()
            // Closing outside outputLock interrupts a writer blocked on the socket.
            // The host releases any active pointer and barrel buttons on disconnect.
            try { socket?.close() } catch (_: Exception) {}
        }
    }

    private data class ClockSample(val rttNs: Long, val offsetNs: Long, val receivedAtNs: Long)

    private inner class ClockProbe(private val endpoint: HostEndpoint) : Closeable {
        val hostClockOffsetNs = AtomicLong(Long.MIN_VALUE)
        @Volatile private var socket: SSLSocket? = null
        @Volatile private var output: java.io.OutputStream? = null
        private val stopped = AtomicBoolean(false)
        private val sequence = AtomicLong(0)
        private val outputLock = Any()
        private val samples = java.util.ArrayDeque<ClockSample>()

        fun requestKeyframe() {
            val stream = output ?: return
            try {
                synchronized(outputLock) {
                    if (!stopped.get()) {
                        Protocol.writePacket(
                            stream,
                            Protocol.REQUEST_KEYFRAME,
                            sequence.getAndIncrement(),
                            System.nanoTime(),
                        )
                    }
                }
            } catch (error: Exception) {
                Log.w("SecondScreen", "Could not request an H.264 keyframe", error)
            }
        }

        fun run() {
            try {
                val connected = SecureHostConnection.connect(this@MainActivity, endpoint.host, endpoint.clockPort)
                socket = connected
                if (stopped.get()) {
                    connected.close()
                    return
                }
                // Clock/control traffic is expected at least once per second. A bounded
                // read timeout makes a silent network loss invalidate latency estimates
                // instead of leaving them pinned to an old clock offset indefinitely.
                connected.soTimeout = 5_000
                val input = connected.inputStream
                val output = connected.outputStream
                this.output = output
                while (!stopped.get()) {
                    val sentAt = System.nanoTime()
                    val pingSequence = synchronized(outputLock) {
                        if (stopped.get()) return
                        sequence.getAndIncrement().also { sequenceNumber ->
                            Protocol.writePacket(output, Protocol.PING, sequenceNumber, sentAt)
                        }
                    }
                    val reply = Protocol.readPacket(input)
                    if (reply.type != Protocol.PONG || reply.payload.size != 24 || reply.sequence != pingSequence) {
                        throw IllegalStateException("Invalid clock response")
                    }
                    val receivedAt = System.nanoTime()
                    val payload = ByteBuffer.wrap(reply.payload).order(ByteOrder.BIG_ENDIAN)
                    val echoedAt = payload.long
                    val hostReceivedAt = payload.long
                    val hostSentAt = payload.long
                    if (echoedAt != sentAt) throw IllegalStateException("Clock response did not match the ping timestamp")
                    val rtt = (receivedAt - echoedAt) - (hostSentAt - hostReceivedAt)
                    if (rtt >= 0) {
                        val offsetNs = ((hostReceivedAt - echoedAt) + (hostSentAt - receivedAt)) / 2
                        val cutoffNs = receivedAt - 5_000_000_000L
                        while (samples.peekFirst()?.receivedAtNs?.let { it < cutoffNs } == true) {
                            samples.removeFirst()
                        }
                        samples.addLast(ClockSample(rtt, offsetNs, receivedAt))
                        while (samples.size > 8) samples.removeFirst()
                        val best = samples.minByOrNull { it.rttNs }
                        if (best != null) {
                            hostClockOffsetNs.set(best.offsetNs)
                            latestRttMs.set(best.rttNs / 1_000_000L)
                            Log.i("SecondScreen", "Clock sample t0=$echoedAt t1=$hostReceivedAt t2=$hostSentAt t3=$receivedAt offset=${best.offsetNs} rtt=${best.rttNs}")
                        }
                    }
                    Thread.sleep(1_000)
                }
            } catch (error: PairingRequiredException) {
                requestPairing(error)
            } catch (error: HostBusyException) {
                showHostBusy()
            } catch (error: Exception) {
                samples.clear()
                hostClockOffsetNs.set(Long.MIN_VALUE)
                latestRttMs.set(-1)
                if (!stopped.get()) {
                    Log.w("SecondScreen", "Clock/control connection lost", error)
                    mainHandler.post {
                        if (running.get()) {
                            stopSession("Clock sync lost · reconnecting")
                            scheduleReconnect()
                        }
                    }
                }
            }
        }

        override fun close() {
            if (!stopped.compareAndSet(false, true)) return
            // Do not wait for outputLock: a blocked ping/keyframe write must not
            // prevent session teardown from closing its socket.
            try { socket?.close() } catch (_: Exception) {}
        }
    }
}

