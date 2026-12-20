# ChatCompletionRequest → ConversationRequest：按 JSON 层级逐字段转换

`ChatCompletionRequest` 描述客户端发来的 Chat Completions 请求。`convert` 消费这个请求和调用方提供的 `ConversionOptions`，把 **20 个根字段**拆到 `ConversationRequest` 的 **6 个根字段**。有的字段会影响多处，例如 `tools` 同时影响消息校验、工具定义、采样和输出解析；有的字段只校验，不会出现在结果里。

源码基线：[deepseek-recipe 0.2.0 · `935817c66f5d6e64838f419692545f06787e485f`](https://github.com/ZenOfAutumn/deepseek-recipe/tree/935817c66f5d6e64838f419692545f06787e485f)。以下以 Rust 的 [ChatCompletionRequest][schema] → [ProtocolRequest::convert][convert] → [ConversationRequest][request] 为准。除特别说明外，示例使用 `ConversionOptions::default()`。

**按输入查**：[字段树与根字段对照](#2-根字段对照) · [model、thinking](#3-模型和思考模式) · [messages](#4-消息数组) · [tools、tool_choice](#5-工具声明与选择) · [response_format](#6-输出格式与输出约束) · [Schema 递归规则](#7-schema-内部字段) · [采样、stop、stream](#8-采样参数与流式控制)

**按结果查**：[最小请求与执行顺序](#1-转换入口与执行顺序) · [输出字段索引](#9-从输出反查来源) · [完整请求前后对照](#10-完整请求前后对照) · [容易混淆的输入](#11-容易混淆的输入)

## 1 转换入口与执行顺序

### 1.1 先看最小请求

客户端发送的 JSON：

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

> **读图约定**：输入是实际 JSON，输出是 Rust 内存结构的 JSON 示意，**不是**发送给推理后端的请求体。`ConversationRequest` 没有实现整对象的 `Serialize`。下文以 `$` 表示输入根，以 `R` 表示返回值；`i、j、k` 为从 0 开始的输入下标，`m、p` 为输出下标，两边不一定相等。
>
> 输出示意用 `null` 表示 `Option::None`，有值的 `Some(x)` 直接写 `x`。`"None"` 则是有意义的 `ToolChoice::None`。`role` 用于标出 `InputMessage` 的枚举分支，带数据的其他枚举写成 `{"分支名": 值}`。`Prompt` 展示文本和特殊 token 的 UTF-8 字节区间 `[start, end)`；集合画成数组，`special_tokens` 用映射实现名表示。

### 1.2 先反序列化，再转换

以 [Rust 示例服务入口][server] 为例，`POST /v1/chat/completions` 先由 `Json<ChatCompletionRequest>` 反序列化，再调用 `req.convert(conversion_options())`。两步的失败含义不同：

- **反序列化**决定结构能否成立：缺少必填字段、类型不匹配、未知 `role` 或 `type`、超出 Rust 整数类型范围，会在进入 `convert` 前失败。例如 `n: -1` 不是 `u8`，但 `n: 2` 可以进入转换。
- **转换**决定值与组合是否合法：返回 `Result<ConversationRequest, ConversionError>`，遇到首个错误即返回，不交付半成品。`BadRequest` 与 `Internal` 分别映射为 400 和 500；不能据此推断所有 JSON 解析错误都走这个映射。见 [错误类型][errors]、[状态码][status]。
- **转换之后**才由调用方渲染、编码、解析图片、计算上下文余量、执行推理及工具。`convert` 不生成 `input_ids`，不拉取图片，不执行正则或工具，也不保证后端会实施约束解码。

### 1.3 `convert` 的真实执行顺序

下表的行号都在 [chat_completion/request/convert.rs][convert]。后文为方便查字段按 JSON 层级展开，**报错先后以这里为准**。

| 顺序 | 行号 | 做什么 | 后续使用的结果 |
| --- | --- | --- | --- |
| 1 | 48–53 | 精确查模型名，再解析 `thinking.type` 和 `reasoning_effort` | `model_version`、`thinking_mode`、`reasoning_effort` |
| 2 | 54–69 | 缺省工具变为空数组；先遍历所有声明校验工具名；扫描原始消息；从配置取图片 token | `has_tools`、`has_tool_context`、`image_token` |
| 3 | 70–82 | `transform_messages` 转消息并配对工具结果；`normalize_reasoning_content` 处理历史推理；`validate_prefix` 检查位置 | 转换后的 `messages`、`is_prefix_continuation` |
| 4 | 83–92 | 若为 `json_object`，先在转换后的正文中找 `json`；再执行 `convert_tools` | `json_mode`、过滤后的 `tools`、`tool_choice` |
| 5 | 93–107 | 依次检查前缀与 JSON 模式、工具上下文的冲突；校验 `stop` 和流式组合 | 组合合法才继续 |
| 6 | 108–134 | 解析输出格式，必要时校验或规范化 Schema；再按有效工具选择约束 | `response_format`、`output_constraint` |
| 7 | 135–153 | 检查采样字段，生成 `InferenceOptions`；根据模型和有效工具重算 `top_p`，填入选好的约束 | `inference_options`、`parse_tool_calls` |
| 8 | 154–182 | 构造 `ParsingOptions`，将会话、推理、解析、版本、流式开关和响应设置装入返回值 | `R` |

例如，`tool_choice: "none"` 能跳过工具参数 Schema 校验，却跳不过第 2 步的工具名检查；同时传错模型名和 `n` 时，先报模型名错误。

## 2 根字段对照

### 2.1 输入 JSON 字段树

树中缩进表示嵌套，`[]` 表示数组元素，`?` 表示可选，`→` 后是取值或分支条件。按 `role` 或 `type` 列出的分支是候选形态，不是多加一层同名对象。`S` 表示可递归的 Schema，见 §7。

```text
$  ChatCompletionRequest
├─ model
├─ messages[]
│  ├─ role → system / user / assistant / tool / latest_reminder
│  ├─ name?                         system、user、assistant
│  ├─ content                       字符串或块数组；assistant 可省，latest_reminder 只能是字符串
│  │  └─ [j]                        仅当 content 为数组时才有这一层
│  │     ├─ type → text / image_url / file
│  │     ├─ text                    type=text 时必填
│  │     ├─ image_url               type=image_url 时必填
│  │     │  ├─ url
│  │     │  └─ detail?
│  │     ├─ file_id?                type=file
│  │     ├─ file_data?              type=file
│  │     └─ filename?               type=file
│  ├─ reasoning_content?            assistant
│  ├─ prefix?                       assistant
│  ├─ tool_calls[]?                 assistant
│  │  ├─ id
│  │  ├─ type → function
│  │  └─ function
│  │     ├─ name
│  │     └─ arguments               字符串，不是对象
│  └─ tool_call_id                  tool
├─ thinking?
│  ├─ type → enabled / adaptive / disabled
│  └─ budget_tokens?
├─ reasoning_effort?
├─ tools[]?
│  ├─ type → function
│  └─ function
│     ├─ name
│     ├─ description?
│     ├─ parameters? → S
│     └─ strict?
├─ tool_choice?                     字符串 none / auto / required，或如下对象
│  ├─ type → function
│  └─ function
│     └─ name
├─ parallel_tool_calls?
├─ response_format?
│  ├─ type → text / json_object / regex / json_schema
│  ├─ regex                         type=regex 时必填
│  └─ json_schema                   type=json_schema 时必填
│     ├─ schema → S
│     ├─ name?
│     └─ strict?
├─ n?
├─ presence_penalty?
├─ frequency_penalty?
├─ temperature?
├─ top_p?
├─ logprobs?
├─ top_logprobs?
├─ max_tokens?
├─ seed?
├─ stop?                            字符串或字符串数组
├─ stream?
└─ stream_options?
   └─ include_usage?
```

### 2.2 逐字段去向

[输入定义：schema.rs:17–60][schema]。只有 `messages` 和 `model` 必填。表中 `?` 表示 `Option<T>`，缺省或 JSON `null` 都变成 `None`；传入非空值仍须满足声明类型。`u8/u32/u64` 是无符号整数，`f32` 是浮点数。表中目的路径均相对 `R`。

| 输入 JSON 路径 | 类型 | 目的路径或去向 | 规则 |
| --- | --- | --- | --- |
| `$.messages` | 消息数组 | `conversation.messages` | 非空；按 `role` 逐条转换，可能丢弃空 system，见 §4 |
| `$.model` | string | `model_version` | 查配置表；原始名字不保留，见 §3 |
| `$.frequency_penalty` | f32? | 不保留 | 在 `[-2, 2]` 内才通过 |
| `$.logprobs` | bool? | `inference_options.logprobs` | 仅 `true` 开启；缺省 `false` |
| `$.top_logprobs` | u8? | `inference_options.top_logprobs` | 缺省 `None`；指定时要求 `logprobs=true` 且在 `[0, 20]` |
| `$.max_tokens` | u32? | `inference_options.max_tokens` | 指定时校验上下限；未传时保留 `None`，不是立即填默认值 |
| `$.n` | u8? | 不保留 | 指定时只能是 `1` |
| `$.presence_penalty` | f32? | 不保留 | 在 `[-2, 2]` 内才通过 |
| `$.seed` | u64? | `inference_options.seed` | `[0, 2^63)`，缺省 `None`，本层不生成随机种子 |
| `$.stop` | string 或 string[]，可选 | `parsing_options.stop_sequences` | 单串包成数组，缺省 `[]`，见 §8 |
| `$.stream` | bool? | `stream` | 缺省 `false`；不影响是否构造 `parsing_options` |
| `$.stream_options` | object? | `response_options.include_usage` | 非空对象要求 `stream=true`，取子字段，见 §8 |
| `$.temperature` | f32? | `inference_options.temperature` | 先验 `[0, 2]`，思考时强制 `1.0`，否则缺省 `1.0` |
| `$.top_p` | f32? | `inference_options.top_p` | 先验有限且在 `(0, 1]`，再按模型、思考和有效工具重算 |
| `$.response_format` | object? | `conversation.response_format`、`inference_options.output_constraint`、`parsing_options.parse_json_output` | 同一输入产生三种不同用途的结果，见 §6 |
| `$.tools` | 工具数组? | `conversation.tools` 及工具相关派生项 | 缺省 `[]`；原始声明与最终有效工具要分开看，见 §5 |
| `$.tool_choice` | string 或 object，可选 | `conversation.tool_choice`，并筛选 `conversation.tools` | 结果只有 `Auto`、`None`、`Required` 三种 |
| `$.reasoning_effort` | 枚举字符串? | `conversation.thinking_mode`、`conversation.reasoning_effort` | 决定是否思考及档位；显式 `thinking.type` 优先 |
| `$.thinking` | object? | 同上，并间接影响历史消息、采样和解析 | 读取 `type`，不用 `budget_tokens` |
| `$.parallel_tool_calls` | bool? | 不保留 | 仅反序列化检查类型；`false` 不会禁止历史消息中的多个调用 |

**未声明的键不会自动透传。** 例如 `max_completion_tokens` 不是 `max_tokens` 的别名，`user`、`functions`、`function_call`、`logit_bias` 等也没有根字段承接。未知键被忽略与已知枚举值非法是两件事：`messages[i].role: "developer"` 不会被当成普通未知键跳过。

## 3 模型和思考模式

### 3.1 `$.model` → `R.model_version`

[模型与默认配置][options]、[模型名查找][lookup]。`resolve_model_version` 对输入原串做 `HashMap::get`，不去空格、不转小写、不按前缀推断。未命中返回 `BadRequest`，错误中按排序后的名字列出支持的模型。调用方若需要原名回显，应在消费请求前另存。

| 默认键（区分大小写） | 返回枚举 | 对本次转换的影响 |
| --- | --- | --- |
| `DeepSeek-V4-Pro` | `DeepseekV4Pro` | 图片块降级为普通文本；`top_p` 按 V4 规则处理 |
| `DeepSeek-V4.1-Flash` | `DeepseekV41Flash` | 构造图片占位符和来源；`top_p` 按 V4.1 规则处理 |

`with_model_alias` 增加或覆盖一个名字，`with_model_versions_by_name` 替换整张表。[server-rs 示例配置][aliases] 额外接受 `deepseek-v4-pro`、`deepseek-flash`，这两个名字不是库的默认键。

### 3.2 `$.thinking` → `type`、`budget_tokens`

| 路径 | 输入要求 | 处理 |
| --- | --- | --- |
| `$.thinking` | 可省略或为 `null`；非空时为对象 | 对象存在时必须有 `type`，`{}` 不等于缺省 |
| `$.thinking.type` | `"enabled"`、`"adaptive"`、`"disabled"` | `adaptive` 是 `enabled` 的别名；前两者强制开启，后者强制关闭 |
| `$.thinking.budget_tokens` | u64? | 只反序列化；不限制推理长度，不填 `max_tokens`，也不选择档位 |

### 3.3 `$.reasoning_effort` → 开关与档位分两步决定

[resolve_thinking_mode：reasoning.rs:6–78][reasoning]。**先定开关，再定档位**，不能把显式 `thinking` 理解成总是覆盖档位。

| `thinking.type` | `reasoning_effort` | `R.conversation.thinking_mode` | `R.conversation.reasoning_effort` |
| --- | --- | --- | --- |
| `disabled` | 任意合法值或缺省 | `false` | `None` |
| `enabled` / `adaptive` | 缺省或 `none` | `true` | `Some(High)` |
| `enabled` / `adaptive` | 除 `none` 外的合法值 | `true` | 按下表映射 |
| 未指定 | `none` | `false` | `None` |
| 未指定 | 除 `none` 外的合法值 | `true` | 按下表映射，即使默认开关关闭也会开启 |
| 未指定 | 未指定 | `options.default_thinking_mode`，默认 `true` | 开启为 `Some(High)`，关闭为 `None` |

| 思考已开启时的输入档位 | `ReasoningEffort` |
| --- | --- |
| `minimal`、`low` | `Low` |
| `medium`、`high` | `High` |
| `xhigh` | `Xhigh` |
| `ultra`、`max` | `Max` |

同一个 `thinking_mode` 还决定是否清空历史 `reasoning_content`、能否强制工具调用、使用哪套 `max_tokens` 上限、如何重算 `temperature` / `top_p`，以及 `thinking_initial_stage` 是否有值。

## 4 消息数组

### 4.1 `$.messages` → `$.messages[i].role` → `R.conversation.messages[m]`

[消息输入定义][message-schema] · [transform_messages][messages] · [InputMessage 与 ToolCall][input-message]。原始数组为 `[]` 时返回 `Empty input messages`。转换按输入顺序遍历，不合并相邻同角色消息；遇到带调用的 assistant 会在本次迭代内额外消费紧随其后的工具结果。

| `role` 必填值 | 该层其余字段，`?` 为可选 | 产生的枚举分支及全部成员 |
| --- | --- | --- |
| `system` | `content`、`name?` | `System { content, image_sources, tools }`，空内容可能不产生消息 |
| `user` | `content`、`name?` | `User { content, image_sources }` |
| `assistant` | `content?`、`reasoning_content?`、`name?`、`tool_calls?`、`prefix?` | `Assistant { content, reasoning_content, tool_calls, prefix }` |
| `tool` | `content`、`tool_call_id` | `Tool { content, image_sources, tool_call_id }`，只能作为上一组调用的结果 |
| `latest_reminder` | `content` | `LatestReminder { content }` |

`role` 选中 Rust 枚举分支，不再作为独立字符串保存。前三类的 `name` 均为可选字符串，校验类型但不写入结果；不要与 `function.name` 混淆。除 `latest_reminder` 外，四类消息共用下面的 `content` 合并规则，再按角色做额外处理。

### 4.2 `$.messages[i].content` → 一份正文和一组图片来源

[into_content 与 convert_user_content][content] · [Prompt][prompt]。`into_content` 返回 `(Prompt, Vec<ImageSource>)`。输入的内容块数组不会原样出现在 `R` 中。

| 当前值 | `content` 的构造 | `image_sources` |
| --- | --- | --- |
| 字符串 | `Prompt::plain`，不裁剪、不解释其中的特殊 token 字面量 | `[]` |
| 数组 | 每块先转为一段 `Prompt`，再按原顺序用两个换行 `\n\n` 连接；空文本块也占一个位置 | 只收集实际生成的图片来源，保持块顺序 |
| `[]` | 空 `Prompt`；不等于缺失 | `[]` |
| 缺省或 `null` | 仅 assistant 可接收，且还必须有 `tool_calls`；此时正文按空串处理 | `[]` |

`Prompt.text` 存合并后的字符串，`Prompt.special_ranges` 只标记**由转换器插入**的特殊 token，偏移单位是 UTF-8 字节而不是字符。默认图片标记为 `<｜image｜>`，来自 [特殊 token 映射][special]；在普通 `text` 里手写同一串字符不会生成图片来源或特殊区间。

#### 4.2.1 `$.messages[i].content[j]` → 由 `type` 选块

| 路径 | 输入 | 处理 |
| --- | --- | --- |
| `content[j].type` | 必填，`text`、`image_url`、`file` 三选一 | 决定读哪些子字段；不支持的类型反序列化失败 |
| `content[j].text` | `type=text` 时必填字符串 | 生成普通文本片段，不生成图片来源 |
| `content[j].image_url` | `type=image_url` 时必填对象 | 继续读 `url` 和 `detail`，见 §4.2.2 |
| `content[j].file_id`、`file_data`、`filename` | `type=file` 时直接位于块上，都是可选字符串 | 不是 `content[j].file.file_data`，组合见 §4.2.3 |

**模型分叉发生在块结构解析之后。** V4 Pro 对每个 `image_url` 或 `file` 块直接追加普通文本 `[Unsupported Image]`，不检查 URL、文件组合或 Base64，不生成 `ImageSource`，assistant 也如此。但 `image_url.url` 缺失、`detail` 枚举非法等结构错误，仍会在更早的反序列化阶段失败。以下图片处理规则针对 V4.1 Flash。

#### 4.2.2 `$.messages[i].content[j].image_url` → `image_sources[p]`

[image_url_source 与数据校验][image] · [ImageDetail、ImageSource 与 URL 判定][multimodal]。

| 子字段 | 输入与分支 | `R.conversation.messages[m].image_sources[p]` |
| --- | --- | --- |
| `image_url.url` | 必填字符串；前 4 个字节忽略 ASCII 大小写等于 `http` | `Url.url` 保留原串；最多 8192 个 UTF-8 字节。这里不完整解析 URL，也不发起下载 |
| `image_url.url` | 不符合上述前缀 | 作为 `DataUrl.data_url` 保留原串，不接受裸 Base64 作为正常的图片 Data URL |
| `image_url.detail` | 可选 `low` / `high` / `original` / `auto` | 写入对应 `ImageDetail`；缺省或 `null` 为 `High`，不是 `Auto` |
| 无输入字段 | 从原始消息下标 `i` 派生 | 两个分支的 `path` 均为 `.messages[i]`，同一消息内多张图片共用路径，不含块下标 |

每个图片来源对应正文里的一个 `Prompt::special(image_token)`。对保留的 system、user、tool 消息，`validate_data_url_sources` 还要求 Data URL 含字面量 `base64,`，可按 Data URL 解析，媒体类型受支持且正文可解码。支持 `image/jpeg`（含 `image/jpg`）、`image/png`、`image/gif`、`image/webp`，MIME 比较不区分大小写。解码只为校验，存的仍是原串，不是 `Bytes`，也不代表像素内容已验证。

#### 4.2.3 `$.messages[i].content[j]` 中的 `file` → `DataUrl`

[文件字段组合][file-block] · [file_data_image_source][file-image]。此处的 `file` 只接收内嵌图片。下表“有”指反序列化后为 `Some`，空字符串也算有。

| `file_id` | `file_data` | `filename` | 结果 |
| --- | --- | --- | --- |
| 无 | 无 | 任意 | 拒绝：两种来源都未提供 |
| 有 | 有 | 任意 | 拒绝：两种来源同时提供 |
| 有 | 无 | 有 | 拒绝：`file_id` 不能与 `filename` 同时使用 |
| 有 | 无 | 无 | 拒绝：不支持按 `file_id` 取文件 |
| 无 | 有 | 任意 | 解析 `file_data`，检查图片 MIME 和可解码性；`filename` 丢弃 |

成功分支生成 `DataUrl { data_url: file_data, detail: High, path: ".messages[i]" }` 和一个图片占位符。它先在块内做文件检查；若作为 system、user、tool 正文保留，还会经过 §4.2.2 的统一 Data URL 校验。没有独立的文件名、文件 ID 或二进制字段传到 `R`。

### 4.3 `role=system`、`user`、`latest_reminder` 的落点

| 输入路径 | 输出成员 | 额外处理 |
| --- | --- | --- |
| `messages[i].content`（system） | `System.content: Prompt`、`System.image_sources` | 合并块后先清理计费头；结果非空才校验 Data URL 并保留整条消息 |
| `messages[i].name`（system） | 不保留 | `System.tools` 固定为 `None`，不把根 `tools` 填入单条 system |
| `messages[i].content`（user） | `User.content: Prompt`、`User.image_sources` | 合并并校验图片；空正文也保留 |
| `messages[i].name`（user） | 不保留 | 不拼接到正文中 |
| `messages[i].content`（latest_reminder） | `LatestReminder.content: String` | 必须是字符串，直接保留；不经过块合并或计费头清理 |

[strip_billing_header][billing] 只处理**以** `x-anthropic-billing-header` 开头的 system 正文。找第一个换行与第一次出现 `You are` 中较早的位置，从该处保留后缀并去掉前导空白；两者都找不到则清空。普通 system 不做通用 `trim`。例如 `"x-anthropic-billing-header: abc\n  你是助手"` 最终为 `"你是助手"`。

原数组非空只在入口检查一次。因此，只有一条空 system 的请求可能得到空的 `conversation.messages`。若前一条 system 被丢弃，原 `messages[1]` 可能变成输出 `messages[0]`，但其图片 `path` 仍是 `.messages[1]`。这里不按模型把中间的 system 改成 user。

### 4.4 `role=assistant` → `Assistant`

[assistant 分支][assistant]。先检查 `content` 与 `tool_calls` 至少一个非 `null`。仅有 `reasoning_content` 不够；`content: ""` 或 `content: []` 则算已提供。

| 输入路径 | 输出成员 | 转换规则 |
| --- | --- | --- |
| `messages[i].content` | `Assistant.content: String` | 合并后取 `Prompt.as_str()` 的字符串；无正文且有调用时为 `""`。若合并产生任何图片来源则拒绝，assistant 没有 `image_sources` 字段 |
| `messages[i].reasoning_content` | `Assistant.reasoning_content: Option<String>` | 暂存输入，整组消息转完再按 §4.5 归一化 |
| `messages[i].name` | 不保留 | 可选字符串 |
| `messages[i].tool_calls` | `Assistant.tool_calls: Option<Vec<ToolCall>>` | 未传为 `None`；显式 `[]` 报错，即使有正文也不行 |
| `messages[i].prefix` | `Assistant.prefix: bool` | 只有 `true` 产生续写，默认 `false`；位置和组合见 §4.6 |

#### 4.4.1 `$.messages[i].tool_calls[k]` → `Assistant.tool_calls[k]`

| 输入路径 | 必要类型 | 目标与规则 |
| --- | --- | --- |
| `tool_calls[k].id` | string | `ToolCall.id` 原样保留；同一条 assistant 内不能重复，检查集合不跨轮次 |
| `tool_calls[k].type` | `"function"` | 只用于类型约束，目标没有 `type` |
| `tool_calls[k].function` | object | 去掉 `function` 这一层 |
| `tool_calls[k].function.name` | string | `ToolCall.name`；不按本轮 `tools` 查找，也不套用声明名的正则校验 |
| `tool_calls[k].function.arguments` | string | `ToolCall.arguments` 保留字符串；这里不把字符串解析成 JSON，也不按参数 Schema 校验 |

因此 `"arguments":"{\"id\":1}"` 是字符串，能被这一步接收；`"arguments":{"id":1}` 是对象，反序列化就失败。转换器接收某个字符串，不代表后续渲染或工具执行也能接受它。

#### 4.4.2 紧随其后的 `$.messages[i+1]` 至 `$.messages[i+N]` → `Tool`

若某条 assistant 有 `N` 个调用，转换器立即从同一迭代器读取接下来的 **N 条连续 `role=tool` 消息**。每条结果仍是独立消息，并不嵌回 `tool_calls`。

| 输入路径 | 目标 | 约束 |
| --- | --- | --- |
| `messages[i+t].role` | `InputMessage::Tool` | `1 ≤ t ≤ N`。提前结束或被其他角色打断都报结果不足；外层单独遇到 tool 也报错 |
| `messages[i+t].tool_call_id` | `Tool.tool_call_id = Some(原串)` | 必填字符串；必须属于本组调用 ID，且每个 ID 恰好被响应一次 |
| `messages[i+t].content` | `Tool.content: Prompt`、`Tool.image_sources` | 必填；和 user 一样合并文本、图片并校验，图片路径用这条结果自己的原始下标 |

例如调用顺序为 `[a, b]`，结果按 `[b, a]` 紧随也合法。`convert` 输出仍是 `Assistant → Tool(b) → Tool(a)`，不会在这里按调用顺序排序。`[a, a]`、`[a, c]`、只回 `[a]` 或多出一条孤立结果都失败。

### 4.5 `messages[i].reasoning_content` 的第二次处理

[normalize_reasoning_content][history] 遍历的是**转换后的消息**，先找最后一条 `User`，只修改 `Assistant`。

| 条件 | 结果 |
| --- | --- |
| 思考关闭 | 全部置 `None`，即使客户端提供了文本 |
| 思考开启，字段有值 | 原样保留，显式 `""` 也算有值 |
| 思考开启，缺省或为 `null`，策略为默认 `FillEmpty` | 补成 `Some("")` |
| 思考开启，缺省或为 `null`，策略为 `Reject` | 仅下列三个条件同时成立才拒绝，否则也补 `Some("")` |

1. 该 assistant 位于最后一条 user 之后，或者根本没有 user。
2. 该 assistant 自己带 `tool_calls`，**或**请求原始 `tools` 非空，即使稍后 `tool_choice: "none"` 会清空声明。
3. 该 assistant 的调用 ID 中，没有任何一个命中[空思考标记][empty-thinking]。实现仅对 ASCII ID 检查从 0 开始的字节切片 `[8,11)` 是否为 `ET_`，或 `[6,8)` 是否为 `ET`。

### 4.6 `messages[i].prefix` → 续写和解析起点

[validate_prefix、thinking_initial_stage][prefix]。首个 `prefix=true` 的 assistant 必须是**转换后最后一条**消息，因此不能出现两个有效前缀。其他角色没有 `prefix` 成员，额外传这个键不会开启续写。

- `prefix=true` 不能与 `response_format.type=json_object` 共用。此检查不笼统禁止 `json_schema` 或 `regex`。
- 也不能有工具上下文：原始工具声明非空、任意历史 assistant 带 `tool_calls` 或有 tool 消息，任一成立都冲突。`tool_choice: "none"` 不能消除这个冲突。

| 成功请求的状态（按优先级） | `R.parsing_options.thinking_initial_stage` |
| --- | --- |
| 思考关闭 | `None` |
| 思考开启，最后一条是前缀，且 `content` 非空 | `Some(ContentContinuation)`，即使也有推理文本仍先续正文 |
| 思考开启，最后一条是前缀，`content` 为空且 `reasoning_content` 非空 | `Some(ReasoningContinuation)` |
| 思考开启，其他情况，包括前缀的两段都为空 | `Some(ReasoningStart)` |

这里的“非空”按字符串长度判断，不做 `trim`。例如，续写推理可传 `{"role":"assistant","content":"","reasoning_content":"已知条件","prefix":true}`；删掉 `content` 且不提供调用，会先在 §4.4 被拒绝。

## 5 工具声明与选择

历史 `messages[i].tool_calls` 记录**已经发生**的调用，根 `tools` 和 `tool_choice` 决定**接下来可用**的工具。历史配对不依赖本轮是否声明工具，本轮清空工具也不删除历史。

### 5.1 `$.tools` → `$.tools[k]` → `$.tools[k].function`

[协议工具结构][tool-schema] · [convert_tools][tools] · [convert_client_tools][client-tools] · [ToolDefinition][tool-def]。

| 输入路径 | 输入类型 | 最终 `R.conversation.tools[p]` | 处理 |
| --- | --- | --- | --- |
| `$.tools` | 数组? | `Vec<ToolDefinition>` | 缺省、`null`、`[]` 均视为无声明；保留项维持声明顺序 |
| `$.tools[k].type` | 必填 `"function"` | 无同名字段 | 不支持 server tool；其他值在反序列化阶段失败 |
| `$.tools[k].function` | 必填对象 | 展平为一个 `ToolDefinition` | 不保留 `function` 外壳 |
| `$.tools[k].function.name` | 必填 string | `name` | 长度 1–128 个 UTF-8 字节，只允许 ASCII 字母、数字、`_`、`-`；按原串比较 |
| `$.tools[k].function.description` | string? | `description` | 有值则保留，否则 `None` |
| `$.tools[k].function.parameters` | JSON 值? | `parameters` | 见下表；最终是 `Value`，不是 `Option<Value>` |
| `$.tools[k].function.strict` | bool? | `strict` | 保留 `Some(true)`、`Some(false)`、`None` 的差别；只有 `true` 走严格模式 |
| 无对应输入字段 | — | `defer_loading` | Chat Completions 固定写 `false`，不会从请求读取 |

[工具名检查][name-check] 在消息处理之前执行。下表的 [参数处理][schema-check] 只在声明非空且未被 `tool_choice: "none"` 短路时执行。

| `parameters` | `strict` 缺省、`null` 或 `false` | `strict=true` |
| --- | --- | --- |
| 缺省或 `null` | 最终填 `{}`，不对这个兜底值再做校验 | 填 `{"type":"object","properties":{},"required":[],"additionalProperties":false}` |
| 显式提供 | 用 `jsonschema` 离线构建校验器，且根 `type` 必须精确为 `"object"`；成功后保留原值 | 按 §7 的子集解析、递归规范化，根必须是 object，允许根对象没有属性 |

**省略 `parameters` 与传 `{}` 不等价**。显式 `{}` 在非严格模式缺少 `type: "object"`，在严格模式缺少可识别的 Schema 分支；两者都被拒绝。

### 5.2 `$.tool_choice` → `type` → `function.name`

字符串只接受 `"none"`、`"auto"`、`"required"`。对象表示点名调用，形如 `{"type":"function","function":{"name":"weather"}}`。

| 点名对象路径 | 要求 | 去向 |
| --- | --- | --- |
| `$.tool_choice.type` | 必填 `"function"` | 识别点名分支，不写入结果 |
| `$.tool_choice.function` | 必填对象 | 读取子字段，不保留外壳 |
| `$.tool_choice.function.name` | 必填字符串 | 有声明时按名称精确筛选；结果不另存名字，由保留的唯一工具表达 |

转换按下表自上而下匹配，比较前已完成所有反序列化和工具名格式检查。

| 原始工具 | `tool_choice` | 思考限制 | `R.conversation.tools` | `R.conversation.tool_choice` |
| --- | --- | --- | --- | --- |
| 任意 | `none` | 无 | `[]`，跳过去重与参数 Schema 校验 | `None` 枚举 |
| 空 | 除 `none` 外的任意合法选择，含点名、`required` | 无 | `[]`，不查点名是否存在 | `Auto` |
| 非空 | 缺省、`null`、`auto` | 无 | 全部已处理的工具 | `Auto` |
| 非空 | `required` | 必须关闭思考 | 全部已处理的工具 | `Required` |
| 非空 | 点名对象 | 必须关闭思考 | 只保留同名工具，找不到报错 | `Required` |

后 3 行先按声明顺序对每个工具做“判重 → 校验或规范化参数”，之后才查点名、筛选、检查思考冲突。未选中的工具也可能因 Schema 错误让请求失败。严格与非严格能否共用则看**筛选后的集合**，见 §6.3。

### 5.3 为什么同一请求会有三种“有工具”判断

| 判断 | 计算时机与条件 | 用途 |
| --- | --- | --- |
| `has_tools` | 清理前 `tools` 数组非空 | 历史 `reasoning_content` 缺失时是否需要拒绝 |
| `has_tool_context` | `has_tools` 或原始消息里存在带 `tool_calls` 的 assistant 或任一 tool | 校验 `prefix` 冲突 |
| `parse_tool_calls` | 最终 `tools` 非空且最终 `tool_choice` 不为 `ToolChoice::None` | 写入 `parsing_options`，参与 V4 思考时的 `top_p`；选择工具约束也用同一条件 |

例如 `tools` 非空但 `tool_choice="none"` 时，三者依次为 `true / true / false`。若只有合法的历史调用与结果、没有本轮工具声明，则为 `false / true / false`。

## 6 输出格式与输出约束

### 6.1 `$.response_format` → `type` 和对应载荷

[输入格式定义][format-schema] · [转换分支][format-convert] · [ResponseFormat][conversation]。`response_format` 非空时 `type` 必填；下表最后一列先假设没有有效工具。

| 输入 `type` | 该分支继续读取 | `R.conversation.response_format` | `R.parsing_options.parse_json_output` | `R.inference_options.output_constraint` |
| --- | --- | --- | --- | --- |
| 整个对象缺省或 `null` | 无 | `Text` | `false` | `None` |
| `text` | 无 | `Text` | `false` | `None` |
| `json_object` | 无 | `JsonObject` | `true` | `Some(Json { schema: None })` |
| `json_schema` | 必填 `json_schema` 对象 | `JsonSchema(原始 schema)` | `false` | `Some(Json { schema: Some(校验或规范化后的 schema) })` |
| `regex` | `response_format.regex` 必填字符串 | `Regex(原串)` | `false` | `Some(Regex(原串))` |

- `json_object` 要求转换后的任意一条消息的 **content 正文**含连续子串 `json`，只忽略 ASCII 大小写，不要求独立单词。`JSONL` 能匹配；只写在 `reasoning_content`、工具参数或工具描述中不算。五种消息的正文都参与，见 [contains_json_instruction][json-check]。
- `json_schema` 不要求正文写 `json`，也不启用 `parse_json_output`。`regex` 仅透传，不在此处编译，不能据此断定正则有效。
- `conversation.response_format` 是给渲染层的格式信息；`parse_json_output` 是输出解析开关，不是 JSON 语法校验器；`output_constraint` 是候选解码约束，是否执行由调用方决定。

### 6.2 `$.response_format.json_schema` → `schema`、`name`、`strict`

| 输入路径 | 类型 | 转换 |
| --- | --- | --- |
| `$.response_format.json_schema.schema` | 必填 JSON 值 | 先校验。会话保留原值；候选约束用原值的副本或严格规范化后的副本 |
| `$.response_format.json_schema.name` | string? | 反序列化后不用；不会作为 Schema 的 `title` |
| `$.response_format.json_schema.strict` | bool? | 仅 `true` 启用 §7 的严格规范化；标志本身不保存。否则用 `jsonschema` 离线校验，**不额外要求**根类型是 object |

例如，下面是独立请求，未声明任何工具：

```json
{
  "model": "DeepSeek-V4-Pro",
  "messages": [{"role": "user", "content": "给出城市名"}],
  "response_format": {
    "type": "json_schema",
    "json_schema": {
      "name": "city_answer",
      "strict": true,
      "schema": {
        "type": "object",
        "properties": {"city": {"type": "string", "minLength": 1}}
      }
    }
  }
}
```

只摘出与格式有关的输出。对比两份 Schema：原始 `minLength` 在会话中仍在；严格约束只保留支持的关键字，并补齐对象限制。

```json
{
  "conversation": {
    "response_format": {
      "JsonSchema": {
        "type": "object",
        "properties": {"city": {"type": "string", "minLength": 1}}
      }
    }
  },
  "inference_options": {
    "output_constraint": {
      "Json": {
        "schema": {
          "type": "object",
          "properties": {"city": {"type": "string"}},
          "required": ["city"],
          "additionalProperties": false
        }
      }
    }
  },
  "parsing_options": {"parse_json_output": false}
}
```

### 6.3 有效工具与 `response_format` 同时出现时谁生效

[resolve_output_constraint][constraint] 在完成格式校验之后执行。表中“有效”按 §5.3 最后一行判断；`strict` 缺省或 `false` 都算非严格。

| 最终工具集合 | 是否显式指定 `response_format` | 结果 |
| --- | --- | --- |
| 无有效工具 | 任意 | 按 §6.1 从输出格式选约束 |
| 含严格和非严格工具 | 任意 | 拒绝混用 |
| 全部严格且非空 | 是，**含 `{"type":"text"}`** | 拒绝；`response_format: null` 不算指定 |
| 全部严格且非空 | 否 | 生成工具调用约束 |
| 全部非严格且非空 | 任意 | 工具调用约束优先。保留 `conversation.response_format` 和相应解析开关，不会同时叠加两种约束 |

工具约束是 `OutputConstraint::ToolCalls { tools, required }`：`tools` 克隆筛选并规范化后的 `conversation.tools`，`required` 等于最终选择是否为 `Required`。即使工具约束优先，无效的响应 Schema 或不含 `json` 的 `json_object` 请求也会先失败。

[OutputConstraint 的访问方法][constraint-api] 不是额外的结构字段：`kind()` 分别返回 `json`、`regex`、`tool_call`、`tool_call_required`；`schema()` 分别返回空串（无 Schema 的 JSON）、紧凑 Schema JSON、正则原串或重新包装成 `type` / `function` 结构的工具数组 JSON 字符串。工具名、描述、参数和 `strict` 在 `function` 下，当前适配器的 `defer_loading=false` 不会写入该字符串。

## 7 Schema 内部字段

这里的父路径 `S` 代表 `$.tools[k].function.parameters` 或 `$.response_format.json_schema.schema`。两者先作为 JSON 值接收，只有 **`strict=true`** 时才按本节的固定字段树解析。非严格模式由 `jsonschema::options().offline().build` 校验，不远程获取引用，不用下面这份字段白名单改写输入。

### 7.1 `S` → 选择节点形态

[JsonSchema 与 JsonSchemaType][schema-types]、[分支匹配顺序][untagged]。按下列顺序选首个命中分支，不把几个分支合并；选中后字段解析失败不会回退。

| 节点形态 | 读取的子字段 | 规则 |
| --- | --- | --- |
| `S.type` 是数组 | `type[]`、可选 `description` | 成员限 `string`、`number`、`integer`、`boolean`、`null`，不是任意 Schema 列表 |
| 存在其他形式的 `S.type` | `type` 和该类型的字段 | 进入 §7.2；单一类型必须是受支持的字符串 |
| 存在 `S.anyOf` | `anyOf[]`、可选 `description` | 每个分支是具有单一 `type` 的 `JsonSchemaType`，逐项规范化 |
| 存在 `S.$ref` | `$ref` 字符串 | 保留引用字符串，不在严格规范化中展开引用 |
| 以上均无 | — | 拒绝；不能只给 `description` 或 `{}` |

两处严格 Schema 的**最外层**最终都必须是单一 `type: "object"`。即使 `anyOf` 的各分支全是 object，也不能用来替代根 object。

### 7.2 `S.type` → 类型专属字段与下一层

下列单一类型都可保留字符串 `description`。未声明的关键字不会进入严格规范化后的值；已声明字段类型错误则会失败。子节点继续按 §7.1 展开。

| `type` | 读取的字段 | 递归或取值规则 |
| --- | --- | --- |
| `object` | `properties`、`required`、`additionalProperties`、`$def` | 见 §7.3 |
| `array` | `items` | 必填单个 Schema 节点，递归处理 `S.items` |
| `string` | `pattern`、`format`、`enum` | `pattern` 为字符串；`format` 只支持 `email`、`hostname`、`ipv4`、`ipv6`、`uuid`；`enum` 为字符串数组 |
| `number` | `const`、`default`、`minimum`、`maximum`、`exclusiveMinimum`、`exclusiveMaximum`、`multipleOf` | 各值按 JSON number 读取 |
| `integer` | 与 `number` 相同的七个字段 | 各值按有符号 `i64` 读取 |
| `boolean`、`null` | 除 `type`、`description` 外无其他保留字段 | 不再递归 |

### 7.3 `S.type=object` → `properties`、`required`、`additionalProperties`、`$def`

[递归规范化与严格入口][normalize]。先处理子节点，再检查当前对象的 `required` 与 `additionalProperties`，最终重新序列化。

| 路径 | 输入 | 规范化后的值或拒绝条件 |
| --- | --- | --- |
| `S.properties` | 属性名 → Schema 的对象，可省略 | 缺省按空映射处理。仅严格工具的**根**对象可为空；响应根对象以及两者的嵌套对象均不可为空 |
| `S.properties.<属性名>` | Schema | 递归调用相同规则；例如 `properties.rows.items.properties.id` 可以一直向下展开 |
| `S.required` | 字符串数组，可省略 | 省略时补全；若显式提供，不能缺属性、多出属性或重复。最终按 `properties` 遍历顺序重建全部属性名 |
| `S.additionalProperties` | bool，可省略 | 缺省或 `false` 最终写 `false`；`true` 拒绝；不接收用对象表示的附加属性 Schema |
| `S.$def.<名称>` | 命名 Schema | 按节点递归规范化。实现保留单数 `$def`，不是 `$defs` 或 `definitions` |

例如 `properties` 有 `a`、`b` 时，**不写** `required` 会补为 `["a","b"]`，而显式写 `["a"]` 会报错，不会自动把它补齐。另一个边界是标准的 `$defs` 会从规范化结果消失，指向它的 `$ref` 字符串却可能仍在；不能把严格规范化等同于完整 JSON Schema 引用解析。

严格 Schema 的结构、递归规则或根类型不合法，返回 `ConversionError::BadRequest`。若规范化已经成功，但最后将内部类型转回 `serde_json::Value` 失败，则返回 `ConversionError::Internal`。

## 8 采样参数与流式控制

### 8.1 `$.stop`、`$.stream`、`$.stream_options.include_usage`

[validate_api_params][api-check] 先检查停止串，再检查流式组合；[停止串规则][stop-check] 与最终装配在不同位置。

| 输入路径 | 写到哪里 | 规则 |
| --- | --- | --- |
| `$.stop` 缺省、`null` 或 `[]` | `R.parsing_options.stop_sequences` | `[]`，允许空数组 |
| `$.stop` 为字符串 | 同上 | 不能为空串；`"END"` 变为 `["END"]` |
| `$.stop[k]` | 同上 | 数组最多 16 项，每项必须是非空字符串；不去重、不排序、不裁剪空白 |
| `$.stream` | `R.stream` | 只有显式 `true` 为真 |
| `$.stream_options` | 对象本身不保留 | 只要非 `null`，即使是 `{}` 或 `include_usage=false`，也要求 `stream=true` |
| `$.stream_options.include_usage` | `R.response_options.include_usage` | 可选 bool，缺省、`null` 均为 `false` |

`stop` 不写入 `InferenceOptions`，它交给输出解析器匹配。`include_usage` 也不是“是否计算用量”的开关：[chunk_generator][generator] 实际使用 `!R.stream || R.response_options.include_usage`。流式时该开关只决定最终块之前是省略 `usage` 还是写 `usage: null`；正常 Finish 块仍携带用量，见 [new_chunk 与 Finish][usage]。

### 8.2 根级采样字段 → `R.inference_options`

[RawInferenceOptions::into_inference_options][sampling] 按下表顺序检查。即使某个值最终被覆盖或丢弃，也先检查原值。

| 顺序 | 输入 | 通过条件 | 最终结果 |
| --- | --- | --- | --- |
| 1 | `n` | 未给或等于 `1` | 丢弃，不生成多份结果 |
| 2 | `presence_penalty` | `[-2, 2]` | 丢弃 |
| 3 | `frequency_penalty` | `[-2, 2]` | 丢弃 |
| 4 | `temperature` | `[0, 2]` | 开启思考固定 `Some(1.0)`；关闭时 `Some(请求值或 1.0)` |
| 5 | `top_p` | 有限数且 `0 < top_p ≤ 1` | 暂存输入，再按 §8.3 覆盖为 `Some(最终值)` |
| 6 | `logprobs`、`top_logprobs` | 指定后者时先要求前者为 `true`，再检查后者不超过 20；`0` 也要开启 `logprobs` | `logprobs` 为 bool；`top_logprobs` 保留 `Option<u8>`，不自动补 0 |
| 7 | `max_tokens` | `1 ≤ 值 ≤ 当前模式上限` | 该协议 `clamp_max_tokens=false`，超限报错而非截断；缺省 `None` |
| 8 | `seed` | `0 ≤ 值 < 2^63` | 原值或 `None` |

`output_constraint` 是第七个推理输出成员，不是采样输入。`into_inference_options` 先将它初始化为 `None`，主流程随后把 §6 中已选好的约束写回。

### 8.3 `$.top_p` 的最终值

[ModelVersion::resolve_top_p][top-p]。令 `p` 为请求值，缺省取 `1.0`。参与判断的是最终 `parse_tool_calls`，不是原始 `has_tools`。

| 模型 | 思考关闭 | 思考开启、无有效工具 | 思考开启、有有效工具 |
| --- | --- | --- | --- |
| `DeepseekV4Pro` | `p` | `1.0` | `0.95` |
| `DeepseekV41Flash` | `1.0` | `max(p, 0.95)` | `max(p, 0.95)` |

例如 `top_p=0.7`、关闭思考时，V4 Pro 保留 `0.7`，V4.1 Flash 改为 `1.0`。两者遇到 `top_p=0` 都会先报错。思考开启时，V4 Pro 有效工具非空，即使输入 `0.99` 也会改为 `0.95`；V4.1 Flash 则保留 `0.99`。

### 8.4 `$.max_tokens` 的两个时间点

1. **`convert` 内**：[按思考开关选择上限][upper-bound]。`thinking_max_tokens_upper_bound` 和 `non_thinking_max_tokens_upper_bound` 默认为 `393216`，可由调用方分别调整。只校验显式输入，不根据 `budget_tokens`、上下文或模型名估一个值。
2. **编码后，调用方另调** [R.resolve_max_tokens(prompt_tokens, context_limit)][max-tokens]：先用 `prompt_tokens.saturating_add(显式请求值或 0)` 检查是否超过上下文，超过则报错。未传时，非思考默认 `8192`，思考且档位 `Max` 默认 `131072`，其余思考默认 `65536`。最终取请求值或默认值与剩余上下文的较小者，再至少取 `1`。该方法返回数值，不改写 `R.inference_options.max_tokens`。

例如 `prompt_tokens=1000`、`context_limit=4096`：默认思考且未传 `max_tokens` 时，`convert` 的结果仍为 `None`，后续方法返回 `3096`；显式传 `4000` 虽能通过默认的转换上限检查，但后续会因合计 `5000` 超出上下文报错，而不是自动截到 `3096`。

## 9 从输出反查来源

[最终装配：convert.rs:150–182][assemble]。这里直接构造 `ConversationRequest`，并非调用 `ConversationRequest::new` 后沿用所有默认值。例如 `ParsingOptions::default()` 的 `parse_tool_calls` 为 `true`，本转换在无有效工具时却明确写 `false`。

### 9.1 `R` 的六个根成员

| 输出路径 | Rust 类型 | 直接来源 |
| --- | --- | --- |
| `R.conversation` | `Conversation` | `messages` 来自 §4；`thinking_mode`、`reasoning_effort` 来自 §3；`tools`、`tool_choice` 来自 §5；`response_format` 来自 §6 |
| `R.inference_options` | `InferenceOptions` | `max_tokens`、`temperature`、`top_p`、`logprobs`、`top_logprobs`、`seed` 来自 §8；`output_constraint` 来自 §6 |
| `R.parsing_options` | `ParsingOptions` | 由工具、输出格式、思考与前缀、停止串、特殊 token 映射共同派生，见 §9.2 |
| `R.model_version` | `ModelVersion` | 输入 `model` 查配置表，见 §3.1 |
| `R.stream` | `bool` | 输入 `stream` 或 `false` |
| `R.response_options` | `ResponseOptions` | 只显式填写 `include_usage`，其余四项取默认值，见 §9.3 |

### 9.2 `R.parsing_options` 的六个成员

| 输出成员 | 来源 | 含义 |
| --- | --- | --- |
| `parse_tool_calls` | 最终工具非空且选择不是 `None` | 是否识别模型工具调用标记 |
| `starts_in_tool_calls` | 最终 `tool_choice == Required` | 解析从工具块内部开始；点名成功也为真 |
| `parse_json_output` | 仅 `response_format.type == "json_object"` | 识别 JSON 输出片段；不因 `json_schema` 或约束类型自动开启 |
| `thinking_initial_stage` | §4.6 的思考开关、末条前缀及内容 | `None`、`ReasoningStart`、`ReasoningContinuation`、`ContentContinuation` 四种情况 |
| `stop_sequences` | §8.1 的 `stop` | 有序字符串数组 |
| `special_tokens` | `Arc::clone(&options.special_tokens)` | 共享调用方的特殊 token 映射，而非从请求 JSON 反序列化 |

[解析器定义与初始状态][parser]：`starts_in_tool_calls` 优先；否则按 `thinking_initial_stage` 选推理或正文。两种续写保留开头换行，新起的推理和普通非思考正文会去掉开头换行。

### 9.3 `R.response_options` 的五个成员

| 输出成员 | 当前协议的值 |
| --- | --- |
| `include_usage` | `stream_options.include_usage`，缺省 `false` |
| `custom_tool_names` | 空 `HashSet<String>`，不是把函数名收集到这里 |
| `client_tool_search` | `false` |
| `namespace_tool_map` | `None` |
| `responses_echo` | `None` |

`ConversionOptions` 是独立入参，不是请求里的同名对象。参与本路径的配置已在前文展开：`model_versions_by_name`、`default_thinking_mode`、`reasoning_content_behavior`、两套 `max_tokens` 上限、`special_tokens`。另两个字段 `responses_web_search` 和 `messages_web_search` 属于其他适配器，在这里不生效。

## 10 完整请求前后对照

下例一次提供全部 20 个根字段，包含五种角色、图片、历史调用和工具结果。本轮继续允许非严格工具，同时要求 `json_object`，可以观察三个输出分组为何不完全一致。

### 10.1 输入：ChatCompletionRequest

```json
{
  "model": "DeepSeek-V4.1-Flash",
  "messages": [
    {"role": "system", "name": "setup", "content": "x-anthropic-billing-header: abc\n  请用 JSON 回复。"},
    {
      "role": "user",
      "content": [
        {"type": "text", "text": "看图"},
        {"type": "image_url", "image_url": {"url": "https://example.com/map.png", "detail": "low"}}
      ]
    },
    {
      "role": "assistant",
      "content": null,
      "tool_calls": [
        {"id": "c1", "type": "function", "function": {"name": "lookup", "arguments": "{\"id\":1}"}}
      ]
    },
    {"role": "tool", "tool_call_id": "c1", "content": "杭州"},
    {"role": "latest_reminder", "content": "只给城市名。"}
  ],
  "tools": [
    {
      "type": "function",
      "function": {
        "name": "lookup",
        "description": "按编号查城市",
        "parameters": {"type": "object", "properties": {"id": {"type": "integer"}}},
        "strict": false
      }
    }
  ],
  "tool_choice": "auto",
  "parallel_tool_calls": false,
  "thinking": {"type": "adaptive", "budget_tokens": 256},
  "reasoning_effort": "ultra",
  "response_format": {"type": "json_object"},
  "frequency_penalty": 0.5,
  "presence_penalty": -0.5,
  "n": 1,
  "temperature": 0.2,
  "top_p": 0.7,
  "max_tokens": 512,
  "seed": 7,
  "logprobs": true,
  "top_logprobs": 2,
  "stop": "END",
  "stream": true,
  "stream_options": {"include_usage": true}
}
```

### 10.2 输出：ConversationRequest 的完整结构示意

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
        "role": "User",
        "content": {"text": "看图\n\n<｜image｜>", "special_ranges": [[8, 21]]},
        "image_sources": [
          {"Url": {"url": "https://example.com/map.png", "detail": "Low", "path": ".messages[1]"}}
        ]
      },
      {
        "role": "Assistant",
        "content": "",
        "reasoning_content": "",
        "tool_calls": [{"id": "c1", "name": "lookup", "arguments": "{\"id\":1}"}],
        "prefix": false
      },
      {
        "role": "Tool",
        "content": {"text": "杭州", "special_ranges": []},
        "image_sources": [],
        "tool_call_id": "c1"
      },
      {"role": "LatestReminder", "content": "只给城市名。"}
    ],
    "thinking_mode": true,
    "tools": [
      {
        "name": "lookup",
        "description": "按编号查城市",
        "parameters": {"type": "object", "properties": {"id": {"type": "integer"}}},
        "strict": false,
        "defer_loading": false
      }
    ],
    "tool_choice": "Auto",
    "reasoning_effort": "Max",
    "response_format": "JsonObject"
  },
  "inference_options": {
    "max_tokens": 512,
    "temperature": 1.0,
    "top_p": 0.95,
    "logprobs": true,
    "top_logprobs": 2,
    "seed": 7,
    "output_constraint": {
      "ToolCalls": {
        "tools": [
          {
            "name": "lookup",
            "description": "按编号查城市",
            "parameters": {"type": "object", "properties": {"id": {"type": "integer"}}},
            "strict": false,
            "defer_loading": false
          }
        ],
        "required": false
      }
    }
  },
  "parsing_options": {
    "parse_tool_calls": true,
    "starts_in_tool_calls": false,
    "parse_json_output": true,
    "thinking_initial_stage": "ReasoningStart",
    "stop_sequences": ["END"],
    "special_tokens": "DefaultSpecialTokens"
  },
  "model_version": "DeepseekV41Flash",
  "stream": true,
  "response_options": {
    "include_usage": true,
    "custom_tool_names": [],
    "client_tool_search": false,
    "namespace_tool_map": null,
    "responses_echo": null
  }
}
```

### 10.3 逐项核对变化

1. `system.name` 与计费头消失，剩余正文仍含 `JSON`，因此 `json_object` 的前置检查通过。
2. `看图` 占 6 个 UTF-8 字节，加 2 个换行后图片从字节 8 开始；默认 `<｜image｜>` 占 13 字节，因此区间为 `[8,21)`。链接单独保存在 `image_sources[0]`。
3. assistant 的 `content: null` 因有调用而变成空串；缺失的 `reasoning_content` 因默认 `FillEmpty` 也变成空串。调用去掉 `function` 外壳，`arguments` 仍是字符串，独立 tool 消息以 `c1` 配对。
4. `adaptive + ultra` 得到 `true + Max`；`temperature` 从 `0.2` 改为 `1.0`，V4.1 将 `top_p` 从 `0.7` 提到 `0.95`。`budget_tokens`、两个 penalty、`n` 和 `parallel_tool_calls` 均未写入结果。
5. `response_format=JsonObject` 和 `parse_json_output=true` 同时保留；非严格工具仍有效，故解码约束是 `ToolCalls`，而非 `Json`。`auto` 允许普通回答，所以 `required=false` 且 `starts_in_tool_calls=false`。
6. `stop` 从字符串变成单元素数组。`stream` 留在根层，`include_usage` 写到 `response_options`，没有写进推理参数。

## 11 容易混淆的输入

以下均以 §1.1 的最小请求为底，只替换或补充表中字段。每行独立，未指定的配置沿用默认值。

| 改动 | 结果 | 原因 |
| --- | --- | --- |
| `"max_completion_tokens": 128` | `inference_options.max_tokens` 仍为 `None` | 根结构没有这个字段，也没有为它声明别名 |
| `"thinking":{"type":"enabled"}, "reasoning_effort":"none"` | `true + High` | 显式开启思考，`none` 不提供档位 |
| `"tool_choice":"required"`，没有 `tools` | `tools=[]`、`tool_choice=Auto` | 空工具分支先返回，不触发强制调用的思考限制 |
| `"tools":[{"type":"function","function":{"name":"f"}}], "tool_choice":"required"` | 转换失败 | 默认开思考；有工具时不能强制调用 |
| 声明函数 `f`，不传 `parameters`，设置 `tool_choice="required"` 和 `thinking.type="disabled"` | `Required`、`parameters={}`、`starts_in_tool_calls=true` | 关闭思考后可强制调用，缺省非严格参数使用空对象 |
| `"top_logprobs":0`，未传 `logprobs` | 转换失败 | 只要指定候选数，就要求 `logprobs=true` |
| `"stream_options":{}`，未传 `stream` | 转换失败 | 组合校验看对象是否存在，不看开关值 |
| `"stop":[]` 与 `"stop":[""]` | 前者成功，后者失败 | 允许空列表，不允许空元素 |
| `"response_format":{"type":"json_object"}` | 转换失败 | 最小请求的正文“你好”不含 `json` |
| 最后一条换成 `{"role":"assistant","content":"开头","prefix":true}` | `thinking_initial_stage=ContentContinuation` | 直接续写已有正文，不从新一轮推理开始 |

[schema]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/chat_completion/request/schema.rs#L17-L60
[convert]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/chat_completion/request/convert.rs#L38-L183
[request]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/request/mod.rs#L20-L153
[server]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/server-rs/src/main.rs#L22-L65
[errors]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/request/mod.rs#L238-L267
[status]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/error_response.rs#L33-L42
[options]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/request/options.rs#L52-L170
[lookup]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/request/options.rs#L172-L228
[aliases]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/server-rs/src/lib.rs#L61-L68
[reasoning]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/reasoning.rs#L6-L78
[message-schema]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/chat_completion/request/schema.rs#L62-L140
[messages]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/chat_completion/request/convert.rs#L415-L566
[input-message]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe-core/src/messages.rs#L13-L64
[content]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/chat_completion/request/convert.rs#L285-L371
[prompt]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe-core/src/prompt.rs#L19-L132
[special]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe-core/src/special_tokens.rs#L56-L116
[image]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/image.rs#L73-L124
[multimodal]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe-core/src/multimodal/mod.rs#L20-L161
[file-block]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/chat_completion/request/convert.rs#L332-L353
[file-image]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/image.rs#L126-L157
[billing]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/chat_completion/request/convert.rs#L373-L394
[assistant]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/chat_completion/request/convert.rs#L449-L552
[history]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/reasoning_content.rs#L31-L82
[empty-thinking]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/tool_call_id.rs#L37-L45
[prefix]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/chat_completion/request/convert.rs#L205-L247
[tool-schema]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/chat_completion/request/schema.rs#L191-L242
[tools]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/chat_completion/request/convert.rs#L249-L283
[client-tools]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/client_tools.rs#L51-L105
[tool-def]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe-core/src/tools.rs#L3-L37
[name-check]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/validation.rs#L128-L153
[schema-check]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/validation.rs#L200-L264
[format-schema]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/chat_completion/request/schema.rs#L168-L189
[format-convert]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/chat_completion/request/convert.rs#L83-L134
[conversation]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe-core/src/conversation.rs#L6-L77
[json-check]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/validation.rs#L266-L283
[constraint]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/output_constraint.rs#L28-L60
[constraint-api]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/request/mod.rs#L57-L126
[schema-types]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/json_schema.rs#L13-L147
[untagged]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe-macros/src/untagged.rs#L117-L206
[normalize]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/json_schema.rs#L149-L287
[api-check]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/chat_completion/request/convert.rs#L568-L587
[stop-check]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/validation.rs#L155-L185
[generator]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/chat_completion/request/convert.rs#L185-L203
[usage]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/chat_completion/response/chunk_generator.rs#L77-L210
[sampling]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/validation.rs#L44-L126
[top-p]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/request/options.rs#L79-L93
[upper-bound]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/request/options.rs#L230-L240
[max-tokens]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/request/mod.rs#L155-L236
[assemble]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/chat_completion/request/convert.rs#L150-L182
[parser]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/stream/output_parser.rs#L10-L129
