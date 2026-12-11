package dev.pooltime.core

import app.cash.sqldelight.db.SqlDriver
import app.cash.sqldelight.driver.native.inMemoryDriver
import dev.pooltime.core.db.PooltimeDb

actual fun testDriver(): SqlDriver = inMemoryDriver(PooltimeDb.Schema)
