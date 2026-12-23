package com.otpfromphone.bluetooth

import android.app.Activity
import android.content.DialogInterface
import com.google.android.material.dialog.MaterialAlertDialogBuilder

/**
 * A dialog listing `labels` with checkboxes, all ticked at first unless [ticked] says otherwise. A toggle button reads
 * "Unselect all" while anything is ticked and "Select all" when nothing is; [positive] is disabled
 * while nothing is ticked. [onOk] gets which entries are ticked.
 */
fun checklist(
    activity: Activity,
    title: String,
    labels: List<String>,
    positive: String,
    onCancel: () -> Unit = {},
    ticked: (Int) -> Boolean = { true },
    onOk: (BooleanArray) -> Unit,
) {
    val checked = BooleanArray(labels.size, ticked)
    val dialog = MaterialAlertDialogBuilder(activity)
        .setTitle(title)
        .setMultiChoiceItems(labels.toTypedArray(), checked) { _, i, on -> checked[i] = on }
        .setNeutralButton("Unselect all", null) // listener set below, so the click doesn't close the dialog
        .setNegativeButton("Cancel") { _, _ -> onCancel() }
        .setOnCancelListener { onCancel() }
        .setPositiveButton(positive) { _, _ -> onOk(checked) }
        .show()
    val toggle = dialog.getButton(DialogInterface.BUTTON_NEUTRAL)
    val ok = dialog.getButton(DialogInterface.BUTTON_POSITIVE)
    val refresh = {
        val any = checked.any { it }
        toggle.text = if (any) "Unselect all" else "Select all"
        ok.isEnabled = any
    }
    // Ticking a box: update the toggle and the confirm button too.
    dialog.listView.setOnItemClickListener { _, _, i, _ ->
        checked[i] = dialog.listView.isItemChecked(i)
        refresh()
    }
    toggle.setOnClickListener {
        val target = checked.none { it }
        checked.indices.forEach { i ->
            checked[i] = target
            dialog.listView.setItemChecked(i, target)
        }
        refresh()
    }
    refresh()
}
