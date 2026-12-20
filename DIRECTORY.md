# deepseek-recipe 文件目录说明

本文档梳理 `deepseek-recipe` 仓库的完整目录结构，说明各顶层目录、子模块及具体源码/配置/资源文件的职责。

---

## 一、顶层目录总览

| 目录 | 定位 | 核心职责 |
| --- | --- | --- |
| `deepseek-recipe/` | 核心协议与流式处理 crate | OpenAI Chat Completions / OpenAI Responses / Anthropic Messages 三协议的请求转换、校验与流式/完整响应解析 |
| `deepseek-recipe-core/` | 共享领域模型 crate | 跨 crate 共享的 `Conversation`、`InputMessage`、`Prompt`、`SpecialToken`、多模态图片与工具定义等基础类型 |
| `deepseek-recipe-encoding/` | Prompt 渲染与分词 crate | DeepSeek V4 / V4.1 的 Prompt 模板渲染，以及基于 Hugging Face `tokenizers` 的纯文本/特殊 token 分段编码 |
| `deepseek-recipe-image/` | 多模态图片处理 crate | 外部图片 HTTP 拉取（含 SSRF 过滤与重试）、额度限制，以及基于 OpenCV 的 DeepSeek V4.1 图片预处理与 WebP 编码 |
| `deepseek-recipe-macros/` | 过程宏 crate | 提供构造带特殊 token 区间记录的 `prompt!` 宏，以及按 JSON 字段分发的 `UntaggedDeserialize` 派生宏 |
| `deepseek-recipe-python/` | Python 绑定（PyO3） | 将上述 Rust 组件与 `Tokenizer` 封装为 `deepseek_recipe` Python 扩展包（abi3 稳定 ABI） |
| `encoding-decoding-demo/` | Web 编解码调试工具 | 内置前端页面的 Axum 服务（默认 `127.0.0.1:7778`），用于在线渲染 Prompt、高亮 special token 及调试模型输出解析 |
| `server-rs/` | Rust 示例服务 | 基于 Axum 的三协议（Chat Completions / Responses / Messages）mock 推理 API 示例 |
| `server-py/` | Python 示例服务 | 基于 FastAPI 的三协议 mock 推理 API 示例，演示 Python 侧组合调用 `deepseek_recipe` |
| `docs/` | 项目文档 | 开发指南、Python wheel 构建、流式响应、Tokenizer 使用说明与调用栈分析文档 |
| `static/` | 静态资源 | DeepSeek 图标与随仓库分发的 V4 / V4.1 `tokenizer.json` 词表文件 |

### 模块分层与调用关系

```text
API 请求 (Chat Completions / Responses / Messages)
  └─ deepseek-recipe          协议校验与转换 → ConversationRequest
       ├─ deepseek-recipe-core    共享 Conversation / Prompt / SpecialToken / Tool / ImageSource
       ├─ deepseek-recipe-macros  prompt! / UntaggedDeserialize 过程宏
       ├─ deepseek-recipe-encoding V4 / V4.1 Prompt 渲染 + tokenizers 编码为 token IDs
       ├─ deepseek-recipe-image   外部/Base64 图片拉取与 OpenCV V4.1 预处理
       └─ deepseek-recipe (stream) 模型输出解码 → 思考/工具/JSON/停用词解析 → 协议 Chunk / 完整响应
```

---

## 二、根目录文件

| 文件 | 作用 |
| --- | --- |
| `Cargo.toml` | Rust Workspace 顶层配置：声明成员 crate、共享版本（`0.2.0`）、workspace 依赖（含 `tokenizers = 0.23.2`）及统一 clippy lint 规则 |
| `Cargo.lock` | Workspace 精确依赖锁定文件 |
| `rust-toolchain.toml` | 锁定 Rust 工具链版本（`1.97.1`）及组件（`rustfmt`、`clippy`、`rust-src`、`rust-analyzer`） |
| `rustfmt.toml` | 代码格式化配置（指定 `style_edition = "2024"`） |
| `.gitignore` | Git 忽略规则（忽略 `target/`、Python 虚拟环境及构建产物等） |
| `README.md` | 英文版项目主说明文档 |
| `README.zh.md` | 中文版项目主说明文档 |
| `CHANGELOG.md` | 版本变更记录（含 `0.1` 到 `0.2` 迁移说明） |
| `LICENSE` | 项目 MIT 开源许可证 |
| `DIRECTORY.md` | 本文件：仓库目录与文件职责总览 |

---

## 三、核心 Rust Crates 详细说明

### 1. `deepseek-recipe/`（协议转换与输出流解析）

| 路径 | 作用 |
| --- | --- |
| `Cargo.toml` / `LICENSE` | crate 依赖声明与 MIT 许可证 |
| `src/lib.rs` | crate 入口：导出 `openai`、`anthropic`、`request`、`response`、`stream`、`error_response` 模块 |
| `src/error_response.rs` | 将 `ConversionError` 映射为 OpenAI 风格 JSON 错误响应体 `{"error": {...}}` 与 HTTP 状态码（400 / 500） |
| `src/response.rs` | 定义 `ProtocolResponse` 与 `Accumulate` trait，抽象流式 chunk 累加为完整协议响应以及 SSE 事件名 / `[DONE]` 帧规则 |

#### `deepseek-recipe/src/request/`（统一请求契约与转换选项）

| 路径 | 作用 |
| --- | --- |
| `src/request/mod.rs` | 定义 `ProtocolRequest` trait、转换产物 `ConversationRequest`、`InferenceOptions`、`OutputConstraint`、`ConversionError` 及 `resolve_max_tokens` 上下文长度计算 |
| `src/request/options.rs` | 转换配置 `ConversionOptions`、模型版本 `ModelVersion`（V4 / V4.1 别名映射与默认 `top_p`）、`WebSearchBehavior`、`ReasoningContentBehavior` |

#### `deepseek-recipe/src/stream/`（推理输出解码与流式状态机）

| 路径 | 作用 |
| --- | --- |
| `src/stream/mod.rs` | 流式处理模块入口，定义 `ChunkGenerator` trait、`OutputChunk` 中间事件与 `StreamError` |
| `src/stream/processor.rs` | 核心流水线 `StreamProcessor`：消费 `InferenceChunk` 流，串联 `StreamDecoder` → `OutputParser` → `ChunkGenerator`，并统计 `CompletionUsage`（含 `reasoning_tokens`） |
| `src/stream/decoder.rs` | 定义 `StreamTokenizer` trait 及基于 `tokenizers::Tokenizer` 的增量解码器 `StreamDecoder`，处理多 token UTF-8 字符（`U+FFFD` 缓冲）与 special token 边界切分 |
| `src/stream/output_parser.rs` | 增量输出解析状态机 `OutputParser`：识别思考阶段（`ThinkingInitialStage`）、DSML 工具调用块、JSON fence/裸 JSON 与 stop sequences |
| `src/stream/inference.rs` | 推理后端输入数据结构：`InferenceChunk`（`Ready` / `Text` / `Tokens` / `Finish`）、`PromptUsage`、`CompletionUsage`、`FinishReason` |
| `src/stream/logprobs.rs` | Token logprobs 数据结构（`InferenceTokenLogprob` / `TokenLogprob` / `TopLogprob`）及 byte-level BPE 词表字符到原始字节的还原表 |

#### `deepseek-recipe/src/protocol/`（协议公共逻辑）

| 路径 | 作用 |
| --- | --- |
| `src/protocol/mod.rs` | 协议子模块声明（导出 `anthropic`、`openai`，内部共享各辅助模块） |
| `src/protocol/client_tools.rs` | 跨协议共享的客户端工具声明归一化、重名校验、参数 Schema 校验及 `ToolChoice` 解析 |
| `src/protocol/image.rs` | 图片 URL / Data URL / Base64 校验与 `ImageSource` 构造；定义 `[Unsupported Image]` / `[Unsupported Document]` 占位文本 |
| `src/protocol/json_schema.rs` | 类型化 `JsonSchema` 定义（配合 `UntaggedDeserialize`），提供 strict 模式 Schema 归一化与非 strict Schema 校验 |
| `src/protocol/output_constraint.rs` | 根据工具定义、tool choice 与 `response_format` 推导 `InferenceOptions` 中的 `OutputConstraint` |
| `src/protocol/reasoning.rs` | 请求侧 `ThinkingType`、`RequestReasoningEffort` 解析及向内部 `ReasoningEffort` 与思考模式开关的映射 |
| `src/protocol/reasoning_content.rs` | 思考模式下历史 assistant 消息缺失 `reasoning_content` 时的填充或拒绝策略实现 |
| `src/protocol/tool_call_id.rs` | 工具调用 ID 生成（含 XXH3-64 校验位与空思考 `ET_` 标记）及空思考标记识别 |
| `src/protocol/validation.rs` | 推理参数统一校验器 `RawInferenceOptions`（`n` / penalty / `temperature` / `top_p` / `logprobs` / `max_tokens` / `seed`）与工具名、stop sequences 校验 |

#### `deepseek-recipe/src/protocol/openai/`（OpenAI 协议适配）

| 路径 | 作用 |
| --- | --- |
| `src/protocol/openai/mod.rs` | 导出 `chat_completion` 与 `responses` 协议类型 |
| `src/protocol/openai/chat_completion/mod.rs` | Chat Completions 协议子模块入口 |
| `src/protocol/openai/chat_completion/request/mod.rs` | Chat Completions 请求模块入口 |
| `src/protocol/openai/chat_completion/request/schema.rs` | `ChatCompletionRequest` 及消息、工具、`response_format` 等请求 JSON Schema |
| `src/protocol/openai/chat_completion/request/convert.rs` | 将 `ChatCompletionRequest`（含 `prefix` 续写、图片、工具、`json_schema`/`regex`）转换为 `ConversationRequest` |
| `src/protocol/openai/chat_completion/response/mod.rs` | Chat Completions 响应模块入口 |
| `src/protocol/openai/chat_completion/response/schema.rs` | `ChatCompletionResponse`、`ChatCompletionChunk`、`ChatCompletionUsage`、logprobs 等响应类型及累加实现 |
| `src/protocol/openai/chat_completion/response/chunk_generator.rs` | `ChatCompletionChunkGenerator`：将 `OutputChunk` 转为 OpenAI Chat Completions 流式 chunk |
| `src/protocol/openai/responses/mod.rs` | OpenAI Responses API 协议子模块入口 |
| `src/protocol/openai/responses/request/mod.rs` | Responses 请求模块入口 |
| `src/protocol/openai/responses/request/schema.rs` | `ResponsesRequest` 及输入项、工具命名空间、`tool_search`、`apply_patch` 自定义工具等请求 Schema |
| `src/protocol/openai/responses/request/tools.rs` | Responses 特有工具处理：命名空间工具扁平化映射、客户端工具搜索与工具调用回传转换 |
| `src/protocol/openai/responses/request/convert.rs` | 将 `ResponsesRequest` 转换为 `ConversationRequest` 及 `ResponsesEcho` 元数据 |
| `src/protocol/openai/responses/response/mod.rs` | Responses 响应模块入口 |
| `src/protocol/openai/responses/response/schema.rs` | `ResponsesResponse`、`ResponsesStreamEvent`、`ResponsesOutputItem`、`ResponsesUsage` 等响应 Schema |
| `src/protocol/openai/responses/response/chunk_generator.rs` | `ResponsesChunkGenerator`：将 `OutputChunk` 转为 Responses SSE 事件序列 |
| `src/protocol/openai/responses/response/accumulator.rs` | 为 `ResponsesResponse` 实现 `Accumulate<ResponsesStreamEvent>`，按序组装完整响应 |
| `src/protocol/openai/responses/response/custom_tool_input.rs` | 流式解析自定义工具（如 `apply_patch`）参数 JSON 中 `{"input": "..."}` 的字符串值 |

#### `deepseek-recipe/src/protocol/anthropic/`（Anthropic 协议适配）

| 路径 | 作用 |
| --- | --- |
| `src/protocol/anthropic/mod.rs` | 导出 Anthropic `messages` 协议类型 |
| `src/protocol/anthropic/messages/mod.rs` | Anthropic Messages 协议子模块入口 |
| `src/protocol/anthropic/messages/request/mod.rs` | Messages 请求模块入口 |
| `src/protocol/anthropic/messages/request/schema.rs` | `MessagesRequest` 及内容块（text / image / thinking / tool_use / tool_result / server_tool 等）Schema |
| `src/protocol/anthropic/messages/request/convert.rs` | 将 `MessagesRequest`（含工具延迟加载、web_search 策略、思考块等）转换为 `ConversationRequest` |
| `src/protocol/anthropic/messages/response/mod.rs` | Messages 响应模块入口 |
| `src/protocol/anthropic/messages/response/schema.rs` | `MessagesResponse`、`MessagesStreamEvent`、内容块增量与 usage 等响应类型及累加实现 |
| `src/protocol/anthropic/messages/response/chunk_generator.rs` | `MessagesChunkGenerator`：将 `OutputChunk` 转为 Anthropic Messages SSE 事件序列 |

---

### 2. `deepseek-recipe-core/`（共享基础类型）

| 路径 | 作用 |
| --- | --- |
| `Cargo.toml` / `LICENSE` | crate 依赖声明与 MIT 许可证 |
| `src/lib.rs` | crate 入口：导出所有子模块并重新导出 `prompt!` 宏 |
| `src/conversation.rs` | 定义 `Conversation`、`ReasoningEffort`、`ResponseFormat` 等统一对话配置结构 |
| `src/messages.rs` | 定义 `InputMessage`（`System` / `User` / `Assistant` / `Tool` / `LatestReminder`）与 `ToolCall` |
| `src/prompt.rs` | 定义 `Prompt` 与 `PromptFragment` / `Special`，在拼接 prompt 时精确维护显式 special token 的字节区间 `special_ranges` |
| `src/special_tokens.rs` | 定义 `SpecialToken` 枚举（BOS/EOS/Thinking/Role/DSML/Image/Grounding 等）、`SpecialTokens` trait 与 V4/V4.1 默认拼写表 |
| `src/tools.rs` | 定义 `ToolDefinition`（含 `strict` / `defer_loading`）与归一化后的 `ToolChoice` |
| `src/json.rs` | 提供匹配 Python `json.dumps` 分隔符（`, ` / `: `）与科学计数法格式的 JSON 序列化器 |
| `src/multimodal/mod.rs` | 定义图片输入/输出类型（`ImageSource`、`ImageInfo`、`MultiModalData`、`ImageMediaType`）、V4.1 图片 token ID 常量 `IMAGE_SPECIAL_TOKEN_ID`（129264） |
| `src/multimodal/token_spec.rs` | DeepSeek V4.1 图片 token 预算与尺寸自适应缩放算法（`ImageTokenSpec`、`ResizeResult`、14px patch + 3x 下采样） |

---

### 3. `deepseek-recipe-encoding/`（Prompt 渲染与 Token 编码）

| 路径 | 作用 |
| --- | --- |
| `Cargo.toml` / `LICENSE` | crate 依赖声明（含 `tokenizers`、`aho-corasick`）与 MIT 许可证 |
| `src/lib.rs` | crate 入口：定义 `PromptEncoding` trait、`RenderedPrompt` 与 `EncodingError` |
| `src/tokenizer.rs` | 定义 `TokenizerEncoder` trait 与默认实现 `PromptTokenizer`（剥离 added vocabulary 批量编码纯文本 + 单独查表编码 `special_ranges`，防止 special token 注入） |
| `src/v4/mod.rs` | V4 与 V4.1 共用的编码组件 `EncodingComponents`、assistant grounding token Aho-Corasick 识别、DSML 工具调用格式化与公共逻辑 |
| `src/v4/dsv4.rs` | `DeepseekV4Encoding`：DeepSeek V4 的系统提示、Reasoning Effort 模板、工具声明、消息轮次与 prefix 续写渲染实现 |
| `src/v4/dsv41.rs` | `DeepseekV41Encoding`：DeepSeek V4.1 的 Prompt 渲染实现（支持数值化 Reasoning Effort 评分、延迟加载工具、图片占位符与新版 DSML 标签） |

---

### 4. `deepseek-recipe-image/`（图片拉取与预处理）

| 路径 | 作用 |
| --- | --- |
| `Cargo.toml` / `LICENSE` | crate 依赖声明（默认 feature：`opencv-preprocess`、`reqwest-fetch`）与 MIT 许可证 |
| `src/lib.rs` | crate 入口：定义 `ImageFetcher`、`ImagePreprocessor` trait 并导出解析器、限额、默认实现与错误类型 |
| `src/resolver.rs` | `ImageResolver`：按并发上限统一解析 HTTP URL / Data URL / 原始字节图片，保持顺序并组装 `MultiModalData` |
| `src/fetcher.rs` | 基于 `reqwest` 的 `ReqwestImageFetcher`（重定向限制、字节流预算控制）及防 SSRF 的 `DestinationFilter` trait |
| `src/opencv.rs` | 基于 OpenCV 的 `OpenCvImagePreprocessor`：校验文件头与分辨率、透明底填充、按 V4.1 token 预算缩放补边并编码为 WebP（质量 90） |
| `src/limits.rs` | 图片处理限额配置 `ImageLimits`、请求级并发/字节预算 `ImageByteBudget`、`ImageQuota` 与 `PreprocessOptions` |
| `src/retry.rs` | 通用异步重试策略 `RetryPolicy`（默认下载重试间隔 0.3s / 0.6s / 1.0s） |
| `src/error.rs` | `ImageError` 错误定义，自动附加出错图片在请求中的路径定位并生成对应 `400`/`500` 错误信息 |

---

### 5. `deepseek-recipe-macros/`（过程宏）

| 路径 | 作用 |
| --- | --- |
| `Cargo.toml` / `LICENSE` | `proc-macro` crate 配置与 MIT 许可证 |
| `src/lib.rs` | 宏入口：导出函数式宏 `prompt!` 与派生宏 `UntaggedDeserialize` |
| `src/prompt.rs` | `prompt!` 宏实现：解析类似 `format!` 的模板字符串与位置/命名参数，按左到右求值并生成区分 plain text 与 `Special` 的 `Prompt` 构造代码 |
| `src/untagged.rs` | `#[derive(UntaggedDeserialize)]` 实现：通过检查 JSON 对象字段精准分发 untagged enum 反序列化并提供清晰字段级错误提示 |

---

## 四、Python 绑定（`deepseek-recipe-python/`）

| 路径 | 作用 |
| --- | --- |
| `Cargo.toml` / `pyproject.toml` | Maturin + PyO3 打包配置，构建 `deepseek_recipe._native` 扩展模块（`cp310-abi3`） |
| `build.rs` | macOS wheel 构建链接参数配置（`-Wl,-headerpad_max_install_names`，便于 `delocate` 修复动态库路径） |
| `README.md` / `LICENSE` / `THIRD_PARTY_LICENSES` | Python 包说明文档、MIT 许可证与随 wheel 分发的第三方组件许可声明 |
| `src/lib.rs` | PyO3 原生模块 `_native` 注册入口，导出全部类、枚举、异常与常量 `IMAGE_SPECIAL_TOKEN_ID` |
| `src/request.rs` | `ChatCompletionRequest` / `ResponsesRequest` / `MessagesRequest`、`ConversionOptions`、`ConversationRequest`、`InferenceOptions` 等 Python 绑定 |
| `src/conversation.rs` | `Conversation`、各角色 `Message`、`ToolCall`、`ToolDefinition`、`ImageSource` 及 `RenderedPrompt` 绑定 |
| `src/encoding.rs` | `DeepseekV4Encoding` 与 `DeepseekV41Encoding` 绑定 |
| `src/tokenizer.rs` | `Tokenizer` 绑定（直接封装 Rust `tokenizers::Tokenizer`，提供 `from_file`/`from_str`/`from_pretrained`/`encode`） |
| `src/image.rs` | `ImageResolver`、`ReqwestImageFetcher`、`OpenCvImagePreprocessor`、`ImageQuota`、`MultiModalData`、`ImageError` 绑定 |
| `src/inference.rs` | `InferenceChunk`、`InferenceFinishReason`、`PromptUsage` 绑定 |
| `src/parsing.rs` | `ParsingOptions` 与 `ThinkingInitialStage` 绑定 |
| `src/response.rs` | `StreamProcessor` 及三协议 `ChunkGenerator` / `Chunk` / `Response` 绑定 |
| `src/special_tokens.rs` | `SpecialToken` 枚举与自定义 `SpecialTokens` 映射绑定 |
| `src/json.rs` | Python 对象与 `serde_json::Value` 之间的双向安全转换（含最大嵌套深度 128 保护） |
| `src/error.rs` | Python `ConversionError` 异常类型定义与构建 |
| `python/deepseek_recipe/__init__.py` | Python 包公开导出入口，从 `_native` 重导出所有 API |
| `python/deepseek_recipe/_native.pyi` | 完整 PEP 484 类型存根文件，为 IDE 与静态类型检查提供补全和签名 |
| `python/deepseek_recipe/py.typed` | PEP 561 标记文件，声明包内置类型注解 |
| `tests/test_bindings.py` | Python 绑定单元与集成测试 |

---

## 五、示例服务与调试工具

### 1. `encoding-decoding-demo/`（Web 编解码调试器）

| 路径 | 作用 |
| --- | --- |
| `Cargo.toml` / `README.md` | Demo crate 配置与运行说明 |
| `src/main.rs` | Axum 后端（默认 `127.0.0.1:7778`）：嵌入静态资源，提供将三协议请求渲染为 Prompt（带 special token 高亮元数据）以及将完整模型输出解析为协议响应的 HTTP 接口 |
| `static/index.html` | 调试器前端页面骨架 |
| `static/app.js` | 前端交互逻辑：协议切换、预设请求加载、Prompt 渲染高亮与解码响应展示 |
| `static/style.css` | 页面与 token 高亮样式表 |
| `static/favicon-32x32.png` | 浏览器标签页图标 |

### 2. `server-rs/`（Rust Axum API 示例）

| 路径 | 作用 |
| --- | --- |
| `Cargo.toml` / `README.md` | 示例服务依赖配置与启动/调用说明 |
| `src/lib.rs` | 请求转换、按模型版本选择 V4/V4.1 渲染、默认图片解析及 mock 推理流封装，供二进制入口与集成测试复用 |
| `src/main.rs` | Axum HTTP 入口（默认 `127.0.0.1:7777`），暴露 `/v1/chat/completions`、`/v1/responses`、`/v1/messages`（同时支持 JSON 与 SSE） |

### 3. `server-py/`（Python FastAPI API 示例）

| 路径 | 作用 |
| --- | --- |
| `README.md` / `requirements.txt` | 示例服务说明与 Python 依赖（`fastapi`、`uvicorn`） |
| `main.py` | FastAPI 三协议示例服务，提供 `create_app(infer=..., options=...)` 钩子以替换 mock 推理回调 |
| `tests/test_smoke.py` | Python 示例服务的端到端冒烟测试 |

---

## 六、文档与静态资源

### 1. `docs/`

| 路径 | 作用 |
| --- | --- |
| `docs/development.md` | 本地开发、原生依赖（C/C++、OpenCV、Clang/libclang）安装、构建与测试指南 |
| `docs/build-python-wheel.md` | 跨平台构建与修复包含 OpenCV 的 Python wheel（`maturin` + `delocate`/`auditwheel`）指南 |
| `docs/streaming.md` / `docs/streaming.zh.md` | 流式响应接入示例（英/中双语，覆盖 Rust 与 Python） |
| `docs/tokenizer.md` / `docs/tokenizer.zh.md` | Tokenizer 附加、Prompt 编码、流式解码与 `max_tokens` 计算文档（英/中双语） |
| `docs/tokenizer-callstack.zh.md` | Tokenizer 从公开 API 到 `tokenizers` crate 的「准备 → 编码 → 解码」完整调用栈与函数职责分析 |

### 2. `static/`

| 路径 | 作用 |
| --- | --- |
| `static/deepseek-whale.svg` | README 使用的 DeepSeek 鲸鱼 Logo 矢量图 |
| `static/tokenizers/README.md` / `LICENSE` | 内置 tokenizer 说明、来源核验方法及上游 MIT 许可证声明 |
| `static/tokenizers/v4/README.md` | DeepSeek-V4-Pro tokenizer 上游 revision、SHA-256 校验值与本地对齐改动记录 |
| `static/tokenizers/v4/tokenizer.json` | DeepSeek V4 使用的标准 Hugging Face `tokenizer.json` 词表文件 |
| `static/tokenizers/v41/README.md` | DeepSeek-V4-Flash-Vision-Exp（V4.1）tokenizer 上游 revision、SHA-256 校验值与本地改动记录 |
| `static/tokenizers/v41/tokenizer.json` | DeepSeek V4.1 使用的标准 Hugging Face `tokenizer.json` 词表文件 |
