package app.vano

import android.content.SharedPreferences

internal data class Computer(
    val pin: String, val name: String, val address: String, val canWake: Boolean, val tower: Boolean
) {
    val scaleKey get() = "scale:$pin"
    val positionKey get() = "position:$pin"

    fun forget(prefs: SharedPreferences) {
        val edit = prefs.edit().remove(scaleKey).remove(positionKey)
        if (prefs.getString("last", null) == pin) edit.remove("last")
        edit.apply()
    }

    fun status(result: Int, hasRoute: Boolean): Int = when {
        address.isEmpty() -> R.string.invalid
        result == 1 -> R.string.available
        result == 2 -> R.string.busy
        !tower && !hasRoute -> R.string.home_only
        else -> R.string.error
    }

    companion object {
        fun valid(name: String, address: String, saved: List<Computer>): Boolean {
            val endpoint = if (':' in address) address else "$address:48372"
            return name != "--cpu" && name.toByteArray().size in 1..48 &&
                name.all { it.isLetterOrDigit() || it in " ._-" } &&
                saved.none { it.name.equals(name, true) || it.address == endpoint }
        }

        fun list(rows: String, last: String?): List<Computer> =
            rows.lineSequence().filter { it.isNotEmpty() }.map {
                val (pin, name, address, wake, tower) = it.split('\t')
                Computer(pin, name, address, wake.toBoolean(), tower.toBoolean())
            }.sortedByDescending { it.pin == last }.toList()
    }
}
