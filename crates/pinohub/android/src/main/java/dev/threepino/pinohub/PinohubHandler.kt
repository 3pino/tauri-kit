package dev.threepino.pinohub

import android.content.Context

/**
 * The app's side of pinohub's messages. Name the class in the app's manifest
 * (`<meta-data android:name="dev.threepino.pinohub.handler" android:value="com.example.MyHandler" />`);
 * it needs a constructor without arguments.
 *
 * Both are called from [PushReceiver] on a background thread, with about ten seconds before Android
 * stops the process: show the notification here and fetch anything big afterwards (a service).
 * The app may not be running: the process was just started for this call.
 */
interface PinohubHandler {
    /** A message from the server for this app. Pinohub already checked this app is the one meant. */
    fun onPush(context: Context, push: Push)

    /** The server (or the login on it) changed. Read the new one with [PinohubLink.server]. */
    fun onServerChanged(context: Context, server: Server) {}
}
