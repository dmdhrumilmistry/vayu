package io.github.dmdhrumilmistry.vayu

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat

/**
 * Keeps the app alive while downloads run and the window is not showing.
 *
 * The downloading itself happens in the app's native library; this service
 * only tells the system, through an ongoing notification, that the work is
 * wanted, and holds the processor and Wi-Fi awake while it lasts. It never
 * accepts connections and has nothing to do with uploading.
 */
class DownloadService : Service() {
  private var wakeLock: PowerManager.WakeLock? = null
  private var wifiLock: WifiManager.WifiLock? = null

  override fun onBind(intent: Intent?): IBinder? = null

  override fun onCreate() {
    super.onCreate()
    try {
      val power = getSystemService(Context.POWER_SERVICE) as PowerManager
      wakeLock = power.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "vayu:downloads").apply {
        setReferenceCounted(false)
        acquire()
      }
      val wifi = applicationContext.getSystemService(Context.WIFI_SERVICE) as WifiManager
      wifiLock = wifi.createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "vayu:downloads").apply {
        setReferenceCounted(false)
        acquire()
      }
    } catch (error: Exception) {
      Log.w(TAG, "could not keep the device awake", error)
    }
  }

  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    val notification = ongoing(
      this,
      intent?.getStringExtra(TITLE) ?: "",
      intent?.getStringExtra(TEXT) ?: "",
      intent?.getIntExtra(PERCENT, -1) ?: -1
    )
    try {
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
        startForeground(ONGOING_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC)
      } else {
        startForeground(ONGOING_ID, notification)
      }
      running = this
    } catch (error: Exception) {
      // The system refused, for instance because the app is in the
      // background. Downloads carry on while the app stays open.
      Log.w(TAG, "could not run in the background", error)
      stopSelf()
    }
    starting = false
    if (!wanted) stopSelf()
    return START_NOT_STICKY
  }

  /** The system's daily allowance for this kind of work has run out. */
  override fun onTimeout(startId: Int, fgsType: Int) {
    stopSelf()
  }

  /** The app was swiped away, which stops it and its downloads. */
  override fun onTaskRemoved(rootIntent: Intent?) {
    stopSelf()
  }

  override fun onDestroy() {
    running = null
    try {
      wakeLock?.release()
      wifiLock?.release()
    } catch (error: Exception) {
      Log.w(TAG, "could not release a lock", error)
    }
    super.onDestroy()
  }

  companion object {
    private const val TAG = "vayu"
    private const val ONGOING_CHANNEL = "downloads"
    private const val FINISHED_CHANNEL = "finished"
    private const val ONGOING_ID = 1
    private const val TITLE = "title"
    private const val TEXT = "text"
    private const val PERCENT = "percent"

    /** The service, once its notification is up. */
    @Volatile
    private var running: DownloadService? = null

    /** Set from asking for the service until it has come up. */
    @Volatile
    private var starting = false

    /** Whether there are downloads to keep running. */
    @Volatile
    private var wanted = false

    /** Starts, refreshes or stops the service to match the downloads. */
    @Synchronized
    fun update(context: Context, active: Int, title: String, text: String, percent: Int) {
      val intent = Intent(context, DownloadService::class.java)
      wanted = active > 0
      if (!wanted) {
        // The system ends an app that stops such a service before its
        // notification is up, so one that is still starting stops itself.
        if (!starting) context.stopService(intent)
        return
      }
      channels(context)
      if (running != null) {
        // Already up: change the notification in place. Starting the service
        // again is not allowed while the app is in the background.
        manager(context).notify(ONGOING_ID, ongoing(context, title, text, percent))
        return
      }
      if (starting) return
      intent.putExtra(TITLE, title).putExtra(TEXT, text).putExtra(PERCENT, percent)
      starting = true
      try {
        ContextCompat.startForegroundService(context, intent)
      } catch (error: Exception) {
        starting = false
        Log.w(TAG, "could not start in the background", error)
      }
    }

    /** Posts a notification that a download is complete. */
    fun announce(context: Context, name: String) {
      channels(context)
      val notification = NotificationCompat.Builder(context, FINISHED_CHANNEL)
        .setSmallIcon(R.drawable.ic_stat_download)
        .setContentTitle("Download complete")
        .setContentText(name)
        .setContentIntent(open(context))
        .setAutoCancel(true)
        .build()
      // Does nothing when the user has turned notifications off.
      manager(context).notify(name.hashCode() or 0x10000, notification)
    }

    private fun ongoing(context: Context, title: String, text: String, percent: Int): Notification {
      return NotificationCompat.Builder(context, ONGOING_CHANNEL)
        .setSmallIcon(R.drawable.ic_stat_download)
        .setContentTitle(title.ifEmpty { "Downloading" })
        .setContentText(text)
        .setProgress(100, percent.coerceIn(0, 100), percent < 0)
        .setContentIntent(open(context))
        .setOngoing(true)
        .setOnlyAlertOnce(true)
        .setCategory(NotificationCompat.CATEGORY_PROGRESS)
        .build()
    }

    /** Opens the app when a notification is tapped. */
    private fun open(context: Context): PendingIntent {
      val intent = Intent(context, MainActivity::class.java)
        .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP)
      return PendingIntent.getActivity(
        context, 0, intent, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
      )
    }

    private fun manager(context: Context): NotificationManager {
      return context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
    }

    private fun channels(context: Context) {
      if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
      val manager = manager(context)
      if (manager.getNotificationChannel(ONGOING_CHANNEL) == null) {
        manager.createNotificationChannel(
          NotificationChannel(ONGOING_CHANNEL, "Downloads in progress", NotificationManager.IMPORTANCE_LOW)
        )
      }
      if (manager.getNotificationChannel(FINISHED_CHANNEL) == null) {
        manager.createNotificationChannel(
          NotificationChannel(FINISHED_CHANNEL, "Finished downloads", NotificationManager.IMPORTANCE_DEFAULT)
        )
      }
    }
  }
}
