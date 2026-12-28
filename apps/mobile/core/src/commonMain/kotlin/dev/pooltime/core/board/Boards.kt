package dev.pooltime.core.board

/**
 * What the app keeps of sessions' boards, past their screens. It is there as long as the app is
 * shown: an answer goes only while the newest board is known to ask for it.
 */
class Boards(val answers: BoardAnswers, val reader: BoardReader, val pictures: BoardPictures) {
    /** Leaving the fleet forgets all of it (what was typed and answered goes with the drafts). */
    fun clearAll() {
        answers.clearAll()
        reader.clearAll()
        pictures.clear()
    }
}
