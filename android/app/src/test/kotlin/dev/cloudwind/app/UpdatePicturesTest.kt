package dev.cloudwind.app

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.unit.dp
import app.cash.paparazzi.DeviceConfig
import app.cash.paparazzi.Paparazzi
import com.android.resources.Density
import dev.cloudwind.app.ui.CwTheme
import dev.cloudwind.app.ui.SheetDragHandle
import dev.cloudwind.app.ui.UpdateCard
import dev.cloudwind.app.ui.UpdateSection
import dev.cloudwind.core.UpdateManifest
import org.junit.Rule
import org.junit.Test

/** The card of a new version in all its states. Run: ./gradlew :app:recordPaparazziDebug */
class UpdatePicturesTest {
    private val small = DeviceConfig.PIXEL_5.copy(screenWidth = 720, screenHeight = 1280, xdpi = 320, ydpi = 320, density = Density.XHIGH)

    @get:Rule
    val paparazzi = Paparazzi(deviceConfig = DeviceConfig.PIXEL_5, theme = "android:Theme.Material.Light.NoActionBar")

    private val offer = UpdateState(
        open = true,
        newer = UpdateManifest(
            1, "0.2.5",
            listOf(
                UpdateManifest.Note("Updates by themselves", "Perch tells you when something new is out and puts it in place."),
                UpdateManifest.Note("A calmer shelf", "Cards open a little faster and stay where you left them."),
                UpdateManifest.Note("A nicer goodbye", "Signing in with Google ends on a page of our own."),
            ),
        ),
    )

    /** As in the sheet, whose window is not drawn here. */
    private fun card(now: UpdateState, dark: Boolean = false, config: DeviceConfig = DeviceConfig.PIXEL_5) {
        paparazzi.unsafeUpdateConfig(deviceConfig = config)
        paparazzi.snapshot {
            CloudwindTheme(dark = dark) {
                Box(Modifier.fillMaxSize().background(CwTheme.colors.bgApp).background(Color(0x52000000)), contentAlignment = Alignment.BottomCenter) {
                    Column(
                        Modifier.padding(top = 40.dp).fillMaxWidth()
                            .background(CwTheme.colors.sheetBg, RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp)),
                        horizontalAlignment = Alignment.CenterHorizontally,
                    ) {
                        SheetDragHandle()
                        Column(
                            Modifier.fillMaxWidth().padding(start = 20.dp, end = 20.dp, top = 4.dp, bottom = 28.dp),
                            verticalArrangement = Arrangement.spacedBy(18.dp),
                        ) { UpdateCard(now, {}, {}, {}, still = true) }
                    }
                }
            }
        }
    }

    @Test fun offer_light() = card(offer)
    @Test fun offer_dark() = card(offer, dark = true)
    @Test fun download_light() = card(offer.copy(step = UpdateStep.DOWNLOAD, progress = 0.6f))
    @Test fun download_dark() = card(offer.copy(step = UpdateStep.DOWNLOAD, progress = 0.6f), dark = true)
    @Test fun allow_light() = card(offer.copy(step = UpdateStep.ALLOW))
    @Test fun problem_light() = card(offer.copy(problem = "The download stopped. Check the internet connection and try again."))
    @Test fun offer_small_large_text() = card(offer, config = small.copy(fontScale = 1.5f))

    @Test fun rows_light() = rows(false)
    @Test fun rows_dark() = rows(true)
    private fun rows(dark: Boolean) = paparazzi.snapshot {
        CloudwindTheme(dark = dark) {
            Column(Modifier.fillMaxSize().background(CwTheme.colors.bgApp).padding(16.dp, 60.dp), verticalArrangement = Arrangement.spacedBy(28.dp)) {
                for (state in listOf(offer, UpdateState(upToDate = true), UpdateState(looking = true, upToDate = true, automatic = false))) UpdateSection(state, {}, {}, {})
            }
        }
    }
}
