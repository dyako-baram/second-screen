package dev.secondscreen.client

import android.content.Context
import android.content.res.ColorStateList
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.view.Gravity
import android.view.SurfaceView
import android.view.View
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import java.util.Locale
import kotlin.math.min

/** Presentation-only tablet UI. The Activity retains the stream surface and all input listeners. */
internal class TabletUi(
    context: Context,
    onConnectionToggle: () -> Unit,
    onOrientationToggle: () -> Unit,
    onResetView: () -> Unit,
) {
    val rootView = FrameLayout(context).apply {
        setBackgroundColor(context.getColor(R.color.screen_background))
        clipChildren = false
        clipToPadding = false
    }
    val surfaceView = SurfaceView(context)
    val connectButton: TextView
    val orientationButton: TextView

    private val connectionText: TextView
    private val stateBadge: TextView
    private val centerCard: LinearLayout
    private val centerTitle: TextView
    private val centerMessage: TextView
    private val metricsRow: LinearLayout
    private val detailsButton: TextView
    private val detailsText: TextView
    private val metricValues: List<TextView>
    private val metricLabels: List<TextView>
    private var metricsExpanded = false
    private var streaming = false

    init {
        rootView.addView(
            surfaceView,
            FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT),
        )

        val header = LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        val brandMark = TextView(context).apply {
            text = "S"
            textSize = 18f
            typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
            gravity = Gravity.CENTER
            setTextColor(context.getColor(R.color.screen_accent_dark))
            background = GradientDrawable(
                GradientDrawable.Orientation.TL_BR,
                intArrayOf(context.getColor(R.color.screen_accent), context.getColor(R.color.screen_blue)),
            ).apply { cornerRadius = dp(context, 12).toFloat() }
        }
        header.addView(brandMark, LinearLayout.LayoutParams(dp(context, 38), dp(context, 38)))

        val brandText = LinearLayout(context).apply { orientation = LinearLayout.VERTICAL }
        val brandTitle = TextView(context).apply {
            text = context.getString(R.string.ui_brand)
            textSize = 11f
            letterSpacing = 0.12f
            typeface = Typeface.create("sans-serif-medium", Typeface.BOLD)
            setTextColor(context.getColor(R.color.screen_text_secondary))
        }
        connectionText = TextView(context).apply {
            text = context.getString(R.string.ui_waiting_title)
            textSize = 14f
            maxLines = 1
            ellipsize = android.text.TextUtils.TruncateAt.END
            typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
            setTextColor(context.getColor(R.color.screen_text_primary))
        }
        brandText.addView(brandTitle)
        brandText.addView(connectionText)
        header.addView(
            brandText,
            LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                marginStart = dp(context, 11)
                marginEnd = dp(context, 8)
            },
        )

        stateBadge = TextView(context).apply {
            text = context.getString(R.string.ui_state_searching)
            textSize = 9f
            letterSpacing = 0.08f
            typeface = Typeface.create("sans-serif-medium", Typeface.BOLD)
            gravity = Gravity.CENTER
            setPadding(dp(context, 9), dp(context, 7), dp(context, 9), dp(context, 7))
            setTextColor(context.getColor(R.color.screen_blue))
            background = roundedBackground(context.getColor(R.color.screen_surface_raised), dp(context, 12))
        }
        header.addView(
            stateBadge,
            LinearLayout.LayoutParams(LinearLayout.LayoutParams.WRAP_CONTENT, dp(context, 30)).apply {
                marginEnd = dp(context, 8)
            },
        )

        connectButton = controlButton(
            context,
            context.getString(R.string.action_connect).uppercase(Locale.ROOT),
            minWidth = 66,
            prominent = true,
            description = context.getString(R.string.action_connect),
            onClick = onConnectionToggle,
        )
        orientationButton = controlButton(
            context,
            context.getString(R.string.action_lock_orientation).uppercase(Locale.ROOT),
            minWidth = 58,
            prominent = false,
            description = context.getString(R.string.action_lock_orientation),
            onClick = onOrientationToggle,
        )
        val resetButton = controlButton(
            context,
            context.getString(R.string.action_reset_view).uppercase(Locale.ROOT),
            minWidth = 58,
            prominent = false,
            description = context.getString(R.string.action_reset_view),
            onClick = onResetView,
        )
        detailsButton = controlButton(
            context,
            context.getString(R.string.action_metrics_details).uppercase(Locale.ROOT),
            minWidth = 66,
            prominent = false,
            description = context.getString(R.string.action_metrics_details),
            onClick = ::toggleMetricsDetails,
        )
        val actions = LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        listOf(connectButton, orientationButton, resetButton, detailsButton).forEachIndexed { index, button ->
            actions.addView(
                button,
                LinearLayout.LayoutParams(LinearLayout.LayoutParams.WRAP_CONTENT, dp(context, 48)).apply {
                    if (index > 0) marginStart = dp(context, 5)
                },
            )
        }
        header.addView(actions)

        val panel = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(context, 13), dp(context, 11), dp(context, 13), dp(context, 12))
            background = roundedBackground(
                context.getColor(R.color.screen_surface),
                dp(context, 18),
                context.getColor(R.color.screen_outline),
            )
            elevation = dp(context, 12).toFloat()
        }
        panel.addView(header, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, dp(context, 44)))

        metricsRow = LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            visibility = View.GONE
        }
        val valueViews = mutableListOf<TextView>()
        val labelViews = mutableListOf<TextView>()
        val metricSpecs = listOf(
            context.getString(R.string.ui_metric_fps),
            context.getString(R.string.ui_metric_refresh),
            context.getString(R.string.ui_metric_bitrate),
            context.getString(R.string.ui_metric_delay),
        )
        metricSpecs.forEachIndexed { index, label ->
            val tile = LinearLayout(context).apply {
                orientation = LinearLayout.VERTICAL
                gravity = Gravity.CENTER_VERTICAL
                setPadding(dp(context, 10), dp(context, 6), dp(context, 8), dp(context, 5))
                background = roundedBackground(context.getColor(R.color.screen_surface_soft), dp(context, 12))
            }
            val value = TextView(context).apply {
                text = "—"
                textSize = 17f
                typeface = Typeface.create("sans-serif-medium", Typeface.BOLD)
                setTextColor(context.getColor(R.color.screen_text_primary))
                maxLines = 1
            }
            val unit = TextView(context).apply {
                text = label
                textSize = 8f
                letterSpacing = 0.12f
                typeface = Typeface.create("sans-serif-medium", Typeface.BOLD)
                setTextColor(context.getColor(R.color.screen_text_muted))
                maxLines = 1
            }
            tile.addView(value)
            tile.addView(unit)
            metricsRow.addView(
                tile,
                LinearLayout.LayoutParams(0, dp(context, 52), 1f).apply {
                    if (index > 0) marginStart = dp(context, 6)
                },
            )
            valueViews.add(value)
            labelViews.add(unit)
        }
        metricValues = valueViews
        metricLabels = labelViews
        panel.addView(
            metricsRow,
            LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, dp(context, 52)).apply {
                topMargin = dp(context, 9)
            },
        )

        detailsText = TextView(context).apply {
            textSize = 11f
            setTextColor(context.getColor(R.color.screen_text_secondary))
            setLineSpacing(dp(context, 3).toFloat(), 1f)
            setPadding(dp(context, 4), dp(context, 9), dp(context, 4), dp(context, 1))
            visibility = View.GONE
        }
        panel.addView(detailsText, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT))

        rootView.addView(
            panel,
            FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.WRAP_CONTENT, Gravity.TOP or Gravity.CENTER_HORIZONTAL).apply {
                leftMargin = dp(context, 16)
                rightMargin = dp(context, 16)
                topMargin = dp(context, 14)
            },
        )
        rootView.addOnLayoutChangeListener { _, left, _, right, _, _, _, _, _ ->
            val availableWidth = (right - left - dp(context, 32)).coerceAtLeast(dp(context, 280))
            val panelParams = panel.layoutParams as FrameLayout.LayoutParams
            val desiredPanelWidth = min(dp(context, 720), availableWidth)
            if (panelParams.width != desiredPanelWidth) {
                panelParams.width = desiredPanelWidth
                panel.layoutParams = panelParams
            }
            val compactControls = desiredPanelWidth < dp(context, 680)
            if (compactControls && actions.parent === header) {
                header.removeView(actions)
                panel.addView(actions, 1)
            } else if (!compactControls && actions.parent === panel) {
                panel.removeView(actions)
                header.addView(actions)
            }
            actions.layoutParams = LinearLayout.LayoutParams(
                if (compactControls) LinearLayout.LayoutParams.MATCH_PARENT else LinearLayout.LayoutParams.WRAP_CONTENT,
                dp(context, 48),
            )
            listOf(connectButton, orientationButton, resetButton, detailsButton).forEachIndexed { index, button ->
                button.setMinWidth(dp(context, if (compactControls) 50 else listOf(66, 58, 58, 66)[index]))
                button.setPadding(dp(context, if (compactControls) 4 else 9), 0, dp(context, if (compactControls) 4 else 9), 0)
                button.layoutParams = LinearLayout.LayoutParams(
                    if (compactControls) 0 else LinearLayout.LayoutParams.WRAP_CONTENT,
                    dp(context, 48),
                    if (compactControls) 1f else 0f,
                ).apply {
                    if (index > 0) marginStart = dp(context, 5)
                }
            }
        }

        centerCard = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            setPadding(dp(context, 24), dp(context, 23), dp(context, 24), dp(context, 23))
            background = roundedBackground(
                context.getColor(R.color.screen_surface),
                dp(context, 22),
                context.getColor(R.color.screen_outline),
            )
            elevation = dp(context, 8).toFloat()
        }
        val centerMark = TextView(context).apply {
            text = "S"
            textSize = 24f
            typeface = Typeface.create("sans-serif-medium", Typeface.BOLD)
            gravity = Gravity.CENTER
            setTextColor(context.getColor(R.color.screen_accent_dark))
            background = GradientDrawable(
                GradientDrawable.Orientation.TL_BR,
                intArrayOf(context.getColor(R.color.screen_accent), context.getColor(R.color.screen_blue)),
            ).apply { cornerRadius = dp(context, 18).toFloat() }
        }
        centerCard.addView(centerMark, LinearLayout.LayoutParams(dp(context, 58), dp(context, 58)).apply {
            bottomMargin = dp(context, 16)
        })
        val eyebrow = TextView(context).apply {
            text = context.getString(R.string.ui_center_eyebrow)
            textSize = 9f
            letterSpacing = 0.18f
            typeface = Typeface.create("sans-serif-medium", Typeface.BOLD)
            setTextColor(context.getColor(R.color.screen_accent))
            gravity = Gravity.CENTER
        }
        centerCard.addView(eyebrow)
        centerTitle = TextView(context).apply {
            text = context.getString(R.string.ui_waiting_title)
            textSize = 20f
            typeface = Typeface.create("sans-serif-medium", Typeface.BOLD)
            setTextColor(context.getColor(R.color.screen_text_primary))
            gravity = Gravity.CENTER
            setPadding(0, dp(context, 7), 0, dp(context, 7))
        }
        centerCard.addView(centerTitle)
        centerMessage = TextView(context).apply {
            text = context.getString(R.string.ui_waiting_message)
            textSize = 13f
            setTextColor(context.getColor(R.color.screen_text_secondary))
            gravity = Gravity.CENTER
            maxLines = 4
            setLineSpacing(dp(context, 3).toFloat(), 1f)
        }
        centerCard.addView(centerMessage)
        rootView.addView(
            centerCard,
            FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.WRAP_CONTENT, Gravity.CENTER).apply {
                leftMargin = dp(context, 28)
                rightMargin = dp(context, 28)
            },
        )
        rootView.addOnLayoutChangeListener { _, left, _, right, _, _, _, _, _ ->
            val availableWidth = (right - left - dp(context, 56)).coerceAtLeast(dp(context, 260))
            val cardParams = centerCard.layoutParams as FrameLayout.LayoutParams
            val desiredCardWidth = min(dp(context, 400), availableWidth)
            if (cardParams.width != desiredCardWidth) {
                cardParams.width = desiredCardWidth
                centerCard.layoutParams = cardParams
            }
        }
    }

    fun setConnectionStatus(message: String) {
        val state = message.lowercase(Locale.ROOT)
        val presentation = when {
            state.startsWith("connected") -> ConnectionPresentation(
                contextString(R.string.ui_state_live),
                contextString(R.string.ui_waiting_title),
                message,
                contextColor(R.color.screen_accent),
            )
            state.contains("connecting") || state.contains("host found") || state.contains("waiting for display surface") -> ConnectionPresentation(
                contextString(R.string.ui_state_connecting),
                contextString(R.string.ui_connecting_title),
                contextString(R.string.ui_connecting_message),
                contextColor(R.color.screen_blue),
            )
            state.contains("reconnect") || state.contains("connection lost") || state.contains("input connection lost") -> ConnectionPresentation(
                contextString(R.string.ui_state_retrying),
                contextString(R.string.ui_retrying_title),
                contextString(R.string.ui_retrying_message),
                contextColor(R.color.screen_warning),
            )
            state.contains("busy") || state.contains("unavailable") || state.contains("failed") || state.contains("error") -> ConnectionPresentation(
                contextString(R.string.ui_state_attention),
                contextString(R.string.ui_attention_title),
                contextString(R.string.ui_attention_message),
                contextColor(R.color.screen_danger),
            )
            state.contains("search") || state.contains("ready") || state.contains("paused") || state.contains("left the network") || state.contains("disconnected") -> ConnectionPresentation(
                contextString(R.string.ui_state_searching),
                contextString(R.string.ui_waiting_title),
                contextString(R.string.ui_waiting_message),
                contextColor(R.color.screen_blue),
            )
            else -> ConnectionPresentation(
                contextString(R.string.ui_state_ready),
                contextString(R.string.ui_waiting_title),
                message,
                contextColor(R.color.screen_blue),
            )
        }
        connectionText.text = presentation.subtitle
        stateBadge.text = presentation.badge
        stateBadge.setTextColor(presentation.accent)
        stateBadge.background = roundedBackground(contextColor(R.color.screen_surface_raised), dpValue(12))
        centerTitle.text = presentation.title
        centerMessage.text = presentation.body
        centerTitle.setTextColor(if (presentation.badge == contextString(R.string.ui_state_attention)) {
            contextColor(R.color.screen_warning)
        } else {
            contextColor(R.color.screen_text_primary)
        })
    }

    fun setRunning(running: Boolean) {
        connectButton.text = contextString(if (running) R.string.action_disconnect else R.string.action_connect).uppercase(Locale.ROOT)
        connectButton.contentDescription = contextString(if (running) R.string.action_disconnect else R.string.action_connect)
        setButtonStyle(connectButton, prominent = !running)
    }

    fun setOrientationLocked(locked: Boolean, systemManagedDescription: String? = null) {
        orientationButton.text = contextString(if (locked) R.string.action_unlock_orientation else R.string.action_lock_orientation).uppercase(Locale.ROOT)
        orientationButton.contentDescription = systemManagedDescription
            ?: contextString(if (locked) R.string.action_unlock_orientation else R.string.action_lock_orientation)
        setButtonStyle(orientationButton, prominent = locked)
    }

    fun setStreaming(active: Boolean) {
        streaming = active
        centerCard.visibility = if (active) View.GONE else View.VISIBLE
        metricsRow.visibility = if (active) View.VISIBLE else View.GONE
        detailsButton.visibility = if (active) View.VISIBLE else View.GONE
        detailsText.visibility = if (active && metricsExpanded) View.VISIBLE else View.GONE
    }

    fun updateMetrics(
        renderedFps: Int,
        receivedFps: Int,
        refreshRate: Int,
        bitrateMbps: Double,
        delay: String,
        details: String,
    ) {
        metricValues[0].text = renderedFps.takeIf { streaming }?.toString() ?: "—"
        metricValues[1].text = refreshRate.takeIf { streaming && it > 0 }?.toString() ?: "—"
        metricValues[2].text = if (streaming) String.format(Locale.ROOT, "%.1f", bitrateMbps) else "—"
        metricValues[3].text = if (streaming && delay != "—") "$delay ms" else "—"
        metricLabels[0].text = contextString(R.string.ui_metric_fps)
        detailsText.text = details
        detailsText.contentDescription = details
        if (streaming && receivedFps == 0) {
            metricValues[0].contentDescription = "Waiting for rendered frames"
        } else {
            metricValues[0].contentDescription = "$renderedFps rendered frames per second"
        }
    }

    private fun toggleMetricsDetails() {
        metricsExpanded = !metricsExpanded
        detailsText.visibility = if (streaming && metricsExpanded) View.VISIBLE else View.GONE
        detailsButton.text = contextString(
            if (metricsExpanded) R.string.action_metrics_hide else R.string.action_metrics_details,
        ).uppercase(Locale.ROOT)
        detailsButton.contentDescription = contextString(
            if (metricsExpanded) R.string.action_metrics_hide else R.string.action_metrics_details,
        )
    }

    private fun controlButton(
        context: Context,
        label: String,
        minWidth: Int,
        prominent: Boolean,
        description: String,
        onClick: () -> Unit,
    ): TextView = TextView(context).apply {
        text = label
        contentDescription = description
        textSize = 9f
        letterSpacing = 0.06f
        typeface = Typeface.create("sans-serif-medium", Typeface.BOLD)
        gravity = Gravity.CENTER
        setMinWidth(dp(context, minWidth))
        setMinHeight(dp(context, 48))
        setPadding(dp(context, 9), 0, dp(context, 9), 0)
        isClickable = true
        isFocusable = true
        setOnClickListener { onClick() }
        setButtonStyle(this, prominent)
    }

    private fun setButtonStyle(button: TextView, prominent: Boolean) {
        val accent = contextColor(R.color.screen_accent)
        button.setTextColor(if (prominent) contextColor(R.color.screen_accent_dark) else contextColor(R.color.screen_text_primary))
        button.background = RippleDrawable(
            ColorStateList.valueOf(Color.argb(64, 255, 255, 255)),
            roundedBackground(
                if (prominent) accent else contextColor(R.color.screen_surface_raised),
                dpValue(12),
            ),
            null,
        )
    }

    private fun roundedBackground(color: Int, radiusPx: Int, strokeColor: Int? = null): GradientDrawable =
        GradientDrawable().apply {
            setColor(color)
            cornerRadius = radiusPx.toFloat()
            strokeColor?.let { setStroke(dpValue(1), it) }
        }

    private fun contextString(resource: Int): String = rootView.context.getString(resource)
    private fun contextColor(resource: Int): Int = rootView.context.getColor(resource)
    private fun dpValue(value: Int): Int = dp(rootView.context, value)

    private fun dp(context: Context, value: Int): Int =
        (value * context.resources.displayMetrics.density + 0.5f).toInt()

    private data class ConnectionPresentation(
        val badge: String,
        val title: String,
        val subtitle: String,
        val accent: Int,
        val body: String = subtitle,
    )
}
