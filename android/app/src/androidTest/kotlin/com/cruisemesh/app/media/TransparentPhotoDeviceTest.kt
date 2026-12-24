package com.cruisemesh.app.media

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Color
import androidx.test.ext.junit.runners.AndroidJUnit4
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class TransparentPhotoDeviceTest {
    @Test
    fun transparentAreasBecomeWhiteNotBlack() {
        val clear = Bitmap.createBitmap(64, 64, Bitmap.Config.ARGB_8888)
        val jpeg = MediaCompressor.compressBitmap(clear)!!
        val sent = BitmapFactory.decodeByteArray(jpeg, 0, jpeg.size).getPixel(32, 32)
        assertTrue("sent as ${Integer.toHexString(sent)}", Color.red(sent) > 240 && Color.blue(sent) > 240)
    }
}
