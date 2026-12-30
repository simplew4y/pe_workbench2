# PE Workbench · M6.1.2

一个本地运行的 Rust 投研工作台，用来核对财务材料、完成多轮问答、发布带证据的报告，并将已确认的公告数据经人工审批写入 Excel 工作副本。[架构与交付边界](docs/architecture.md)

[投研工作流与情景测算](docs/research.md)介绍如何从附件查原文、复核假设，以及在本机比较现金流折现、量价与毛利、产能与良率和组合风险。

聊天只展示最终答文。需要精简时先压缩，再审校选中的正文。压缩失败会保留原文送审。未关联工作簿的聊天修订后，先核对算式和引用，再把原问题、原审校意见和修订稿发给同一模型逐项核对一次。剩余疑点会单独提示。

网页版手动会话关联 Excel 工作簿时，系统会尝试补读缺失的单元格。发现实质问题时，模型沿用会话的思考档位，最多修订两轮，可回查原表、追踪公式和重算。通过本地核验的修订稿会重新接受全文审校。若仍有明确错误或未能确认疑点已经解决，工作台会隐藏有争议的正文并提示核对。CLI 和自动任务保留原有调用预算。正式报告和 Excel 写回沿用独立的发布和审批要求。

网页版新会话默认开启「深度思考」（高档）。在输入框下方切换到「普通」后，该会话会保留你的选择。下次新建会话仍默认开启深度思考。

## 个人投研助理

[本机新版的功能、启动与验收](docs/research-ui.md)使用 `prototype/research-assistant/` 和同一套 Rust 服务。执行 `./scripts/start-research.sh` 后访问 [综合看板](http://127.0.0.1:8790/#dashboard)。默认在 `data_research/` 独立保存资料，原来的启动方式和 `data_rs/` 保持不变。

此分支保留了原有的 Node 服务和独立演示。首次运行个人投研助理时，先按下方步骤创建 Python 环境并配置本机模型，再在仓库根目录运行 `./scripts/start-research.sh`。脚本会安装前端依赖、构建并启动 8790 工作台。下方 `./scripts/start.sh` 单独启动 8787 的经典界面。

## 首次运行

需要 Rust stable 工具链（含 Cargo、rustfmt 和 Clippy）、Python 3 及 pip。本地 PDF worker 使用 PyMuPDF 和 OpenCC。全量测试还会启动真实无头浏览器，需要 Node.js、Playwright 和可用的 Chromium 或 Google Chrome。发布服务直接提供 `web/` 静态文件。

在仓库根目录执行。离线 Cargo 构建需要在本机缓存中备齐 `Cargo.lock` 锁定的依赖。

```sh
export PATH="$HOME/.cargo/bin:$PATH"
python3 -m venv .venv
. .venv/bin/activate
python -m pip install -r runtime/requirements.txt
cp -n .env.example .env.local
CARGO_NET_OFFLINE=true cargo build --locked --release -p pe-server -p pe-agent
./scripts/start.sh
```

离线安装 Python 依赖时，使用已备好的本地 wheel 目录代替上面的 pip 命令。浏览器测试同样使用本机已装的浏览器和 Playwright。

```sh
python -m pip install --no-index --find-links "$WHEELHOUSE" -r runtime/requirements.txt
```

启动脚本可从任意目录调用。脚本读取本仓库根目录的 `.env.local`，缺少发布二进制时自动按锁文件离线构建。监听成功后终端打印实际访问地址；默认地址为 `http://127.0.0.1:8787`。健康检查在 `/api/health`，浏览项目和健康检查均可在尚未配置模型密钥时使用。

```sh
# 手动运行，在仓库根目录执行。按需将配置导出到当前 shell。
./target/release/pe-server --host 127.0.0.1 --port 8787 --data-dir data_rs --web-dir web
```

## 服务配置

启动脚本按“命令行参数 → 调用者已经导出的变量 → 本地配置文件 → 内置默认值”的顺序取值。配置文件支持 `NAME=value`、可选的 `export` 前缀、成对的单或双引号、整行注释。值按字面读取，密码中的 `$`、反引号和 `#` 可以原样填写。该文件只接受下表的服务变量。密钥通过环境传给服务，命令行参数和启动输出均不含密钥。

| 环境变量 | 默认值 | 用途 |
| --- | --- | --- |
| `PE_HOST` | `127.0.0.1` | 监听地址 |
| `PE_PORT` | `8787` | 监听端口，`0` 由系统分配 |
| `PE_DATA_DIR` | `data_rs/` | 项目数据、SQLite、材料与导出 |
| `PE_WEB_DIR` | `web/` | 静态前端目录 |
| `PE_MODEL` | `deepseek-flash` | 上游接受的模型 ID |
| `AUTODL_BASE_URL` | 未设置 | 可选 Qwen4 的 API 基址，例如 `https://your-gateway.example/llm/v1`，服务自动追加 `/chat/completions` |
| `AUTODL_API_KEY` | 未设置 | 只用于 AutoDL，除本机回环端点外必填 |
| `PE_DEFAULT_MODEL` | 同 `PE_MODEL` | 新会话的默认模型，可设为已配置的 `qwen4-35b-a3b-fp8` |
| `PE_QWEN4_BASE_URL` | 未设置 | 可选本机 vLLM 服务，如 `http://127.0.0.1:8008/v1`。仅允许 HTTP 回环地址。 |
| `PE_API_STYLE` | `auto` | 根据模型 ID 的末段判断请求格式，以 `deepseek`、`qwen` 开头时使用相应格式，其他名称采用通用格式。也可指定 `deepseek`、`qwen` 或 `openai`。 |
| `PE_ENDPOINT` | `https://api.deepseek.com/chat/completions` | OpenAI 兼容聊天接口的完整 URL，包括路径 |
| `PE_API_KEY` | 空 | 显式提供给所选模型端点的 Bearer 密钥，优先于官方密钥 |
| `DEEPSEEK_API_KEY` | 空 | 仅在源为 `https://api.deepseek.com` 且没有显式密钥时使用；更换域名、协议或非默认端口均不会继承 |
| 普通聊天 | 后台核验 | 审校中断时提示尚未核实。工作簿纠错失败时隐藏争议正文。其他聊天保留可读正文并标出疑点。`PE_ASYNC_CHAT_AUDIT` 的两种取值都不会提前展示答案。 |
| `PE_PUBLIC_DNS_FALLBACK` | `1` | 仅在公开 HTTPS 域名全部被解析到 198.18.0.0/15 时，向 [Cloudflare 解析服务](https://developers.cloudflare.com/1.1.1.1/encryption/dns-over-https/make-api-requests/dns-json/)复查域名的 A 记录。设为 0 可禁止这一步。 |
| `PE_ENABLE_WEB` | `1` | 允许联网工具；离线演示设为 `0` 并指定本机模型端点 |
| `PE_SCHEDULER_INTERVAL_MS` | `30000` | 检查跟踪任务的间隔，必须为正整数，单位毫秒 |
| `PE_ASR_ENABLED` | `0` | 开关音视频转文字服务 |
| `PE_ASR_API_BASE` | 未设置 | 启用转写时必填，可给基址或完整转写路径；接受 HTTPS 或本机回环 HTTP |
| `PE_ASR_API_KEY` | 空 | 转写服务专用密钥，按上游要求填写 |

例如，使用自定义网关时，将 `PE_ENDPOINT` 设为该网关给出的完整聊天 URL，`PE_MODEL` 设为该网关的模型 ID，`PE_API_KEY` 填入它签发的密钥。地址和模型名由操作者选择，网关自己的密钥要与地址一起更换。

更换模型前先核对端点、模型和密钥。自定义别名可显式指定请求格式。`qwen` 按[百炼兼容接口](https://help.aliyun.com/zh/model-studio/qwen-api-via-openai-chat-completions/)传递 `enable_thinking`，开启思考时在本机解析审校结果。`openai` 省略供应商思考参数。仅 `deepseek` 格式启用 DeepSeek 专用搜索、读取工具，其他格式仍可使用通用联网工具和公告目录。具体模型须支持工具调用和所选格式，适配请求格式无法保证回答质量。

模型连接中断、超时或遇到临时服务错误时，程序会等待 1 秒和 3 秒，最多自动重试两次当前请求。页面显示重试进度，随时可以停止。服务方可能对中断前的生成和重试分别计费。详见[核查边界](docs/research.md#核查边界)。

### 按会话使用本地 Qwen4

配置 `PE_QWEN4_BASE_URL` 并重启服务后，点击工作台右上角的模型名即可切换。未设置 `PE_DEFAULT_MODEL` 时新会话仍使用 `PE_MODEL`，切换只影响当前会话后续轮次。主回答、工具调用和审校共用所选服务。若关闭本机服务，请把使用该模型的会话手动切换回默认模型。

本机配置对应 `qwen4-35b-a3b-fp8`，使用 vLLM 的 `chat_template_kwargs.enable_thinking`，支持关闭和高两档。总上下文为 524,288 token，主回答最多生成 65,536 token，包含思考。较大的请求会先用同一实例的 `/tokenize` 计算输入，按剩余空间减少生成上限，输入占满窗口时提示用户缩短输入。辅助步骤保留各自的输出限制。单个工作台实例同时最多向该模型发出两次生成请求。默认服务的 API 密钥不会转发给本地模型。

模型接口报错时，会话显示 HTTP 状态和分类后的原因。服务只对部分常见错误做识别，不向页面转发上游原始响应体。

### 按会话使用 AutoDL Qwen4

在 `.env.local` 中填写 `AUTODL_BASE_URL` 和 `AUTODL_API_KEY`，保留主端点及 DeepSeek 密钥。AutoDL 和 `PE_QWEN4_BASE_URL` 使用同一模型 ID，请只配置其中一个。可将 `PE_DEFAULT_MODEL` 设为 `qwen4-35b-a3b-fp8`，让新会话默认使用已配置的 Qwen4。切换模型后，历史问答和材料会随请求发给选中的模型。

AutoDL Qwen4 的 512K 窗口按单次模型请求计算。输入最多 480K（491,520 token），主回答和修订为思考与正文合计保留 32K（32,768 token）。开启思考时，主回答和修订使用 vLLM 的 `thinking_token_budget`，思考最多 24K，至少留下 8K 空间给正文。思考少用的部分仍可用于正文。独立审校和压缩沿用各自的生成限制。多次工具调用和审校的累计 token 可以超过单次窗口。`/api/health` 的 Qwen4 条目用 `contextWindow`、`maxInputTokens`、`maxTokens` 分别表示窗口、输入上限和生成上限。

每次生成前，工作台通过同一网关的 vLLM `/tokenize` 接口核对完整请求，包括历史、工具定义、工具结果和聊天模板。例如，基址 `https://your-gateway.example/llm/v1` 对应的分词地址为 `https://your-gateway.example/llm/tokenize`。若服务端窗口更小，输入上限相应降低。工具调用后超限会先移除本轮工具消息附带的旧推理内容再计数，保留原文和工具证据。仍超限时请缩短输入、减少材料或新建会话。分词服务不可用时会提示错误。DeepSeek 保持原有请求方式和预算。

### 审校与原文核对

当问题点名主体并要求查找记录左侧或右侧的数字编号时，工作台会从当前和历史用户原文中核对相邻位置。记录应独占一行，以“字段名：主体名”开头，可带【标签】。左侧取上一非空行末尾的数字串，右侧取下一非空行开头的数字串。编号保留前导零。方向不明或同名记录有冲突时，交由独立审校判断。

初稿、自动修订和压缩均会核对已定位的编号。独立审校和修订都能看到原文提取的对应关系。如果修订使原本正确的编号错位或缺失，工作台保留原稿并再次独立审校，复审未通过时不会标记为已核验。

## 构建与测试

```sh
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_NET_OFFLINE=true
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked --offline -- -D warnings
cargo test --workspace --locked --offline
python -m unittest discover -s runtime -v
cargo build --release --locked --offline -p pe-server -p pe-agent
```

测试中模型、检索与转写请求由本机模拟端点响应，HTTP 和浏览器测试需要回环端口。浏览器库可在 Node 的模块解析路径中提供，也可显式设置位置。PDF worker 使用开发环境已有的 `target/research-venv/bin/python`，否则调用 `PATH` 中的 `python3`；启动脚本会将仓库 `.venv/bin` 加入 `PATH`。

以下变量在对应工具的进程环境中设置。`pe-cli` 随 `pe-agent` 构建，可用 `target/release/pe-cli --help` 查看入口。

| 工具及变量 | 默认值 | 用途 |
| --- | --- | --- |
| Cargo · `CARGO_NET_OFFLINE` | Cargo 默认配置 | 设为 `true` 时仅使用本机依赖缓存；启动脚本首次编译固定使用离线模式 |
| CLI · `PE_LLM_ENDPOINT` | 同官方聊天地址 | CLI 使用的完整模型 URL，任务清单可覆盖 |
| CLI · `PE_LLM_API_KEY` | 空 | 自定义非回环 HTTPS 端点密钥；CLI 访问官方源使用 `DEEPSEEK_API_KEY`，本机模拟端点免密钥 |
| CLI · `PE_TOOL_THINKING`、`PE_PRIMARY_THINKING` | 均为 `off` | 工具阶段、主回答阶段的思考档位，可选 `off/low/high` |
| CLI · `PE_AUDIT_THINKING`、`PE_REPAIR_THINKING` | 审校 `low`，聊天修订 `off`，报告修订 `low` | 显式设置修订档位时同时作用于聊天与报告。思考模式单次输出上限 16,384 token |
| CLI · `PE_ASYNC_CHAT_AUDIT`、`PE_ENABLE_WEB` | CLI 均为 `0` | 前者设为 1 时，简短查数也会独立复核。后者启用网页工具。标准输出只发工具进度、终态和遥测位置。 |
| CLI · `PYTHON_BIN` | 按上述 PDF worker 规则选择 | 显式指定 CLI 的 Python 解释器 |
| 浏览器测试 · `PE_PLAYWRIGHT_PATH` | Node 可解析的 Playwright，或本机工具缓存 | 指向 Playwright 模块入口文件 |
| 浏览器测试 · `PE_CHROME_PATH` | macOS 已装的 Chrome，或 Playwright 的 Chromium | 指向浏览器可执行文件 |

## 数据与迁移边界

- 服务面向单机使用，默认回环监听，无用户登录鉴权。将它绑定到其他网卡会扩大可访问范围。数据目录使用独占锁，每个实例应选择自己的数据目录。
- Rust 服务在 `data_rs/` 初始化自己的数据库和材料版本。迁移旧 JS 项目时，通过材料上传入口导入原始附件并重新建立跟踪；旧版 `data/`、会话数据库和凭据文件不作为服务数据目录。
- PDF 文本和物理页由随仓库提供的本地 Python worker 解析；工作簿计算、审校编排、跟踪及 HTTP 服务在 Rust 中执行。发布二进制与 `web/`、`runtime/` 配套使用，移动源码后应在新位置重新构建。
- `crates/pe-server/offline/httpdate` 是 Cargo 的本地补丁，为 Hyper 响应头提供 `SystemTime` 到 HTTP `Date` 的格式化；它独立于六个工作区成员，只覆盖服务使用的接口。
- 默认前端通过 HTTP/SSE 连接 Rust 服务。`web/ui/copilot-pilot/` 保留旧 CopilotKit 前端试点入口，Rust 健康检查将该功能标为关闭，常规启动和验收使用原生传输。
