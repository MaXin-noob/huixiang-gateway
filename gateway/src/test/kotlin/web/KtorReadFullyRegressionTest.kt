package web

import io.ktor.utils.io.ByteChannel
import io.ktor.utils.io.readFully
import io.ktor.utils.io.writeFully
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.async
import kotlinx.coroutines.runBlocking
import java.io.EOFException
import java.nio.ByteBuffer
import java.nio.file.Files
import java.util.concurrent.TimeUnit
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertTrue

// A child JVM is essential: coroutine cancellation cannot interrupt the old EOF busy loop.
object KtorReadFullyChild {
    @JvmStatic fun main(args: Array<String>) = runBlocking {
        val mode = args.single()
        val channel = ByteChannel(autoFlush = true)
        val capacity = when (mode) { "partial" -> 20; "zero" -> 0; else -> 1 }
        val buffer = ByteBuffer.allocate(capacity)
        val task = async(start = CoroutineStart.UNDISPATCHED) {
            runCatching { channel.readFully(buffer) }
        }
        println("READ_READY")
        System.out.flush()
        when (mode) {
            "full" -> { channel.writeFully(byteArrayOf(42)); channel.flushAndClose() }
            "empty", "zero" -> channel.flushAndClose()
            "partial" -> { channel.writeFully(ByteArray(5)); channel.flushAndClose() }
            "error" -> channel.cancel(IllegalStateException("test cancellation"))
        }
        val result = task.await()
        when (mode) {
            "full" -> { check(result.isSuccess); check(buffer.array()[0] == 42.toByte()) }
            "zero" -> check(result.isSuccess)
            "empty", "partial" -> check(result.exceptionOrNull() is EOFException) { "Expected EOFException, got ${result.exceptionOrNull()}" }
            "error" -> check(result.exceptionOrNull() != null)
        }
        println("PASS")
    }
}
class KtorReadFullyRegressionTest {
    @Test fun success() = child("full")
    @Test fun emptyEof() = child("empty")
    @Test fun partialEof() = child("partial")
    @Test fun errorClose() = child("error")
    @Test fun noBytesRequested() = child("zero")
    private fun child(mode: String) {
        val javaExecutable = java.io.File(System.getProperty("java.home"), "bin/java").absolutePath
        val cp = System.getProperty("gateway.test.classpath")
        val log = Files.createTempFile("ktor-eof-$mode", ".log").toFile()
        val process = ProcessBuilder(javaExecutable, "-cp", cp, KtorReadFullyChild::class.java.name, mode)
            .redirectErrorStream(true).redirectOutput(log).start()
        try {
            val startup = System.nanoTime() + TimeUnit.SECONDS.toNanos(30)
            while (process.isAlive && !log.readText().contains("READ_READY") && System.nanoTime() < startup) Thread.sleep(20)
            assertTrue(log.readText().contains("READ_READY"), "Child did not start: ${log.readText()}")
            if (!process.waitFor(5, TimeUnit.SECONDS)) {
                val jcmd = java.io.File(System.getProperty("java.home"), "bin/jcmd").absolutePath
                val dump = ProcessBuilder(jcmd, process.pid().toString(), "Thread.print").redirectErrorStream(true).start()
                if (dump.waitFor(3, TimeUnit.SECONDS)) println(dump.inputStream.bufferedReader().readText()) else dump.destroyForcibly()
                error("readFully timed out: $mode")
            }
            assertEquals(0, process.exitValue(), log.readText())
            assertTrue(log.readText().contains("PASS"), log.readText())
        } finally {
            if (process.isAlive) { process.destroyForcibly(); process.waitFor(5, TimeUnit.SECONDS) }
            log.delete()
        }
    }
}
