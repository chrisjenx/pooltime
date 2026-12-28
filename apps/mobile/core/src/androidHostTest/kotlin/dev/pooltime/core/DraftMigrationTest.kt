package dev.pooltime.core

import app.cash.sqldelight.driver.jdbc.sqlite.JdbcSqliteDriver
import dev.pooltime.core.db.PooltimeDb
import dev.pooltime.core.drafts.DraftKeys
import dev.pooltime.core.drafts.DraftStore
import kotlinx.coroutines.test.runTest
import kotlin.test.Test
import kotlin.test.assertEquals

/** v4 -> v5: drafts gain their uploads, and a draft saved before keeps its text, images and cursor. */
class DraftMigrationTest {
    @Test
    fun aV4DraftLoadsAfterTheMigration() = runTest {
        val driver = JdbcSqliteDriver(JdbcSqliteDriver.IN_MEMORY)
        // The draft table as v4 left it (migrations 1-3).
        driver.execute(
            null,
            """CREATE TABLE draft (key TEXT NOT NULL PRIMARY KEY, text TEXT NOT NULL, images TEXT NOT NULL DEFAULT '[]',
               updated_at INTEGER NOT NULL, sel_start INTEGER NOT NULL DEFAULT -1, sel_end INTEGER NOT NULL DEFAULT -1)""",
            0,
        )
        driver.execute(
            null,
            """INSERT INTO draft(key, text, images, updated_at, sel_start, sel_end)
               VALUES ('session:s1', 'see [Image #1]' || char(10) || 'Uploaded .pooltime-uploads/a.mp4 (video/mp4, 1 byte)', '[{"id":1,"type":"png","data":"AA"}]', 1, 3, 3)""",
            0,
        )
        assertEquals(6L, PooltimeDb.Schema.version)
        PooltimeDb.Schema.migrate(driver, 4, 6)
        // v6: the outbox, with room for a message and its image.
        PooltimeDb(driver).outboxQueries.run {
            saveMessage("m1", "s1", 1, "{}")
            saveImage("m1", 1, "png", "AA")
            assertEquals("s1", messages().executeAsOne().session)
            assertEquals("AA", images("m1").executeAsOne().data_)
        }
        val d = DraftStore(driver, backgroundScope).load(DraftKeys.session("s1"))
        // An old upload line stays plain text.
        assertEquals("see [Image #1]\nUploaded .pooltime-uploads/a.mp4 (video/mp4, 1 byte)", d.text)
        assertEquals(listOf(1), d.images.map { it.id })
        assertEquals(3, d.selStart)
        assertEquals(emptyList(), d.files)
    }
}
