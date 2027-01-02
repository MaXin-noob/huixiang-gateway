package web

import web.security.Limits
import web.session.*

import tsproto.Command
import tsproto.ChatHistory
import tsproto.FileTransfer
import tsproto.Identity
import tsproto.Json
import tsproto.Pictures
import tsproto.ServerModel
import tsproto.TsClient
import tsproto.MyTsVoiceIdentity
import java.io.OutputStream
import java.nio.file.Path
import java.util.UUID
import java.util.concurrent.CompletableFuture
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

/**
 * One browser tab's connection to a TeamSpeak server.
 *
 * The tab cannot open a UDP socket, so this class holds the real connection: it runs a [TsClient] (the very same
 * protocol code the Android app uses), keeps a [ServerModel] of the channels and people, and hands the tab a
 * snapshot of that state plus the raw Opus frames. Voice needs no transcoding: the browser's WebCodecs decodes
 * what the server sends and encodes what the microphone picks up, so a frame goes through untouched.
 *
 * Threading: [TsClient] calls its listener on its own thread and [ServerModel] is not thread-safe, so every read
 * of the model happens there too (see [push]).
 */
class WebSession(
    internal val sink: Sink,
    /** 频道聊天的历史；网关里的同一份，按服务器地址分档（见 [ChannelHistory]）。 */
    internal val history: ChannelHistory,
    /**
     * 浏览器「记住我」cookie 指向的账号快照（id + 内容）。新标签页打开时凭它自动恢复登录，
     * 不需要用户再输一次密码；空表示这个标签页没有可恢复的登录。恢复动作由 [resumeRemembered]
     * 在口令校验通过之后触发，免得未认证的连接看到账号信息。
     */
    private val remembered: Pair<String, RememberedAccount>? = null,
    internal val log: (String) -> Unit = {},
    /** Whether the myTS username has a persistent third-party login binding (see [AccountSession.logout]). */
    private val isAccountBound: (String) -> Boolean = { false },
) : TsClient.Listener {

    /** Where the tab is written to: a WebSocket in practice, a list in tests. */
    interface Sink {
        fun text(json: String)
        fun binary(bytes: ByteArray)
        /** Flush voice queued for the previous TS connection. */
        fun resetVoice() {}
    }

    enum class Phase { IDLE, CONNECTING, CONNECTED }

    companion object {
        /** How often a changed state may be sent at most: people talk and move faster than a screen needs to know. */
        private const val PUSH_MS = 120L

        /** Uplink frame: [1] opus · Downlink frame: [2] opus. */
        private const val UP_VOICE = 1
        private const val DOWN_VOICE = 2

        internal const val NO_PERMISSION = "2568"
        internal const val WRONG_CHANNEL_PASSWORD = "781"
        internal const val LEVEL_TOO_LOW = "519"
        internal const val IDENTITY_ONLINE = "521"
        internal const val CONNECT_FAILED_BANNED = "3329" // connect_failed_banned
        internal const val BAN_FLOODING = "3331" // ban_flooding

        fun bannerCacheKey(gfx: String): String = SessionBannerCache.bannerCacheKey(gfx)
        fun isValidBannerKey(key: String): Boolean = SessionBannerCache.isValidBannerKey(key)
        fun cachedBanner(key: String): Pair<ByteArray, String>? = SessionBannerCache.cachedBanner(key)
        internal fun cachedBanner(key: String, cacheDir: Path): Pair<ByteArray, String>? =
            SessionBannerCache.cachedBanner(key, cacheDir)
        internal fun rememberBanner(key: String, bytes: ByteArray, type: String, cacheDir: Path = BannerDiskCache.cacheDir()) =
            SessionBannerCache.rememberBanner(key, bytes, type, cacheDir)

        /**
         * Avatar image addresses are opened by `<img>`, which cannot send the file token as a header, so the address
         * carries a token of its own. This one names a session too, but it only opens avatars (channel 0), never the
         * channel file area — a proxy access log that captures it cannot read anyone's documents.
         */
        private val avatars = ConcurrentHashMap<String, WebSession>()

        /** Same ceiling tsproto applies to pictures in the chat: a banner is one of those files. */
        internal const val MAX_BANNER_BYTES = Pictures.PICTURE_MAX_BYTES

        /** A browser will ask for the same visible people many times; keep their pictures for this tab. */
        internal const val AVATAR_CACHE_ENTRIES = 64
        internal const val AVATAR_CACHE_BYTES = 32L * 1024 * 1024

        /**
         * The sessions a file transfer may be run for, by the token in their `files` address.
         *
         * File bytes cannot go over the WebSocket: a frame is capped at [Limits.FRAME] and a 200 MB file would be
         * three thousand of them, each needing reassembly and a hand-written flow control. So the bytes go over
         * HTTP and only the commands go over the socket, which leaves one question — how does a `POST /files/upload`
         * know which tab it belongs to and therefore which TeamSpeak server to write to? This map answers it: the
         * token is a random string handed to that one tab inside its state snapshot, and forgotten with it.
         */
        private val fileSessions = ConcurrentHashMap<String, WebSession>()

        /**
         * 所有还开着的标签页。Web-only 直播的「谁在播」需要广播给同频道的其他网页，这里按房间筛一遍就行；
         * 标签页数量本来就有上限（[Limits.TOTAL]），用 CopyOnWriteArraySet 足够。
         */
        internal val allSessions = java.util.concurrent.CopyOnWriteArraySet<WebSession>()

        /** 一次下载最多这么大。服务器自己也有配额，这里是个防滥用的天花板，也防止一个请求把浏览器撑爆。 */
        const val MAX_FILE_BYTES = 1L shl 30 // 1 GiB

        fun byFile(id: String): WebSession? = fileSessions[id]?.takeUnless { it.closed }

        fun byAvatar(id: String): WebSession? = avatars[id]?.takeUnless { it.closed }
    }

    internal val lifecycle = SessionLifecycle(log)
    private val closed get() = lifecycle.closed

    internal val model = ServerModel()
    /** Channels whose description we've already asked for (the plain channellist doesn't carry it). */
    internal val descRequested = HashSet<Int>()

    /** 最近的服务器事件（进入 / 离开 / 切换频道），最多保留 100 条，供「服务器事件」面板补历史。 */
    internal val recentEvents = ArrayDeque<Map<String, Any>>()
    internal var ownEnterLogged = false
    private val pushTimer = Executors.newSingleThreadScheduledExecutor { r ->
        Thread(r, "web-push").apply { isDaemon = true }
    }
    internal val dirty = AtomicBoolean(false)

    /** 频道管理操作的应答跟踪：一批命令共用一个 return_code，全部成功或出现错误时回页面一条 chanOp。 */
    internal val opSeq = AtomicInteger(0)
    internal val pendingOps = ConcurrentHashMap<String, OpState>()

    /**
     * 新建频道时选了头像的那批操作：频道图标是权限 `i_icon_id`，得等 `channelcreate` 应答带回新频道的 `cid`
     * 后，再补一条 `channeladdperm`。这里按 return_code 记下待设的图标 id，见 [handleOpResult]。
     */
    internal val pendingCreateIcons = ConcurrentHashMap<String, Long>()

    internal class OpState(val label: String, var remaining: Int, var failed: Boolean = false)

    /** 服务器设置命令（serveredit）的应答跟踪；与频道管理、文件传输的 return_code 分开。 */
    internal val serverOpSeq = AtomicInteger(0)
    internal val pendingServerOps = ConcurrentHashMap<String, CompletableFuture<ServerOpResult>>()
    internal data class ServerOpResult(val errorId: String, val message: String, val extra: String?)

    /**
     * The token the HTTP transfer endpoints look this session up by. Handed to the tab in every state snapshot,
     * meaningless to anyone else: it names a session, not a server, and dies with the tab.
     */
    internal val fileId = UUID.randomUUID().toString().replace("-", "")

    /** The token in avatar addresses; see [avatars]. */
    internal val avatarId = UUID.randomUUID().toString().replace("-", "")

    /** The tab's myTeamSpeak account: independent of [client], so it survives leaving a server. */
    internal val account = AccountSession(
        push = { if (!closed) sink.text(it) },
        fileToken = fileId,
        log = { log("account: $it") },
        onSignedIn = { rememberNow() },
        isBoundAccount = isAccountBound,
    )

    /** The tab's cloud chat over Matrix; shares [account]'s myTeamSpeak session, so it needs a signed-in account. */
    private val cloudChat = CloudChatSession(
        push = { if (!closed) sink.text(it) },
        log = { log("cloud: $it") },
        myTsSession = { account.chatSession() },
        username = { account.chatUsername() },
        contacts = { account.contactSnapshot() },
    )

    /** The remembered-account id this tab's cookie stands for; null until a password login is remembered. */
    @Volatile private var rememberedId: String? = remembered?.first

    /** Downloaded server avatars, by "uid|flag"; the flag changes whenever the picture does. */
    internal data class CachedAvatar(val bytes: ByteArray, val type: String)
    internal data class AvatarInfo(val uid: String, val avatarName: String, val flag: String)
    internal val avatarCache = object : LinkedHashMap<String, CachedAvatar>(16, 0.75f, true) {}
    internal var avatarCacheBytes = 0L

    /**
     * A file listing blocks on the TeamSpeak answer, so it cannot run on the connection's thread and it must not
     * wait behind an upload either — hence a pool of its own rather than one thread shared with the bytes. Two is
     * the whole point: a folder opens in the panel while another is still closing.
     */
    internal val listPool = SessionLifecycle.pool(2, 16, "web-file-list")
    internal val bannerPool = SessionLifecycle.pool(1, 2, "web-banner")

    /**
     * Channel passwords, by channel id, hashed the way joining hashes them (the tab only ever sends the plain
     * one). A password channel's files are behind that same password, and the hash is what the commands take.
     */
    internal val channelPasswords = ConcurrentHashMap<Int, String>()

    /**
     * The password of the channel we were dropped into on connecting. It cannot go into [channelPasswords] yet —
     * the channel has no id until the server says which one we are in — so it waits here and [onCommand] files it.
     */
    @Volatile internal var pendingChannelPassword = ""

    /**
     * Screen and camera streams: the talking part of them only. The pictures are WebRTC, straight between the tab
     * and the other end; this just carries the commands and session descriptions, and mends the latter.
     */
    internal val liveRoomState = SessionLiveRoom()
    internal var liveRegistration: Pair<String, LiveKit.Publisher>? = null

    internal val streams = StreamBridge(
        sendCommand = { cmd -> client?.sendCommand(cmd) },
        push = { json -> sink.text(json) },
        ownId = { model.ownClientId },
        log = { log("$address: $it") },
    )

    @Volatile internal var client: TsClient? = null
        private set
    @Volatile internal var ft: FileTransfer? = null
        private set
    /** Test-only injection into an idle local fixture, never an HTTP/WS API. */
    @Synchronized
    internal fun installFixtureTransfer(transfer: FileTransfer) {
        check(!closed && client == null && ft == null)
        ft = transfer
    }

    /** Exact MyTS proof supplied to the current voice connection; prevents stale account callbacks. */
    @Volatile internal var voiceIdentityForClient: MyTsVoiceIdentity? = null
        private set

    /** The downloaded ts3image banner, and its content type; null until it is in (or unless it is an https one). */
    @Volatile internal var banner: ByteArray? = null
    @Volatile internal var bannerType = "image/png"

    /** 当前横幅的稳定缓存键（横幅地址的哈希）；null 表示还没有可展示的 ts3image 横幅。 */
    @Volatile internal var currentBannerKey: String? = null

    /** The gfx address the current [banner] belongs to: when the server changes it, the cache goes stale. */
    @Volatile internal var lastBannerUrl: String? = null
    private var bannerRevision = 0L
    private var bannerControl: FileTransfer.DownloadControl? = null

    /**
     * The last [TsClient] this session made. Kept apart from [client] because a connection that ends by itself
     * (a kick, the network going away) clears that field, and its thread still has to be let go.
     */
    @Volatile internal var phase = Phase.IDLE
    @Volatile internal var error: String? = null
    @Volatile internal var address = ""
        private set
    /** 服务器地址的规范形式：历史按它分档，换大小写或补默认端口都还是同一个服务器（见 [ChatHistory.serverKey]）。 */
    @Volatile internal var serverKey = ""
        private set
    @Volatile internal var nickname = ""
    @Volatile internal var inputMuted = false
    @Volatile internal var outputMuted = false

    init {
        fileSessions[fileId] = this
        avatars[avatarId] = this
        allSessions.add(this)
        pushTimer.scheduleWithFixedDelay({
            lifecycle.release("state-push") { if (!closed && dirty.getAndSet(false)) push() }
        }, PUSH_MS, PUSH_MS, TimeUnit.MILLISECONDS)
    }

    // ====== What the tab asks for ======

    internal var attempt: Long? = null
        private set
    internal var voiceUid: String? = null
        private set
    internal var disconnect: Map<String, Any?>? = null
        private set
    internal var joinError: String? = null

    @Synchronized
    fun connect(host: String, port: Int, nickname: String, password: String, identityText: String?, channel: String = "", channelPassword: String = "", guest: Boolean = false, cloudIdentityId: String? = null, recovery: Long? = null, expectedUid: String? = null) {
        if (closed) return
        // 游客登录：彻底按游客处理——先清掉本标签页可能已恢复的账号会话，
        // 下面连接时不携带任何账号身份证明，服务器只会看到未登录客户端。
        if (guest && account.voiceIdentity() != null) accountLogout()
        leave()
        attempt = recovery
        val useAccountIdentity = !guest && account.hasAccountOrPending()
        if (recovery != null && (expectedUid.isNullOrBlank() || (!useAccountIdentity && identityText.isNullOrBlank()))) {
            fail("原身份不可用，请重新登录")
            return
        }
        val identity = try {
            if (useAccountIdentity) account.syncedIdentity(cloudIdentityId) ?: throw IllegalArgumentException("Account identity unavailable")
            else if (identityText.isNullOrBlank()) Identity.generate() else Identity.import(identityText)
        } catch (e: Exception) {
            log("Could not read the identity the tab sent: ${e.message}")
            fail(if (useAccountIdentity) "账号同步身份不可用；请检查同步状态，或选择一个账号同步身份。" else "身份数据无法读取，请重新生成")
            return
        }
        if (recovery != null && expectedUid != identity.uid) {
            fail("原身份不可用，请重新登录")
            return
        }
        voiceUid = identity.uid
        if (recovery != null) inputMuted = true
        this.nickname = nickname
        address = if (port == 9987) host else "$host:$port"
        serverKey = ChatHistory.serverKey(address) ?: address.lowercase()
        error = null
        phase = Phase.CONNECTING
        model.clear()
        descRequested.clear()
        channelPasswords.clear()
        pendingChannelPassword = channelPassword
        dirty.set(true)
        // Only a locally generated identity is returned to the browser; cloud private keys stay in gateway memory.
        if (!useAccountIdentity) sink.text(Json.write(mapOf("t" to "identity", "v" to identity.export())))

        // 游客：不携带账号身份证明，服务器只会当成未登录客户端。
        val myTsIdentity = if (guest) null else account.voiceIdentity()
        // A closed client may still drain callbacks on its executor.
        lateinit var c: TsClient
        c = TsClient(object : TsClient.Listener {
            private fun current(block: WebSession.() -> Unit) = synchronized(this@WebSession) {
                if (!closed && client === c) this@WebSession.block()
            }
            override fun onConnected(clientId: Int) = current { this.onConnected(clientId) }
            override fun onCommand(cmd: Command) = current { this.onCommand(cmd) }
            override fun onVoice(voice: TsClient.Voice) = current { this.onVoice(voice) }
            override fun onPing(millis: Int) = current { this.onPing(millis) }
            override fun onDisconnected(reason: String?) = current { this.onDisconnected(reason) }
        }) { log("$address: $it") }
        client = c
        voiceIdentityForClient = myTsIdentity
        // 新连接新横幅：上一次的缓存作废，等 initserver 带来新地址再取
        ft = FileTransfer(c)
        lastBannerUrl = null
        banner = null
        currentBannerKey = null
        c.connect(
            TsClient.Options(
                host = host,
                port = port,
                identity = identity,
                nickname = nickname.ifBlank { "Web user" },
                serverPassword = password,
                defaultChannel = channel,
                defaultChannelPassword = channelPassword,
                // Signed in: prove the account to the server, so it can show the account's badges and signed avatar.
                myTsIdentity = myTsIdentity,
            )
        )
    }

    // ====== Account: independent of the voice connection ======

    /**
     * 恢复 cookie 里记住的登录。必须在口令校验通过之后调用——放在 init 里会让没带口令的连接
     * 也能收到账号信息（用户名、邮箱、头像）。
     */
    fun resumeRemembered() {
        remembered?.let { (_, saved) -> account.resume(saved) }
    }

    fun accountLogin(email: String, password: String, otp: String) = account.login(email, password, otp)

    fun accountLogout() {
        // 显式退出登录才真正忘掉这台浏览器；关标签页/刷新不影响记住的登录。
        rememberedId?.let { RememberedAccounts.drop(it) }
        rememberedId = null
        cloudChat.disconnect()
        account.logout()
    }

    fun accountRefresh() = account.refresh()

    /** 当前已登录 myTS 账号名（用于 GitHub 绑定状态查询/解绑）；未登录返回 null。 */
    fun accountUsername(): String? = account.signedInUsername()

    // ====== cloud chat (Matrix), signed-in accounts only ======
    fun cloudConnect() = cloudChat.connect()
    fun cloudDisconnect() = cloudChat.disconnect()
    fun cloudOpen(friendId: String) = cloudChat.open(friendId)
    fun cloudSend(roomId: String, text: String) = cloudChat.send(roomId, text)
    fun cloudHistory(roomId: String) = cloudChat.history(roomId)
    fun cloudMarkRead(roomId: String, eventId: String) = cloudChat.markRead(roomId, eventId)
    fun cloudRefresh() = cloudChat.refresh()

    /**
     * 密码登录成功后把会话存进 [RememberedAccounts]，并把新 id 告诉浏览器（前端拿它换 HttpOnly cookie）。
     * 已有快照（比如这个标签页本来就是从 cookie 恢复来的）只更新内容，不重复下发 id。
     */
    @Synchronized
    private fun rememberNow() {
        if (closed) return
        val saved = account.remember() ?: return
        val existing = rememberedId
        if (existing != null && RememberedAccounts.contains(existing)) {
            RememberedAccounts.update(existing, saved)
            return
        }
        val id = RememberedAccounts.put(saved) ?: return
        rememberedId = id
        sink.text(Json.write(linkedMapOf("t" to "remember", "resume" to id)))
    }

    /** Blocks on an HTTPS round trip; callers run it off Netty's event loop. */
    fun accountSetAvatar(png: ByteArray): String? = account.setAvatar(png)

    fun accountRemoveAvatar(): String? = account.removeAvatar()

    /** Capture a single connection and validate completion under the same session lock. */
    @Synchronized
    internal fun connectionLease(): SessionLifecycle.Lease = lifecycle.lease(client, ft)

    @Synchronized
    internal fun isCurrent(lease: SessionLifecycle.Lease): Boolean =
        lifecycle.matches(lease, client, ft)

    @Synchronized
    internal fun commitCurrent(lease: SessionLifecycle.Lease, block: () -> Unit): Boolean {
        if (!lifecycle.matches(lease, client, ft)) {
            lifecycle.staleResults.incrementAndGet()
            return false
        }
        block()
        return true
    }

    @Synchronized
    internal fun commitClient(c: TsClient, block: () -> Unit): Boolean {
        if (closed || client !== c) {
            lifecycle.staleResults.incrementAndGet()
            return false
        }
        block()
        return true
    }

    internal data class BannerRequest(val lease: SessionLifecycle.Lease, val revision: Long, val url: String, val control: FileTransfer.DownloadControl)

    @Synchronized
    internal fun beginBannerRequest(url: String): BannerRequest {
        lifecycle.release("replace-banner") { bannerControl?.cancel() }
        bannerPool.queue.clear()
        lastBannerUrl = url
        banner = null
        currentBannerKey = null
        dirty.set(true)
        val control = FileTransfer.DownloadControl()
        bannerControl = control
        return BannerRequest(connectionLease(), ++bannerRevision, url, control)
    }

    @Synchronized
    internal fun isCurrentBanner(request: BannerRequest): Boolean =
        isCurrent(request.lease) && bannerRevision == request.revision && lastBannerUrl == request.url

    @Synchronized
    internal fun commitBanner(request: BannerRequest, bytes: ByteArray, type: String, key: String, publish: Boolean = false): Boolean {
        if (!isCurrentBanner(request)) {
            lifecycle.staleResults.incrementAndGet()
            return false
        }
        if (publish) SessionBannerCache.rememberMemory(key, bytes, type)
        banner = bytes
        bannerType = type
        currentBannerKey = key
        dirty.set(true)
        return true
    }

    @Synchronized
    fun leave() {
        releaseConnection(abnormal = false, reason = null)
    }

    /** All detach paths share one sequence. Caller holds the session monitor; no network waits here. */
    private fun releaseConnection(abnormal: Boolean, reason: String?) {
        // Keep the exact refusal/recovery record before detaching the TS client.
        val c = client
        val transfer = ft
        if (abnormal && c != null) {
            disconnect = disconnectInfo(c.end, c.refusal, attempt != null)
        } else {
            disconnect = null
            attempt = null
            joinError = null
            voiceUid = null
        }
        lifecycle.invalidate()
        lifecycle.release("live") { webLiveStop() }
        liveRoomState.update(null)
        lifecycle.release("streams") { streams.reset() }
        lifecycle.release("voice-queue") { sink.resetVoice() }
        client = null
        ft = null
        voiceIdentityForClient = null
        lifecycle.release("server-operations") { failPendingServerOps("连接已断开") }
        pendingOps.clear()
        pendingCreateIcons.clear()
        channelPasswords.clear()
        pendingChannelPassword = ""
        descRequested.clear()
        recentEvents.clear()
        ownEnterLogged = false
        listPool.queue.clear()
        bannerPool.queue.clear()
        lifecycle.release("banner-cancel") { bannerControl?.cancel(disconnected = true) }
        bannerControl = null
        bannerRevision++
        synchronized(avatarCache) { avatarCache.clear(); avatarCacheBytes = 0L }
        banner = null
        currentBannerKey = null
        lastBannerUrl = null
        serverKey = ""
        model.clear()
        phase = Phase.IDLE
        error = if (abnormal) reason else null
        dirty.set(!closed)
        lifecycle.releaseConnection(c, transfer)
    }

    @Synchronized
    fun joinChannel(channelId: Int, password: String = "", recovery: Long? = null) = joinChannelImpl(channelId, password, recovery)

    /** A channel (targetmode 2) or a person (1): the same text the app sends. */
    @Synchronized
    fun sendMessage(text: String, channelId: Int, clientId: Int) = sendMessageImpl(text, channelId, clientId)

    /**
     * 一个频道更早的消息。
     *
     * 历史只在网关连着这个服务器的时候才收得到，所以网关重启、或这个频道从来没人连过，这里就是空的。
     * [before] 传 0 表示从最新往回取；返回的 [ChannelHistory.Page.more] 告诉页面还能不能继续往上翻。
     * 只给频道消息：私聊按对方身份分档，不放在这里。
     */
    fun requestHistory(channel: Int, before: Long, limit: Int) = requestHistoryImpl(channel, before, limit)

    @Synchronized
    fun rename(name: String) = renameImpl(name)

    /** 页面打开「服务器事件」面板时，补一份本会话已经看到的事件（实时事件另外单独推送）。 */
    @Synchronized
    fun requestServerEvents() = requestServerEventsImpl()

    /**
     * 前端要看某人的资料卡：单独问一次服务器（clientinfo 能拿到平台/版本/地区/描述；权限不足时会回 2568），
     * 只把服务器愿意公开的字段回给前端。
     * 用 return_code=person-<clid> 认这一条应答；服务器拒绝时不会带这个 return_code，前端就只看本地快照。
     */
    @Synchronized
    fun personDetails(clid: Int) = personDetailsImpl(clid)

    /**
     * 戳一戳：给某个在线成员发一条 clientpoke。不要求自定义文案（[text] 为空时用一句默认的「戳了你一下」）。
     * 成功/失败按频道管理的同一套 op 回执（chanOp）回到页面，前端弹「戳一戳成功 / 失败：原因」。
     */
    @Synchronized
    fun poke(clid: Int, text: String = "") = pokeImpl(clid, text)

    @Synchronized
    fun setInputMuted(muted: Boolean) = setInputMutedImpl(muted)

    @Synchronized
    fun setOutputMuted(muted: Boolean) = setOutputMutedImpl(muted)

    /**
     * 设置 / 取消暂离（含离开留言）。服务器确认后会用 notifyclientupdated 把 client_away
     * 推回来，模型更新后随快照带到前端；前端不本地记状态，一切以服务器为准。
     */
    @Synchronized
    fun setAway(away: Boolean, message: String) = setAwayImpl(away, message)

    // ====== 频道管理：建 / 删 / 改 / 踢 / 封（权限由服务器判定，失败以中文回到页面） ======

    @Synchronized
    fun createChannel(
        name: String,
        description: String,
        kind: String,
        password: Boolean,
        newPassword: String,
        codec: Int,
        quality: Int,
        maxClients: Int,
        parent: Int,
        after: Int,
        iconId: Long?,
    ) = createChannelImpl(name, description, kind, password, newPassword, codec, quality, maxClients, parent, after, iconId)

    @Synchronized
    fun editChannel(
        cid: Int,
        name: String?,
        description: String?,
        kind: String?,
        password: Boolean?,
        newPassword: String?,
        codec: Int?,
        quality: Int?,
        maxClients: Int?,
        parent: Int?,
        after: Int?,
        iconId: Long?,
    ) = editChannelImpl(cid, name, description, kind, password, newPassword, codec, quality, maxClients, parent, after, iconId)

    @Synchronized
    fun deleteChannel(cid: Int) = deleteChannelImpl(cid)

    @Synchronized
    fun kickClient(clid: Int, fromChannel: Boolean, reason: String) = kickClientImpl(clid, fromChannel, reason)

    @Synchronized
    fun banClient(clid: Int, seconds: Int, reason: String) = banClientImpl(clid, seconds, reason)

    /** One Opus frame from the browser's microphone: handed to the server as it is. */
    fun voice(codec: Int, opus: ByteArray) {
        if (!inputMuted && phase == Phase.CONNECTED) client?.sendVoice(codec, opus)
    }

    fun voiceStop(codec: Int) {
        client?.sendVoiceStop(codec)
    }

    // ====== Streams: the talking part (the pictures go straight between the two ends) ======

    /** Start sharing: 1 camera, 2 screen, with the tab's own capture. */
    @Synchronized
    fun streamShare(kind: Int, name: String, audio: Boolean) = streams.share(kind, name, audio)

    @Synchronized
    fun streamStop() = streams.stopShare()

    /** Watch [streamer]: the stream id is asked from the server first, the join follows it. */
    @Synchronized
    fun streamWatch(streamer: Int) = streams.watch(streamer)

    @Synchronized
    fun streamUnwatch() = streams.unwatch()

    @Synchronized
    fun streamShareOffer(viewer: Int, sdp: String) = streams.shareOffer(viewer, sdp)

    @Synchronized
    fun streamAnswer(streamer: Int, sdp: String) = streams.answer(streamer, sdp)

    @Synchronized
    fun streamCandidate(to: Int, candidate: String, mid: String?, mLine: Int?) = streams.candidate(to, candidate, mid, mLine)

    // ====== Files: the channel's own file area, which lives on the TeamSpeak server ======
    //
    // 文件在服务器的频道文件区里（`ftgetfilelist` / `ftinitdownload` 的 cid + 虚拟路径），不在网关磁盘上，
    // 也不在浏览器缓存里。这是有意的：安卓 App 和 TeamSpeak 官方客户端读的是同一批文件，网页这边只是
    // 多开一个查看、取用和管理的入口；权限由 TeamSpeak 服务端判断。
    //
    // 字节不走 WebSocket：一帧上限 64 KB，一个大文件要拆成上千帧，重组和流控都得自己写。所以命令走
    // WS（[listFiles]），字节走 HTTP（[downloadFile]，由 Gateway.kt 的 /files/download 调用，令牌
    // 见 [fileSessions]）。两边都靠 [FileTransfer] 做真正的事。

    /** 这个会话的传输令牌。只随状态快照发给这一个标签页，别人拿到也用不上（它认的是会话不是服务器）。 */
    fun fileToken(): String = fileId

    // ====== 服务器设置：封面与密码（仅此两项） ======
    //
    // 页面通过 HTTP 把原始封面字节或 JSON 密码交给网关，网关用当前连接的 FileTransfer / serveredit 落到 TeamSpeak。
    // 密码值只出现在这一条命令里，不写 session.error，也不进日志。

    fun updateServerBanner(bytes: ByteArray, type: Pictures.Type) = updateServerBannerImpl(bytes, type)

    fun updateServerPassword(password: String) = updateServerPasswordImpl(password)

    // ====== Web-only 直播（LiveKit）：网关只签 token、记谁在播，媒体不经过这里 ======

    /** 当前标签页所在的房间名（服务器 + 频道）；不在服务器/频道里时为空。 */
    internal fun liveRoomKey(): String? = liveRoomKeyImpl()

    /** 给同一房间的其他网页写一条事件；线程安全（sink 是 Channel）。 */
    internal fun liveEmit(room: String, json: String) = liveEmitImpl(room, json)

    /** 页面要一个进房 token；publish=true 是主播，false 是观众。厂商由 LiveProvider 决定。 */
    @Synchronized
    fun liveToken(publish: Boolean): LiveKit.TokenResult = liveTokenImpl(publish)

    /** 主播开始推流：登记并广播给同频道。返回 null 表示成功。 */
    @Synchronized
    fun webLiveStart(): String? = webLiveStartImpl()

    /** 主播停止推流（或切频道/掉线）：撤销登记并广播。 */
    @Synchronized
    fun webLiveStop() = webLiveStopImpl()

    /**
     * 把频道 [cid] 里 [path] 这一层的内容推给标签页。立刻返回：列表要等服务器答，所以在 [listPool] 上跑，
     * 结果以一条 `files` 消息回来，形状和 `state` 一样。
     */
    fun listFiles(cid: Int, path: String) = listFilesImpl(cid, path)

    /** Pin the transfer instance for both directory lookup and download, including a concurrent reconnect. */
    @Synchronized fun channelDownload(cid: Int, path: String): ChannelDownload? = channelDownloadImpl(cid, path)

    class ChannelDownload internal constructor(
        private val transfer: FileTransfer, private val cid: Int, private val path: String, private val password: String,
    ) {
        fun find(control: FileTransfer.DownloadControl): FileTransfer.Entry? {
            val parent = path.substringBeforeLast('/', "").ifEmpty { "/" }
            val name = path.substringAfterLast('/')
            return transfer.list(cid, parent, password, control).firstOrNull { it.name == name }
        }

        fun readSmall(size: Long, control: FileTransfer.DownloadControl, progress: (Long) -> Unit): ByteArray =
            transfer.download(cid, path, SMALL_DOWNLOAD_BYTES, password, size, control) { done, _ -> progress(done) }

        fun writeLarge(out: OutputStream, size: Long, control: FileTransfer.DownloadControl, progress: (Long) -> Unit): Long =
            transfer.download(cid, path, out, password, MAX_FILE_BYTES, expectedSize = size, control = control,
                progress = { done, _ -> progress(done) })
    }

    /** 上传：把 [input] 的 [size] 字节写成频道 [cid] 的 [path]（完整路径）。[overwrite] 为 false 时同名文件会被拒。阻塞。 */
    fun uploadFile(cid: Int, path: String, input: java.io.InputStream, size: Long, overwrite: Boolean) = uploadFileImpl(cid, path, input, size, overwrite)

    /** 删除频道 [cid] 的 [path]（文件或整个目录）。阻塞。 */
    fun deleteFile(cid: Int, path: String) = deleteFileImpl(cid, path)

    /** 在频道 [cid] 新建目录 [path]（完整路径；已存在不算错）。阻塞。 */
    fun createFolder(cid: Int, path: String) = createFolderImpl(cid, path)

    /** 把频道 [cid] 的 [path] 改名为同目录下的 [newName]，返回新的完整路径。目标已存在时抛 [FileTransfer.FILE_EXISTS]。阻塞。 */
    fun renameFile(cid: Int, path: String, newName: String): String = renameFileImpl(cid, path, newName)

    /**
     * Someone's server avatar, downloaded through the connection's file transfer on channel 0 and remembered here.
     * Null when the person has none, or their avatar file is gone: the tab then falls back to their myTeamSpeak
     * picture or an initial.
     */
    fun avatar(clientId: Int): Pair<ByteArray, String>? = avatarImpl(clientId)

    /** 传输失败的原因，说人话。错误码是服务器自己的，见 tsproto 的 [FileTransfer]。 */
    fun fileError(e: Throwable): String = fileErrorImpl(e)

    fun close() {
        synchronized(this) {
            if (!lifecycle.beginClose()) return
            lifecycle.release("file-token") { fileSessions.remove(fileId, this) }
            lifecycle.release("avatar-token") { avatars.remove(avatarId, this) }
            lifecycle.release("registry") { allSessions.remove(this) }
            releaseConnection(abnormal = false, reason = null)
        }
        lifecycle.release("account") { account.close() }
        lifecycle.release("cloud-chat") { cloudChat.close() }
        lifecycle.release("push-timer") { pushTimer.shutdownNow() }
        lifecycle.release("file-list") { listPool.shutdownNow() }
        lifecycle.release("banner-pool") { bannerPool.shutdownNow() }
    }

    /** Refused before anything was opened (a disallowed address, say): the tab shows it like any other failure. */
    @Synchronized
    fun reject(text: String, recovery: Long? = null) {
        if (closed) return
        releaseConnection(abnormal = false, reason = null)
        attempt = recovery
        disconnect = null
        error = text
        phase = Phase.IDLE
        dirty.set(true)
    }

    // ====== What the server says ======

    override fun onConnected(clientId: Int) = onConnectedImpl(clientId)

    override fun onCommand(cmd: Command) = onCommandImpl(cmd)

    override fun onVoice(voice: TsClient.Voice) {
        if (closed) return
        // An empty frame is "stopped talking": the tab needs to know, so it cancels the tail of the last one.
        val head = byteArrayOf(DOWN_VOICE.toByte(), voice.codec.toByte(), (voice.clientId ushr 8).toByte(), voice.clientId.toByte())
        sink.binary(head + voice.data)
    }

    override fun onPing(millis: Int) {
        // The tab adds this to its own round trip to the gateway for the latency it shows.
        sink.text(Json.write(mapOf("t" to "serverPing", "v" to millis)))
    }

    /** The tab's own round-trip probe: echo the token straight back so it can time the WebSocket hop. */
    fun pong(token: Any?) {
        sink.text(Json.write(mapOf("t" to "pong", "v" to token, "recovery" to true)))
    }

    @Synchronized
    override fun onDisconnected(reason: String?) {
        if (closed || client == null) return
        releaseConnection(abnormal = true, reason = reason)
    }

    private fun fail(text: String) {
        phase = Phase.IDLE
        error = text
        dirty.set(true)
    }

    // ====== Snapshots ======

    private fun push() {
        val lease = connectionLease()
        val c = lease.client
        if (c == null) {
            commitCurrent(lease) { sink.text(snapshotText()) }
            return
        }
        // TS thread owns model; the lease prevents a delayed push from a replaced connection.
        c.post { commitCurrent(lease) { sink.text(snapshotText()) } }
    }

    /**
     * 频道 / 身份组 / 服务器的图标文件：id 对应的 /icon_<id> 在服务器自己的文件区（channel 0），
     * 和头像走同一条文件传输。id 在 1..999 是 TeamSpeak 内置图标、没有文件，前端自己画。
     * 服务器没开文件传输或没有这个图标时返回 null，前端退回默认图标。
     */
    fun icon(id: Long): Pair<ByteArray, String>? = iconImpl(id)

}
