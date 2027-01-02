package web

import io.ktor.websocket.Frame
import io.ktor.websocket.readBytes
import io.ktor.websocket.readText
import kotlinx.coroutines.runBlocking
import java.util.concurrent.TimeUnit
import web.websocket.OutboundQueue
import kotlin.test.*

class OutboundQueueTest {
    private fun speech(id:Int,sequence:Int)=byteArrayOf(2,4,(id ushr 8).toByte(),id.toByte(),sequence.toByte())
    private fun stop(id:Int)=speech(id,0).copyOf(4)
    private fun id(frame:ByteArray)=((frame[2].toInt() and 255) shl 8) or (frame[3].toInt() and 255)

    @Test fun perSpeakerLimitKeepsRecentFramesAndStopOrder() = runBlocking {
        var clock=0L
        val q=OutboundQueue(clock={clock})
        val who=0xABC
        repeat(6){q.binary(speech(who,it))}
        q.binary(stop(who))
        q.binary(speech(99,7))
        q.binary(speech(who,6))
        assertEquals(7,q.stats().ordinary)
        assertEquals(1L,q.stats().capacityDrops)
        val frames=(1..8).map{(q.take() as Frame.Binary).readBytes()}
        assertEquals(listOf(1,2,3,4,5),frames.take(5).map{it[4].toInt()})
        assertContentEquals(stop(who),frames[5])
        assertEquals(99,id(frames[6]))
        assertEquals(6,frames[7][4].toInt())
        q.close()
    }

    @Test fun globalVoiceCapAndNormalOrdering() = runBlocking {
        val q=OutboundQueue(clock={0L})
        q.text("before")
        (1..65).forEach{q.binary(speech(it,1))}
        q.text("after")
        assertEquals(64,q.stats().ordinary)
        assertEquals(1L,q.stats().capacityDrops)
        assertEquals("before",(q.take() as Frame.Text).readText())
        assertEquals((2..65).toList(),(1..64).map{id((q.take() as Frame.Binary).readBytes())})
        assertEquals("after",(q.take() as Frame.Text).readText())
        q.close()
    }

    @Test fun expiredAudioIsPurgedOnEnqueueAndDequeueButSurvivingStopIsNot() = runBlocking {
        var now=0L
        val q=OutboundQueue(clock={now})
        q.binary(speech(1,1));q.binary(stop(1));q.text("control")
        now=TimeUnit.MILLISECONDS.toNanos(121)
        q.binary(speech(2,2))
        assertEquals(1L,q.stats().expiredDrops)
        assertContentEquals(stop(1),(q.take() as Frame.Binary).readBytes())
        assertEquals("control",(q.take() as Frame.Text).readText())
        now+=TimeUnit.MILLISECONDS.toNanos(120)
        q.text("last")
        assertEquals("last",(q.take() as Frame.Text).readText())
        assertEquals(2L,q.stats().expiredDrops)
        q.binary(speech(3,3));now+=TimeUnit.MILLISECONDS.toNanos(119)
        assertContentEquals(speech(3,3),(q.take() as Frame.Binary).readBytes())
        assertEquals(TimeUnit.MILLISECONDS.toNanos(119),q.stats().maximumOrdinarySentWaitNanos)
        q.close()
    }

    @Test fun expiryAtActualDequeueWithNoNewFrame() = runBlocking {
        var now=0L
        val q=OutboundQueue(clock={now})
        q.binary(speech(1,1));q.binary(stop(1))
        now=TimeUnit.MILLISECONDS.toNanos(121)
        assertContentEquals(stop(1),(q.take() as Frame.Binary).readBytes())
        assertEquals(1L,q.stats().expiredDrops)
        q.close()
    }
}

