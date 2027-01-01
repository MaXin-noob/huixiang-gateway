package web

import tsproto.Command
import tsproto.Commands
import tsproto.FileTransfer
import java.net.InetAddress
import java.util.concurrent.CountDownLatch
import java.util.concurrent.ExecutionException
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertTrue

class FileListConcurrencyTest {
    @Test fun sameFolderRepliesCannotCompleteAnotherQuery() {
        val pool = Executors.newFixedThreadPool(2)
        val firstBatch = CountDownLatch(1)
        val finishFirst = CountDownLatch(1)
        val secondSent = CountDownLatch(1)
        val secondThread = AtomicReference<Thread>()
        val calls = AtomicInteger()
        val sendLock = Any()
        lateinit var transfer: FileTransfer
        fun batch(name: String) = transfer.onCommand(Command("notifyfilelist", listOf(mapOf("cid" to "1", "path" to "/", "name" to name, "type" to "1", "size" to "1"))))
        fun finish() = transfer.onCommand(Command("notifyfilelistfinished", listOf(mapOf("cid" to "1", "path" to "/"))))
        transfer = FileTransfer({ raw ->
            synchronized(sendLock) {
                assertEquals("ftgetfilelist", Commands.parse(raw).name)
                when (calls.incrementAndGet()) {
                    1 -> { batch("first"); firstBatch.countDown(); assertTrue(finishFirst.await(5, TimeUnit.SECONDS)); finish() }
                    2 -> secondSent.countDown() // response deliberately arrives asynchronously below
                    else -> error("unexpected list call")
                }
            }
        }, { InetAddress.getLoopbackAddress() })
        try {
            val first = pool.submit<List<FileTransfer.Entry>> { transfer.list(1, "/") }
            assertTrue(firstBatch.await(3, TimeUnit.SECONDS))
            val second = pool.submit<List<FileTransfer.Entry>> { secondThread.set(Thread.currentThread()); transfer.list(1, "/") }
            val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(3)
            while (secondThread.get()?.state !in setOf(Thread.State.BLOCKED, Thread.State.WAITING, Thread.State.TIMED_WAITING) && System.nanoTime() < deadline) Thread.sleep(5)
            assertTrue(secondThread.get()?.state in setOf(Thread.State.BLOCKED, Thread.State.WAITING, Thread.State.TIMED_WAITING))
            finishFirst.countDown()
            assertEquals(listOf("first"), first.get(3, TimeUnit.SECONDS).map { it.name })
            assertTrue(secondSent.await(3, TimeUnit.SECONDS))
            assertFailsWith<TimeoutException> { second.get(150, TimeUnit.MILLISECONDS) }
            batch("second"); finish()
            assertEquals(listOf("second"), second.get(3, TimeUnit.SECONDS).map { it.name })
        } finally {
            finishFirst.countDown()
            transfer.onDisconnected()
            pool.shutdownNow()
        }
    }

    @Test fun cancellingQueuedQueryDoesNotBlockOtherListings() {
        val pool = Executors.newFixedThreadPool(2)
        val firstSent = CountDownLatch(1)
        val calls = AtomicInteger()
        val control = FileTransfer.DownloadControl()
        lateinit var transfer: FileTransfer
        transfer = FileTransfer({
            if (calls.incrementAndGet() == 1) firstSent.countDown()
            else transfer.onCommand(Command("notifyfilelistfinished", listOf(mapOf("cid" to "1", "path" to "/"))))
        }, { InetAddress.getLoopbackAddress() })
        try {
            val first = pool.submit<List<FileTransfer.Entry>> { transfer.list(1, "/") }
            assertTrue(firstSent.await(3, TimeUnit.SECONDS))
            val queued = pool.submit<List<FileTransfer.Entry>> { transfer.list(1, "/", control = control) }
            control.cancel()
            val error = assertFailsWith<ExecutionException> { queued.get(3, TimeUnit.SECONDS) }
            assertTrue(error.cause is FileTransfer.Cancelled)
            assertEquals(1, calls.get())
            transfer.onCommand(Command("notifyfilelistfinished", listOf(mapOf("cid" to "1", "path" to "/"))))
            assertEquals(emptyList(), first.get(3, TimeUnit.SECONDS))
            assertEquals(emptyList(), transfer.list(1, "/"))
            assertEquals(2, calls.get())
        } finally {
            transfer.onDisconnected()
            pool.shutdownNow()
        }
    }
}
