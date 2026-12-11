package dev.rune

import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.text.TextUtils
import android.view.KeyEvent
import android.view.inputmethod.CompletionInfo
import android.view.inputmethod.CorrectionInfo
import android.view.inputmethod.ExtractedText
import android.view.inputmethod.ExtractedTextRequest
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputContentInfo
import android.view.inputmethod.SurroundingText

/**
 * [InputConnection] bridging Android soft keyboards (IME) to [RuneView].
 *
 * Implements [InputConnection] directly instead of subclassing `BaseInputConnection` in dummy
 * mode (`fullEditor = false`): dummy mode causes keyboards like Gboard to disable composing
 * spans and drop API 33+/34+ text-attribute and `replaceText` calls that bypass the 2-arg
 * overrides. Rune's Rust TextEdit remains the sole source of truth while text queries read from
 * the focused paragraph window in UTF-16 offsets that never split a surrogate pair, and edits
 * forward synchronously on the UI thread in event order.
 */
internal class RuneInputConnection(
    private val view: RuneView,
) : InputConnection {

    private var batchDepth: Int = 0

    override fun beginBatchEdit(): Boolean {
        batchDepth += 1
        return true
    }

    override fun endBatchEdit(): Boolean {
        if (batchDepth > 0) {
            batchDepth -= 1
        }
        return batchDepth > 0
    }

    override fun getTextBeforeCursor(n: Int, flags: Int): CharSequence? {
        if (n < 0) return null
        return view.onImeGetTextBeforeCursor(n) ?: ""
    }

    override fun getTextAfterCursor(n: Int, flags: Int): CharSequence? {
        if (n < 0) return null
        return view.onImeGetTextAfterCursor(n) ?: ""
    }

    override fun getSelectedText(flags: Int): CharSequence? {
        return view.onImeGetSelectedText()
    }

    override fun getExtractedText(request: ExtractedTextRequest?, flags: Int): ExtractedText? {
        val text = view.onImeGetWindowText() ?: return null
        val sel = view.onImeGetSelection() ?: return null
        if (sel.size < 2) return null
        return ExtractedText().apply {
            this.text = text
            startOffset = 0
            partialStartOffset = -1
            partialEndOffset = -1
            selectionStart = sel[0]
            selectionEnd = sel[1]
        }
    }

    override fun getSurroundingText(
        beforeLength: Int,
        afterLength: Int,
        flags: Int,
    ): SurroundingText? {
        if (Build.VERSION.SDK_INT < 31) return null
        if (beforeLength < 0 || afterLength < 0) return null
        val before = view.onImeGetTextBeforeCursor(beforeLength) ?: return null
        val selected = view.onImeGetSelectedText() ?: ""
        val after = view.onImeGetTextAfterCursor(afterLength) ?: return null
        val sel = view.onImeGetSelection()
        val offset = if (sel != null && sel.isNotEmpty() && sel[0] >= before.length) {
            sel[0] - before.length
        } else {
            -1
        }
        return SurroundingText(
            before + selected + after,
            before.length,
            before.length + selected.length,
            offset,
        )
    }

    override fun getCursorCapsMode(reqModes: Int): Int {
        if (reqModes == 0) return 0
        val text = view.onImeGetWindowText() ?: return 0
        val sel = view.onImeGetSelection() ?: return 0
        if (sel.size < 2) return 0
        val offset = minOf(sel[0], sel[1]).coerceIn(0, text.length)
        return TextUtils.getCapsMode(text, offset, reqModes)
    }

    override fun commitText(text: CharSequence?, newCursorPosition: Int): Boolean {
        view.onImeCommitText(text?.toString() ?: "")
        return true
    }

    override fun setComposingText(text: CharSequence?, newCursorPosition: Int): Boolean {
        view.onImeSetComposingText(text?.toString() ?: "", newCursorPosition)
        return true
    }

    override fun setComposingRegion(start: Int, end: Int): Boolean {
        view.onImeSetComposingRegion(start, end)
        return true
    }

    override fun finishComposingText(): Boolean {
        view.onImeFinishComposingText()
        return true
    }

    override fun setSelection(start: Int, end: Int): Boolean {
        view.onImeSetSelection(start, end)
        return true
    }

    override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
        view.onImeDeleteSurroundingText(beforeLength, afterLength)
        return true
    }

    override fun deleteSurroundingTextInCodePoints(beforeLength: Int, afterLength: Int): Boolean {
        view.onImeDeleteSurroundingTextInCodePoints(beforeLength, afterLength)
        return true
    }

    override fun sendKeyEvent(event: KeyEvent): Boolean {
        return view.onImeKeyEvent(event)
    }

    override fun performEditorAction(editorAction: Int): Boolean {
        return view.onImeEditorAction(editorAction)
    }

    /**
     * Android IMEs commit the replacement text themselves immediately after calling
     * [commitCorrection]; this callback only asks the editor to flash/highlight the change, so
     * inserting text here would duplicate the committed word.
     */
    override fun commitCorrection(correctionInfo: CorrectionInfo?): Boolean = true

    override fun commitCompletion(text: CompletionInfo?): Boolean {
        val label = text?.text?.toString() ?: return false
        view.onImeCommitText(label)
        return true
    }

    override fun clearMetaKeyStates(states: Int): Boolean = true

    override fun performContextMenuAction(id: Int): Boolean = false

    override fun performPrivateCommand(action: String?, data: Bundle?): Boolean = false

    override fun commitContent(
        inputContentInfo: InputContentInfo,
        flags: Int,
        opts: Bundle?,
    ): Boolean {
        return view.onImeCommitContent(inputContentInfo, flags)
    }

    /** Rune reports selection updates via `InputMethodManager.updateSelection`. */
    override fun requestCursorUpdates(cursorUpdateMode: Int): Boolean = false

    override fun getHandler(): Handler? = view.handler

    override fun reportFullscreenMode(enabled: Boolean): Boolean = false

    override fun closeConnection() {
        batchDepth = 0
    }
}
