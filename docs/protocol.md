# 阶段三实际 TeamSpeak 协议原语

| 领域 | 已实现 | 单独验收 |
|---|---|---|
| 地址 | 显式端口、IPv4/IPv6、邀请URI、昵称→TS SRV→TSDNS→默认9987；Hickory、固定TLS昵称服务、目标IP固定与策略回调 | Kotlin向量、注入本机假DNS/TSDNS TCP |
| 命令 | 转义、分组、构造及不转码的二进制参数；10条突发/4条每秒，唯一回码、明确524有限重试，256待命令/200已发送/4MiB总体 | 命令、异常、节流用例 |
| UDP | C2S 5字节/S2C 3字节header、8字节MAC、出站500字节、接收4096上限，固定已核准IP | 本机echo、包异常、合成旧握手 |
| 可靠性 | 16位序号/代次，MAC验证回绕、1024重排/重放窗口，ACK，1000ms重传、30s放弃，待确认最多1024 | 回绕、重复、滞后、超时 |
| 分片 | C2S487负载、first/last标记、1MiB/4096片/30秒上限，QuickLZ1带长度校验 | Kotlin真实压缩fixture、畸形输入 |
| 身份 | P-256、TeamSpeak DER与obfuscated导入导出/INI、UID/HWID、有界可取消安全级别搜索、ECDH | Kotlin合成向量、双向签名验证 |
| 加密 | RustCrypto AES-128 EAX 8字节tag、初始MAC/密钥、20/64字节IV代次派生、切换期dummy后关闭 | Kotlin ciphertext/tag/key/nonce一致 |
| 新旧握手 | init0/2/4、有界谜题、旧ECDH IV、新Edwards license/hash+clientek proof+IV、心跳1s/10s、TS语音payload | 本机模拟UDP旧握手及现代签名/IV向量 |

持续TS会话、自动重连、游客真实连接待阶段四；真实语音待阶段五。实际目标策略须基于原始精确白名单、解析后的IP/端口，不再次解析已验证目的地。阶段三所有网络测试均为本机假服务器，没有向TS外部服务器、昵称服务或真实账号发起请求。

## 离线互操作

使用原Kotlin固定SHA 09e2024 已生成的 installDist lib/* 执行 tests/fixtures/tsproto/KotlinVectors.java，产出 kotlin-vectors.txt（人工小标量和测试值，绝不使用真实身份）。Rust协议测试实际读取该文件。执行 cargo test -p tsproto --test handshake -- --nocapture 的 RUST_PROOF_HEX，可交给同一Java程序 --verify-rust-signature <hex>；本次 Kotlin 验证 Rust 签名实际通过，反向 Rust 验证 Kotlin 签名也通过。

安全加强：严格DER/License/QuickLZ长度及Edwards合法子群，MAC固定时比对，dummy key切换之后拒绝，精确白名单尾点不剔除，异常积压/泛洪有限。有效向量等价；真实服务行为验收留至相应阶段。


## 阶段四：连接交互与回环验收
- TsClient 使用固定已验证 SocketAddr，实际网络 UDP actor 完成 init0/2/4、ACK、旧 ECDH 或现代 clientek/IV、加密 clientinit/initserver、命令节流及可靠 ACK、心跳、断开。现代 actor 测试使用测试编译专用合成临时 key 与实际 Kotlin shared-secret 向量，验证 proof、加密 clientinit、拒绝 dummy 冒充 initserver 后接受真正加密 initserver；正常程序仅使用随机临时 key。
- 服务器失联分类、重复/错序隔离、未加密心跳16位回绕和重传/10s无回答均有回环/单元测试。IP内部白名单必须匹配原主机及实际解析主机，实际IP核验后连接且不重解析。
- 实际网页 Gateway TypeScript 类通过本地 WebSocket 识别完整状态、服务器关闭、同一 UID 恢复及默认闭麦。上述模拟测试未连接真实 TeamSpeak；随后经用户单独授权实际TS6游客连接通过。仅登录/频道7/两次心跳/退出，不发声，语音转发仍待五期。


## 阶段五：语音转发
- 浏览器上行 `01 codec opus...`，支持4/5；两个字节为stop；下行 `02 codec clientIdBE opus...` 原codec保留。TS client voice body = packet id BE + codec + opus，server voice/whisper = packet id BE + client id BE + codec + opus。使用原 UDP EAX/可靠命令通路之外的语音包，语音不可靠重传；接受乱序去重，超长或非法codec拒绝。
- 模拟TS服务器重加密转发两个WS客户端，实际合成Opus编码帧逐字节相等，包含普通voice/whisper和空stop。当前原前端Gateway类的 voice/onVoice/setMuted 真实回环验证。未把模拟Opus输出来宣称真正听到，真实TS6双端随后获单独授权并验证，见下。


2027-01-02 21:20（UTC+08）用户另行明确授权真实双端语音；独立本机 Release 程序 c3841fa，两名新游客确认仅软件测试专用频道7内彼此存在，使用真实TS6通道Codec4、合成非音乐Opus，不依赖麦克风/播放或用户音频。第一次本机DEBUG启动WS出错、无语音/TS会话，独立回环两个鉴权/Pong通过后关闭日志重试。21:23轮24/24普通、6个正常stop、闭麦探针未转发，已经静音且停止后冗余空stop未收到致旧脚本过严失败；21:24轮24/24（含4个讲话中闭麦前普通）、5个正常stop、讲话中闭麦自动stop及说话状态清除、开麦恢复、冗余空stop也收到1个、闭麦有声探针仍0收到，PASS。两轮共48/48普通帧、11个正常stop及1个自动stop，Codec4匹配，无其他成员录制、无播放；两端leave、WS1000、本机进程与监听均回收。普通帧真实编码链路观测约4.45–6.77ms（不含采集/解码/播放、非长期统计），真实Codec5未验证（专用频道Codec4，Codec5已本地验证）。脱敏证据 target/stage5-real-voice/20270102-212228、20270102-212318、20270102-212412/result.json。第五阶段真实双端专项通过；真实物理声卡/UI播放、长测、Linux/Docker及其余业务仍待后续或独立授权；未改变生产。


## 阶段六频道、成员及服务器设置
阶段六实现频道创建/差异编辑/排序/删除（创建后独立图标权限命令）、昵称/离开状态/成员踢出和封禁/戳一戳/公开资料、按序服务器事件及100条内存历史、普通及恢复 join 的独立回码。每个会话单Actor拥有操作结果，256个有界逻辑操作（含资料和密码请求）、每次最多8个命令、15秒单调截止、图标二阶段新截止、过期/重复/旧代回码不重用。操作超时提示用户确认服务器状态，不自动重试。密码 POST /server/password 经 Origin、X-File-Token 和当前代租约检查，64KiB/5秒读取限制，HTTP请求经32条有界邮箱到当前会话、同一密码编辑串行、15秒结果期限，回显脱敏，快照只提供布尔/未知。封面 POST /server/banner 已接通来源、会话、5MiB和图片类型/魔数边界及安全目录/文件名/URL工具；有效上传明确501直到阶段八 RS-032 实现文件传输，阶段七 RS-028 实现磁盘缓存。未连接真实管理员、未修改真实服务器频道/成员/权限/密码。


## 阶段七聊天与本地存储
阶段七频道和私聊通过 sendtextmessage / notifytextmessage 真正回显确认，私聊按 peerUid 识别对方且不进入网关历史；频道按规范化地址与频道编号存储，90天、每频道300条、每服务器100个会话、时间游标分页，额外全局64MiB存储内存和1MiB单页软上限。JSONL 保持 SHA256前24位文件名及 server/cid/time/from/name/uid/text 字段；和旧版一样追加落盘，查询及重载时修剪旧数据，不静默改写旧历史原件；逐行防损坏，断尾隔离。128条独立历史工作队列，每会话8个挂起分页，旧连接代数拒绝响应。SQLite 原三表、索引/主键/字段/BLOB保留，重复绑定保留 created_at、事务化一次性OAuth state，5秒busy timeout、32条独立数据库工作队列、POSIX 0600、不可开库时独立降级，退出等待已接受任务。AUTH_DB_PATH 明确配置才打开账号数据库，实际登录、加解密和OAuth外部流程留阶段九。横幅 HXB1 文件兼容、32条/64MiB内存 LRU、64条/256MiB磁盘 LRU、16MiB图像限制、临时文件原子替换与损坏处理，16条独立缓存工作队列；现有 /server-banner/{key} 实现200/404/304、内容哈希 ETag 和缓存头，已缓存 ts3image 可随状态同步；实际 TS 文件拉取/上传阶段八。三个独立工作线程隔离语音与同步 I/O。


## 阶段八文件与媒体资源
阶段八真正接通 TeamSpeak ftgetfilelist/ftinitdownload/ftinitupload/ftcreatedir/ftdeletefile/ftrenamefile/ftstop 及服务器封面 serveredit。每连接4个活跃传输槽位，全局32、每会话16个文件请求、64个命令等待者、列表单并发串行且分组/结束通知按频道和目录正确归属；列表无标签超时先隔离旧通知，迟到终态后恢复；传输ID回绕避开活跃和迟到编号，独立return_code，15秒命令/槽位等待、10秒TCP连接、120秒数据I/O。所有TCP仅使用已通过策略的TS UDP同一IP和协商端口，连接代数、文件/头像令牌隔离、路径、频道密码哈希、请求Origin、资源取消统一检查。HTTP文件最大1GiB；下载先查目录与类型/大小，小于等于64KiB读满才返回200，大于阈值固定Content-Length、65,536字节块和2块有界背压队列流式；截断、提前EOF、元数据变化或超时释放TCP/槽位，已提交响应中止，不追加错误正文；上传逐块、不落盘，按Content-Length校验、同名409、取消时清理部分文件，改名同会话串行预查目标。TS头像4MiB、图标1MiB、每连接64项/32MiB媒体缓存，ts3image封面16MiB自动下载与共享HXB1缓存，5MiB合法封面HTTP真实上传、缓存及serveredit确认，旧连接及同URL不同请求序号结果不生效；SVG只允许读取必要的图标/封面并施加沙箱和nosniff。文件权限错误中文化，传输资源与回包同属当前连接。

本阶段不涉及用户账号头像上传/Matrix云头像、外部登录或OAuth；这些须阶段九账号功能接通（旧账号头像上限512KiB）。测试只用本机隔离合成文件、模拟TS及旧Kotlin固定基准；真实服务器文件不读写、不上线。Linux Docker实际运行与长期压力专项留后续。


## Ultra 深度复审补记
用户22:31明确授权一名最高可用GPT子代理深度复审；GPT-6.3 Astra 不受当前Codex ChatGPT账户支持，实际 GPT-6.2 Astra / Ultra 执行。修复5类边界：文件/封面回包满时等待有界队列且可由会话取消，历史查询提交前预留回包槽位防止pending永远占住；服务器拒绝封面设置前不发布公开缓存，上传前先准入并受连接代数取消保护；自动读取/发布使用规范化TS服务器地址+gfx作用域的新32位十六进制缓存键，不同服务器同URL不会串图。保留HXB1原文件格式、旧缓存键函数及旧公开直链直接读取，不能确认来源的旧盘条目不自动归属/改写/迁移，新作用域需要重新下载；迟到相反方向传输开始不会误触发删除或停止。新增5个定向回归、扩展真实HTTP/WS双服务器隔离测试；子代理定向全部通过。

## 阶段九账号与登录系统

账号/Matrix 的 WS 消息、HTTP 接口、TS 账号身份和 Cookie 语义见[第九阶段说明](stage9-account.md)。

## 阶段十：RTC 及原生信令

POST /rtc/token、/rtc/state 均使用 X-File-Token 和 Origin 校验；WS 维持 t=stream / t=weblive / state.webLive 字段。房间用规范化 serverKey 与 TS channelId 计算；状态和令牌身份来自当前 TS 连接，不从请求体接受任意身份、房间/频道或授权。 [实现与复测](stage10-rtc.md)。
