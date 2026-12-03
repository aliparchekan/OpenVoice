# OpenVoice

Agent 原生语音个人助手，Powered by vLLM-Omni。

语音是原生交互方式，不是聊天机器人的外壳：OpenVoice 听得懂、能行动——跑持久任务、跨模型路由、跨设备接力，而语音偏好与知识库留在本地。

Local First：语音偏好与知识库存在本地，不上传云端；
云端大模型按阶段可选接入，由用户自行权衡隐私与效果。

## 首期

ASR + 实时翻译。情感化 TTS 与全双工打断插话在后续阶段加入。

## 架构

本地 Personal Host 统一管理语音会话、持久任务、模型路由、
设备注册、本地模型 workers 与存储（SQLite）。
各子系统见 `docs/subsystems/`，每个子系统一篇文档。

## 文档

- `docs/product-definition.zh-CN.md` — 产品定义、目标人群、整体架构与开发路标（English: `docs/product-definition.md`）
- `docs/reference.md` — 配置 / CLI / API 参考
- `docs/integrating.md` — 作为输入法或 SDK 接入 OpenVoice
- `docs/subsystems/` — 每个子系统一篇文档
- `docs/code-standards.md` — 代码规范

## 状态

首期 Host 已可在 Apple silicon 本地运行：听写（精确 / 快速两档识别模型）、整理、翻译，以及类似 Voxt 的应答模式（流式输出、可追问）。时延见 `docs/subsystems/asr-pipeline.md`。

```bash
python3 -m venv .venv && .venv/bin/pip install -r host/requirements.txt
host/workers/start_local.sh        # 启动本地模型和 Host，然后打开 http://127.0.0.1:8765/demo
```

接口：`docs/reference.md` · 客户端接入：`docs/integrating.md` · 演示：`docs/demo.md`。文档目录结构参考 yetone/magpie。
