# 回响 Gateway

「回响」网页版的网关：Kotlin + Ktor 实现的 WebSocket / HTTP 服务，向下通过 tsproto（TeamSpeak 协议栈，UDP）连接 TeamSpeak 服务器。

本仓库从 [huixiang-web](https://github.com/MaXin-noob/huixiang-web) 拆分而来，只包含网关与协议栈相关代码；前端页面仓库在 huixiang-web。

## 目录

- `gateway/` — 网关服务（Ktor / Netty，入口 `web.GatewayKt`）
- `tsproto/` — TeamSpeak 协议栈
- `gradle/`、`gradlew`、`gradlew.bat` — Gradle Wrapper
- `Dockerfile` — 网关独立容器镜像
- `deploy/` — 部署文档与配置

## 构建

```bash
export JAVA_HOME=/d/dev-env/huixiang/java/jdk-21.0.2
bash ./gradlew -p gateway build --console=plain
bash ./gradlew -p gateway installDist --console=plain
```

## 容器

```bash
docker build -t huixiang-gateway .
docker run -d --restart=always   -p 127.0.0.1:8080:8080   -e ACCESS_TOKEN=你的访问口令   -e ALLOWED_ORIGINS=https://ts.xinmouren.cn   -v "$PWD/chat-history:/app/chat-history"   --name huixiang-gateway huixiang-gateway
```

常用环境变量（详见原 huixiang-web README 与 deploy/DEPLOY.md）：

| 变量 | 默认 | 说明 |
|---|---|---|
| `PORT` | `8080` | 监听端口 |
| `HOST` | `127.0.0.1` | 监听地址（镜像内为 `0.0.0.0`） |
| `ACCESS_TOKEN` | 空 | 共享访问口令，公开部署务必设置 |
| `ALLOWED_ORIGINS` | 空 | 允许的页面来源，如 https://ts.xinmouren.cn |
| `CHAT_HISTORY_DIR` | `chat-history` | 频道聊天历史落盘目录 |
| `LIVEKIT_URL` / `LIVEKIT_API_KEY` / `LIVEKIT_API_SECRET` | 空 | 需要网页直播（LiveKit）时配置 |
