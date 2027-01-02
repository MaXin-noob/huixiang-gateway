package web

import tsproto.Command
import tsproto.Commands
import tsproto.FileTransfer
import tsproto.Json
import java.net.InetAddress
import java.util.UUID
import java.util.concurrent.CountDownLatch
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import kotlin.test.*

class StaleSessionResultTest {
    private fun session(messages: LinkedBlockingQueue<Map<*, *>> = LinkedBlockingQueue()) =
        WebSession(object:WebSession.Sink {
            override fun text(json:String) { val m=Json.parse(json) as Map<*, *>; if(m["t"]=="files")messages.offer(m) }
            override fun binary(bytes:ByteArray)=Unit
        },ChannelHistory(null))

    @Test fun delayedFileListCannotOverwriteNewConnection() {
        val queue=LinkedBlockingQueue<Map<*,*>>()
        val s=session(queue)
        val started=CountDownLatch(1)
        val release=CountDownLatch(1)
        fun answer(f:FileTransfer,cmd:Command,name:String) {
            val cid=cmd["cid"]!!; val path=cmd["path"]!!
            f.onCommand(Command("notifyfilelist",listOf(mapOf("cid" to cid,"path" to path,"name" to name,"type" to "1","size" to "8"))))
            f.onCommand(Command("notifyfilelistfinished",listOf(mapOf("cid" to cid,"path" to path))))
        }
        lateinit var old:FileTransfer
        old=FileTransfer({raw -> started.countDown(); check(release.await(4,TimeUnit.SECONDS)); answer(old,Commands.parse(raw),"OLD")},{InetAddress.getLoopbackAddress()})
        lateinit var fresh:FileTransfer
        fresh=FileTransfer({raw -> answer(fresh,Commands.parse(raw),"NEW")},{InetAddress.getLoopbackAddress()})
        try {
            s.installFixtureTransfer(old)
            s.listFiles(1,"/")
            assertTrue(started.await(3,TimeUnit.SECONDS))
            s.leave();s.installFixtureTransfer(fresh);s.listFiles(1,"/")
            val current=assertNotNull(queue.poll(3,TimeUnit.SECONDS))
            assertEquals("NEW",((current["entries"] as List<*>).single() as Map<*,*>)["name"])
            release.countDown()
            val deadline=System.nanoTime()+TimeUnit.SECONDS.toNanos(3)
            while(s.lifecycle.staleResults.get()==0L && System.nanoTime()<deadline)Thread.sleep(10)
            assertTrue(s.lifecycle.staleResults.get()>0)
            assertNull(queue.poll(100,TimeUnit.MILLISECONDS))
            assertSame(fresh,s.ft)
        } finally { release.countDown();s.close() }
    }

    @Test fun oldBannerAndSameUrlRequestAreRejected() {
        val s=session()
        val a=FileTransfer({},{InetAddress.getLoopbackAddress()})
        val b=FileTransfer({},{InetAddress.getLoopbackAddress()})
        try {
            s.installFixtureTransfer(a)
            val old=s.beginBannerRequest("ts3image://A")
            s.leave();s.installFixtureTransfer(b)
            val first=s.beginBannerRequest("ts3image://B")
            val middle=s.beginBannerRequest("ts3image://C")
            val latest=s.beginBannerRequest("ts3image://B")
            assertTrue(s.commitBanner(latest,byteArrayOf(3),"image/png","latest"))
            assertFalse(s.commitBanner(old,byteArrayOf(1),"image/png","old"))
            assertFalse(s.commitBanner(first,byteArrayOf(1),"image/png","first"))
            assertFalse(s.commitBanner(middle,byteArrayOf(2),"image/png","middle"))
            assertContentEquals(byteArrayOf(3),s.banner)
            assertEquals("latest",s.currentBannerKey)
        } finally {s.close()}
    }

    @Test fun cleanupRemovesOnlyOwnedLiveRegistration() {
        val s=session()
        val room="fixture-"+UUID.randomUUID()
        val owned=LiveKit.Publisher(1,"test","uid")
        val other=LiveKit.Publisher(2,"other","uid2")
        try {
            LiveKit.add(room,owned); LiveKit.add(room,other)
            s.liveRegistration=room to owned
            s.liveRoomState.update(room)
            s.leave()
            assertNull(s.liveRoomKey())
            assertEquals(listOf(other), LiveKit.list(room))
            val newer=LiveKit.Publisher(1,"newer","uid3")
            LiveKit.add(room,newer)
            s.liveRegistration=room to owned
            s.leave()
            assertTrue(LiveKit.list(room).any{it===newer})
        } finally {s.close();LiveKit.remove(room,1);LiveKit.remove(room,2)}
    }
}

