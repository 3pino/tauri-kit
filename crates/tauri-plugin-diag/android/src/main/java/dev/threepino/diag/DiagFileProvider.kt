package dev.threepino.diag

import androidx.core.content.FileProvider

/** Dedicated FileProvider subclass so `tauri-plugin-diag` never collides with app providers. */
class DiagFileProvider : FileProvider()
