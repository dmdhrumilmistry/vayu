package io.github.dmdhrumilmistry.vayu

import android.app.Activity
import android.os.Environment
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSArray
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin

@InvokeArg
class StatusArgs {
  var active: Int = 0
  var title: String = ""
  var text: String = ""
  var percent: Int = -1
}

@InvokeArg
class FinishedArgs {
  var name: String = ""
}

/** What the download list needs from the device: storage and notifications. */
@TauriPlugin
class DevicePlugin(private val activity: Activity) : Plugin(activity) {
  /**
   * The folders downloads can go to: the shared Downloads folder, the app's
   * own folder, and both of those on each memory card that is in.
   */
  @Command
  fun locations(invoke: Invoke) {
    val result = JSObject()
    val cards = JSArray()
    val shared = Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS)
    result.put("downloads", shared.absolutePath)
    val own = activity.applicationContext.getExternalFilesDirs(Environment.DIRECTORY_DOWNLOADS)
    own.forEachIndexed { index, dir ->
      if (dir == null) return@forEachIndexed
      val path = dir.absolutePath
      if (index == 0) {
        result.put("app", path)
        return@forEachIndexed
      }
      if (Environment.getExternalStorageState(dir) != Environment.MEDIA_MOUNTED) {
        return@forEachIndexed
      }
      // The card's root is the part before the app's own folder on it.
      val at = path.indexOf("/Android/data/")
      if (at <= 0) return@forEachIndexed
      val card = JSObject()
      card.put("root", path.substring(0, at))
      card.put("app", path)
      cards.put(card)
    }
    result.put("cards", cards)
    invoke.resolve(result)
  }

  /** Shows, updates or removes the notification that keeps downloads running. */
  @Command
  fun background(invoke: Invoke) {
    val args = invoke.parseArgs(StatusArgs::class.java)
    DownloadService.update(
      activity.applicationContext, args.active, args.title, args.text, args.percent
    )
    invoke.resolve()
  }

  /** Tells the user that a download is complete. */
  @Command
  fun finished(invoke: Invoke) {
    val args = invoke.parseArgs(FinishedArgs::class.java)
    DownloadService.announce(activity.applicationContext, args.name)
    invoke.resolve()
  }
}
