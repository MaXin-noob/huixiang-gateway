package web

import tsproto.Command
import tsproto.Commands
import tsproto.FileTransfer
import java.io.InputStream
import java.net.InetAddress
import java.net.ServerSocket
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import kotlin.test.*

class TransferResourceTest {
    @Test fun disconnectedUploadClosesOwnSocketAndBodyAndReleasesSlot() {
        val addr=InetAddress.getByName("127.0.0.1")
        val server=ServerSocket(0,1,addr)
        val pool=Executors.newFixedThreadPool(2)
        val reading=CountDownLatch(1)
        val bodyClosed=CountDownLatch(1)
        val peerClosed=CountDownLatch(1)
        val body=object:InputStream(){
            override fun read():Int { reading.countDown();check(bodyClosed.await(5,TimeUnit.SECONDS));return -1 }
            override fun close(){bodyClosed.countDown()}
        }
        lateinit var transfer:FileTransfer
        transfer=FileTransfer({raw->
            val cmd=Commands.parse(raw)
            if(cmd.name=="ftinitupload"){
                transfer.onCommand(Command("notifystartupload", listOf(mapOf(
                    "clientftfid" to cmd["clientftfid"]!!,"serverftfid" to "1","port" to server.localPort.toString(),"ftkey" to "key"
                ))))
            }
        },{addr})
        try {
            val peer=pool.submit{
                server.accept().use {sock ->
                    sock.soTimeout=5000
                    assertContentEquals("key".toByteArray(),sock.getInputStream().readNBytes(3))
                    assertEquals(-1,sock.getInputStream().read())
                    peerClosed.countDown()
                }
            }
            val uploading=pool.submit<Boolean>{
                try {transfer.upload(1,"/fixture",body,10L);false}
                catch(e:FileTransfer.Cancelled){e.disconnected}
            }
            assertTrue(reading.await(3,TimeUnit.SECONDS))
            assertEquals(1,transfer.activeTransferCount())
            transfer.onDisconnected();transfer.onDisconnected()
            assertTrue(uploading.get(3,TimeUnit.SECONDS))
            assertTrue(peerClosed.await(3,TimeUnit.SECONDS))
            peer.get(3,TimeUnit.SECONDS)
            assertEquals(0,transfer.activeTransferCount())
            assertEquals(4,transfer.availableSlots())
            assertEquals(0,transfer.pendingWaiters())
        } finally {transfer.onDisconnected();body.close();server.close();pool.shutdownNow()}
    }
}

