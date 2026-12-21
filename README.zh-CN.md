<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/openvoice-wordmark-dark.svg">
    <img alt="OpenVoice" src="docs/assets/openvoice-wordmark.svg" width="420">
  </picture>
</p>

<p align="center"><b>开源语音输入法与语音精灵，Powered by vLLM/vLLM-Omni。</b></p>

<p align="center"><a href="https://thinkflowlab.github.io/OpenVoice/">官网</a></p>

<p align="center"><a href="README.md">English</a> · <b>简体中文</b></p>

OpenVoice 从语音输入法做起：在任何应用里开口说话，光标处就得到干净、带标点或已翻译的文字。在此基础上，它逐步成长为能回答问题、跟上会议、读给你听的语音精灵，而语音偏好与知识库始终留在本地。

Local First：语音偏好与知识库存在本地，不上传云端；
云端大模型按阶段可选接入，由用户自行权衡隐私与效果。

## 演示

OpenVoice 宣传短片：

https://github.com/user-attachments/assets/8395649d-22b1-4378-92f7-8fbd332ea80a

## 架构

<p align="center">
  <a href="docs/architecture-overview.zh-CN.svg">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="docs/architecture-overview-dark.zh-CN.svg">
      <img alt="OpenVoice 架构：端侧经流式连接到本地 Personal Host，Host 内为语音处理、上下文与记忆、Agent 编排三层；默认在本地 vLLM/vLLM-Omni 推理，云端推理需逐阶段授权" src="docs/architecture-overview.zh-CN.svg" width="720">
    </picture>
  </a>
</p>

- **端侧**：macOS 首发，Windows 与 HarmonyOS 随后跟进（同样从“听”做起），iOS 与 Android 后续支持。端侧负责采集音频、显示浮窗、把文字写入应用。
- **Personal Host**：运行在本机的 Agent 运行时。语音依次经过三层：语音处理（VAD、流式 ASR、说话人标注，“说”里程碑起加入 TTS）、上下文与记忆（个人词库、会话记忆、本地知识库）、Agent 编排（技能、任务规划、模型路由，以及执行前先确认的 MCP 工具）。
- **推理**：默认在本地用 vLLM/vLLM-Omni 推理。“听”目前运行在 vLLM（Mac 上为 vllm-metal）上，Mac app 默认用 mlx-audio 运行语音模型（几秒即可启动），也可在设置中改用 vLLM；vLLM-Omni 是计划中的运行时，用于“听”的后续版本，以及语音输出（“说”）和全双工（“对话”）。云端模型可选，每个阶段需单独授权。
- **设备边界**：个人数据留在本机。只有选中的音频或文字、且只在你授权的阶段才会出端。

[ARCHITECTURE.md](ARCHITECTURE.md)（英文）把这几部分对应到代码，并走一遍一次听写的完整流程。

## 快速开始

### 安装 macOS app

macOS app 内置了主机和模型运行时（[vllm-metal](https://github.com/vllm-project/vllm-metal)），不需要另外安装任何东西。
首个构建 [0.1.158](https://github.com/ThinkFlowLab/OpenVoice/releases/tag/macos-v0.1.158) 是预发布版本，之后的版本会放在 [Releases](https://github.com/ThinkFlowLab/OpenVoice/releases)。

1. **下载**：从 Releases 下载 `OpenVoice-0.1.N-arm64.dmg`，打开后把 **OpenVoice** 拖到 **应用程序**。
2. **打开 OpenVoice**：在完成公证之前，macOS 会在首次打开时拦截它。打开 系统设置 → 隐私与安全性，点击 **仍要打开**。
   然后在引导里允许麦克风、输入监控和辅助功能。
3. **下载模型**：打开 OpenVoice 窗口的 **模型** 标签页，在语音识别（Qwen3-ASR，4.7 GB）和文本模型（Qwen3 4B，2.3 GB）
   旁点击 **下载**。每个模型下载完就会自动启动。想要更小、更快的语音模型，可先在语音识别下拉菜单中选择
   Cohere Transcribe 2（2.6 GB）或它的 Nano 版（0.57 GB）（见下方「选择语音模型」）。本机 Ollama 或 LM Studio
   已提供的模型，也可以选作文本模型或翻译。
4. 可选：要更快的转写，在语音识别下拉菜单中选择 **Qwen3-ASR 1.7B · 快速**，再点击 **安装**
   （约一分钟；在本机由语音模型生成，2.1 GB）。只加载你选的那个速度，所以选快速不会在内存里多一个语音模型。
5. **轻按左 Option 键**，在任意 app 里说话：每句话会粘贴到光标处。再按一次或按 Esc 停止。

每次启动都会把模型加载进内存，最多需要一分钟。更多说明见 `apps/macos/README.md`。

### 选择语音模型

「模型」标签页提供三个语音模型。默认是 Qwen3-ASR；Cohere 模型下载更小、更快，但中文错误更多。

| 模型 | 下载大小 | 中文错字率 | 英文错词率 | 每句耗时 |
|---|---:|---:|---:|---:|
| Qwen3-ASR 1.7B（默认） | 4.7 GB | **2.2%** | 0% | 283 ms |
| Cohere Transcribe 2 | 2.6 GB | 7.8% | 0% | 140 ms |
| Cohere Transcribe 2 Nano | 0.57 GB | 10.7% | 0% | **53 ms** |

在 M1 Max 上用 72 句短句（14 句中文、10 句英文，各由三个合成语音朗读）测得。在清晰语音上三个模型每句都正确；
Cohere 模型的错误出现在不太清晰的语音上。它们也不使用你的词汇表，选用时没有单独的快速模型。详情和已知问题见
[asr-pipeline](docs/subsystems/asr-pipeline.md#choosing-a-speech-model)。

### 系统要求

- Apple 芯片的 Mac，macOS 15 或更高版本。
- 16 GB 内存：模型运行时约占 11 GB。
- app 约 1.6 GB，模型约 7 GB，快速语音模型另需 2.1 GB。

### 从源码运行

如果要从源码运行：个人主机（Personal Host）在 Apple 芯片的 Mac（macOS 15+）上运行“听”里程碑。
所有内容都留在本机：模型在本地运行，主机只监听 `127.0.0.1`。

1. 在 `~/openvoice-work` 下安装 [vllm-metal](https://github.com/vllm-project/vllm-metal)（见
   `docs/subsystems/model-workers.md`），然后启动模型服务：`host/workers/start_local.sh`。首次启动会下载语音和文本模型（约 7 GB）。
2. 安装并启动主机：

   ```bash
   python3 -m venv .venv && .venv/bin/pip install -r host/requirements.txt
   .venv/bin/python -m host.sessions
   ```

3. 检查状态并听写一段录音：

   ```bash
   curl -s http://127.0.0.1:8765/v1/health
   curl -s -F audio=@hello.wav -F 'options={"mode": "polish"}' http://127.0.0.1:8765/v1/dictate
   ```

可选项，默认全部关闭。在 macOS 应用中，「笔记与工具」标签页可设置前三项：
- `OPENVOICE_TOOLS=1`：回答模式下的天气和网页搜索（查询会发送到本机之外）。
- `OPENVOICE_MCP=host/mcp.example.json`：MCP 工具，例如示例 macOS 服务；执行操作前会先询问。
- `OPENVOICE_NOTES=host/notes.example.json`（复制一份并填入你自己的文件夹）：回答模式根据你的笔记作答，读取和向量化都在本机完成。运行 `start_local.sh` 时也要设置，它会随之启动向量模型服务。
- `OPENVOICE_STYLES=~/.openvoice/styles.json`：按应用或输入框类型自定义整理风格（格式见 `docs/reference.md`）。
- `OPENVOICE_LABS=1`：后续里程碑的功能，目前是说话人标签（配置见 `host/README.md`）。

API 和全部设置见 `docs/reference.md`；`.venv/bin/python -m pytest -q host` 运行测试。

## 状态

“听”里程碑正在 macOS（Apple Silicon）上开发。目前 `main` 上已有：

- **Personal Host**（`host/`）：流式 `/v1/listen`、口语清理、翻译、可追问的语音问答、本地知识库，以及执行前先确认的 MCP 工具。
- **macOS app**（`apps/macos`）：轻按快捷键听写、免手动收听、历史记录，以及模型标签页：每个阶段一个下拉菜单（内置模型、本机 Ollama 或 LM Studio 提供的模型，或其他服务器），旁边可下载，并可删除已下载的模型。某个阶段可以发送到你自己的服务器或付费云端模型（任何兼容 OpenAI 的服务器），但需你先同意发送的内容；API 密钥保存在钥匙串中（[cloud-provider](docs/subsystems/cloud-provider.md)）。
- **发布构建**：`main` 通过 CI 后生成候选版本，按[真机验证流程](docs/verification/README.md)检查。

尚未完成：经过公证的构建和自动更新，以及 app 里其余“听”功能，见 [#166](https://github.com/ThinkFlowLab/OpenVoice/issues/166)。Windows 版尚未开始开发。
[HarmonyOS PC 客户端](apps/harmonyos/README.md) 已能打开原生窗口，尚未接入语音输入。

## 发布计划

冷启动和热听写的延迟中位数都不得高于当前公开版本。版本号（`0.1.N`）按提交次数计算。

| 渠道 | 内容 | 面向 |
| --- | --- | --- |
| `daily` | 最新发布的版本 | 贡献者和尝鲜用户 |
| `stable` | 每周更新一次，取本周开始时已发布满 3 天的最新版本 | 所有用户 |

发布说明以 **Urgent release** 开头的版本（修复安全漏洞或数据丢失）会立即进入 `stable`。

`1.0.0` 是兼容性承诺，而不是某个功能：从那以后，设置、本地数据、SDK 和 API 保持兼容，或者自动迁移。

功能按里程碑规划，按优先级排列。后面里程碑的功能可以提前合入，用默认关闭的 Labs 开关控制。

```text
  听        语音输入法
   │        语音输入 · 语气词与自我更正清理 · 实时翻译
   │        总结 · 本地知识库 · 按应用切换风格
   │        选中文字语音改写 · 本地历史 · 模型管理
   │        免手动收听 · 语音问答 · 执行前先确认的工具（MCP）
   │
  会议      实时转写（麦克风 + 系统音频）· 说话人区分
   │        实时总结 · 可回溯纪要 · 会议记忆
   │        音视频文件转写 · 先征得同意
   │
  说        情感化朗读：有声书、新闻、文章、邮件
   │        朗读选中内容与网页 · 断点续听
   │        定时播报 · 语音回答 · 按个人词库读准名字
   │
  看        多模态输入：语音 + 屏幕、图像、视频
   │        与本地知识库融合上下文
   │        智能补全 · 实时意图识别
   │
  对话      全双工打断插话 · 跨设备接力
```

里程碑按功能划分，不按平台划分。OpenVoice 先在 macOS（Apple Silicon）上做；Windows 和 HarmonyOS 随后跟进，同样从“听”做起，再逐个跟上后面的里程碑；iOS 和 Android 后续支持。

每个里程碑都遵守同一条规则：默认全部在本机运行，云端模型按阶段可选。

### 听：语音输入法

语音输入法：用说代替打字，在任何应用里都能用。

- **语音输入**：按住或切换全局快捷键，浮窗实时显示草稿，确认一次即写入光标处。如果说话时焦点切走了，文字保留在浮窗里供复制。
- **口语清理**：去掉语气词和不流畅的部分（“uh”“um”“嗯”“那个”），自我更正只保留最终说法（“周二，不对，周三”→“周三”），并自动加标点、分段。
- **实时翻译**：说一种语言，写入另一种语言。支持多语言，以中译英为首要评测方向。原文与译文并排显示，修改原文会重新翻译。
- **总结**：把一长段口述或选中的文字变成简短摘要、要点列表或通顺的书面稿。
- **本地知识库**：个人词库收录名字、术语和热词，提升识别与翻译准确度；本地的笔记和文档文件夹在本机建立索引，作为上下文。
- **按应用切换风格**：为不同应用预设风格，比如聊天随意、邮件正式、终端和代码编辑器保留原话。
- **选中文字语音改写**：选中文字后说“短一点”“正式一点”或“翻译成英文”。
- **本地历史**：可搜索的听写历史只存在本机，可一键重新写入或删除。
- **模型管理**：下载、切换、删除本地 ASR 和 LLM 模型，并查看每个阶段在哪里运行。
- **免手动收听**：不用按快捷键，语音活动检测自动找到每句话的起止，说话时实时显示文字。
- **语音问答与追问**：用语音提问，得到文字回答。会话保留上下文，可以接着追问。“说”里程碑加入 TTS 后可以用语音回答。
- **执行前先确认的工具**：OpenVoice 是 MCP 客户端。只读工具直接运行；其他工具要等你点击或说“是”才执行，不回应即视为拒绝。

平台：先支持 Apple Silicon 的 macOS，随后是 Windows 和 HarmonyOS。

### 会议

会议还在进行时就能跟上。

- **实时会议转写**：同时采集麦克风和系统音频，显示双语字幕。
- **说话人区分**：在整场会议中标注谁说了什么；在本人同意后注册声纹，标注即可显示名字。标注仅供参考，不能用来授权任何操作。
- **实时总结**：议题列表随讨论滚动更新。
- **会议纪要**：会议结束后输出议题、决定、行动项、负责人和期限。每一条都能跳回原话，没有明确点名的负责人留空。
- **会议记忆**：确认后的纪要存入本地知识库，可以跨多场会议提问。
- **音视频文件**：转写并总结已有的录音和录像。
- **先征得同意**：录音时有明显的提示，开启会议模式前提醒征得参会者同意。

### 说

用自然、贴切的声音读给你听。

- **情感化朗读**：有声书（EPUB、TXT）、新闻、文章、论文和邮件，标题、正文、引文和对话各用合适的语气。
- **什么都能读**：朗读当前选中的内容或整个网页。
- **收听控制**：调整语速和音色，按段落跳转，从上次停下的地方继续听，重启后也不丢进度。
- **定时播报**：从你授权的新闻源、论文订阅或邮件摘要生成播报。
- **语音回答**：用语音回答关于本地知识库的问题。
- **按个人词库发音**：你的名字和术语都能读对。

### 看

把语音和屏幕上的内容结合起来，理解你真正的意思。

- **多模态输入**：把语音和屏幕、图像、视频结合起来，比如“总结这张图表”“回复这封邮件”“这张截图哪里有问题？”。
- **上下文融合**：语音、当前应用、选中内容、屏幕内容和本地知识库合成一个请求上下文，私密上下文只交给本地模型。
- **智能补全**：根据你自己的写作和知识，在你说话时建议句子或短语的后半部分。
- **实时意图识别**：边说边区分听写、指令和提问，再交给对应的操作或工具。

### 对话

- **全双工打断插话**：助手边说边听。说“停”“上一段”或“这是什么意思？”，它立即停下、回答，然后继续。
- **跨设备接力**：在手机上从桌面停下的地方继续听长内容。

## 文档

- `docs/product-definition.zh-CN.md` — 产品定义、目标人群、整体架构与开发路标（English: `docs/product-definition.md`）
- `docs/reference.md` — 配置 / CLI / API 参考
- `docs/integrating.md` — 作为输入法或 SDK 接入 OpenVoice
- `docs/code-standards.md` — 代码规范


## 社区

欢迎扫码加入微信 **OpenVoice 开发者交流群**，讨论使用体验、反馈问题、了解开发进展。问题和想法也可以提到 [Issues](https://github.com/ThinkFlowLab/OpenVoice/issues)。

<p align="center">
  <img src="docs/assets/openvoice-dev-group-wechat-qr.png" alt="OpenVoice 开发者交流群微信二维码" width="280">
</p>

<p align="center"><sub>二维码有效期至 2026 年 12 月 25 日。如已过期，请在
<a href="https://github.com/ThinkFlowLab/OpenVoice/issues">Issues</a> 中索取新的二维码。</sub></p>

如果 OpenVoice 对你有帮助，欢迎在 GitHub 上[点个 Star](https://github.com/ThinkFlowLab/OpenVoice)。

## 参与贡献

在 [Issues](https://github.com/ThinkFlowLab/OpenVoice/issues) 中报告问题或提出建议，请使用问题报告或功能建议模板。代码或文档修改请向默认分支 `dev` 提交 Pull Request：issue 和 PR 的处理流程见 [CONTRIBUTING.md](CONTRIBUTING.md)，每个 PR 需要包含什么、如何评审，见 [docs/code-standards.md](docs/code-standards.md)。修改 `README.md` 的 PR 必须同时修改 `README.zh-CN.md`（CI 会检查）。

## 许可证

OpenVoice 采用 [Apache License 2.0](LICENSE) 开源。仓库中的第三方内容见 [NOTICE](NOTICE)。
