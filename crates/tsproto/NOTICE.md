# tsproto 来源与许可

本 crate 为 Rust 移植自回响 Kotlin tsproto（基准 09e2024e83900512cef22ca5e81367865803335c），原协议栈移植自 [PocketTS](https://github.com/korppujauho/pocketts)，作者 KorppuJauho，采用 GNU GPL-3.0。原 LICENSE 完整保留。

Rust 派生代码继续按 GPL-3.0 授权；网关原创部分由根目录 MIT LICENSE 覆盖。组合产物正式分发前需审查 GPL-3.0 义务与第三方依赖许可；本文件不表示整个组合可按 MIT 分发。当前移植的命令转义、协议 codec 标识改写为 Rust，保留原始出处和行为。

阶段三对应原Kotlin ServerAddress.kt（DNS由Hickory实现）、JoinLink.kt（原注释提及Stefan3Dx fork，保留来源）、Commands.kt、CommandPacer.kt、TsClient.kt包格式/分片/ACK重传、QuickLz.kt、Crypto.kt、Identity.kt、Ed25519.kt、License.kt。成熟RustCrypto/p256/curve25519-dalek用于密码操作；未复制未提供的外部仓库文件。Java合成fixture由旧构建直接生成，人工小标量不得用于真实身份。
