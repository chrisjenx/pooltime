package dev.pooltime.core.board

/** What the app keeps of sessions' boards, past their screens. */
class Boards(val answers: BoardAnswers, val cache: BoardCache, val pictures: BoardPictures) {
    /** Leaving the fleet forgets all of it (the typed words go with the drafts). */
    fun clearAll() {
        answers.clearAll()
        cache.clearAll()
        pictures.clear()
    }
}
