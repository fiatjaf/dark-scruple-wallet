package cash.scruple.dark.wallet

import android.os.Build
import android.os.Bundle
import android.view.WindowManager
import dev.rune.RuneActivity

/** Rune does not see the keyboard before Android 11, so make it part of the insets. */
class WalletActivity : RuneActivity() {
    @Suppress("DEPRECATION")
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (Build.VERSION.SDK_INT < 30) {
            window.setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE)
        }
    }
}
