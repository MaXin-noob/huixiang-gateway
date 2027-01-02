# 阶段十：直播与共享（RS-037～040）

本阶段在 Rust 候选实现直播控制面。屏幕/摄像机画面及系统声音不经过网关，未引入转码器或录屏权限。阶段十不替代完整性能验收，不涉及生产部署。

| 模式 | 前端与网关交换 | 媒体去向 |
|---|---|---|
| TS 原生共享/观看 | WebSocket stream ↔ TS 的 setupstream、requeststreaminfo、joinstreamrequest、respondjoinstreamrequest、streamsignaling、stopstream | 浏览器/原生对端的 WebRTC |
| 网页直播 | /rtc/token 授权；/rtc/state 开停；同频道收 weblive，晚加入者从 state.webLive 初始化 | 浏览器通过相应 SDK 连接 LiveKit 或火山 RTC |

## 模块索引

- tsproto/command/stream.rs：TS 命令转义。gateway/rtc/stream_bridge.rs：每个 TS 连接的主播、观众、目标、流 ID 和命令应答。rtc/sdp.rs：按观众、按 payload 保存 H.264 原值，剔除无效 payload 和旋转扩展，修正 answer 版本和共享发送级别。session/streams 只负责桥接实际 TS/WS 队列。
- rtc/routes.rs 校验 HTTP 请求。provider.rs 选择厂商，生成房间标识；livekit.rs、volcengine.rs 分别签发两种令牌。rtc/mod.rs 管理成员和发布者，广播在同一个叶子锁内入队，不持锁做网络 I/O。

## 授权、角色与清理

- 两套完整配置不能共存；显式厂商必须有对应密钥，未知厂商拒绝启动。未指定、两者都不完整时仅禁用网页直播，原生信令和普通语音不依赖提供商。[环境变量](configuration.md)；不要把真实密钥写入源码、日志或浏览器。
- 两条 POST 均校验 Origin 与当前标签页 X-File-Token。只有布尔类型 publish=true 才是主播；房间是 r_ 加上规范化 serverKey、分隔符和频道 ID 的 SHA-1 摘要前 24 个十六进制字符。摘要只用于命名。房间、昵称、TS clientId 来自网关会话，不信任请求体指定的房间、身份或额外权限。
- LiveKit 返回 ok/provider/url/token，HS256 JWT 允许入房及订阅、按需发布、禁止发布 data。火山返回 ok/provider/appId/room/userId/token，保留 001 版本、标准 Base64、小端长度、权限表及 HMAC。两种角色均使用 p/v 加数字 clientId，令牌有效期 6 小时。
- 无会话 401；没配置时 /rtc/token 返回 503；未连接或未入频道 409；停止直播幂等。切频道、退出、异常断线和复用 clientId 仅清理拥有者。请求正在读取时离开再重入同一频道，不能用旧成员资格开启、停止新直播。已经签出的服务商令牌保留旧版有效期；网关清理本地状态不等于服务商实时吊销令牌。
- 原生桥接按返回码关联当前请求。共享与观看可并行；ICE 按目标定位到正确的流，观众的 SDP 映射互相隔离。拒绝、撤销、退出、流终止、重新协商和重连分开处理。SDP/ICE 有尺寸上限且不记日志。

## 如何复测

    cargo fmt --all -- --check
    cargo check --workspace --all-targets --offline --locked -j 2
    cargo clippy --workspace --all-targets --offline --locked -j 2 -- -D warnings
    cargo test --workspace --offline --locked -j 2
    cargo build --workspace --release --offline --locked -j 2
    node tests/compatibility/compare.mjs
    python tests/compatibility/run-rtc-frontend.py

- rtc_stage10.rs：HTTP/WS 连临时网关，合成 TS UDP 对端实际收发原生命令；摄像头配置单测及双端屏幕共享信令、H.264、ICE、重连和协商；多个发布者在同频道收消息，异频道/异服务器看不到广播，TS 主动移动及浏览器断开后验证清理。
- stream_bridge_tests.rs 逐项迁移 12 个固定 Kotlin 断言，还包括迟到事件、错误目标、尺寸和并行观看/共享；provider::tests 验证选择/缺项/冲突；rtc::tests 验证房间成员资格。97 条原测试见 tests/compatibility/test-ledger.json。
- 可选 STAGE10_SYNTHETIC_RTC_DIR 指向已有临时目录：actual_http_grants_scope_errors_and_provider_interop 会保存四份合成 HTTP 响应 rtc-http-tokens.json。所有密钥在测试代码中明确为虚构。固定 Kotlin 09e2024 的独立对照覆盖 15 种启动配置、7 套可启动配置 × 10 个 HTTP 请求；原签名器和独立 HMAC 解析用于验证四个实际 Rust HTTP 令牌的角色、房间、权限、时效。
- run-rtc-frontend.py 离线加载原前端 gateway.ts 和 weblive.ts，Node HTTP 仅限回环，调用原 fetchLiveKitToken、reportLivePublishing、Gateway.stream，并接收 onWebLive、onStream。不加载供应商 SDK，不捕获摄像头、麦克风或屏幕。
- **未验证**：真实浏览器屏幕或摄像头采集/显示、实际 TS 客户端解码播放、两家线上 RTC 入房/媒体互通、公网 NAT/ICE、长期直播压力及生产切换。真实媒体验收应另行授权，使用测试账户和频道。

### 独立 Kotlin 复测入口

- 先构建固定旧 Kotlin 和 Rust Release，在 Rust 仓库根目录依次运行 `python tests/compatibility/run-rtc-parity.py kotlin`、`python tests/compatibility/run-rtc-parity.py rust`。15 种配置启动结果及 70 项无会话/Origin/健康 HTTP 响应逐项比较，差异非零即失败；证据在 `target/stage10-rtc-parity/`。
- 使用合成临时目录作为 `STAGE10_SYNTHETIC_RTC_DIR`，运行 `cargo test --offline --locked -p gateway --test rtc_stage10 actual_http_grants_scope_errors_and_provider_interop -- --exact`；随后 `python tests/compatibility/verify-rtc-tokens.py <合成目录>/rtc-http-tokens.json`。脚本编译 `tests/fixtures/tsproto/Stage10RtcFixture.java` 调用固定 Kotlin 的真实 roomName/LiveKit.sign/VolcRtc.generate，并独立验证 HMAC、角色、房间、TTL、claims、权限表。仅使用虚构密钥/回环测试，不访问真实服务商。
- 最终 Windows 自动化全量 167 passed / 0 failed / 1 ignored（原前端可选专项）；另执行该专项 1 passed，LiveKit 与火山两个前端路径通过。fmt/check/Clippy 全目标 -D warnings/Release 及协议夹具通过。真实媒体仍待阶段十一及独立授权。
