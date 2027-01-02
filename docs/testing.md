# 阶段二验证与后续门槛

Windows 锁定工具链 fmt/check/Clippy/test/release 通过，24/24 Rust 测试；包括实际 HTTP、WS 调用、鉴权超时、Origin、配额限制、64KiB 帧、非法请求、三次业务探针、分片 PONG、错误/无应答/关闭/第二次探针失败、优雅关闭后 listener/租约/任务回收。

运行 `python tests/compatibility/run-local.py` 需要固定旧网关基准及已有 Kotlin installDist、新 Rust release 两个二进制和 Node 22。进程使用分别动态选择的 loopback 端口、独立数据目录及合成静态资源；结果保存至 target/stage2-parity，不接外部网络，不改生产数据，退出只清理本次进程。实际测试 Release 探针正常退出0、错误口令退出1、重复绑定端口退出1，验证监听已关闭。进程强制清理与单测正常优雅退出结果分开记录。

CI 已定义 Windows/Linux 常规校验、Linux Docker 构建以及容器内业务探针冒烟；尚无远端，Docker CLI 未安装，未实际执行 Linux/Docker。原队列/TS 模拟/真实业务及专项测试按后续阶段验证。

## 阶段三

Windows本机最终48/48通过，包括新增24项协议测试：实际Kotlin向量、UDP假握手、DNS SRV/TSDNS、可靠队列/重放/压缩/分片、签名反验及畸形输入。运行cargo test -p tsproto --locked；Kotlin反向签名验证命令见protocol.md。Windows ring C依赖默认Temp曾报MSVC D8050，本轮仅在当前shell使用 E:/huixiang/.tmp/rust-native-build-temp 作为TEMP/TMP 后构建成功，未改系统配置。


## 阶段四
- `cargo test --workspace --locked`：63项常规回归，包含传统/现代真实回环握手、事件队列预算、静默重传、心跳回绕、游客状态、身份恢复/拒绝、旧连接与旧回复隔离、文件及头像token生命周期和树模型。全程仅 localhost。
- `python tests/compatibility/run-session-parity.py --frontend`：必须有原 Kotlin 固定SHA的 installDist 及原前端已安装 esbuild，动态回环端口、合成 TS 身份/服务、独立数据；实际 Kotlin/Rust 完整状态比较及现有 TypeScript Gateway 类通过断线恢复。证据位于 target/stage4-parity。运行测试不修改前端或旧网关源码，不运行浏览器/录制、不访问真实服务。
- 最新阶段仍未进行真实语音、Linux Docker、压力长测；分别授权后再验收。

- 2027-01-02 20:56（UTC+08）用户单独授权真实TS6游客连接，使用独立本机 Release 候选0069a5c、随机回环端口和临时本地鉴权，仅连接 ts6.xinmouren.cn:9987，生成游客身份并进入软件测试专用频道7。登录至连接快照81ms，2个心跳RTT 5/6ms，双向静音，无发送/播放/录制语音、无记录其他成员。正常 leave 与WS 1000，测试进程关闭、回环端口回收。脱敏报告 target/stage4-real-guest/20270102-205644/result.json。该次仅验证连接，不是语音/长期压力测试；未改服务器、未上线。


## 阶段五
- `cargo test --workspace --locked`：76项常规测试（63前序+13新增），覆盖原7个队列/慢消费者场景、加严边界测试、双WS加密UDP模拟双向真实Opus帧、stop、输入静音、说话状态和误帧拒绝。假阻塞写任务在控制溢出时取消，另一个队列仍正常；不是外网压力测试。
- `python tests/compatibility/run-session-parity.py --frontend`：应再次验证原Kotlin完整状态、现有前端Gateway类断线恢复；新增同一前端类对两个本地模拟TS端的Codec4/5、停止、静音回调。
- `python tests/compatibility/run-voice-parity.py`：同机同协议同负载。每版两个WS、两个加密UDP端；合成非音乐诊断纯音在48kHz本地libopus编码20ms、4=mono/32kbps、5=stereo/64kbps；两方向每版72个有声包和2个停止，共74帧。其中8个预热不计时、64个样本；逐条等到另一端接收完整payload并按20ms间隔继续，不压力、不播放。Release优化的Rust嵌入服务和原Kotlin installDist（只读aggregate诊断Java启动器）实际同机测试，保存target/stage5-voice-parity各版P95/P99和独立的最大队列等待，按Kotlin+2/+5ms门槛。此本机比较未运行真实双端；真实TS6另授后验收见下。长测和Linux Docker尚未运行。

最终证据：
- target/stage4-parity/20270102-211317/result.json：KOTLIN_RUST_FULL_STATE_PARITY、ACTUAL_FRONTEND_GATEWAY_RECOVERY、ACTUAL_FRONTEND_GATEWAY_VOICE 均 PASS。
- target/stage5-voice-parity/20270102-211321/result.json：正常负载64个计时样本/版，Kotlin P95 1.4823ms / P99 2.4294ms，Rust Release P95 0.2116ms / P99 0.2317ms；原始队列最大普通帧等待0.109999ms→0.006ms，各74帧完整送达、过期与容量0，均通过+2/+5ms门槛。仅合成回环、网关及模拟UDP链路，不含麦克风、物理播放、真实网关公网或语音端到端人耳时延。旧实现会话/WS/TS活动资源归零，Rust连接和配额归零。


2027-01-02 21:20（UTC+08）用户另行明确授权真实双端语音；独立本机 Release 程序 c3841fa，两名新游客确认仅软件测试专用频道7内彼此存在，使用真实TS6通道Codec4、合成非音乐Opus，不依赖麦克风/播放或用户音频。第一次本机DEBUG启动WS出错、无语音/TS会话，独立回环两个鉴权/Pong通过后关闭日志重试。21:23轮24/24普通、6个正常stop、闭麦探针未转发，已经静音且停止后冗余空stop未收到致旧脚本过严失败；21:24轮24/24（含4个讲话中闭麦前普通）、5个正常stop、讲话中闭麦自动stop及说话状态清除、开麦恢复、冗余空stop也收到1个、闭麦有声探针仍0收到，PASS。两轮共48/48普通帧、11个正常stop及1个自动stop，Codec4匹配，无其他成员录制、无播放；两端leave、WS1000、本机进程与监听均回收。普通帧真实编码链路观测约4.45–6.77ms（不含采集/解码/播放、非长期统计），真实Codec5未验证（专用频道Codec4，Codec5已本地验证）。脱敏证据 target/stage5-real-voice/20270102-212228、20270102-212318、20270102-212412/result.json。第五阶段真实双端专项通过；真实物理声卡/UI播放、长测、Linux/Docker及其余业务仍待后续或独立授权；未改变生产。


## 阶段六专项验证
实际本机 Kotlin 09e2024 与 Rust 在合成加密UDP对端的频道创建、图标、差异编辑、移动排序、并发编辑/戳/踢、重复回码、封禁拒绝、改名、离开、资料、戳、移动离开事件、删除后的状态逐项一致；原前端 Gateway TypeScript 类通过对应操作、回调、状态及历史验收。HTTP密码清空/设置/权限拒绝及布尔快照实际双版本一致；并发、15秒超时、迟到回码、连接租约失效、鉴权、内容边界和正常 join 拒绝测试通过。证据 target/stage6-actions-parity/20270102-214207（comparison.log、server-settings.log、result.json）；前五期功能仍回归验证，无生产变化。
Windows fmt/check/Clippy、97项自动化测试（57 gateway+40 tsproto，较76项新增21项），夹具和 Release。

回归证据：target/stage4-parity/20270102-214455（完整快照、前端恢复和双向语音均PASS）；target/stage5-voice-parity/20270102-214459（同机普通负载每端74帧、64延迟样本、Rust无丢包，P95/P99 0.2197/0.2461ms，Kotlin 1.4226/1.6125ms）。指标仅为模拟WS+加密UDP链路，不含声卡/播放或公网。


## 阶段七聊天与本地存储
阶段七频道和私聊通过 sendtextmessage / notifytextmessage 真正回显确认，私聊按 peerUid 识别对方且不进入网关历史；频道按规范化地址与频道编号存储，90天、每频道300条、每服务器100个会话、时间游标分页，额外全局64MiB存储内存和1MiB单页软上限。JSONL 保持 SHA256前24位文件名及 server/cid/time/from/name/uid/text 字段；和旧版一样追加落盘，查询及重载时修剪旧数据，不静默改写旧历史原件；逐行防损坏，断尾隔离。128条独立历史工作队列，每会话8个挂起分页，旧连接代数拒绝响应。SQLite 原三表、索引/主键/字段/BLOB保留，重复绑定保留 created_at、事务化一次性OAuth state，5秒busy timeout、32条独立数据库工作队列、POSIX 0600、不可开库时独立降级，退出等待已接受任务。AUTH_DB_PATH 明确配置才打开账号数据库，实际登录、加解密和OAuth外部流程留阶段九。横幅 HXB1 文件兼容、32条/64MiB内存 LRU、64条/256MiB磁盘 LRU、16MiB图像限制、临时文件原子替换与损坏处理，16条独立缓存工作队列；现有 /server-banner/{key} 实现200/404/304、内容哈希 ETag 和缓存头，已缓存 ts3image 可随状态同步；实际 TS 文件拉取/上传阶段八。三个独立工作线程隔离语音与同步 I/O。

新增12项存储测试与4项WS/UDP/HTTP专项；实际 Kotlin 存储程序创建、Rust 读写和 Kotlin 再次读取。真实 SQLite 写锁期间双向 Codec4/5 合成 Opus 和 WS 业务 Pong 均通过，释放锁后写入成功；另有5秒busy失败后恢复、旧租约历史响应隔离和缓存HTTP/ETag 的实际测试。


阶段七最终 Windows 113/113（73 gateway + 40 tsproto），fmt/check/Clippy/Release、协议夹具均通过。证据：target/stage7-storage-parity/20270102-215930（三格式双向；还验证 Kotlin 读取 Rust 新建 SQLite）；target/stage7-chat-parity/20270102-215933（实际 Kotlin/Rust 聊天、原前端）；target/stage2-parity/20270102-220002（9个HTTP/静态/封面响应+2种WS鉴权，封面200原始字节/ETag、304、404）；target/stage6-actions-parity/20270102-215937、target/stage4-parity/20270102-215950 前序状态、密码、管理、前端语音与恢复均PASS；target/stage5-voice-parity/20270102-215955：64延迟样本，74帧Rust无丢包，P95/P99 Rust 0.2198/0.2254ms vs Kotlin 1.4929/2.6841ms。仅本机模拟链路，未测试真实账号、真实频道聊天或物理音频设备，未上线。阶段八继续实际文件上传/下载/资源清理，阶段九继续账号登录。


## 阶段八文件与媒体资源
阶段八真正接通 TeamSpeak ftgetfilelist/ftinitdownload/ftinitupload/ftcreatedir/ftdeletefile/ftrenamefile/ftstop 及服务器封面 serveredit。每连接4个活跃传输槽位，全局32、每会话16个文件请求、64个命令等待者、列表单并发串行且分组/结束通知按频道和目录正确归属；列表无标签超时先隔离旧通知，迟到终态后恢复；传输ID回绕避开活跃和迟到编号，独立return_code，15秒命令/槽位等待、10秒TCP连接、120秒数据I/O。所有TCP仅使用已通过策略的TS UDP同一IP和协商端口，连接代数、文件/头像令牌隔离、路径、频道密码哈希、请求Origin、资源取消统一检查。HTTP文件最大1GiB；下载先查目录与类型/大小，小于等于64KiB读满才返回200，大于阈值固定Content-Length、65,536字节块和2块有界背压队列流式；截断、提前EOF、元数据变化或超时释放TCP/槽位，已提交响应中止，不追加错误正文；上传逐块、不落盘，按Content-Length校验、同名409、取消时清理部分文件，改名同会话串行预查目标。TS头像4MiB、图标1MiB、每连接64项/32MiB媒体缓存，ts3image封面16MiB自动下载与共享HXB1缓存，5MiB合法封面HTTP真实上传、缓存及serveredit确认，旧连接及同URL不同请求序号结果不生效；SVG只允许读取必要的图标/封面并施加沙箱和nosniff。文件权限错误中文化，传输资源与回包同属当前连接。

本阶段不涉及用户账号头像上传/Matrix云头像、外部登录或OAuth；这些须阶段九账号功能接通（旧账号头像上限512KiB）。测试只用本机隔离合成文件、模拟TS及旧Kotlin固定基准；真实服务器文件不读写、不上线。Linux Docker实际运行与长期压力专项留后续。

实际双版本文件HTTP与WS完整对照、原前端 Gateway 文件列表和下载通过：target/stage8-files-parity/20270102-222704。实际 HTTP 1GiB完整流式测试25.21秒；100轮每轮三条阻塞下载随会话断开，另一会话心跳/1024字节下载正常，传输槽位、等待者、全局许可逐轮归零，70.11秒。四槽、第五请求等待、取消、协商中断、重连、阻塞读超时504和上游RST502、上传取消/断开、短/空EOF、元数据异常、旧URL回调、缓存未命中都验证。


深度复审前最终 Windows 全量回归：127/127（80 gateway +47 tsproto），fmt/check/Clippy/Release均通过，完整日志 target/stage8-final-20270102-222801/tests.log，含100轮断连/1GiB/槽位和上传取消。前序回归 target/stage2-parity/20270102-223109、target/stage7-storage-parity/20270102-223112、target/stage7-chat-parity/20270102-223116、target/stage6-actions-parity/20270102-223119、target/stage4-parity/20270102-223133 通过；target/stage5-voice-parity/20270102-223138：74帧、64延迟样本、Rust无丢包，Rust P95/P99 0.5249/0.6899ms vs Kotlin 2.2602/2.6295ms，普通负载本机模拟，不是公网或物理设备。用户22:31要求最高推理子代理复审，复审结果另记。


## Ultra 深度复审补记
用户22:31明确授权一名最高可用GPT子代理深度复审；GPT-6.3 Astra 不受当前Codex ChatGPT账户支持，实际 GPT-6.2 Astra / Ultra 执行。修复5类边界：文件/封面回包满时等待有界队列且可由会话取消，历史查询提交前预留回包槽位防止pending永远占住；服务器拒绝封面设置前不发布公开缓存，上传前先准入并受连接代数取消保护；自动读取/发布使用规范化TS服务器地址+gfx作用域的新32位十六进制缓存键，不同服务器同URL不会串图。保留HXB1原文件格式、旧缓存键函数及旧公开直链直接读取，不能确认来源的旧盘条目不自动归属/改写/迁移，新作用域需要重新下载；迟到相反方向传输开始不会误触发删除或停止。新增5个定向回归、扩展真实HTTP/WS双服务器隔离测试；子代理定向全部通过。


Ultra复审后最终回归 Windows 132/132（84 gateway +48 tsproto）通过，fmt/check/Clippy/Release、协议夹具通过；1GiB与100轮零残留重新通过。最终证据 target/stage8-ultra-review-final-20270102-223939/tests.log、target/stage8-files-parity/20270102-224259（实际Kotlin/Rust文件、前端Gateway）、target/stage2-parity/20270102-224319、target/stage7-storage-parity/20270102-224321、target/stage7-chat-parity/20270102-224325、target/stage6-actions-parity/20270102-224329、target/stage4-parity/20270102-224343、target/stage5-voice-parity/20270102-224347。隔离普通模拟语音64样本，74帧零丢包；Rust P95/P99 0.3897/0.4706ms vs Kotlin 2.0952/3.4414ms，不含设备/公网。

## 阶段九账号与登录系统

真实网关到独立模拟服务的测试、Kotlin 跨实现对照及待授权真实账号项目见[第九阶段说明](stage9-account.md)。

## 阶段十：阶段十隔离验证

新测试：rtc_stage10，rtc::stream_bridge::tests、rtc::provider::tests、rtc::tests。可选使用原前端编译产物运行测试 original_frontend_rtc_http_and_gateway_stream_callbacks；见下述专页。不需要屏幕捕获、供应商账号或外部网络。 [实现与复测](stage10-rtc.md)。

## 第十一阶段：完整兼容性验收

[本机证据、可重跑检查及尚待授权的验收](stage11-parity.md)。模拟提供方不能替代真实账号/媒体；本阶段不部署。
