# 阶段九：账号、第三方登录和云聊天（RS-033～036）

本阶段改动只在 Rust 网关。网页仍使用原有 HTTP/WS 契约，原 Kotlin 服务、前端、Windows 壳及生产数据未改。以下验收为本机隔离候选，不是实际账号验收或部署报告。

| 编号 | 生产代码 | 实现以及隔离验收 |
|---|---|---|
| RS-033 | `crates/gateway/src/account/{net,proto,myts,runtime,routes}.rs` | 邮箱密码/OTP、登录失败原因、刷新资料、头像设置/删除。测试通过真正 WS/HTTP 驱动本地仿真账号服务；头像上传检查体积/格式/尺寸、会话、Origin 和签发上传目标。 |
| RS-034 | `myts.rs`、`runtime.rs`、`keys.rs`、`websocket/connection.rs` | 书签、联系人/公开显示名、同步身份、记住登录。WS 只公开身份摘要；退出清空标签页数据、取消进行中的请求；关闭 TS 语音不等于退出账号。 |
| RS-035 | `oauth.rs`、`routes.rs`、`storage/auth.rs` | GitHub 和 Mapay 的授权、回调、绑定、状态、解绑与恢复；QQ、微信和已有的支付宝适配，状态接口只展示前两者。三张 SQLite 表与旧版兼容；数据库中保存加密快照而不是密码。 |
| RS-036 | `matrix.rs`、`voice.rs`、`session/mod.rs`、`tsproto/src/client.rs` | 服务发现、账号云聊登录、私聊房间同步/打开/创建、历史/已读/发消息以及断开重连。加密房用于只读展示，不解密，也不退化成明文发送。语音身份使用当前账号授权材料；不向前端导出私钥。 |

## 原前端契约

已对照前端 `src/gateway.ts` 的方法与回调分派、`src/protocol.ts` 类型，以及旧网关的 AccountSession/CloudChatSession。账号帧为 `account(login: email/password/otp, refresh, logout)`；云聊为 `cloud(connect, disconnect, refresh, open: friendId, send: roomId/text, history: roomId, read: roomId/eventId)`。回包保留：
- `account` 的 phase、username、email、avatarUrl、identities、identitiesLoading/Error、error、fileToken；每条身份只有 id、name、nickname、ts6Uid。书签与联系人按原来的 items/error/loading；`remember.resume` 是短期交给 HTTP 换 Cookie 的随机标识，不是上游密码或令牌。
- `cloud` 的 phase/connected/userId/error/errorText；`cloudChat` 的 roomId/peer/name/encrypted/messages/more/friendId/error/errorText；`cloudMessage` 的 roomId/message，消息本身包含 id/sender/body/time/encrypted；`cloudSend` 的 roomId/ok/error/errorText。
- 失败用固定错误码和中文信息；网关不回传 HTTP 上游原文。这里核对的是前端协议，不是实际用户界面/视觉回归。

## 会话与边界

- **语音与账号分开。** 每个通过入口鉴权的 WebSocket 拥有一个账号会话；切换、断开或重连 TS 不丢掉账号。账号、Matrix 和头像操作分别限制并发，注销时取消旧代在途结果，不把旧账号的消息写回新账号。
- **记住登录。** 默认 30 天；`ACCOUNT_REMEMBER_DAYS=0` 关闭。Cookie 叫 `huixiang_account`，仅保存随机引用，HttpOnly、SameSite=Lax；通过 HTTPS 反代时 Secure。内存映射最多 4096 条，重启后 Cookie 不再恢复会话。显式登出作废该记忆 ID。为兼容已绑定账号，以第三方绑定快照恢复所必需的上游会话不会因退出当前标签页被主动吊销；不是保留该网页的登录。
- **授权状态。** 随机 state 在数据库内按事务消费一次，过期拒绝。第一次外部回调不会向非发起浏览器发登录 Cookie。Mapay 扫码手机/桌面重复回调仅允许持有本次短期 HttpOnly 证明的原发起浏览器领取已完成结果；不会重复换码或重做绑定。
- **隔离外部 I/O。** 可信 HTTPS 服务、关闭跳转，15 秒连接/35 秒请求超时，单响应最多 4 MiB，全局 32 个活跃外部请求、4 个密码派生槽。Matrix 发现只接受许可域名、标准 HTTPS 端口；单标签页工作队列 16 项，最多 512 个房间，每房最多 500 条、全局历史正文预算 8 MiB。快照与敏感材料不写业务日志，临时密钥/快照在生命周期结束时清除。
- **配置。** `AUTH_ENCRYPTION_KEY` 为 Base64 编码的 32 字节服务端密钥，沿用旧部署的密钥才可读取旧绑定。GitHub：`GITHUB_CLIENT_ID`、`GITHUB_CLIENT_SECRET`、`GITHUB_REDIRECT_URI`；Mapay：`MAPAY_APPID`、`MAPAY_APPKEY`，可选 `MAPAY_REDIRECT_URI`、`MAPAY_API_BASE`。配置实际 provider 时使用 `AUTH_DB_PATH` 或兼容的默认位置；未启用第三方登录时无需开绑定库。其他配置：`WEB_APP_ORIGIN`、`AUTH_STATE_TTL_SECONDS`。测试夹具用构造器显式注入数字回环地址，无生产环境变量可将已有账号流量指向夹具。

## 如何复测

```text
cargo fmt --all -- --check
cargo check --offline --locked --workspace -j 2
cargo clippy --offline --locked --workspace --all-targets -j 2 -- -D warnings
cargo test --offline --locked --workspace -j 2
cargo build --offline --locked --release -j 2
```

- `crates/gateway/tests/account_stage9.rs` 启动真正 Rust 网关、独立 HTTP 上游模拟服务、WebSocket 客户端、TS UDP 测试端和临时 SQLite。包括密码/验证码、头像、身份/联系人/书签、记忆 Cookie、退出/慢请求、GitHub 以及三种 Mapay 流程、回调过期/失败、Matrix 房间和已读、云聊与语音独立，以及账号语音连接只暴露公开材料。UDP 用例验证本次会话的账号签名、公开元数据及聊天标签，不是仅调用底层函数。
- `crates/gateway/tests/account_crypto.rs`：用合成材料交叉验证 Kotlin/Rust 加密信封，另用真实 Kotlin `GitHubAuth.encodeSnapshot` 产生七字段样本，Rust 解密解析后重新编码；真实 Kotlin `decodeSnapshot` 回读、七字段逐值相等。无需真实密钥或账号。可用 `STAGE9_SYNTHETIC_CRYPTO_DIR` / `STAGE9_SYNTHETIC_SNAPSHOT_DIR` 指向专用合成输入输出目录；不要使用生产库。
- 独立固定版 Kotlin 与 Rust HTTP 回环实跑：存储关闭/开启和记忆关闭三种设置，99/99 项的状态、正文、跳转及 Cookie 一致。该对比针对不依赖真实供应商的路由条件，不代表真正的 GitHub/QQ/微信账号已验收。
- **待另行授权：** 用测试用真实账号演练 OTP、账号语音身份、真实 Matrix 私聊和第三方扫码/回调，验证服务商现网差异。未访问现网账号、未使用实际凭据、未发布或切流；本阶段不包含阶段十直播。

### 原 Kotlin 独立对照复测

- 先构建固定原 Kotlin 基准和 Rust Release，然后在 Rust 仓库根目录依次运行 `python tests/compatibility/run-account-parity.py kotlin`、`python tests/compatibility/run-account-parity.py rust`；响应差异非零即失败，证据写入 `target/stage9-account-parity/`。只使用独立临时数据库和模拟配置，对重定向不跟随。
- `tests/fixtures/tsproto/Stage9CryptoFixture.java`、`Stage9SnapshotFixture.java` 可用 JDK 按原 `gateway/build/install/webgateway/lib/*` 编译，调用 `create <合成夹具目录>` 生成 Java 样本；运行二项 Rust `account_crypto`（同目录设置上述两个环境变量）后，各自 `verify <合成夹具目录>` 由真实 Kotlin 解密并检查七字段。仅使用固定合成数据和测试密钥。
