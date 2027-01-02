package web.session

import java.util.concurrent.TimeUnit

/** One logical operation, distinct TS return codes for each command, and one terminal result. */
internal class PendingOperations(
    private val now: () -> Long = System::nanoTime,
    private val timeoutMillis: Long = 15_000,
    private val capacity: Int = 256,
) {
    data class Ticket(val id: String, val codes: List<String>)
    data class Finished(val id: String, val label: String, val ok: Boolean, val error: String? = null)
    sealed interface Reply {
        data class Done(val result: Finished) : Reply
        data class Icon(val id: String, val code: String, val cid: Int, val iconId: Long) : Reply
    }
    private data class Operation(
        val id: String, val label: String, val generation: Long,
        val awaiting: MutableSet<String>, var deadline: Long, var iconId: Long?,
    )
    private val operations = LinkedHashMap<String, Operation>()
    private val byCode = HashMap<String, String>()
    private var sequence = 0L
    private fun deadline() = now() + TimeUnit.MILLISECONDS.toNanos(timeoutMillis)

    @Synchronized
    fun begin(generation: Long, label: String, commands: Int, iconId: Long? = null, prefix: String = "chop"): Ticket? {
        require(commands > 0)
        if (operations.size >= capacity) return null
        val id = "$prefix-${++sequence}"
        val codes = (1..commands).map { "$id-$it" }
        val op = Operation(id, label, generation, codes.toMutableSet(), deadline(), iconId)
        operations[id] = op
        codes.forEach { byCode[it] = id }
        return Ticket(id,codes)
    }

    @Synchronized
    fun accept(generation: Long, code: String, error: String?, cid: Int?): Reply? {
        val id = byCode[code] ?: return null
        val op = operations[id] ?: return null
        if (op.generation != generation) return null
        if (now() - op.deadline >= 0) return Reply.Done(finish(op, false, TIMEOUT))
        if (!op.awaiting.remove(code)) return null
        byCode.remove(code)
        if (error != null) return Reply.Done(finish(op,false,error))
        if (op.awaiting.isNotEmpty()) return null
        val icon = op.iconId
        if (icon != null) {
            op.iconId = null
            if (cid == null || cid <= 0) return Reply.Done(finish(op,false,"频道已创建，但图标设置结果尚未确认"))
            val next = "${op.id}-icon"
            op.awaiting.add(next)
            byCode[next] = op.id
            op.deadline = deadline()
            return Reply.Icon(op.id,next,cid,icon)
        }
        return Reply.Done(finish(op,true,null))
    }

    @Synchronized
    fun expire(generation: Long): List<Finished> =
        operations.values.filter { it.generation == generation && now() - it.deadline >= 0 }
            .map { finish(it,false,TIMEOUT) }

    @Synchronized
    fun clear() { operations.clear(); byCode.clear() }

    @Synchronized
    fun count(): Int = operations.size

    private fun finish(op: Operation, success: Boolean, error: String?): Finished {
        operations.remove(op.id)
        op.awaiting.forEach { byCode.remove(it) }
        op.awaiting.clear()
        return Finished(op.id,op.label,success,error)
    }

    companion object {
        const val TIMEOUT = "操作结果尚未确认，请检查服务器状态后再试"
    }
}

