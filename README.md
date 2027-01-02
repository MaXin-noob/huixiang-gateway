# 回响 Gateway Rust

原网关仓库现在承载 Rust 实现；Kotlin 固定参考版本 `09e2024e83900512cef22ca5e81367865803335c` 仍可从 Git 历史独立检出。

## 阶段十二：容器化与上线准备（不代表已切换生产）

见[部署契约、数据权限与回滚手册](docs/stage12-release.md)、[原版兼容性证据及限制](docs/stage11-parity.md)及 [NOTICE](NOTICE.md)。Windows/Linux 例行 CI 和独立合成容器演练都不执行生产部署；实际切换须另获授权。下列早期阶段描述为历史记录，不是当前功能或门禁结论。

### 十期：直播与共享

网页直播支持 LiveKit 或火山 RTC（二选一），同一 TS 服务器、同一频道内可并行开播；原生共享则转发信令，媒体不经过网关。连接保留原有语音、文件及账号路径。不配置 RTC 时仅停用网页直播。见[阶段十实现、复测与未验证项](docs/stage10-rtc.md)。

### 九期：账号与登录系统

- 已接通 myTeamSpeak、同步身份/书签/联系人、记住登录、GitHub/Mapay 绑定恢复、Matrix 云聊及账号语音身份。外部账号全用独立模拟服务；不代表现网账号、实际设备或生产切换已验收。模块索引、配置、验证方式见 [阶段九账号文档](docs/stage9-account.md)。

- Cargo Workspace：gateway 单向依赖 tsproto，锁定 Rust 1.100.1 与 Cargo.lock。
- Axum + Tokio 实际 HTTP/WS 监听；默认 127.0.0.1:8080。实现 /healthz、/auth、/ws 的基础鉴权及业务 ping/pong、Origin/CORS、每地址4/全局96限额、帧上限、静态 SPA、优雅关闭。
- 独立健康检查程序实际建立三条连接匹配业务 Pong，8秒总时限，不执行重启。
- TeamSpeak 地址与邀请链接、DNS SRV/TSDNS、命令节流、有界可靠UDP/重传/分片/QuickLZ、P-256身份、Edwards license、AES-EAX及握手原语已实现，通过Kotlin合成向量与本机模拟旧握手；持续TS UDP Actor、游客身份生成/导入、频道与成员树、连接代数、注册表和恢复协议已接通并在隔离模拟服务验证；真实TS6游客连接专项已获授权并通过（测试频道7、双向静音、无语音、正常退出）；已接通 WebSocket ↔ TeamSpeak 加密 UDP 的 Codec4/5 双向语音与停止帧，原样转发、闭麦保护、有界低延时队列及慢连接隔离；本地模拟验收通过。真实 TS6 双端合成Opus专项已获授权并通过（48/48，正常停止、闭麦、恢复；未测试物理捕获和播放）。**账号与直播控制面现已实现；综合验收、真实 RTC 媒体验收及生产切换仍待后续**。未实现的明确业务接口显式返回 501，而不是静态页面伪装成功。
- 阶段六实现频道创建/差异编辑/排序/删除（创建后独立图标权限命令）、昵称/离开状态/成员踢出和封禁/戳一戳/公开资料、按序服务器事件及100条内存历史、普通及恢复 join 的独立回码。每个会话单Actor拥有操作结果，256个有界逻辑操作（含资料和密码请求）、每次最多8个命令、15秒单调截止、图标二阶段新截止、过期/重复/旧代回码不重用。操作超时提示用户确认服务器状态，不自动重试。密码 POST /server/password 经 Origin、X-File-Token 和当前代租约检查，64KiB/5秒读取限制，HTTP请求经32条有界邮箱到当前会话、同一密码编辑串行、15秒结果期限，回显脱敏，快照只提供布尔/未知。封面 POST /server/banner 已接通来源、会话、5MiB和图片类型/魔数边界及安全目录/文件名/URL工具；有效上传已由阶段八 RS-032 接通文件传输，阶段七 RS-028 实现磁盘缓存。未连接真实管理员、未修改真实服务器频道/成员/权限/密码。
- 阶段七频道和私聊通过 sendtextmessage / notifytextmessage 真正回显确认，私聊按 peerUid 识别对方且不进入网关历史；频道按规范化地址与频道编号存储，90天、每频道300条、每服务器100个会话、时间游标分页，额外全局64MiB存储内存和1MiB单页软上限。JSONL 保持 SHA256前24位文件名及 server/cid/time/from/name/uid/text 字段；和旧版一样追加落盘，查询及重载时修剪旧数据，不静默改写旧历史原件；逐行防损坏，断尾隔离。128条独立历史工作队列，每会话8个挂起分页，旧连接代数拒绝响应。SQLite 原三表、索引/主键/字段/BLOB保留，重复绑定保留 created_at、事务化一次性OAuth state，5秒busy timeout、32条独立数据库工作队列、POSIX 0600、不可开库时独立降级，退出等待已接受任务。AUTH_DB_PATH 明确配置才打开账号数据库，阶段九已接通登录、加解密和OAuth外部流程。横幅 HXB1 文件兼容、32条/64MiB内存 LRU、64条/256MiB磁盘 LRU、16MiB图像限制、临时文件原子替换与损坏处理，16条独立缓存工作队列；现有 /server-banner/{key} 实现200/404/304、内容哈希 ETag 和缓存头，已缓存 ts3image 可随状态同步；实际 TS 文件拉取/上传已由阶段八接通。三个独立工作线程隔离语音与同步 I/O。
- 阶段八真正接通 TeamSpeak ftgetfilelist/ftinitdownload/ftinitupload/ftcreatedir/ftdeletefile/ftrenamefile/ftstop 及服务器封面 serveredit。每连接4个活跃传输槽位，全局32、每会话16个文件请求、64个命令等待者、列表单并发串行且分组/结束通知按频道和目录正确归属；列表无标签超时先隔离旧通知，迟到终态后恢复；传输ID回绕避开活跃和迟到编号，独立return_code，15秒命令/槽位等待、10秒TCP连接、120秒数据I/O。所有TCP仅使用已通过策略的TS UDP同一IP和协商端口，连接代数、文件/头像令牌隔离、路径、频道密码哈希、请求Origin、资源取消统一检查。HTTP文件最大1GiB；下载先查目录与类型/大小，小于等于64KiB读满才返回200，大于阈值固定Content-Length、65,536字节块和2块有界背压队列流式；截断、提前EOF、元数据变化或超时释放TCP/槽位，已提交响应中止，不追加错误正文；上传逐块、不落盘，按Content-Length校验、同名409、取消时清理部分文件，改名同会话串行预查目标。TS头像4MiB、图标1MiB、每连接64项/32MiB媒体缓存，ts3image封面16MiB自动下载与共享HXB1缓存，5MiB合法封面HTTP真实上传、缓存及serveredit确认，旧连接及同URL不同请求序号结果不生效；SVG只允许读取必要的图标/封面并施加沙箱和nosniff。文件权限错误中文化，传输资源与回包同属当前连接。
- 本阶段不涉及用户账号头像上传/Matrix云头像、外部登录或OAuth；这些须阶段九账号功能接通（旧账号头像上限512KiB）。测试只用本机隔离合成文件、模拟TS及旧Kotlin固定基准；真实服务器文件不读写、不上线。Linux Docker实际运行与长期压力专项留后续。
- 用户22:31明确授权一名最高可用GPT子代理深度复审；GPT-6.3 Astra 不受当前Codex ChatGPT账户支持，实际 GPT-6.2 Astra / Ultra 执行。修复5类边界：文件/封面回包满时等待有界队列且可由会话取消，历史查询提交前预留回包槽位防止pending永远占住；服务器拒绝封面设置前不发布公开缓存，上传前先准入并受连接代数取消保护；自动读取/发布使用规范化TS服务器地址+gfx作用域的新32位十六进制缓存键，不同服务器同URL不会串图。保留HXB1原文件格式、旧缓存键函数及旧公开直链直接读取，不能确认来源的旧盘条目不自动归属/改写/迁移，新作用域需要重新下载；迟到相反方向传输开始不会误触发删除或停止。新增5个定向回归、扩展真实HTTP/WS双服务器隔离测试；子代理定向全部通过。
- 原 97 项测试台账：64 完整迁移通过，3 部分通过，30 待迁移。Windows Ultra复审后132项全量测试通过；实际本机 Kotlin/Rust 的9个 HTTP/静态/封面响应和2种 WS 鉴权场景对照全部通过。不是完整30接口兼容。
- GitHub CI 定义和容器配置已更新；无远端、本机无 Docker CLI，未宣称 Linux Docker 实际通过。

## 开发验证（本机隔离）

```powershell
node tests/compatibility/compare.mjs --fixtures
cargo fmt --all -- --check
cargo check --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --release -p gateway --bins --locked
.\target\release\gateway.exe --version
python tests/compatibility/run-local.py
python tests/compatibility/run-session-parity.py --frontend
python tests/compatibility/run-session-parity.py --actions --frontend
python tests/compatibility/run-session-parity.py --chat --frontend
python tests/compatibility/run-storage-parity.py
python tests/compatibility/run-session-parity.py --files --frontend
python tests/compatibility/run-voice-parity.py
```

对照脚本依赖原 Kotlin 固定基准且已有 installDist 产物，使用两个独立动态回环端口、合成数据及自己的测试口令并清理本轮进程。第四阶段对比实际 Kotlin/Rust 状态（剔除随机 token 和动态UDP地址）并运行原前端 Gateway 类断线恢复；仅使用本地假 UDP 服务器。第五阶段对照为两个本机WS、两个固定加密UDP模拟端及合成Opus，普通负载比对Kotlin/Rust Release P95/P99和队列等待，不是实际设备通话。第六阶段使用同一隔离流程比较频道成员操作、事件、密码与现有前端 Gateway 类。第七阶段实际使用旧 Kotlin 创建隔离 SQLite/JSONL/HXB1 后 Rust 读取与修改、再用 Kotlin 核对，同时本机模拟双版本聊天和原前端回调。第八阶段实际 Kotlin/Rust 文件协议/HTTP/原前端联调，1GiB精确流及100轮断连回归。不要将本机候选接入正式服务。真实账号、双端语音、压力长测、切换生产须单独授权。

参见 [架构说明](docs/architecture.md)、[兼容基线](docs/compatibility.md)、[配置](docs/configuration.md)、[协议](docs/protocol.md)、[测试](docs/testing.md)、[许可](NOTICE.md)。

## 第十一阶段：完整兼容性验收

[本机证据、可重跑检查及尚待授权的验收](docs/stage11-parity.md)。模拟提供方不能替代真实账号/媒体；本阶段不部署。
