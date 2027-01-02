# 许可与来源

网关原创部分见根目录 MIT LICENSE。协议 crate `tsproto` 由原 Kotlin 实现移植，追溯自 PocketTS（KorppuJauho）；其完整 GPL-3.0-only 正文与修改来源说明保留在 `crates/tsproto/{LICENSE,NOTICE.md}`。链接了这个 crate 的组合二进制**不能当作纯 MIT 产品分发**。

镜像构建从锁定的 Cargo 依赖按实际构建目标生成 `/usr/share/doc/huixiang-gateway/inventory.json`，并在同目录 `crates/` 下附各包的许可/版权/NOTICE 原文。范围包含普通依赖和构建依赖，不表示每个构建工具都静态链接。保留 Unicode 数据、webpki-roots 的 CDLA-Permissive-2.0、ring 的 BoringSSL/其他组件声明，以及 libsqlite3-sys 的 MIT 和 SQLite 合并源码的独立声明。固定 Rust 标准库的上游版权清单与许可证文本另存于同目录的 `rust-standard-library/`。运行镜像携带 Debian 系统 CA 证书包；Cargo 的 webpki-roots 与系统信任库分别清点。Debian 系统包的版权说明在 `/usr/share/doc/<包名>/copyright`，不在 Cargo 清单内。Docker 镜像包含两个原生 Rust 可执行文件，无需 JRE。

向第三方提供镜像/二进制前，将**该精确提交对应的完整源代码、Cargo.lock、构建和安装脚本及声明**以符合 GPL-3.0 的方式一同提供或提供有效获取方式，确保与实际制品一致、来源可追溯；不能只贴一个可能变动的 main 链接。构建时发现新许可表达式或缺少所需文本会中止；该检查是工程清点，不是法律意见或漏洞扫描。发布者仍须检查实际交付物与上游义务。
