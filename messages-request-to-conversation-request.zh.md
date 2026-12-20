# MessagesRequest → ConversationRequest：Anthropic Messages 逐字段转换

`MessagesRequest` 描述客户端发来的 Anthropic Messages 请求（`POST /v1/messages`）。`convert` 消费这个请求和调用方提供的 `ConversionOptions`，把 **13 个根字段**拆到 `ConversationRequest` 的 **6 个根字段**。与 Chat Completions 相比，Messages 适配器有几处结构性差异：`user` 的内容块会拆成多条消息、工具结果靠 `tool_result` 与上一轮 `tool_use` 配对、服务器工具默认拒绝、没有 `response_format`、工具永远不走严格 Schema 规范化、`max_tokens` 超上限时截断而不是报错。

源码基线：[deepseek-recipe 0.2.0 · `935817c66f5d6e64838f419692545f06787e485f`](https://github.com/ZenOfAutumn/deepseek-recipe/tree/935817c66f5d6e64838f419692545f06787e485f)。以下以 Rust 的 [MessagesRequest][schema] → [ProtocolRequest::convert][convert] → [ConversationRequest][request] 为准。除特别说明外，示例使用 `ConversionOptions::default()`，其中 `messages_web_search = Reject`。

**按输入查**：[字段树与根字段对照](#2-根字段对照) · [model、thinking、output_config](#3-模型与思考模式) · [messages 与内容块](#4-消息与内容块) · [tools、tool_choice](#5-工具声明与选择) · [输出约束](#6-输出格式与输出约束) · [stop_sequences、采样、stream](#7-停止序列采样参数与流式控制)

**按结果查**：[最小请求与执行顺序](#1-转换入口与执行顺序) · [输出字段索引](#8-从输出反查来源) · [完整请求前后对照](#9-完整请求前后对照) · [容易混淆的输入](#10-容易混淆的输入)

## 1 转换入口与执行顺序

### 1.1 先看最小请求

客户端发送的 JSON（注意：`max_tokens` 在本结构里可省略）：

```json
{
  "model": "DeepSeek-V4.1-Flash",
  "messages": [{"role": "user", "content": "你好"}]
}
```

`convert` 成功返回的 `ConversationRequest`，按内部字段展开：

```json
{
  "conversation": {
    "messages": [
      {"role": "User", "content": {"text": "你好", "special_ranges": []}, "image_sources": []}
    ],
    "thinking_mode": true,
    "tools": [],
    "tool_choice": "Auto",
    "reasoning_effort": "High",
    "response_format": "Text"
  },
  "inference_options": {
    "max_tokens": null,
    "temperature": 1.0,
    "top_p": 1.0,
    "logprobs": false,
    "top_logprobs": null,
    "seed": null,
    "output_constraint": null
  },
  "parsing_options": {
    "parse_tool_calls": false,
    "starts_in_tool_calls": false,
    "parse_json_output": false,
    "thinking_initial_stage": "ReasoningStart",
    "stop_sequences": [],
    "special_tokens": "DefaultSpecialTokens"
  },
  "model_version": "DeepseekV41Flash",
  "stream": false,
  "response_options": {
    "include_usage": false,
    "custom_tool_names": [],
    "client_tool_search": false,
    "namespace_tool_map": null,
    "responses_echo": null
  }
}
```

> **读图约定**：输入是实际 JSON，输出是 Rust 内存结构的 JSON 示意，**不是**发送给推理后端的请求体。`ConversationRequest` 没有实现整对象的 `Serialize`。下文以 `$` 表示输入根，以 `R` 表示返回值；`i、j、k` 为从 0 开始的输入下标，`m、b、p` 为输出或块下标，两边不一定相等。
>
> 输出示意用 `null` 表示 `Option::None`，有值的 `Some(x)` 直接写 `x`。`"None"` 则是有意义的 `ToolChoice::None`。`role` 用于标出 `InputMessage` 的枚举分支，带数据的其他枚举写成 `{"分支名": 值}`。`Prompt` 展示文本和特殊 token 的 UTF-8 字节区间 `[start, end)`；集合画成数组，`special_tokens` 用映射实现名表示。`ToolDefinition.strict` 在 Messages 中恒为 `null`。

### 1.2 先反序列化，再转换

以 [Rust 示例服务入口][server] 为例，`/v1/messages` 先由 `Json<MessagesRequest>` 反序列化，再调用 `req.convert(conversion_options())`。两步的失败含义不同：

- **反序列化**决定结构能否成立：
  - `model`、`messages` 缺失会失败；`messages` 的元素必须是带 `role` 和 `content` 的对象，`role` 只能是 `user`、`assistant`、`system`。`content` 不是字符串或数组（包括 `null`）时报 `expected a string or a list`。
  - 内容块、工具、工具选择、`thinking`、图片 `source` 等枚举按 `type` 选分支；未知 `type`、缺少必填字段、字段类型不匹配、枚举值非法都会让反序列化失败。
  - `System` 顶层字段只接受字符串或 `{"type":"text","text":...}` 数组；数组里出现其他块类型会在反序列化失败。
  - 未声明的键默认被忽略（没有 `deny_unknown_fields`）。例如 `top_k`、`service_tier`、块上的 `cache_control`、`assistant` 消息里的 `thinking` 字段都会被忽略；`metadata` 虽然有结构，也只在反序列化时检查类型，转换时丢弃。
- **转换**决定值与组合是否合法：返回 `Result<ConversationRequest, ConversionError>`，遇到首个错误即返回，不交付半成品。`BadRequest` 与 `Internal` 分别映射为 400 和 500。见 [错误类型][errors]、[状态码][status]。
- **转换之后**才由调用方渲染、编码、解析图片、计算上下文余量、执行推理及工具。`convert` 不生成 `input_ids`，不拉取图片，不执行正则或工具，也不保证后端会实施约束解码。

反序列化与转换的边界有几处容易误判：

- `content: []` 能通过反序列化，但 `user` / `assistant` 消息会在转换时报 `messages.{i}: all messages must have non-empty content`；`system` 角色消息的 `[]` 合法。
- `content: ""` 对 `user` / `assistant` / `system` 角色都合法。`user` 会生成空 `User`；`system` 在 V4.1 生成空 `System`，在 V4 不生成消息。
- 工具 `input_schema` 在本结构中不是反序列化必填：缺失时按 `null` 反序列化，进入转换后才因 Schema 校验失败。
- 工具声明对象只要有 `type` 键就走服务器工具分支，即使该键是 `null` 或同时写了 `name`；`type` 不匹配字符串类型时才在反序列化失败。
- `tool_choice` 必须是对象（`{"type":"auto"}` 这种形态），传字符串 `"auto"` 会在反序列化失败。

### 1.3 `convert` 的真实执行顺序

下表的行号都在 [messages/request/convert.rs][convert]。后文为方便查字段按 JSON 层级展开，**报错先后以这里为准**。

| 顺序 | 行号 | 做什么 | 后续使用的结果 |
| --- | --- | --- | --- |
| 1 | 66 | 精确查模型名 | `model_version` |
| 2 | 67–71 | 解析 `thinking.type` 和 `output_config.effort` | `thinking_mode`、`reasoning_effort` |
| 3 | 72 | `partition_tools`：划分客户端/服务器工具、校验客户端工具名、检查全延迟 | `client_tools`、`dropped_server_tool_names`、`has_tools` |
| 4 | 73–81 | 取图片特殊 token；`transform_messages` 转换顶层 `system` 和全部消息，配对 `tool_use` / `tool_result`，解析 `tool_reference` / `tool_addition`，校验图片与文档 | 转换后的 `messages` |
| 5 | 82–92 | `normalize_reasoning_content` 处理历史推理 | 规范化后的 `messages`，或特定错误文本 |
| 6 | 93–94 | `convert_tools` 判重、校验 Schema、解析点名工具与思考限制；`normalize_message_tools` 按最终工具过滤系统消息里的工具 | `tools`、`tool_choice`、过滤后的 `messages` |
| 7 | 95–98 | 选择输出约束；校验 `stop_sequences` | `output_constraint`、`stop_sequences` |
| 8 | 99–107 | 构造 `RawInferenceOptions`（`clamp_max_tokens=true`）并校验采样参数 | `inference_options`（不含 `top_p` 最终值、约束） |
| 9 | 108–111 | 计算 `parse_tool_calls`，按模型、思考和有效工具重算 `top_p`，写回 `output_constraint` | `parse_tool_calls`、`inference_options` |
| 10 | 112–134 | 构造 `ParsingOptions`，装入 `ConversationRequest` | `R` |

例如：错模型名先于任何消息错误报出；工具名格式错误先于消息错误报出；消息内容、配对、图片错误先于工具 Schema、点名工具和停止串错误报出；`temperature` 非法则在工具 Schema 全部合法之后才报出。

## 2 根字段对照

### 2.1 输入 JSON 字段树

树中缩进表示嵌套，`[]` 表示数组元素，`?` 表示可选，`→` 后是取值或分支条件。按 `role` 或 `type` 列出的分支是候选形态，不是多加一层同名对象。

```text
$  MessagesRequest
├─ model                            必填 string
├─ messages[]                       必填，非空数组
│  ├─ role → user / assistant / system
│  └─ content                        字符串或内容块数组
│     └─ [j]                        仅当 content 为数组
│        ├─ type → text / image / document / thinking / server_tool_use / tool_use /
│        │          tool_result / web_search_tool_result / tool_addition
│        ├─ text                    type=text
│        ├─ source                  type=image / document
│        │  ├─ type → base64 / url / file      仅 image
│        │  ├─ media_type、data     image source=base64
│        │  ├─ url                  image source=url
│        │  ├─ file_id              image source=file
│        │  └─ media_type?          document（其他字段忽略）
│        ├─ thinking、signature?    type=thinking
│        ├─ id、name、input         type=server_tool_use / tool_use
│        ├─ tool_use_id             type=tool_result / web_search_tool_result
│        ├─ is_error?               type=tool_result
│        ├─ content?                type=tool_result：字符串或 tool_result 块数组
│        │  └─ [k]                  type → text / image / document / tool_reference
│        │     ├─ text
│        │     ├─ source            image / document，同图片/文档 source
│        │     └─ tool_name         type=tool_reference
│        ├─ content                 type=web_search_tool_result，任意 JSON
│        └─ tool                    type=tool_addition → {"type":"tool_reference","name":...}
├─ system?                          字符串或 text 块数组
│  └─ [j]                           type → text（仅此一种），text
├─ max_tokens?                      u32
├─ temperature?                     f32
├─ top_p?                           f32
├─ stop_sequences?                  string[]
├─ stream?                          bool
├─ tools[]?
│  ├─ 无 type 键：客户端工具          name、description?、input_schema?、defer_loading?
│  └─ 有 type 键：服务器工具          type、name?
├─ tool_choice?                     对象，按 type 分支
│  ├─ type=auto / any / tool        可带 disable_parallel_tool_use?
│  ├─ type=tool                     必填 name
│  └─ type=none
├─ thinking?
│  ├─ type → enabled / adaptive / disabled
│  └─ budget_tokens?                u64
├─ output_config?
│  └─ effort? → none / minimal / low / medium / high / xhigh / ultra / max
└─ metadata?
   └─ user_id?                      string
```

### 2.2 逐字段去向

[输入定义：schema.rs:19–35][schema]。只有 `model` 和 `messages` 必填。表中 `?` 表示 `Option<T>`，缺省或 JSON `null` 都变成 `None`；传入非空值仍须满足声明类型。目的路径均相对 `R`。

| 输入 JSON 路径 | 类型 | 目的路径或去向 | 规则 |
| --- | --- | --- | --- |
| `$.model` | string | `model_version` | 查配置表；原始名字不保留，见 §3.1 |
| `$.messages` | 消息数组 | `conversation.messages` | 反序列化必须存在；转换要求非空；按 `role` 逐条转换，可能拆成多条或丢弃，见 §4 |
| `$.system` | string 或 text 块数组，可选 | `conversation.messages` 开头的一条 `System` | 有值即生成 `System`（可能为空）；块数组第一块可被计费头过滤，见 §4.5 |
| `$.max_tokens` | u32? | `inference_options.max_tokens` | 超上限先截断到上限；最终须在 `[1, 上限]`；缺省保持 `None`，见 §7.4 |
| `$.temperature` | f32? | `inference_options.temperature` | 先验 `[0, 2]`；思考时固定 `1.0`，否则缺省 `1.0` |
| `$.top_p` | f32? | `inference_options.top_p` | 先验有限且在 `(0, 1]`；再按模型、思考和有效工具重算 |
| `$.stop_sequences` | string[]? | `parsing_options.stop_sequences` | 缺省 `[]`；最多 16 项，每项非空；必须是数组，不能是单个字符串 |
| `$.stream` | bool? | `stream` | 缺省 `false`；不影响是否构造 `parsing_options` |
| `$.tools` | 数组? | `conversation.tools` 及派生项 | 缺省 `[]`；服务器工具按 `messages_web_search` 拒绝或丢弃，见 §5 |
| `$.tool_choice` | 对象? | `conversation.tool_choice`，并筛选 `conversation.tools` | `auto` / `any` 得到 `Auto`，点名得到 `Required`，`none` 得到 `None`，见 §5.2 |
| `$.thinking` | 对象? | `conversation.thinking_mode`、`reasoning_effort`，并间接影响消息、采样、解析 | `type` 决定开关；`budget_tokens` 只检查类型，见 §3.2 |
| `$.output_config.effort` | 枚举字符串? | 同上 | 无显式 `thinking` 时决定开关；思考开启时提供档位，见 §3.3 |
| `$.metadata.user_id` | string? | 不保留 | 仅反序列化检查类型 |

**未声明的键不会自动透传。** 例如 `top_k`、`service_tier`、`mcp_servers`、`response_format`（Messages 没有此字段）都会作为未知键被忽略。未知键被忽略与已知枚举值非法是两件事：`messages[i].role: "developer"`、内容块 `type: "redacted_thinking"`、图片 `source.type: "s3"` 都会在反序列化失败。

## 3 模型与思考模式

### 3.1 `$.model` → `R.model_version`

[模型与默认配置][model-config]、[模型名查找][lookup]。`resolve_model_version` 对输入原串做 `HashMap::get`，不去空格、不转小写、不按前缀推断。未命中返回 `BadRequest`，错误中按排序后的名字列出支持的模型。调用方若需要原名回显，应在消费请求前另存。

| 默认键（区分大小写） | 返回枚举 | 对本次转换的影响 |
| --- | --- | --- |
| `DeepSeek-V4-Pro` | `DeepseekV4Pro` | 图片块降级为普通文本；`role=system` 消息转 `User` 包裹 `<system-reminder>`；`defer_loading` 恒为 `false`；`top_p` 按 V4 规则处理 |
| `DeepSeek-V4.1-Flash` | `DeepseekV41Flash` | 构造图片占位符和来源；支持会话中 `System` 与 `tool_addition` / `tool_reference` 工具承载；可设置 `defer_loading`；`top_p` 按 V4.1 规则处理 |

`with_model_alias` 增加或覆盖一个名字，`with_model_versions_by_name` 替换整张表。[server-rs 示例配置][aliases] 额外接受 `deepseek-v4-pro`、`deepseek-flash`，这两个名字不是库的默认键。

### 3.2 `$.thinking` → `type`、`budget_tokens`

| 路径 | 输入要求 | 处理 |
| --- | --- | --- |
| `$.thinking` | 可省略或为 `null`；非空时为对象 | 对象存在时必须有 `type`，`{}` 不等于缺省，会反序列化失败 |
| `$.thinking.type` | `"enabled"`、`"adaptive"`、`"disabled"` | `adaptive` 是 `enabled` 的 serde 别名；两者强制开启，`disabled` 强制关闭 |
| `$.thinking.budget_tokens` | u64? | 只反序列化检查类型；不限制推理长度，不填 `max_tokens`，也不选择档位 |

### 3.3 `$.output_config.effort` 与 `$.thinking.type` 共同决定开关和档位

[resolve_thinking_mode：reasoning.rs:58–78][reasoning]。Messages 没有 Chat Completions 的顶层 `reasoning_effort` 字段，档位来自 `output_config.effort`。**先定开关，再定档位**：

| `thinking.type` | `output_config.effort` | `R.conversation.thinking_mode` | `R.conversation.reasoning_effort` |
| --- | --- | --- | --- |
| `disabled` | 任意合法值或缺省 | `false` | `None` |
| `enabled` / `adaptive` | 缺省或 `none` | `true` | `Some(High)` |
| `enabled` / `adaptive` | 除 `none` 外的合法值 | `true` | 按下表映射 |
| 未指定 | `none` | `false` | `None` |
| 未指定 | 除 `none` 外的合法值 | `true` | 按下表映射，即使默认开关关闭也会开启 |
| 未指定 | 未指定 | `options.default_thinking_mode`，默认 `true` | 开启为 `Some(High)`，关闭为 `None` |

| 思考已开启时的 `output_config.effort` | `ReasoningEffort` |
| --- | --- |
| `minimal`、`low` | `Low` |
| `medium`、`high` | `High` |
| `xhigh` | `Xhigh` |
| `ultra`、`max` | `Max` |

`output_config` 可以是空对象或只含其他未知键，此时 `effort` 为 `None`；字段值非法在反序列化失败。

### 3.4 `thinking_mode` 的连带影响

同一个 `thinking_mode` 还决定：

- 历史助手消息的 `reasoning_content` 是否清空、是否因缺失被拒绝（§4.9）；
- 点名 `tool_choice` 是否允许（§5.2）；
- 使用哪套 `max_tokens` 上限（§7.4）；
- `temperature` 是否强制 `1.0`、`top_p` 如何重算（§7.3）；
- `parsing_options.thinking_initial_stage` 是否有值（思考开启固定 `Some(ReasoningStart)`，关闭为 `None`）。

## 4 消息与内容块

### 4.1 `$.messages` → 三条角色分支与两种 `content` 形态

[消息输入定义][message-schema] · [transform_messages][messages] · [InputMessage][input-message]。`messages` 为空数组会在最前面报 `messages: at least one message is required`。三类 `role` 的 `content` 都是同一个 `MessagesContent`：字符串（`Raw`）或内容块数组（`Blocks`）。转换按输入顺序遍历；相邻同角色消息不合并。

| `role` 必填值 | `content` 形态 | 转换结果 |
| --- | --- | --- |
| `user` | 字符串 | 一条 `User`，正文 `Prompt::plain`，允许空串 |
| `user` | 块数组 | 每个 `text` / `image` / `document` 块各生成**一条** `User`；每个 `tool_result` 块生成一条 `Tool`；空数组报错，见 §4.6 |
| `assistant` | 字符串 | 一条 `Assistant`，`content` 为原串，`reasoning_content=null`、`tool_calls=null`、`prefix=false`；允许空串 |
| `assistant` | 块数组 | 一条 `Assistant`：文本/图片/文档块拼接为 `content`，`thinking` 块拼接为 `reasoning_content`，`tool_use` 块转为 `tool_calls`；空数组报错，见 §4.7 |
| `system` | 字符串 | V4.1：一条 `System`（即使空串）；V4：内容非空时转一条包在 `<system-reminder>` 里的 `User`，空串不产生消息 |
| `system` | 块数组 | V4.1：一条 `System`（可为空，可携带 `tool_addition` 工具）；V4：内容非空时转一条 `<system-reminder>` `User`，空内容不产生消息；空数组合法，见 §4.8 |

`Raw` 字符串一律按纯文本处理：不裁剪、不解析其中的特殊 token 字面量，也不会生成 `image_sources`。`User` / `Assistant` / `System` 的空串与空块数组不等价：空串一定生成消息（V4 的 `system` 除外），空块数组对 `user` / `assistant` 报错。

### 4.2 内容块总表

[块定义：MessagesContentBlock][blocks-schema] · [块转换][block-convert]。消息的 `content` 数组使用 `MessagesContentBlock`；顶层 `system` 字段使用只含 `Text` 的 `MessagesSystemBlock`；`tool_result.content` 数组使用只含 `Text` / `Image` / `Document` / `ToolReference` 的 `MessagesToolResultBlock`。三种枚举都按 `type` 分支，未知 `type` 在反序列化失败。

| `type` | 该块字段 | 可出现的上下文 | 转换行为 |
| --- | --- | --- | --- |
| `text` | `text: String` 必填 | 三类角色消息块；`tool_result` 块；顶层 `system` 块 | 生成普通文本；`user` 中每块单独成一条 `User`，`assistant` / `system` 中按 `\n\n` 拼接 |
| `image` | `source: MessagesImageSource` 必填 | `user` / `assistant` / `system` 消息块；`tool_result` 块 | V4.1 生成占位符和 `ImageSource`；V4 变成纯文本 `[Unsupported Image]`；`assistant` 在 V4.1 被拒绝，见 §4.3 |
| `document` | `source: MessagesDocumentSource` 必填 | 同 `image` | 一律变成占位文本 `[Unsupported document type: {media_type}]`，见 §4.4 |
| `thinking` | `thinking: String` 必填；`signature: String?` | 仅 `assistant` 消息块 | 多个 `thinking` 按原顺序以 `\n\n` 拼成 `reasoning_content`；`signature` 只检查类型，丢弃 |
| `tool_use` | `id: String`、`name: String`、`input: JSON 值` 必填 | 仅 `assistant` 消息块 | 转 `ToolCall { id, name, arguments: stringify_spaced(input) }`；同时登记待回答 ID，见 §4.7 |
| `tool_result` | `tool_use_id: String` 必填；`content?`、`is_error?: bool` | 仅 `user` 消息块 | 生成 `InputMessage::Tool`，按 §4.6 与上一条 `assistant` 的 `tool_use` 配对；`is_error` 忽略 |
| `server_tool_use` | `id`、`name`、`input` 必填 | 仅 `assistant` 消息块（其他角色报 `tool_use` 只能位于 assistant 的错误） | `messages_web_search=Drop` 时丢弃；`Reject`（默认）时报 `Unsupported content block: server tools are not supported` |
| `web_search_tool_result` | `tool_use_id: String`、`content: JSON 值` 必填 | 仅 `assistant` 消息块 | 同 `server_tool_use`，按 `messages_web_search` 丢弃或拒绝 |
| `tool_addition` | `tool: {"type":"tool_reference","name":String}` 必填 | 仅 `system` 角色消息块 | 按 `name` 查找根 `tools` 里声明的客户端工具；V4.1 把工具定义挂到该 `System.tools`，V4 不挂载，见 §4.8 |

**角色限制检查发生在转换阶段。** 例如在 `user` 消息块里放 `thinking` 块，反序列化成功，转换时报 `messages.{i}.content: thinking blocks may only be in assistant messages`；把 `tool_use` 放入 `user` 报 `` `tool_use` blocks can only be in `assistant` messages ``；把 `tool_result` 放入 `assistant` 报 `` `tool_result` blocks can only be in `user` messages ``；把 `tool_addition` 放入 `user` 或 `assistant` 报 `` `tool_addition` blocks can only be in `system` messages ``。

### 4.3 图片块与图片来源

[image_block：convert.rs:260–290][image-block] · [image.rs][image] · [ImageSource 与 URL 判定][multimodal]。模型分叉发生在块结构解析之后：

| 目标模型 | `image` 块处理 | `source` 校验 |
| --- | --- | --- |
| `DeepseekV4Pro` | 直接生成纯文本 `Prompt::plain("[Unsupported Image]")`，不生成 `ImageSource` | URL 前缀、长度、Base64 解码、`file_id` 都不检查；但 `media_type` 枚举、必填字段等结构错误仍会先在反序列化失败 |
| `DeepseekV41Flash` | 成功时生成一个 `Prompt::special(image_token)` 和一个 `ImageSource` | 按 `source.type` 分支校验，失败返回 `BadRequest` |

V4.1 下的 `source` 分支（`MessagesImageSource` 也是按 `type` 分支的内部标签枚举）：

| `source.type` | 字段 | 处理与结果 |
| --- | --- | --- |
| `base64` | `media_type`、`data` 必填 | `media_type` 只接受 `image/jpeg`（别名 `image/jpg`）、`image/png`、`image/gif`、`image/webp`，大小写敏感、非法值反序列化失败。`base64_image_source` 先规范化尾部 `=` 填充，再用标准 Base64 解码；失败报 `{path}: base64 decode error`。成功生成 `DataUrl { data_url: "data:{规范 MIME};base64,{规范化后的 data}", detail: High, path: image_path }` |
| `url` | `url` 必填 | `external_image_source` 检查 `is_http_url`：前 4 个 UTF-8 字节忽略 ASCII 大小写等于 `http`，否则报 `{path}: invalid url: {url:?}`；UTF-8 字节长度不得超过 `8192`，超过报 `{path}: external link length {len} too long, max link length 8192. ...`。不完整解析 URL，不下载。成功生成 `Url { url, detail: High, path: image_path }` |
| `file` | `file_id` 必填 | 报 `{path}: file_id is not supported. Pass the image as a base64 data url instead.`（V4 不报错，变成 `[Unsupported Image]`） |

- **`detail` 恒为 `High`。** Messages 的图片 `source` 没有 `detail` 字段；`ImageDetail::default()` 是 `High`，不是 `Auto`。
- **图片来源的 `path` 取决于上下文**：

| 图片来源位置 | 错误前缀 `path` | `ImageSource.path` |
| --- | --- | --- |
| `user` 消息的 `image` 块 | `messages.{i}.content[{j}]` | `messages.{i}.content[{j}]` |
| `assistant` 消息的 `image` 块 | `messages.{i}.content[{j}]` | 同左（V4.1 会先建源再因 assistant 不允许图片被拒绝） |
| `system` 角色消息的 `image` 块 | `messages.{i}.content[{j}]` | `messages.{i}`（消息位置，不含块下标） |
| `tool_result` 的 `content[{k}]` 内 `image` 块 | `messages.{i}.content.{b}.tool_result.content[{k}]` | `messages.{i}.content.{b}.tool_result`（`tool_result` 块位置） |

- **assistant 中的图片**：V4.1 在块转换成功生成 `ImageSource` 后，由 assistant 分支报 `Image in assistant message is unsupported`；如果是 `file`、非法 URL 或非法 Base64，会先报该来源自己的错误。V4 下 assistant 图片只是 `[Unsupported Image]` 文本，不报错。
- **特殊 token**：V4.1 的每个图片块在正文里是 `Prompt::special(image_token)`，默认 `<｜image｜>`（13 字节），来自 [特殊 token 映射][special]；`special_ranges` 只标记转换器插入的占位符，手写同一字符串不产生特殊区间。V4 的 `[Unsupported Image]` 是纯文本，没有特殊区间。Messages 不调用 Chat Completions 的 `validate_data_url_sources`；Base64 已在构造时解码校验，像素内容留给后续 `ImageResolver` / 预处理器检查。

### 4.4 文档块 → 占位文本

[document_block：convert.rs:292–297][doc-block]。`document` 块不区分模型、角色或上下文，一律转换为纯文本：

```text
[Unsupported document type: {media_type}]
```

`source.media_type` 缺省或 `null` 时写 `unknown`，例如 `{"type":"document","source":{}}` 生成 `[Unsupported document type: unknown]`，`{"type":"document","source":{"type":"base64","media_type":"application/pdf","data":"..."}}` 生成 `[Unsupported document type: application/pdf]`；`source` 的其他字段（`type`、`data`、`title` 等）不读取也不校验。

### 4.5 顶层 `$.system` → 开头的一条 `System`

[convert_system_field：convert.rs:363–383][system-field]。`$.system` 只要有值（`Some`，包括空串或空数组），就在所有 `messages` 之前插入一条 `InputMessage::System`：`image_sources=[]`、`tools=None`；不检查工具上下文，也不参与 `pending tool_use` 配对。

| 输入形态 | 构造 |
| --- | --- |
| 字符串 | `Prompt::plain(content)`，不做计费头过滤、不裁剪 |
| text 块数组 | 各 `text` 块转 `Prompt::plain`，按顺序用 `\n\n` 拼接；**仅下标 0 的块**若满足 `text.to_lowercase().starts_with("x-anthropic-billing-header")`，整个块被丢弃，其余块保留 |
| `[]` | 空 `Prompt`，仍生成一条内容为空的 `System` |

计费头规则只作用于块数组的第 0 块：`to_lowercase()` 是 Unicode 小写转换；它不会像 Chat Completions 的 `strip_billing_header` 那样在换行或 `You are` 处截取后缀。第一块不是计费头时，后续块即使以该前缀开头也不会被删除。

### 4.6 `role=user` → `User` / `Tool` 与 `tool_result` 配对

[transform_messages][messages] · [tool_result 内容转换][tool-result-content] · [配对检查][pending]。

**字符串形态**先执行待回答检查 `ensure_no_pending_tool_uses`：如果上一条 `assistant` 还有未回答的 `tool_use`，会在此报错。通过后生成一条 `InputMessage::User { content: Prompt::plain(content), image_sources: [] }`，空串也保留。字符串无法表达 `tool_result`，紧随工具调用之后直接发字符串形式的 `user` 消息会失败。

**块数组形态**按块下标 `j` 顺序遍历；空数组报 `messages.{i}: all messages must have non-empty content`。各块行为：

| 块 | 输出 | 说明 |
| --- | --- | --- |
| `text` | 单独一条 `User` | 正文 `Prompt::plain(text)`；空文本块也生成一条空 `User` |
| `image` | 单独一条 `User` | V4.1 生成一个图片占位符与唯一一个 `ImageSource`；V4 生成 `[Unsupported Image]` 文本；见 §4.3 |
| `document` | 单独一条 `User` | 生成 `[Unsupported document type: ...]` 文本 |
| `tool_result` | 单独一条 `Tool` | 与上一条 `assistant` 的 `tool_use` 配对；见下表 |
| `tool_use` / `server_tool_use` | 报错 | `` `tool_use` blocks can only be in `assistant` messages `` |
| `tool_addition` | 报错 | `` `tool_addition` blocks can only be in `system` messages `` |
| `thinking` | 报错 | `thinking blocks may only be in assistant messages` |
| `web_search_tool_result` | 报错 | `` `web_search_tool_result` blocks can only be in `assistant` messages `` |

**关键差异：`user` 的块不会被合并。** 例如 `content: [{"type":"text","text":"a"},{"type":"text","text":"b"}]` 输出两条 `User` 消息 `"a"` 和 `"b"`，不是一条 `"a\n\nb"`；中间夹一个图片块会再多一条 `User`。输出消息顺序与块顺序一致（`tool_result` 生成的 `Tool` 也在相遇位置插入）。

#### 4.6.1 `tool_use` / `tool_result` 配对状态机

`transform_messages` 维护一个 `pending_tool_use_ids: BTreeMap<String, usize>`，保存上一条 `assistant` 尚未回答的调用 ID 及其块下标；每条 `user` 消息内另有 `matched_tool_use_ids: HashSet<String>` 防止同一消息重复回答。

1. `assistant` 的每个 `tool_use` 把 ID 加入 `pending`；同一条 `assistant` 内 ID 重复报 `messages.{i}.content.{j}: \`tool_use\` ids must be unique`。不同轮次在 `pending` 清空后复用同一 ID 不冲突。
2. `pending` 必须被**紧邻的下一条消息**清空。遇到下一条 `user` 字符串、`assistant`、`system` 角色消息时，入口的 `ensure_no_pending_tool_uses` 会立即报错，错误引用当前消息下标；遍历完最后一条消息仍有 `pending` 则用 `messages.{len-1}` 报错。错误文本列出剩余 ID。
3. 下一条 `user` 块数组中，每个 `tool_result` 检查：
   - `tool_use_id` 已在本次 `matched_tool_use_ids` → 报 `each tool_use must have a single result. Found multiple \`tool_result\` blocks with id: ...`；
   - 不在 `pending` 中 → 报 `unexpected ... tool_use_id ...`；
   - 否则从 `pending` 删除并加入 `matched`。
4. 同一 `user` 块数组中的 `text` / `image` / `document` 块在转换前会调用 `ensure_no_pending_tool_uses`。因此一旦上一条 `assistant` 有调用，**回答该调用的 `tool_result` 必须排在所有 `text` / `image` / `document` 之前**；全部 `pending` 清空后，后面的文本块才能通过。
5. 块遍历结束后若 `pending` 仍非空，报错（路径写 `messages.{i-1}`，列出未回答 ID）；若是最后一条消息则在外层循环结束处报错。
6. 结果顺序按 `tool_result` 在消息里的块顺序输出为 `InputMessage::Tool`，不会按 `tool_use` 声明顺序排序，也不会嵌回 `Assistant.tool_calls`。

#### 4.6.2 `tool_result.content` → `Tool.content`、`Tool.image_sources`

[`MessagesToolResultContent::into_content`：convert.rs:328–360][tool-result-content]。`is_error`（bool?）只检查类型，不改变正文，也不生成额外标记。

| `tool_result.content` | `Tool.content` | `Tool.image_sources` |
| --- | --- | --- |
| 缺省或 `null` | 空 `Prompt` | `[]` |
| 字符串 | `Prompt::plain(content)` | `[]` |
| 块数组 `[]` | 空 `Prompt` | `[]` |
| 块数组 | 各块按顺序转 `Prompt`，用 `\n\n` 拼接 | 仅收集实际生成的图片来源，保持块顺序 |

`tool_result.content` 的块数组只接受 `MessagesToolResultBlock` 的四种 `type`：

| `type` | 字段 | 转换 |
| --- | --- | --- |
| `text` | `text: String` | 普通文本 |
| `image` | `source: MessagesImageSource` | 同 §4.3；V4.1 图片来源 `path` 记为 `messages.{i}.content.{b}.tool_result`，块内校验错误前缀为 `messages.{i}.content.{b}.tool_result.content[{k}]` |
| `document` | `source: MessagesDocumentSource` | `[Unsupported document type: ...]` 文本 |
| `tool_reference` | `tool_name: String` | 先校验工具存在，再把 `tool_name` 原串作为普通文本写入结果；并在 V4.1 额外生成一条携带该工具定义的 `System`，见下 |

#### 4.6.3 `tool_reference` → 额外工具定义消息（仅 V4.1 输出）

`tool_reference` 块在 `tool_result.content` 中出现时：

- 先按 `tool_name` 在 `tool_by_name` 中查找。该映射由 [partition_tools][partition-tools] 产出的客户端工具声明构建（此时还没做工具重名和参数 Schema 校验；不包含服务器工具，包括被丢弃的 `web_search`）。找不到报 `messages.{i}.content.{b}: tool reference '{name}' not found in available tools`；该错误发生在 `tool_use_id` 配对检查之后、`tool_result` 正文转换之前。
- 命中时把 `ToolDefinition::from(tool)` 追加到本次 `user` 消息的 `referenced_tools`。这个定义来自原始声明：`parameters` 是未校验、未规范化的 `input_schema`，`strict=null`，`defer_loading` 按模型与声明计算；多个 `tool_reference` 不去重。
- 内容转换仍把 `tool_name` 当普通文本拼入 `Tool.content`（所以文本里会读到工具名）。
- 整条 `user` 消息遍历完、`pending` 检查通过后，如果 `referenced_tools` 非空且模型支持会话中 `System`（只有 `DeepseekV41Flash`），在**这条消息产生的所有 `Tool` / `User` 之后**追加一条 `InputMessage::System { content: 空 Prompt, image_sources: [], tools: Some(referenced_tools) }`。V4 Pro 仍执行查找校验并把 `tool_name` 写入正文，但不会追加这条 `System`。

### 4.7 `role=assistant` → `Assistant`

[assistant 分支：convert.rs:621–714][messages]。字符串形态先执行 `ensure_no_pending_tool_uses`，再生成 `Assistant { content: 原串, reasoning_content: None, tool_calls: None, prefix: false }`。块数组形态要求非空数组，入口同样先检查 `pending`。

| 块 | 对 `Assistant` 的处理 | 约束 |
| --- | --- | --- |
| `text` | 追加到 `content` | 若此前已出现 `tool_use`（`tool_calls` 已为 `Some`）则报错 |
| `image` | V4.1：报 `Image in assistant message is unsupported`；V4：追加 `[Unsupported Image]` 文本 | 若此前已出现 `tool_use` 则先报顺序错误；V4.1 若图片来源本身非法，先报来源错误 |
| `document` | 追加 `[Unsupported document type: ...]` 文本 | 若此前已出现 `tool_use` 则报顺序错误 |
| `thinking` | 追加到 `reasoning_content`，多块用 `\n\n` 连接 | `signature` 忽略；可以出现在 `tool_use` 前后任意位置；`thinking` 可为空串 |
| `tool_use` | `tool_calls` 增加 `ToolCall { id, name, arguments: stringify_spaced(input) }` | `id` 同一条消息内唯一；`name` 不查本轮 `tools`，不套用工具名规则；`input` 是任意 JSON 值 |
| `server_tool_use` / `web_search_tool_result` | `Drop` 时忽略；`Reject`（默认）报 `Unsupported content block: server tools are not supported` | 不参与 `pending` 配对 |
| `tool_result` | 报错 | `` `tool_result` blocks can only be in `user` messages `` |
| `tool_addition` | 报错 | `` `tool_addition` blocks can only be in `system` messages `` |

细节：

- **文本/图片/文档块拼接**：对每个块，如果当前 `content` 非空先追加 `\n\n`，再追加该块文本。非空文本块之间等价于标准 `join("\n\n")`；空字符串块可能影响首尾分隔（例如 `["", "a"]` 得到 `"a"`，`["a", ""]` 得到 `"a\n\n"`）。
- **`tool_use` 顺序限制**：`text` / `image` / `document` 出现在任意 `tool_use` 之后会报 `messages.{i}.{j}: \`tool_use\` ids were found without \`tool_result\` blocks immediately after: ...`（路径格式就是 `messages.{i}.{j}`，没有 `content[...]`）。`thinking` 和按 `Drop` 忽略的服务器工具块不受此限制。
- **`arguments` 是重新序列化的 JSON**：`input` 反序列化为 `serde_json::Value`，再用 `stringify_spaced` 输出（`,` 后一个空格、`:` 后一个空格、无换行）。`{"id":1}` 变成 `{"id": 1}`，不是原 JSON 文本的逐字符拷贝；字符串值会带引号，数组/数字也可接受。见 [stringify_spaced][stringify-json]。
- **没有 `prefix`**：Messages 协议没有前缀续写字段，所有 `Assistant.prefix` 固定为 `false`，`thinking_initial_stage` 也不会出现 `ReasoningContinuation` / `ContentContinuation`。
- 即使所有块都被 `Drop` 丢弃（例如仅含被丢弃的服务器工具块且 `messages_web_search=Drop`），只要没报错仍会生成一条 `Assistant`：`content=""`、`reasoning_content=None`、`tool_calls=None`。

### 4.8 `role=system` → `System`（V4.1）或 `<system-reminder>` `User`（V4）

[system 分支与块转换：convert.rs:474–500、733–788][system-message]。`system` 角色消息先执行 `ensure_no_pending_tool_uses`，因此它也必须在工具调用被回答之后才能出现。

| 目标模型 | `content` 非空 | `content` 为空（含 `[]` 或只有 `tool_addition`） |
| --- | --- | --- |
| `DeepseekV41Flash` | 生成 `InputMessage::System`，`content` 为正文，`tools` 在存在 `tool_addition` 时为 `Some`，否则 `None` | 仍生成 `InputMessage::System { content: 空 Prompt, image_sources: [], tools: ... }`；若 `tools=None`，后续 `normalize_message_tools` 也不会丢弃它 |
| `DeepseekV4Pro` | 生成 `InputMessage::User { content: "<system-reminder>\n{正文}\n</system-reminder>", image_sources }`（正文为 `Prompt`，`prompt!` 拼接保留其中图片特殊 token 的区间） | 不生成任何消息；已做的 `tool_addition` 存在性校验不撤销，但工具定义已被丢弃 |

块数组处理：

- 允许 `text` / `image` / `document` / `tool_addition`。
- `text` / `image` / `document` 先转 `Prompt`，按顺序用 `\n\n` 拼接；`tool_addition` 不占正文位置。
- 图片：V4.1 图片来源的 `path` 记为 `messages.{i}`（消息位置），校验错误前缀仍为块路径 `messages.{i}.content[{j}]`；V4 变成 `[Unsupported Image]` 文本且不生成来源。
- `tool_addition`：结构为 `{"type":"tool_addition","tool":{"type":"tool_reference","name":"..."}}`。按 `name` 在 `tool_by_name` 查找根 `tools` 中声明的客户端工具，找不到报 `messages.{i}.content.{j}: \`tool_addition\` references unknown tool '{name}'`；找到后追加到 `added_tools`。V4.1 把 `added_tools` 放到这条 `System` 的 `tools`；V4 虽校验存在性但不输出。
- 禁止块：`thinking` 报只能在 assistant；`tool_use` / `server_tool_use` 报 `` `tool_use` blocks can only be in `assistant` messages ``；`tool_result` 报只能在 user；`web_search_tool_result` 报只能在 assistant。
- 字符串形态直接 `Prompt::plain(content)`，不进行 §4.5 的计费头过滤；V4.1 生成 `System.tools=None`。

### 4.9 `reasoning_content` 的第二次处理

[normalize_reasoning_content][reasoning-content]。转换后统一调用，遍历的是**转换后的消息**，先找最后一条 `InputMessage::User`，只修改 `Assistant`；拒绝时错误文本在 Messages 适配器里被替换为固定文案：

```text
The `content[].thinking` in the thinking mode must be passed back to the API.
```

| 条件 | 结果 |
| --- | --- |
| 思考关闭 | 所有 `Assistant.reasoning_content` 置 `None`，即使输入提供 `thinking` 块 |
| 思考开启，`reasoning_content` 有值 | 原样保留；`thinking` 块拼接出的显式 `""` 也算有值 |
| 思考开启，缺省（无 `thinking` 块或 `assistant` 为字符串形态），策略为默认 `FillEmpty` | 补成 `Some("")` |
| 思考开启，缺省，策略为 `Reject` | 仅下列三个条件同时成立才拒绝；否则仍补成 `Some("")` |

1. 该 `Assistant` 位于**转换后的**最后一条 `User` 之后，或者转换后的消息里没有 `User`。注意 V4 Pro 的 `system` 角色消息会转成 `User`，因此能充当最后一条 `User`；V4.1 的 `system` 角色消息是 `System`，不能；`tool_result` 生成的 `Tool` 也不是 `User`。
2. 该 `Assistant` 自己带 `tool_calls`，**或**请求原始 `tools` 非空（`has_tools`，包含被丢弃的 `web_search` 服务器工具；`tool_choice: {"type":"none"}` 也不会让 `has_tools` 变假）。
3. 该 `Assistant` 的调用 ID 中，没有任何一个命中[空思考标记][empty-thinking]。实现仅对 ASCII ID 检查从 0 开始的字节切片 `[8,11)` 是否为 `ET_`，或 `[6,8)` 是否为 `ET`。

`normalize_reasoning_content` 在 `convert_tools` 之前执行，所以即使后面会因点名筛选或 `tool_choice: none` 清空/裁剪工具，条件 2 仍按 `has_tools` 判断。

## 5 工具声明与选择

历史 `messages` 中的 `tool_use` / `tool_result` 记录**已经发生**的调用，根 `tools` 和 `tool_choice` 决定**接下来可用**的工具。历史配对不依赖本轮是否声明工具，本轮清空工具也不会删除历史调用与结果。

### 5.1 `$.tools` → 客户端工具与服务器工具

[工具定义][tool-schema] · [partition_tools][partition-tools] · [convert_tools][convert-tools] · [convert_client_tools][client-tools] · [ToolDefinition][tools-core]。

`tools` 缺省、`null`、`[]` 都视为空数组。`MessagesTool` 用 `UntaggedDeserialize` 判别分支，**依据是 JSON 键是否存在**：

| 分支 | 判别条件 | 字段 | 处理 |
| --- | --- | --- | --- |
| 服务器工具 `MessagesTool::Server` | 对象含有 `type` 键（值可为 `null`；同时含 `name` 也先命中此分支） | `type: String` 必填，`name: Option<String>` | 见下方服务器工具规则 |
| 客户端工具 `MessagesTool::Client` | 对象不含 `type` 键且含有 `name` 键 | `name`、`description?`、`input_schema?`、`defer_loading?` | 校验工具名后加入 `client_tools` |

**服务器工具规则**（[WebSearchBehavior][options]，Messages 默认 `Reject`）：

| `type` 值 | `messages_web_search = Reject`（默认） | `messages_web_search = Drop`（`with_messages_web_search`） |
| --- | --- | --- |
| 以 `web_search` 开头，如 `web_search_20250305` | 报 `tools[{index}]: server tools are not supported` | 丢弃；把 `name.unwrap_or("web_search")` 记入 `dropped_server_tool_names` |
| 其他任何值 | 同上报错 | 仍报 `tools[{index}]: server tools are not supported` |

**客户端工具字段与处理**：

| 路径 | 输入类型 | 最终 `ToolDefinition` | 处理 |
| --- | --- | --- | --- |
| `tools[k].name` | 必填 string（缺少时反序列化报 `missing field \`name\``） | `name` | 在消息转换之前按声明顺序调用 [validate_tool_name][name-check]：UTF-8 字节长度 1–128，只允许 ASCII 字母、数字、`_`、`-`；错误前缀 `tools[{index}]`；按原串比较 |
| `tools[k].description` | string? | `description` | 有值保留，否则 `None` |
| `tools[k].input_schema` | JSON 值；键缺失会反序列化为 `null` | `parameters` | 见下表；最终保留原 Schema（不做严格规范化） |
| `tools[k].defer_loading` | bool? | `defer_loading` | 只有 `DeepseekV41Flash` 且显式为 `true` 才为 `true`；V4 Pro 恒为 `false` |
| 无输入字段 | — | `strict` | 恒为 `None`（Messages 协议没有严格工具标志） |

所有 `client_tools` 处理完后，如果列表非空且**每一个**都 `defer_loading == true`，报：

```text
tools: at least one tool must have defer_loading=false. All tools cannot be deferred.
```

被丢弃的服务器工具不参与这个“全延迟”判断；V4 Pro 下所有客户端工具 `defer_loading` 都是 `false`，所以该错误实际只在 V4.1 出现。这个检查在 `partition_tools` 阶段执行，早于消息转换，也早于 `tool_choice: none` 短路。

**参数 Schema 校验**：Messages 的 `ClientToolDeclaration.strict` 恒为 `None`，`normalize_tool_parameters` 永远走非严格分支；`parameters` 恒为 `Some(input_schema)`（缺失时为 `Some(Null)`），没有 Chat Completions“缺省 parameters 填 `{}`”的回退：

| `input_schema` | 结果 |
| --- | --- |
| 缺失或 `null` | `validate_schema` 用 `jsonschema::options().offline().build` 构建失败，或后续根类型检查失败；请求报错 |
| `{}` | `jsonschema::options().offline().build({})` 能通过，但根 `type` 不是 `"object"`，报 `Invalid schema for function '{name}': schema must be a JSON Schema of 'type: "object"', got 'type: null'.` |
| 非法 Schema | `validate_schema` 报错，包装为 `Invalid schema for function '{name}': {err}` |
| 合法但根 `type` 不是精确字符串 `"object"` | 报 `Invalid schema for function '{name}': schema must be a JSON Schema of 'type: "object"', got 'type: ...'.` |
| 合法且根 `type: "object"` | 保留原始 `input_schema`，不补 `required` / `additionalProperties` |

Schema 校验只在 `convert_tools` 真正调用 `convert_client_tools` 时执行；被 `tool_choice: {"type":"none"}` 或原始 `tools` 为空短路时不会检查 Schema，也不会检查工具重名。

### 5.2 `$.tool_choice` → `conversation.tool_choice` 与工具筛选

[输入定义：MessagesToolChoice][tool-choice-schema]。`tool_choice` 是 `Option`，缺省或 `null` 等价于未指定。JSON 必须是带 `type` 的对象：

| JSON 形态 | 分支 | 说明 |
| --- | --- | --- |
| `{"type":"none"}` | `None` | 不保留任何工具 |
| `{"type":"auto","disable_parallel_tool_use?":bool}` | `Auto` | 默认；`disable_parallel_tool_use` 只检查类型后忽略 |
| `{"type":"any","disable_parallel_tool_use?":bool}` | `Any` | **转换后映射为 `Auto`，不是 `Required`**，模型仍可只回文本 |
| `{"type":"tool","name":"x","disable_parallel_tool_use?":bool}` | `Tool { name }` | 点名；`name` 必填字符串；转换后得到 `Required` |

`convert_tools` 按“原始 `tools` + `tool_choice` + `thinking_mode`”的结果：

| 原始工具数组 | `tool_choice` | 思考限制 | `R.conversation.tools` | `R.conversation.tool_choice` |
| --- | --- | --- | --- | --- |
| 任意 | `{"type":"none"}` | 无 | `[]`；跳过重名、Schema、点名与思考限制检查 | `None` |
| 空（缺省、`null`、`[]`） | 除 `none` 外的任意合法选择，含 `auto`、`any`、点名 | 无 | `[]`；不查点名工具是否存在 | `Auto` |
| 非空（含仅有被丢弃服务器工具） | 缺省、`null`、`auto`、`any`，或点名命中 `dropped_server_tool_names` | 无 | 全部已处理的客户端工具（没有客户端工具则为 `[]`） | `Auto` |
| 非空，且点名 `x` 不是被丢弃的服务器工具名 | `{"type":"tool","name":"x"}` | 必须关闭思考 | 先对所有客户端工具判重并校验 Schema；`x` 不是客户端工具名则报错；否则只保留同名工具 | `Required`；思考开启直接报错 |

补充规则：

- **`any` 不强制调用工具**：它和 `auto` 都走 `ClientToolChoice::Auto`，既不会被 `thinking_mode` 拒绝，也不会把 `starts_in_tool_calls` 置真。
- **点名被丢弃的 `web_search` 工具退化为 `Auto`**：只有当 `tool_choice.name` 精确等于被丢弃服务器工具的 `name`（缺省 `"web_search"`）时触发；例如丢弃工具名为 `ws1`，点名 `{"type":"tool","name":"ws1"}` 得到 `Auto`，点名 `{"type":"tool","name":"web_search"}` 仍按客户端点名处理，找不到就报未知工具。
- **判重与 Schema 校验先于点名**：非空工具且未短路时，先按声明顺序逐个“判重 → 校验 Schema”，全部通过后才查点名工具是否存在、筛选、检查思考冲突。未被点名的工具也可能因非法 Schema 让请求失败。重名报 `Tool names must be unique.`；点名不存在报 `Invalid value for 'tool_call': no function named '{name}' was specified in the 'tools' parameter.`；思考模式禁止点名或强制调用时报 `Thinking mode does not support this tool_choice`。
- **`disable_parallel_tool_use` 只是类型占位**：反序列化为 bool? 后忽略；`true` 既不限制历史多调用，也不改变输出解析。
- **无 `required` 形态**：Messages 没有 Chat Completions 的 `"required"` 字符串或 Responses 的同类强制选择；要强制调用只能用点名 `tool`，因此才受思考模式限制。

### 5.3 三种“有工具”判断与查找时机

| 判断 / 映射 | 计算时机与条件 | 用途 |
| --- | --- | --- |
| `has_tools` | `partition_tools` 开始时按**原始** `tools` 数组非空计算，包含服务器工具（即使随后被丢弃） | `convert_tools` 是否进入客户端工具处理分支；`normalize_reasoning_content` 第 2 个条件 |
| `tool_by_name` | `partition_tools` 产出的 `client_tools` 按 `name` 建 `HashMap`（尚未判重、未校验 Schema；重名时后声明覆盖先声明） | 消息转换阶段查询 `tool_addition` 与 `tool_reference` 是否已声明 |
| 最终 `conversation.tools` | `convert_client_tools` 判重、校验 Schema、按点名筛选后的定义 | 渲染工具提示、输出约束、`normalize_message_tools` 过滤系统消息工具 |
| `parse_tool_calls` | `tool_choice != ToolChoice::None && !tools.is_empty()`（最终工具） | 写入 `parsing_options.parse_tool_calls`；参与 V4 思考时的 `top_p` |

例如：`tools` 只有 `web_search` 且 `messages_web_search=Drop` 时，`has_tools=true`，但最终 `tools=[]`、`tool_choice=Auto`、`parse_tool_calls=false`；`tools` 非空但 `tool_choice={"type":"none"}` 时，`has_tools=true`、最终 `tools=[]`、`tool_choice=None`、`parse_tool_calls=false`。

### 5.4 `normalize_message_tools`：按最终工具过滤系统消息

[normalize_message_tools][normalize-message-tools]。`convert_tools` 完成后执行一次，只处理满足 `InputMessage::System { content, tools: Some(tools), .. }` 的消息——来源只有两处，且都只在 V4.1 产生：

- `role=system` 消息上的 `tool_addition`；
- 带 `tool_reference` 的 `tool_result` 末尾追加的 `System`。

处理规则：

1. 把该列表里的每个工具按 `name` 映射到最终 `conversation.tools` 中已校验的定义（保留原有顺序和重复项）；不在最终工具集合里的被移除。若前面只做 `Drop`/`none` 短路导致最终工具为空，则系统消息里的工具列表变成 `[]`。
2. 过滤后如果 `content` 为空**且**工具列表为空，删除这条 `System` 消息；否则保留。
3. `InputMessage::System` 且 `tools: None` 的消息不受影响：顶层 `$.system` 生成的 `System`、V4.1 不含 `tool_addition` 的 `system` 角色消息（即使 `content` 为空）都不会被这一步删除。

例如：`role=system` 只有 `tool_addition` 且选择了 `tool_choice: {"type":"none"}` 时，该 `System` 初始 `content` 为空、`tools=Some([...])`，过滤后工具为空，于是整条消息被删除；若 `role=system` 还有文本 `"补充规则"`，消息保留但 `tools` 变成 `[]`。`tool_result` 附带的 `System` 的 `content` 恒为空，因此引用的工具若被点名筛选掉（最终工具只有另一个工具），该 `System` 会被删除；若引用工具仍在最终集合中则保留。

## 6 输出格式与输出约束

Messages 请求没有 `response_format` 字段，也不能声明 JSON / regex 输出或严格工具：`conversation.response_format` 取 `Conversation::default()` 的 [`ResponseFormat::Text`][conversation]，`parsing_options.parse_json_output` 始终 `false`。转换调用 [resolve_output_constraint][output-constraint]：

```text
resolve_output_constraint(&tools, tool_choice, &ResponseFormat::Text, false)
```

因为所有 Messages 工具的 `ToolDefinition.strict` 都是 `None`，函数里的“严格与非严格混用”“全部严格且显式指定 `response_format`”两条报错在本适配器不可达；唯一可能的输出约束是工具调用约束：

| 最终 `conversation.tools` | `conversation.tool_choice` | `R.inference_options.output_constraint` |
| --- | --- | --- |
| 空 | `Auto` 或 `None` | `None` |
| 非空 | `Auto` | `Some(ToolCalls { tools: 全部最终工具, required: false })` |
| 非空 | `Required`（点名工具成功） | `Some(ToolCalls { tools: 只保留的点名工具, required: true })` |

注意 `tool_choice: {"type":"none"}` 时 `convert_tools` 已把 `tools` 清空，因此同样落在第一行得到 `None`；`tools` 只有被丢弃的 `web_search` 时最终工具为空，也得到 `None`。

[`OutputConstraint` 的访问方法][constraint-api] 不是额外的结构字段：

- `kind()` 在 Messages 中只可能返回 `"tool_call"`（`required=false`）或 `"tool_call_required"`（`required=true`）；不会出现 `json`、`regex`。
- `schema()` 把最终工具数组写成紧凑 JSON，每个元素形如 `{"type":"function","function":{"name":...,"description":...,"parameters":...,"strict":null}}`。与 Chat Completions 不同，Messages 的 `defer_loading` 可以因 V4.1 声明而为 `true`；此时会**在外层工具对象上**追加 `"defer_loading":true`（不在 `function` 内）：

```json
[
  {
    "type": "function",
    "function": {
      "name": "search",
      "description": "搜索",
      "parameters": {"type": "object", "properties": {"q": {"type": "string"}}},
      "strict": null
    },
    "defer_loading": true
  }
]
```

约束是否真正由后端执行仍由调用方决定，`convert` 只选择并保存它。

## 7 停止序列、采样参数与流式控制

### 7.1 `$.stop_sequences`、`$.stream`

[validate_stop_sequences][stop-check]。`stop_sequences` 的校验位于第 7 步（工具与消息之后、采样参数之前）。

| 输入路径 | 写到哪里 | 规则 |
| --- | --- | --- |
| `$.stop_sequences` 缺省、`null` 或 `[]` | `R.parsing_options.stop_sequences` | `[]`，允许空数组 |
| `$.stop_sequences` 为字符串 | — | 反序列化失败；Messages 只接受数组，不像 Chat Completions 接受单个字符串 |
| `$.stop_sequences[k]` | 同上 | 数组最多 16 项，超过报 `Stop string array too long: {len}`；每项必须是非空字符串，空串报 `Invalid 'stop[{index}]': empty string. ...`；不去重、不排序、不裁剪空白 |
| `$.stream` | `R.stream` | 只有显式 `true` 为真，缺省 `false` |
| 无 `stream_options` 字段 | `R.response_options` 全部默认值 | Messages 请求结构没有 `stream_options` / `include_usage`，即使传了也是未知键被忽略 |

`stop` 系列只交给输出解析器，不写入 `InferenceOptions`。Messages 的 `response_options.include_usage` 恒为 `false`，响应流里用量如何输出由 `MessagesChunkGenerator` 自行决定，不由本请求字段驱动。

### 7.2 `temperature`、`top_p`、`max_tokens`

[RawInferenceOptions::into_inference_options][sampling]。Messages 只向 `RawInferenceOptions` 填 `thinking_mode`、`temperature`、`top_p`、`max_tokens`，并把 `clamp_max_tokens` 设为 `true`；`n`、`presence_penalty`、`frequency_penalty`、`logprobs`、`top_logprobs`、`seed` 都保持默认 `None`（Messages 请求结构本身也没有这些字段）。

共享函数检查顺序是 `n → presence_penalty → frequency_penalty → temperature → top_p → logprobs/top_logprobs → max_tokens → seed`；Messages 实际只会触发中间三项，且 `temperature` 错误先于 `top_p`，`top_p` 错误先于 `max_tokens`：

| 输入 | 通过条件 | 最终结果 |
| --- | --- | --- |
| `temperature` | 缺省，或值在 `[0, 2]` | 思考开启固定 `Some(1.0)`；思考关闭为 `Some(请求值或 1.0)`。即使思考会覆盖，非法原值仍先报错 |
| `top_p` | 缺省，或有限数且 `0 < top_p ≤ 1` | 先暂存输入，再由 §7.3 覆盖为 `Some(最终值)`；`0`、负数、`>1`、非有限数报 `Invalid top_p value...` |
| `max_tokens` | 先截断：`min(请求值, 当前模式上限)`；再要求截断后的值在 `[1, 上限]` | `Some(截断后值)`；缺省保持 `None` |
| `logprobs` / `top_logprobs` / `seed` | 请求结构无对应字段，恒为默认 | `logprobs=false`、`top_logprobs=null`、`seed=null` |

`output_constraint` 不在 `into_inference_options` 内决定，先被初始化为 `None`，由主流程第 7 步的 `resolve_output_constraint` 结果写回。

### 7.3 `$.top_p` 的最终值

[ModelVersion::resolve_top_p][top-p]。令 `p` 为请求值，缺省取 `1.0`；参与判断的是最终 `parse_tool_calls`（最终工具非空且 `tool_choice != None`），不是原始 `has_tools`。

| 模型 | 思考关闭 | 思考开启、无有效工具 | 思考开启、有有效工具 |
| --- | --- | --- | --- |
| `DeepseekV4Pro` | `p` | `1.0` | `0.95` |
| `DeepseekV41Flash` | `1.0` | `max(p, 0.95)` | `max(p, 0.95)` |

例如：`top_p=0.7`、思考关闭时，V4 Pro 保留 `0.7`，V4.1 Flash 改为 `1.0`；`top_p=0` 在重算前就被校验拒绝。思考开启、V4 Pro 且有效工具非空时，即使输入 `0.99` 也固定为 `0.95`；V4.1 Flash 则保留 `0.99`。Messages 用 `tool_choice: {"type":"any"}` 得到 `Auto`，有效工具非空，因此 V4 Pro 思考时同样走 `0.95` 一列；`{"type":"none"}` 或只有被丢弃的服务器工具则走“无有效工具”一列。

### 7.4 `$.max_tokens` 的两个时间点

1. **`convert` 内**：按思考开关选择上限（[resolve_max_tokens_upper_bound][upper-bound]）。`thinking_max_tokens_upper_bound` 和 `non_thinking_max_tokens_upper_bound` 默认为 `393216`，可由调用方分别调整。Messages 把 `clamp_max_tokens` 设为 `true`，所以先执行 `max_tokens.min(upper_bound)`，再检查 `1..=upper_bound`：
   - `max_tokens: 0` 报 `Invalid max_tokens value, the valid range of max_tokens is [1, {bound}]`；
   - `max_tokens: 500000` 在默认思考模式下变成 `Some(393216)`，不报错；
   - 缺省保持 `None`，不根据 `thinking.budget_tokens`、上下文或模型名估一个值；上限选择只看 `thinking_mode`。
2. **编码后，调用方另调** [R.resolve_max_tokens(prompt_tokens, context_limit)][max-tokens]：先用 `prompt_tokens.saturating_add(显式请求值或 0)` 检查是否超过上下文，超过报 `BadRequest`（错误文本给出上下文上限、请求总数、消息数和补全数）。未传时，非思考默认 `8192`，思考且档位 `Max` 默认 `131072`，其余思考默认 `65536`。最终取请求值或默认值与剩余上下文 `context_limit - prompt_tokens` 的较小者，再至少取 `1`。该方法返回数值，不改写 `R.inference_options.max_tokens`。

例如 `prompt_tokens=1000`、`context_limit=4096`、默认思考且未传 `max_tokens`：`convert` 的结果仍为 `None`，后续方法返回 `3096`；显式传 `4000` 能通过转换上限检查（`4000 ≤ 393216`），但后续会因合计 `5000` 超出上下文报错，而不是自动截到 `3096`。

## 8 从输出反查来源

[最终装配：convert.rs:112–135][assemble]。这里直接构造 `ConversationRequest`，且 `Conversation` 用 `..Conversation::default()` 补全：`response_format` 恒为 `Text`；`response_options` 整个用 `Default::default()`。

### 8.1 `R` 的六个根成员

| 输出路径 | Rust 类型 | 直接来源 |
| --- | --- | --- |
| `R.conversation` | `Conversation` | `messages` 来自 §4（含 `normalize_message_tools` 过滤）；`thinking_mode`、`reasoning_effort` 来自 §3；`tools`、`tool_choice` 来自 §5；`response_format` 始终 `Text` |
| `R.inference_options` | `InferenceOptions` | `max_tokens`、`temperature`、`top_p` 来自 §7；`logprobs=false`、`top_logprobs=None`、`seed=None`；`output_constraint` 来自 §6 |
| `R.parsing_options` | `ParsingOptions` | 由思考、工具、停止串、特殊 token 映射派生，见 §8.2 |
| `R.model_version` | `ModelVersion` | 输入 `model` 查配置表，见 §3.1 |
| `R.stream` | `bool` | 输入 `stream` 或 `false` |
| `R.response_options` | `ResponseOptions` | 全部默认值，见 §8.3 |

### 8.2 `R.parsing_options` 的六个成员

[`MessagesRequest::parsing_options`：convert.rs:147–162][parsing-options]。

| 输出成员 | 来源 | 含义 |
| --- | --- | --- |
| `parse_tool_calls` | 最终 `tools` 非空且最终 `tool_choice != None` | 是否识别模型工具调用标记 |
| `starts_in_tool_calls` | 最终 `tool_choice == Required` | 解析从工具块内部开始；Messages 中只有点名客户端工具成功时为真，`any` 不算 |
| `parse_json_output` | 始终 `false` | Messages 没有 JSON 输出模式，回退到 `ParsingOptions::default()` 的 `false` |
| `thinking_initial_stage` | `thinking_mode == true` 时 `Some(ReasoningStart)`，否则 `None` | Messages 没有前缀续写，永远从新推理开始，不出现 `ReasoningContinuation` / `ContentContinuation` |
| `stop_sequences` | §7.1 的 `stop_sequences` | 有序字符串数组 |
| `special_tokens` | `Arc::clone(&options.special_tokens)` | 共享调用方的特殊 token 映射；同一映射在第 4 步也用于取图片占位符 token |

[解析器定义与初始状态][parser]：`starts_in_tool_calls` 优先；否则按 `thinking_initial_stage` 选推理或正文。`ReasoningStart` 开头的推理会去掉前导换行；`None` 按普通正文解析，也会去掉前导换行。

### 8.3 `R.response_options` 的五个成员

| 输出成员 | Messages 下的值 |
| --- | --- |
| `include_usage` | `false`（无 `stream_options.include_usage` 字段） |
| `custom_tool_names` | 空 `HashSet<String>` |
| `client_tool_search` | `false` |
| `namespace_tool_map` | `None` |
| `responses_echo` | `None` |

`ConversionOptions` 是独立入参，不是请求里的同名对象。参与本路径的配置有：`model_versions_by_name`、`default_thinking_mode`、`reasoning_content_behavior`、`messages_web_search`（默认 `Reject`）、`thinking_max_tokens_upper_bound`、`non_thinking_max_tokens_upper_bound`、`special_tokens`。`responses_web_search` 属于 Responses 适配器，在这里不生效。

## 9 完整请求前后对照

下例一次提供全部 13 个根字段，包含顶层 `system` 与 `system` 角色消息、文本与图片块被拆成多条 `User`、带 `thinking` 的 `tool_use`、`tool_result` 中的 `tool_reference`、会话中 `tool_addition`、两个客户端工具（其中一个 `defer_loading: true`）、`tool_choice: auto`、思考与档位、停止串、流式与元数据。

### 9.1 输入：MessagesRequest

```json
{
  "model": "DeepSeek-V4.1-Flash",
  "system": [
    {"type": "text", "text": "x-anthropic-billing-header: abc"},
    {"type": "text", "text": "请用 JSON 回复。"}
  ],
  "messages": [
    {
      "role": "system",
      "content": [
        {"type": "text", "text": "补充规则。"},
        {"type": "tool_addition", "tool": {"type": "tool_reference", "name": "lookup"}}
      ]
    },
    {
      "role": "user",
      "content": [
        {"type": "text", "text": "看图"},
        {"type": "image", "source": {"type": "url", "url": "https://example.com/map.png"}}
      ]
    },
    {
      "role": "assistant",
      "content": [
        {"type": "thinking", "thinking": "先查编号。", "signature": "sig-1"},
        {"type": "tool_use", "id": "c1", "name": "lookup", "input": {"id": 1}}
      ]
    },
    {
      "role": "user",
      "content": [
        {
          "type": "tool_result",
          "tool_use_id": "c1",
          "content": [
            {"type": "tool_reference", "tool_name": "lookup"},
            {"type": "text", "text": "杭州"}
          ]
        },
        {"type": "text", "text": "只给城市名。"}
      ]
    }
  ],
  "tools": [
    {
      "name": "lookup",
      "description": "按编号查城市",
      "input_schema": {"type": "object", "properties": {"id": {"type": "integer"}}},
      "defer_loading": false
    },
    {
      "name": "search",
      "description": "搜索",
      "input_schema": {"type": "object", "properties": {"q": {"type": "string"}}},
      "defer_loading": true
    }
  ],
  "tool_choice": {"type": "auto", "disable_parallel_tool_use": true},
  "thinking": {"type": "adaptive", "budget_tokens": 512},
  "output_config": {"effort": "ultra"},
  "max_tokens": 1024,
  "temperature": 0.3,
  "top_p": 0.7,
  "stop_sequences": ["END"],
  "stream": true,
  "metadata": {"user_id": "u1"}
}
```

### 9.2 输出：ConversationRequest 的完整结构示意

```json
{
  "conversation": {
    "messages": [
      {
        "role": "System",
        "content": {"text": "请用 JSON 回复。", "special_ranges": []},
        "image_sources": [],
        "tools": null
      },
      {
        "role": "System",
        "content": {"text": "补充规则。", "special_ranges": []},
        "image_sources": [],
        "tools": [
          {
            "name": "lookup",
            "description": "按编号查城市",
            "parameters": {"type": "object", "properties": {"id": {"type": "integer"}}},
            "strict": null,
            "defer_loading": false
          }
        ]
      },
      {
        "role": "User",
        "content": {"text": "看图", "special_ranges": []},
        "image_sources": []
      },
      {
        "role": "User",
        "content": {"text": "<｜image｜>", "special_ranges": [[0, 13]]},
        "image_sources": [
          {"Url": {"url": "https://example.com/map.png", "detail": "High", "path": "messages.1.content[1]"}}
        ]
      },
      {
        "role": "Assistant",
        "content": "",
        "reasoning_content": "先查编号。",
        "tool_calls": [
          {"id": "c1", "name": "lookup", "arguments": "{\"id\": 1}"}
        ],
        "prefix": false
      },
      {
        "role": "Tool",
        "content": {"text": "lookup\n\n杭州", "special_ranges": []},
        "image_sources": [],
        "tool_call_id": "c1"
      },
      {
        "role": "User",
        "content": {"text": "只给城市名。", "special_ranges": []},
        "image_sources": []
      },
      {
        "role": "System",
        "content": {"text": "", "special_ranges": []},
        "image_sources": [],
        "tools": [
          {
            "name": "lookup",
            "description": "按编号查城市",
            "parameters": {"type": "object", "properties": {"id": {"type": "integer"}}},
            "strict": null,
            "defer_loading": false
          }
        ]
      }
    ],
    "thinking_mode": true,
    "tools": [
      {
        "name": "lookup",
        "description": "按编号查城市",
        "parameters": {"type": "object", "properties": {"id": {"type": "integer"}}},
        "strict": null,
        "defer_loading": false
      },
      {
        "name": "search",
        "description": "搜索",
        "parameters": {"type": "object", "properties": {"q": {"type": "string"}}},
        "strict": null,
        "defer_loading": true
      }
    ],
    "tool_choice": "Auto",
    "reasoning_effort": "Max",
    "response_format": "Text"
  },
  "inference_options": {
    "max_tokens": 1024,
    "temperature": 1.0,
    "top_p": 0.95,
    "logprobs": false,
    "top_logprobs": null,
    "seed": null,
    "output_constraint": {
      "ToolCalls": {
        "tools": [
          {
            "name": "lookup",
            "description": "按编号查城市",
            "parameters": {"type": "object", "properties": {"id": {"type": "integer"}}},
            "strict": null,
            "defer_loading": false
          },
          {
            "name": "search",
            "description": "搜索",
            "parameters": {"type": "object", "properties": {"q": {"type": "string"}}},
            "strict": null,
            "defer_loading": true
          }
        ],
        "required": false
      }
    }
  },
  "parsing_options": {
    "parse_tool_calls": true,
    "starts_in_tool_calls": false,
    "parse_json_output": false,
    "thinking_initial_stage": "ReasoningStart",
    "stop_sequences": ["END"],
    "special_tokens": "DefaultSpecialTokens"
  },
  "model_version": "DeepseekV41Flash",
  "stream": true,
  "response_options": {
    "include_usage": false,
    "custom_tool_names": [],
    "client_tool_search": false,
    "namespace_tool_map": null,
    "responses_echo": null
  }
}
```

### 9.3 逐项核对变化

1. 顶层 `system` 的第 0 块以 `x-anthropic-billing-header` 开头，整块被删除；第 1 块保留，成为输出第一条 `System`。该 `System` 的 `tools` 始终为 `null`。
2. `messages[0]` 是 V4.1 的 `system` 角色消息：保留为 `System`，正文 `"补充规则。"` 与 `tool_addition` 引用的 `lookup` 定义挂在同一条消息上；若模型是 V4 Pro，它会变成 `User` 且 `<system-reminder>` 包裹，`tool_addition` 定义被丢弃（但仍校验 `lookup` 是否存在）。
3. `messages[1]` 的两个内容块没有合并：`text` 生成第二条 `User`（正文 `"看图"`），`image` 生成第三条 `User`（单独一个 `<｜image｜>` 占位符与一个 `ImageSource`）。图片的 `path` 用原始消息和块下标 `messages.1.content[1]`；占位符占 13 字节，特殊区间为 `[0,13)`；`detail` 为 `High`。
4. `messages[2]` 的 `thinking` 块成为 `reasoning_content: "先查编号。"`，`signature` 丢弃；`tool_use` 的 `input: {"id":1}` 被重新序列化为 `"{\"id\": 1}"`；没有正文，`content` 为空串；`prefix` 恒为 `false`。
5. `messages[3]` 先出现 `tool_result`，把上一条的 `c1` 配对为一条 `Tool`；其 `content` 数组里 `tool_reference` 先把工具名 `"lookup"` 作为普通文本写入，再与 `"杭州"` 以 `\n\n` 拼接为 `"lookup\n\n杭州"`，并在 V4.1 下于这条 `user` 消息处理完后追加最后一条空正文、携带 `lookup` 定义的 `System`；随后的 `text` 块生成 `User` `"只给城市名。"`。顺序因此是 `Assistant → Tool → User → System`。
6. `thinking: adaptive` 开启思考，`output_config.effort: ultra` 给出档位 `Max`；`temperature` 从 `0.3` 被覆盖为 `1.0`；V4.1 思考时 `top_p` 从 `0.7` 抬到 `0.95`；`budget_tokens` 和 `disable_parallel_tool_use` 被忽略；`metadata` 不保留。
7. 两个客户端工具都保留在 `conversation.tools` 中，`strict` 均为 `null`，`search` 因 V4.1 且显式 `defer_loading: true` 保留延迟标志；`auto` 得到 `ToolChoice::Auto`，`parse_tool_calls=true`、`starts_in_tool_calls=false`；全部工具非严格且有效，`output_constraint` 是 `ToolCalls { required: false }`；`response_format` 仍为 `Text`，`parse_json_output=false`。`stop_sequences` 保持 `["END"]`；`stream` 留在根层。

## 10 容易混淆的输入

以下均以 §1.1 的最小请求为底，只替换或补充表中字段。每行独立，未指定的配置沿用默认值（默认开启思考、`messages_web_search = Reject`、`reasoning_content_behavior = FillEmpty`）。

| 改动 | 结果 | 原因 |
| --- | --- | --- |
| `"max_tokens": 0` | 转换失败 | 截断后仍需在 `[1, 393216]` |
| `"max_tokens": 500000` | `inference_options.max_tokens = 393216` | Messages 的 `clamp_max_tokens=true`，先截断再检查，不报超限 |
| `"temperature": 3.0` | 转换失败 | 即使思考会覆盖为 `1.0`，也先按原值检查 `[0, 2]` |
| `"top_p": 0.7`（默认思考、V4.1） | `top_p = 0.95` | V4.1 思考开启时 `top_p = max(p, 0.95)` |
| `"stop_sequences": "END"` | 反序列化失败 | 字段类型是 `Vec<String>`，不接受单字符串 |
| `"stop_sequences": [""]` | 转换失败 | 禁止空停止串；`[]` 则允许 |
| `"tool_choice": "auto"` | 反序列化失败 | 必须是内部标签对象 `{"type":"auto"}` |
| 声明 `lookup` 工具并设 `"tool_choice":{"type":"tool","name":"lookup"}` | 默认思考下转换失败 | 点名会得到 `Required`，思考模式禁止强制调用；“Thinking mode does not support this tool_choice” |
| 同上但加 `"thinking":{"type":"disabled"}` | `Required`、`starts_in_tool_calls=true`、只保留 `lookup` | 关闭思考后允许点名；输出约束 `required=true` |
| 声明 `lookup` 工具并设 `"tool_choice":{"type":"any"}`（思考开启） | `Auto`、`starts_in_tool_calls=false` | `any` 被映射为 `Auto`，不强制调用，也不触发思考限制 |
| `"tools":[{"name":"lookup","input_schema":{"type":"object"},"defer_loading":true}]`，V4.1 | 转换失败 | 唯一客户端工具不能全部延迟；再加一个非延迟工具或用 V4 Pro 则通过（V4 Pro 会把该标志降为 `false`） |
| `"tools":[{"name":"lookup"}]` 或 `"input_schema":{}` | 反序列化通过、转换失败 | 缺省 Schema 变成 `null` 校验失败；`{}` 缺少根 `type: "object"` |
| `"tools":[{"type":"web_search_20250305"}]` | 默认转换失败：`tools[0]: server tools are not supported` | Messages 的 `messages_web_search` 默认是 `Reject`；设为 `Drop` 后变成 `tools=[]`、`tool_choice=Auto`，但 `has_tools=true` |
| `"tools":[{"type":"web_search_20250305"}]` + `Drop` + `"tool_choice":{"type":"tool","name":"web_search"}` + 思考开启 | 成功：`tools=[]`、`tool_choice=Auto` | 点名命中被丢弃服务器工具的缺省名，退化为 `Auto`，不触发思考限制 |
| `"messages":[{"role":"user","content":[{"type":"text","text":"a"},{"type":"text","text":"b"}]}]` | 两条 `User`：`"a"`、`"b"` | `user` 的每个文本/图片/文档块各成一条消息，不合并；`assistant` 的同类块才会用 `\n\n` 拼接 |
| `"messages":[{"role":"user","content":[{"type":"text","text":"看图"},{"type":"image","source":{"type":"file","file_id":"f1"}}]}]` | V4.1 转换失败；V4 Pro 成功且第二条正文为 `[Unsupported Image]` | V4.1 拒绝 `file_id`；V4 不校验来源，直接降级为文本 |
| `tool_image` 的 URL 为 `"ftp://x"`（V4.1） | 转换失败：`invalid url` | `is_http_url` 要求前 4 字节忽略大小写为 `http`；V4 Pro 不检查 |
| `"messages":[{"role":"assistant","content":[{"type":"thinking","thinking":"t"}]}]` | 默认思考：`Assistant { content:"", reasoning_content:"t", tool_calls:null, prefix:false }`；关闭思考：`reasoning_content=null` | `thinking` 块转推理内容；关闭思考时归一化清空 |
| `"messages":[{"role":"assistant","content":[{"type":"tool_use","id":"c1","name":"lookup","input":{"id":1}},{"type":"text","text":"x"}]}]` | 转换失败 | `tool_use` 后不能再出现 `text`/图片/文档块 |
| assistant 调用 `c1` 后，下一条 user 的块顺序为 `text` 在前、`tool_result` 在后 | 转换失败 | `text` 块遇到未回答 `pending` 即报错；`tool_result` 必须排在前面 |
| assistant 调用 `c1` 后，下一条 user 直接传字符串 `"结果"` | 转换失败 | 字符串形式无法携带 `tool_result`，入口的 pending 检查报错 |
| `"messages":[{"role":"system","content":"规则"}]` | V4.1：`System` 正文 `"规则"`；V4 Pro：`User` 正文 `<system-reminder>\n规则\n</system-reminder>` | 会话中 system 能力只在 V4.1 支持 |
| `"system":{"type":"text","text":"规则"}` 或 `"system":[{"type":"image","source":{...}}]` | 反序列化失败 | 顶层 `system` 只接受字符串或 `text` 块数组；角色消息才允许更多块类型 |
| `"messages":[]` 且 `"system":"规则"` | 转换失败：`messages: at least one message is required` | `messages` 非空检查先于顶层 `system` 插入 |
| `"thinking":{"type":"enabled"},"output_config":{"effort":"none"}` | `thinking_mode=true`、`reasoning_effort=High` | 显式 `thinking` 决定开关；`none` 不提供档位，回退 `High` |
| 无 `thinking`，`"output_config":{"effort":"minimal"}` | `thinking_mode=true`、`reasoning_effort=Low` | 非 `none` 的档位在未指定 `thinking` 时会开启思考（即使 `default_thinking_mode=false`） |

[schema]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/anthropic/messages/request/schema.rs#L19-L35
[convert]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/anthropic/messages/request/convert.rs#L50-L144
[request]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/request/mod.rs#L20-L153
[server]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/server-rs/src/main.rs#L55-L70
[errors]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/request/mod.rs#L238-L290
[status]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/error_response.rs#L33-L42
[model-config]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/request/options.rs#L52-L93
[lookup]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/request/options.rs#L205-L228
[aliases]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/server-rs/src/lib.rs#L61-L68
[reasoning]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/reasoning.rs#L6-L78
[message-schema]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/anthropic/messages/request/schema.rs#L43-L68
[messages]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/anthropic/messages/request/convert.rs#L426-L728
[input-message]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe-core/src/messages.rs#L13-L56
[blocks-schema]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/anthropic/messages/request/schema.rs#L147-L203
[block-convert]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/anthropic/messages/request/convert.rs#L306-L326
[image-block]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/anthropic/messages/request/convert.rs#L260-L290
[image]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/image.rs#L42-L223
[multimodal]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe-core/src/multimodal/mod.rs#L20-L161
[special]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe-core/src/special_tokens.rs#L56-L116
[doc-block]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/anthropic/messages/request/convert.rs#L292-L297
[system-field]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/anthropic/messages/request/convert.rs#L363-L383
[tool-result-content]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/anthropic/messages/request/convert.rs#L328-L360
[pending]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/anthropic/messages/request/convert.rs#L385-L398
[partition-tools]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/anthropic/messages/request/convert.rs#L169-L221
[system-message]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/anthropic/messages/request/convert.rs#L474-L500
[reasoning-content]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/reasoning_content.rs#L31-L82
[empty-thinking]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/tool_call_id.rs#L37-L45
[tool-schema]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/anthropic/messages/request/schema.rs#L205-L230
[tool-choice-schema]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/anthropic/messages/request/schema.rs#L232-L250
[convert-tools]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/anthropic/messages/request/convert.rs#L229-L251
[client-tools]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/client_tools.rs#L63-L105
[tools-core]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe-core/src/tools.rs#L3-L37
[options]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/request/options.rs#L8-L50
[name-check]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/validation.rs#L128-L153
[normalize-message-tools]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/client_tools.rs#L109-L133
[stringify-json]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe-core/src/json.rs#L113-L122
[output-constraint]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/output_constraint.rs#L28-L60
[constraint-api]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/request/mod.rs#L57-L126
[conversation]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe-core/src/conversation.rs#L6-L38
[sampling]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/validation.rs#L44-L125
[stop-check]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/validation.rs#L160-L174
[top-p]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/request/options.rs#L79-L93
[upper-bound]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/request/options.rs#L230-L240
[max-tokens]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/request/mod.rs#L155-L236
[defaults]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/request/options.rs#L98-L148
[parsing-options]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/anthropic/messages/request/convert.rs#L147-L162
[parser]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/stream/output_parser.rs#L10-L129
[assemble]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/anthropic/messages/request/convert.rs#L112-L135

