package dev.pooltime.core

import app.cash.sqldelight.db.SqlDriver

/** A fresh in-memory database with the app's schema. */
expect fun testDriver(): SqlDriver
