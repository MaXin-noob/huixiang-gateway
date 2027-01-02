<div align="center">

# 回响 Gateway

**浏览器即客户端，打开网页就能连 TeamSpeak。**

[![GitHub](https://img.shields.io/badge/GitHub-huixiang--gateway-181717?logo=github&logoColor=white)](https://github.com/MaXin-noob/huixiang-gateway)
[![Kotlin](https://img.shields.io/badge/Kotlin-JVM%2017-7F52FF?logo=kotlin&logoColor=white)](https://kotlinlang.org/)
[![Ktor](https://img.shields.io/badge/Ktor-3.2.3-087CFA?logo=ktor&logoColor=white)](https://ktor.io/)
[![License](https://img.shields.io/badge/License-MIT%20%2F%20GPL--3.0-blue.svg)](LICENSE)

</div>

「回响」网页版的服务端 / 网关组件。它把 TeamSpeak 的 UDP 协议封装成 WebSocket 与 HTTP 接口，让浏览器用户**不用下载、安装和配置官方 TeamSpeak 客户端**，打开网页就能连接 TeamSpeak 服务器：进入频道、语音通话、文字聊天、管理频道和文件。

一句话：**Gateway 负责和 TeamSpeak 说话，浏览器负责把说话的人接进来。**

> 本项目是非官方开源实现，与 TeamSpeak Systems GmbH 没有隶属或背书关系。TeamSpeak 是其权利人的商标。

## ✨ 为什么是回响 Gateway

| | 传统方式 | 回响 Web |
| --- | --- | --- |
| 上手 | 下载并安装对应平台的官方客户端 | 打开浏览器网页 |
| 连接 | 启动客户端后填写服务器地址 | 填写服务器地址或打开邀请链接即可进入 |
| 跨端 | 每个平台分别安装 | 页面统一，浏览器直接使用 |
| 更新 | 客户端与服务器两端分别升级 | Web 页面更新后立即生效 |
| 语音链路 | 客户端直接连接 TeamSpeak | 网关代持 UDP 连接，浏览器通过网页语音通信 |

> 回响的前端页面、网关和桌面壳可以独立部署与演进；本仓库只包含**网关与协议栈**。

## 🚀 核心能力

### 🎙️ 语音与在线状态
- 浏览器端 Opus 语音通话，网关代持与 TeamSpeak 服务器的 UDP 音频与信令连接。
- 频道树、成员列表、说话状态等以状态快照推送；支持进入 / 切换频道、频道密码与静音状态同步。
- 麦克风 / 扬声器音量、说话方式由网页端控制；音频帧直通，不在网关转码。

### 🧩 频道与成员管理
- 频道创建、编辑、删除、排序与父子层级调整；支持头像、类型、人数上限、密码等设置。
- 成员昵称修改、踢出频道、踢出服务器与封禁；权限统一由 TeamSpeak 服务器判定。
- 服务器设置只提供 **服务器封面（banner）** 与 **服务器密码** 两项；其他服务器属性不在网页端开放。

### 💬 文字聊天与账号
- 频道文字聊天与频道聊天历史；支持 myTeamSpeak 登录、云书签、好友与账号头像。
- 在线好友可通过服务器私聊；离线好友支持云端聊天（Matrix）；游客与登录态分离。
- 可选 GitHub OAuth 和 Mapay（QQ、微信、支付宝）。用户先登录 myTeamSpeak 完成绑定，之后可通过第三方账号恢复有效的 myTeamSpeak 会话。网关提供绑定状态查询和解绑接口。
- 普通「记住登录」会话保存在进程内存中，网关重启后失效。第三方绑定另存于 SQLite，包含账号标识及加密的会话快照。自建时请按[部署手册](deploy/DEPLOY.md)配置持久化目录、密钥和回调地址。

### 📁 频道文件
- 浏览、下载、上传、新建文件夹、改名、删除；文件保存在 TeamSpeak 服务器，官方客户端、安卓端与网页端看到同一批文件。
- 文件字节通过 HTTP 传输，WebSocket 只承载控制与信令，便于显示进度与取消操作。

### 🖥️ 屏幕共享与网页直播
- 屏幕共享信令、WebRTC 点对点观看与开播。
- 可选 LiveKit 或火山引擎 RTC 网页直播，单个网关实例只启用一家。主播只上行一路，由服务商分发给同频道观众。网关通过 `POST /rtc/token` 签发凭据、通过 `POST /rtc/state` 接收开播和停播通知。
- 摄像头共享入口当前不提供。

### 🖼️ 服务器封面缓存
- 服务器封面的共享缓存：内存命中快速返回，磁盘持久化让网关重启后仍可复用已缓存封面。
- 对外保持原有封面 URL、ETag 与浏览器缓存语义；下载失败不写入缓存。

### 🔐 服务器封面与密码设置

服务器设置当前只提供两项，权限与参数能否生效由 TeamSpeak 服务器判定：

| 接口 | 请求 | 说明 |
| --- | --- | --- |
| `POST /server/banner` | 原始图片字节，`Content-Type: image/png` 等 | 接受 PNG / JPEG / WebP / GIF，大小不超过 5MB；按当前 banner 配置上传新文件，再用 `serveredit` 把 `virtualserver_hostbanner_gfx_url` 指向新封面。 |
| `POST /server/password` | JSON `{"password":"..."}` | 设置服务器密码，空字符串清除密码；密码不会写入网关日志或回显。 |

- 两个接口都必须携带文件会话令牌 `X-File-Token`，并通过 `ALLOWED_ORIGINS` 的 `Origin` 校验；前端单独部署到 `https://ts.xinmouren.cn` 时，生产环境应把 `ALLOWED_ORIGINS` 设为该地址（多个来源用逗号分隔）。
- 成功返回 `{"ok":true}`，失败返回可读的 JSON 错误；TeamSpeak 权限不足会转换成中文提示（如“没有权限修改服务器设置”），不会让当前 WebSocket 会话断开。
- WebSocket 状态快照的 `serverInfo` 只新增 `passwordRequired` 布尔值（读不到时为 `null`），不返回实际密码。

### 🛡️ 连接安全
- 网关默认拒绝解析到内网或回环地址的 TeamSpeak 目标，避免成为开放代理；只有经过明确配置的目标才可放行。
- 文件、头像与封面等媒体接口按能力拆分，不暴露网关内部文件系统。

## 🏗️ 架构

```text
浏览器（回响 Web 前端）
   │  WebSocket：频道树 / 成员状态 / 语音帧 / 实时信令
   │  HTTP：文件、头像、服务器封面与设置
   ▼
回响 Gateway（Ktor + Netty）
   ├─ WebSocket / HTTP 网关与会话管理
   ├─ 账号、聊天、文件、缓存、媒体信令等能力
   └─ tsproto：纯 Kotlin TeamSpeak 协议栈（UDP）
   │
   ▼
TeamSpeak 服务器

浏览器 ──WebRTC──► LiveKit 或火山引擎 RTC（可选，网页直播）
```

- **纯 Kotlin 协议栈**：`tsproto/` 不依赖 Android，JVM 网关与 Android 客户端可复用同一套 TeamSpeak 协议实现。
- **浏览器零安装**：用户只需要浏览器，不需要下载或运行官方 TeamSpeak 客户端。
- **网关独立部署**：前端页面单独托管，Gateway 是独立容器 / 服务，通过 WebSocket 与 HTTP 和页面通信。

## 🛠️ 技术栈

| 层面 | 使用 |
| --- | --- |
| 语言 / 运行时 | Kotlin，JVM 17 目标 |
| HTTP / WebSocket | Ktor 3.2.3 + Netty |
| TeamSpeak 协议 | `tsproto`（纯 Kotlin，UDP，移植自 PocketTS） |
| 媒体 / 语音 | 浏览器端 Opus 编解码、WebRTC；可选 LiveKit 或火山引擎 RTC |
| 数据 | SQLite JDBC 保存第三方绑定和授权状态，频道历史与封面缓存使用文件目录 |
| 测试与日志 | `kotlin.test` + JUnit Platform；Logback |
| 构建与镜像 | Gradle Wrapper；JDK 构建、JRE 运行的多阶段 `Dockerfile` |

## ⚡ 快速开始

### 环境要求
- JDK 17 或更高版本，并确保系统能找到 `java` 命令。
- 如果要构建容器镜像，需要 Docker。

### 本地构建
```bash
# 编译网关与协议栈
bash ./gradlew -p gateway build --console=plain

# 生成可运行的安装分发包
bash ./gradlew -p gateway installDist --console=plain

# 运行测试
bash ./gradlew -p gateway test --console=plain
```

Windows 环境可将 `bash ./gradlew` 换成 `gradlew.bat`。

### 容器镜像
```bash
docker build -t huixiang-gateway .
```

容器部署、运行参数与配置方式请参考 [deploy/DEPLOY.md](deploy/DEPLOY.md)；本文不展开具体部署配置。

## 📂 项目结构

```text
.
├─ gateway/          # 网关服务：路由、会话、文件 / 聊天 / 账号 / 媒体能力
│  ├─ src/main/kotlin/web/   # 入口 web.GatewayKt
│  └─ test/                  # 网关测试与联调脚本
├─ tsproto/          # 纯 Kotlin TeamSpeak 协议栈（UDP）
├─ deploy/           # 部署文档与配置（见 DEPLOY.md）
├─ Dockerfile        # 网关独立容器镜像
├─ gradle/           # Gradle Wrapper
├─ CHANGELOG.md      # 变更记录
├─ LICENSE           # MIT 许可
└─ README.md
```

## 模块职责（两期架构重构与稳定性）

单一 Ktor/Netty 进程和原有 TeamSpeak UDP 栈不变。启动入口仍是 `web.GatewayKt`，容器健康入口仍为 `web.HealthCheckKt`。

| 位置 | 职责 |
| --- | --- |
| `web/Gateway.kt` | 环境配置、数据库/历史初始化、插件安装、各路由装配 |
| `web/routes/` | Auth/GitHub/Mapay/Account/File/Media/Server/Rtc/Static 九组 Ktor 路由 |
| `web/security/` | Origin、访问口令、内部主机限制、来源 IP、文件路径、会话 Cookie/身份 |
| `web/websocket/WebSocketRoute.kt` | 握手、每标签页会话、认证后恢复账号、单一发送协程与关闭 |
| `web/websocket/MessageDispatcher.kt` | JSON 消息分派、语音二进制解析（codec 4/5，保留空帧） |
| `web/websocket/ConnectionLimiter.kt` | 原单 IP 4、全局 96 连接限制 |
| `web/WebSession.kt` | 当前 TS 连接和会话资源的唯一所有者；保留原入口和同步边界 |
| `web/session/` | ChannelActions、ClientActions、SessionChat、SessionFiles、SessionMedia、SessionLive、SessionServerSettings、SessionSnapshot、SessionEvents |
| `web/session/SessionSnapshot.kt` | 只读构造状态、频道树与成员字段；120ms 合并推送仍由会话协调 |
| `web/session/SessionEvents.kt` | 按原顺序处理 TS 回调：文件应答、更新前事件、模型、媒体和信令 |
| `tsproto/` | 底层协议、账号/文件/加密实现，现有文件传输修复保留 |

一期采用包内 `internal` 扩展操作来拆分真实业务方法体，WebSession 保留单一状态所有权和 HTTP/WS 调用入口；不会引入 DI、事件总线或复制状态。回调原有的会话锁、TS 线程约束和状态快照顺序不变。媒体缓存保持原容量和磁盘路径。第二期在此基础上统一连接生命周期与资源管理，保留原对外协议、Ktor 版本和部署方式。

### 二期稳定性与实时通信

- `web/session/SessionLifecycle.kt`：每次连接有独立代次，断开先失效旧连接、解绑直播、清空待操作与媒体队列，再释放传输、缓存、TS 连接等；标签页账号状态与连接状态分离，最终关闭重复执行安全。文件列表与封面异步任务采用有界队列，旧代次结果不得修改新连接。
- `web/session/PendingOperations.kt`：频道操作使用唯一内部应答标识与 15 秒单调时钟超时，区分后续图标步骤，重复或迟到应答不会重复完成；断开回收，超时不自动重发。服务器设置保留 15 秒等待上限。
- `web/websocket/OutboundQueue.kt`：每个连接独立有界队列，最多 256 项；普通语音至多 64 帧、每说话者 6 帧，等待 120ms 即淘汰；容量不足先淘汰旧普通语音，控制消息及停止语音帧保持顺序。若仅剩受保护消息仍超容量，主动关闭该慢连接（1013，无法发送关闭帧时取消连接），不拖累其他用户。
- `tsproto/FileTransfer.kt`：保留既有短读与下载中断修复，补充上传中断、输入流/传输 socket、排队名额和断开清理。
- `web/GatewayDiagnostics.kt`：汇总活动会话/TS/WS、待操作与传输数、工作线程、JVM 堆/CPU、语音队列峰值与等待、容量/过期淘汰、慢连接断开、超时与资源清理异常；异常摘要限频，不记录音频内容或凭据，无新增公开监控端点。

常规本地验证（无需真实服务）：`.\\gradlew.bat -p gateway test build installDist --console=plain`。真实双端、压力、`gatewayDownloadSoak` 与长测必须获本轮授权，不能默认进入 CI。


## 🔗 相关仓库

| 仓库 | 说明 |
| --- | --- |
| [huixiang-gateway](https://github.com/MaXin-noob/huixiang-gateway) | 本仓库：服务端网关与 TeamSpeak 协议栈 |
| [huixiang-web](https://github.com/MaXin-noob/huixiang-web) | Web 前端：浏览器里的「回响」界面 |
| [huixiang](https://github.com/youareanimal/huixiang) | Android 客户端 |

同系列还提供 Windows 桌面端（`huixiang-win`，Tauri 2 薄壳加载同一 Web 页面）；它不是本仓库的一部分。

## 📄 许可与致谢

- 本仓库除 `tsproto/` 外的自有代码采用 **MIT License**，见 [LICENSE](LICENSE)。
- `tsproto/` 移植自开源项目 [PocketTS](https://github.com/korppujauho/pocketts)（作者 KorppuJauho），按 **GPL-3.0** 发布，见 [tsproto/LICENSE](tsproto/LICENSE) 与 [tsproto/NOTICE.md](tsproto/NOTICE.md)。
- 感谢 PocketTS 作者与所有贡献者。
