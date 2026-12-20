# ResponsesRequest → ConversationRequest：OpenAI Responses 逐字段转换

`ResponsesRequest` 描述客户端发来的 OpenAI Responses 请求（`POST /v1/responses`）。`convert` 消费这个请求和调用方提供的 `ConversionOptions`，把 **13 个根字段**拆到 `ConversationRequest` 的 **6 个根字段**。Responses 适配器与 Chat Completions、Messages 相比有几处结构性差异：`input` 既可以是字符串也可以是输入项数组，输入项包含工具调用/输出、推理项与工具发现项；工具调用按 `call_id` 聚合成组并重新排序；`developer` 角色在 V4.1 转 `System`、在 V4 Pro 转普通 `User`；支持命名空间工具、`apply_patch` 自定义工具、客户端 `tool_search` 与动态发现的工具；支持严格工具 Schema 与 `json_schema` 输出；`web_search` 默认丢弃；没有 `stop_sequences`、`thinking`、`stream_options` 字段；`max_output_tokens` 超上限直接报错而不截断。

源码基线：[deepseek-recipe 0.2.0 · `935817c66f5d6e64838f419692545f06787e485f`](https://github.com/ZenOfAutumn/deepseek-recipe/tree/935817c66f5d6e64838f419692545f06787e485f)。以下以 Rust 的 [ResponsesRequest][schema] → [ProtocolRequest::convert][convert-entry] → [ConversationRequest][request] 为准。除特别说明外，示例使用 `ConversionOptions::default()`，其中 `responses_web_search = Drop`、`default_thinking_mode = true`、`reasoning_content_behavior = FillEmpty`。

**按输入查**：[字段树与根字段对照](#2-根字段对照) · [model、reasoning](#3-模型与思考模式) · [instructions、input 与输入项](#4-输入与消息) · [tools、tool_choice](#5-工具声明与选择) · [text 与输出约束](#6-输出格式与输出约束) · [采样、top_logprobs、stream](#7-采样参数日志概率与流式控制)

**按结果查**：[最小请求与执行顺序](#1-转换入口与执行顺序) · [输出字段索引](#8-从输出反查来源) · [完整请求前后对照](#9-完整请求前后对照) · [容易混淆的输入](#10-容易混淆的输入)

## 1 转换入口与执行顺序

### 1.1 先看最小请求

客户端发送的 JSON：

```json
{
  "model": "DeepSeek-V4.1-Flash",
  "input": "你好"
}
```

`convert` 成功返回的 `ConversationRequest`，按内部字段展开：

```json
{
  "conversation": {
    "messages": [
      {
        "role": "User",
        "content": {"text": "你好", "special_ranges": []},
        "image_sources": []
      }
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
    "namespace_tool_map": {},
    "responses_echo": {
      "instructions": null,
      "max_output_tokens": null,
      "reasoning": {
        "effort": null,
        "summary": null,
        "generate_summary": null
      },
      "temperature": 1.0,
      "text": {"format": {"type": "text"}, "verbosity": null},
      "tool_choice": "auto",
      "tools": [],
      "top_logprobs": 0,
      "top_p": 1.0,
      "user": null
    }
  }
}
```

> **读图约定**：输入是实际 JSON，输出是 Rust 内存结构的 JSON 示意，**不是**发送给推理后端的请求体。`ConversationRequest` 没有实现整对象的 `Serialize`。下文以 `$` 表示输入根，以 `R` 表示返回值；`i、j、k` 为从 0 开始的输入下标，`m、b、p` 为输出或块下标，两边不一定相等。
>
> 输出示意用 `null` 表示 `Option::None`，有值的 `Some(x)` 直接写 `x`。`"None"` 是有意义的 `ToolChoice::None`。`role` 用于标出 `InputMessage` 的枚举分支，带数据的其他枚举写成 `{"分支名": 值}`。`Prompt` 展示文本和特殊 token 的 UTF-8 字节区间 `[start, end)`；集合画成数组，`special_tokens` 用映射实现名表示。与 Messages 不同，Responses 的 `ToolDefinition.strict` 可以是 `true`、`false` 或 `null`，`defer_loading` 可以因动态发现的工具为 `true`；`namespace_tool_map` 总是 `Some`（空表写 `{}`），`responses_echo` 总是 `Some`。

### 1.2 先反序列化，再转换

以 [Rust 示例服务入口][server] 为例，`/v1/responses` 先由 `Json<ResponsesRequest>` 反序列化，再调用 `req.convert(conversion_options())`。两步的失败含义不同：

- **反序列化**决定结构能否成立：
  - `model` 必填；`input` 可缺省或为 `null`，非空时必须是字符串或**输入项对象数组**，其他 JSON 类型报 `input should be a string or a list of input items`。
  - 输入项是对象：有 `type` 键走 `ResponsesTypedInputItem`，否则有 `role` 键走无类型的消息；两者都没有报 `invalid input item`。已知的 `type` 缺必填字段、字段类型不匹配、未知枚举值都会失败；未知 `type` 落入 `Unsupported` 变体，不报错。
  - 消息的 `content` 必须是字符串或块数组，否则报 `content should be a string or a list of content blocks`；工具输出的 `output` 报 `output should be a string or a list of output content parts`。块按 `type` 分支，未知 `type` 在反序列化失败。
  - `tools[]` 每个工具必须带 `type`，缺失报 `missing field \`type\``；未知 `type` 变成 `ResponsesTool::Unsupported`，不报错。`tool_choice` 的字符串形态只接受 `none`、`auto`、`required`；对象形态必须带可识别的 `type`。
  - `reasoning.effort`、`reasoning.summary`、`reasoning.generate_summary`、`text.verbosity`、`text.format.type`、图片 `detail` 都按枚举反序列化，非法值在此失败。
  - 未声明的顶层键默认被忽略（没有 `deny_unknown_fields`）。例如 `previous_response_id`、`store`、`include`、`metadata`、`service_tier`、`truncation`、`parallel_tool_calls`、`background` 都被忽略；`user` 虽然在结构里，也只检查类型并进入回显，不参与转换。
- **转换**决定值与组合是否合法：返回 `Result<ConversationRequest, ConversionError>`，遇到首个错误即返回，不交付半成品。`BadRequest` 与 `Internal` 分别映射为 400 和 500。见 [错误类型][errors]、[状态码][status]。
- **转换之后**才由调用方渲染、编码、解析图片、计算上下文余量、执行推理及工具。`convert` 不生成 `input_ids`，不拉取图片，不执行工具，也不保证后端会实施约束解码。

反序列化与转换的边界有几处容易误判：

- `instructions: ""` 是合法字符串，但转换时会被忽略，不生成空 `System`；`input: ""` 合法且会生成一条空 `User`；`input: []` 能反序列化，转换时报 `Input items array must not be empty`。
- 同时缺省 `input` 与 `instructions`（或 `instructions` 为空串）时，转换阶段报 `Either input or instructions must be provided`。
- `tools[]` 缺少 `type` 是反序列化错误；这与 Messages 相反，Messages 中没有 `type` 的对象正是客户端工具。
- `input_file` 块的所有字段都被忽略，`{"type":"input_file","file_id":"f1"}` 合法并转成 `[Unsupported Document]`。
- `function_call_output` 的 `call_id` 可省略，但 `custom_tool_call_output`、`custom_tool_call`、`function_call` 的 `call_id` 必填；`function_call_output.output` 必填，而 `custom_tool_call_output.output` 可省略。
- `tool_search_call.arguments` 必须是 JSON 对象（`serde_json::Map`），缺失、数组或 `null` 都会在反序列化失败。

### 1.3 `convert` 的真实执行顺序

下表的行号都在 [responses/request/convert.rs][convert-entry]。后文为方便查字段按 JSON 层级展开，**报错先后以这里为准**。

| 顺序 | 行号 | 做什么 | 后续使用的结果 |
| --- | --- | --- | --- |
| 1 | 740 | 精确查模型名 | `model_version` |
| 2 | 743–749 | 仅由 `reasoning.effort` 与 `default_thinking_mode` 解析思考模式和档位 | `thinking_mode`、`reasoning_effort` |
| 3 | 750 | 读取回显设置 `echo()` | `ResponsesEcho` |
| 4 | 751–756 | `ResponsesToolSet::from_declarations`：校验名称、展开命名空间、处理 `apply_patch` / `tool_search` / `web_search`，并从 V4.1 的 `tool_search_output` 收集发现工具 | `client_tools`、`discovered_tools`、`namespace_tool_map`、`custom_tool_names`、`client_tool_search`、`has_tools` |
| 5 | 757–760 | 取图片特殊 token，构造内容转换器 | `image_token`、`converter` |
| 6 | 761–771 | 若 `instructions` 非空，先插入一条 `System` | 初始 `messages` |
| 7 | 773–787 | `input` 为字符串则生成 `User`；为输入项数组则 `transform_input_items`，同步做工具调用配对、推理项、图片/文档、工具发现与缩放提示消费；都未提供则报错 | 转换后的 `messages` |
| 8 | 789–799 | `normalize_reasoning_content` 处理历史推理，`has_tools = !client_tools.is_empty()` | 规范化后的 `messages`，或 `reasoning_text` 错误 |
| 9 | 800–804 | 组装 `ResponseOptions`（命名空间映射、请求回显等） | `response_options` |
| 10 | 805–807 | `convert_tools` 判重、校验 Schema、解析点名工具与思考限制；`normalize_message_tools` 过滤系统消息里的工具声明 | `tools`、`tool_choice`、过滤后的 `messages` |
| 11 | 808 | `convert_text_format` 处理 `text.format` | `response_format`、`constraint_format` |
| 12 | 809–814 | `resolve_output_constraint` 决定输出约束 | `output_constraint` |
| 13 | 815–824 | 构造 `RawInferenceOptions`（`logprobs` 由 `top_logprobs` 派生，`clamp_max_tokens` 保留默认 `false`）并校验采样参数 | `inference_options`（不含最终 `top_p` 与约束） |
| 14 | 825–828 | 计算 `parse_tool_calls`，按模型、思考与有效工具重算 `top_p`，写回 `output_constraint` | `parse_tool_calls`、最终 `top_p`、约束 |
| 15 | 829–836 | 构造 `ParsingOptions` | `parsing_options` |
| 16 | 837–851 | 装入 `ConversationRequest` | `R` |

例如：工具名不合法会先于任何输入项错误报出；输入项/配对/图片错误先于工具 Schema、点名工具、文本格式和采样参数错误报出；`text.format` 的 Schema 错误在工具转换之后、采样参数之前报出；`temperature` 非法最后才报。

## 2 根字段对照

### 2.1 输入 JSON 字段树

树中缩进表示嵌套，`[]` 表示数组元素，`?` 表示可选，`→` 后是取值或分支条件。按 `role` 或 `type` 列出的分支是候选形态，不是多加一层同名对象。

```text
$  ResponsesRequest
├─ model                            必填 string
├─ input?                           字符串或输入项数组
│  ├─ 字符串                        直接生成 User
│  └─ [i]                           输入项对象
│     ├─ 有 type 键 → ResponsesTypedInputItem
│     │  ├─ type=message            role、content
│     │  ├─ type=function_call      arguments(string)、call_id、name、namespace?
│     │  ├─ type=function_call_output  call_id?、output（字符串或输出块数组）
│     │  ├─ type=reasoning          content?[]（每项 text 必填）、encrypted_content?
│     │  ├─ type=custom_tool_call   call_id、name、input(string)
│     │  ├─ type=custom_tool_call_output  call_id、output?（字符串或输出块数组）
│     │  ├─ type=tool_search_call   call_id、execution?（client/server）、arguments(JSON 对象)
│     │  ├─ type=tool_search_output call_id、execution?、tools[]（ResponsesTool）
│     │  ├─ type=web_search_call    无字段要求，全部忽略
│     │  └─ 其他 type               Unsupported，忽略
│     └─ 无 type 键、有 role 键 → 消息，与 type=message 相同
│        ├─ role → user / assistant / system / developer
│        └─ content                 字符串或内容块数组
│           ├─ type=input_text      text
│           ├─ type=output_text     text
│           ├─ type=input_image     image_url?、detail?、file_id?
│           └─ type=input_file      所有字段忽略
├─ instructions?                    string
├─ max_output_tokens?               u32
├─ reasoning?
│  ├─ effort? → none / minimal / low / medium / high / xhigh / ultra / max
│  ├─ summary? → auto / concise / detailed（转换忽略）
│  └─ generate_summary? → auto / concise / detailed（转换忽略）
├─ stream?                          bool
├─ temperature?                     f32
├─ text?
│  ├─ format?（缺省 type=text）
│  │  ├─ type=text
│  │  ├─ type=json_schema           name、schema、description?、strict?
│  │  └─ type=json_object
│  └─ verbosity? → low / medium / high（转换忽略）
├─ tool_choice?                     "none" / "auto" / "required" 或带 type 对象
│  ├─ type=function                 name
│  ├─ type=web_search
│  ├─ type=web_search_2025_08_26
│  └─ type=custom                   name
├─ tools?[]                         ResponsesTool，按 type 分支
│  ├─ type=function                 name、description?、parameters?、strict?
│  ├─ type=web_search / web_search_2025_08_26
│  │  ├─ search_context_size? → low / medium / high
│  │  └─ user_location? → city?、country?、region?、timezone?
│  ├─ type=namespace                name、description?、tools[]（function / custom）
│  ├─ type=custom                   name
│  ├─ type=tool_search              execution?（client/server）、description?、parameters?
│  └─ 其他 type                     Unsupported，忽略
├─ top_logprobs?                    u8
├─ top_p?                           f32
└─ user?                            string（转换忽略，仅回显）
```

### 2.2 逐字段去向

[输入定义：schema.rs:17–35][schema]。只有 `model` 必填，其余字段均为 `Option`。表中 `?` 表示 `Option<T>`，缺省或 JSON `null` 都变成 `None`；传入非空值仍须满足声明类型。目的路径均相对 `R`。

| 输入 JSON 路径 | 类型 | 目的路径或去向 | 规则 |
| --- | --- | --- | --- |
| `$.model` | string | `model_version` | 查配置表；原始名字不保留，见 §3.1 |
| `$.instructions` | string? | `conversation.messages` 开头的一条 `System` | 仅非空字符串生成；空串忽略，见 §4.1 |
| `$.input` | string 或输入项数组? | `conversation.messages` | 字符串生成一条 `User`；数组逐项转换；与 `instructions` 都空时报错，见 §4 |
| `$.max_output_tokens` | u32? | `inference_options.max_tokens` | 直接校验 `[1, 上限]`，不截断；缺省保持 `None`，见 §7.4 |
| `$.reasoning` | 对象? | `conversation.thinking_mode`、`reasoning_effort`，并进入回显 | `effort` 决定开关与档位；`summary`、`generate_summary`、`encrypted_content` 不参与转换，见 §3 |
| `$.stream` | bool? | `stream` | 缺省 `false` |
| `$.temperature` | f32? | `inference_options.temperature` | 先验 `[0, 2]`；思考时固定 `1.0`，否则缺省 `1.0` |
| `$.text` | 对象? | `conversation.response_format` 与输出约束 | `format` 决定 `Text` / `JsonObject` / `JsonSchema`；`verbosity` 忽略，见 §6 |
| `$.tool_choice` | 字符串或对象? | `conversation.tool_choice`，并筛选 `conversation.tools` | `none` 得到 `None`；`required` 与点名得到 `Required`；其余得到 `Auto`，见 §5.3 |
| `$.tools` | 数组? | `conversation.tools` 及派生项 | 按 `type` 分支，命名空间展开，`web_search` 按 `responses_web_search` 丢弃或拒绝，见 §5 |
| `$.top_logprobs` | u8? | `inference_options.logprobs`、`top_logprobs`，并进入回显 | 有值即 `logprobs=true`；值须在 `[0, 20]`，见 §7.2 |
| `$.top_p` | f32? | `inference_options.top_p` | 先验有限且在 `(0, 1]`；再按模型、思考和有效工具重算 |
| `$.user` | string? | 不参与转换，仅进入 `responses_echo.user` | 只做反序列化类型检查 |

**未声明的键不会自动透传。** 例如 `stop_sequences`、`thinking`、`stream_options`、`response_format`、`n`、`seed`、`metadata` 都会被忽略；即使客户端传入 `thinking`，也不会覆盖 Responses 的 `reasoning.effort` 与默认思考模式。

## 3 模型与思考模式

### 3.1 `$.model` → `R.model_version`

[模型与默认配置][model-config]、[模型名查找][lookup]。`resolve_model_version` 对输入原串做 `HashMap::get`，不去空格、不转小写、不按前缀推断。未命中返回 `BadRequest`，错误中按排序后的名字列出支持的模型并给出传入值。调用方若需要原名回显，应在消费请求前另存。

| 默认键（区分大小写） | 返回枚举 | 对本次转换的影响 |
| --- | --- | --- |
| `DeepSeek-V4-Pro` | `DeepseekV4Pro` | 图片块降级为纯文本 `[Unsupported Image]`；`developer` 消息转普通 `User`；忽略 `tool_search_call` / `tool_search_output` 输入项；不消费 `<image_resize_notice>`；命名空间分隔符为 `__` 或按连字符拼接；`apply_patch` 描述做一处换行替换；不能用图片输入与动态发现工具 |
| `DeepSeek-V4.1-Flash` | `DeepseekV41Flash` | 构造图片占位符和 `ImageSource`；支持 `developer` 转 `System`、`tool_search` 输入项与动态发现工具；消费 `<image_resize_notice>`；命名空间名用 `::` 拼接并把命名空间描述前置到函数描述；`apply_patch` 使用原始描述 |

`with_model_alias` 增加或覆盖一个名字，`with_model_versions_by_name` 替换整张表。[server-rs 示例配置][aliases] 额外接受 `deepseek-v4-pro`、`deepseek-flash`，这两个名字不是库的默认键。

### 3.2 `$.reasoning` 的字段

[输入定义：schema.rs:213–233][reasoning-schema]。`reasoning` 可省略或为 `null`；对象内各字段均可选，未知字段被忽略。

| 路径 | 输入要求 | 处理 |
| --- | --- | --- |
| `$.reasoning.effort` | `none`、`minimal`、`low`、`medium`、`high`、`xhigh`、`ultra`、`max` | 唯一影响转换的字段；非法值反序列化失败 |
| `$.reasoning.summary` | `auto`、`concise`、`detailed` | 只检查类型并进入回显，不改变思考模式、档位或输出 |
| `$.reasoning.generate_summary` | `auto`、`concise`、`detailed` | 同上；回显时若 `summary` 缺省则合并到 `summary` |
| `$.reasoning.encrypted_content` | 不在请求结构里（属于输入项 `reasoning`） | 请求顶层的 `reasoning` 不读取此字段；输入项中的 `encrypted_content` 仅类型检查，丢弃 |

### 3.3 `$.reasoning.effort` 决定开关和档位

[resolve_thinking_mode：reasoning.rs:58–78][reasoning-mode]。Responses 请求没有显式的 `thinking` 开关，调用 `resolve_thinking_mode` 时 `thinking_type` 恒为 `None`。**先定开关，再定档位**：

| `reasoning.effort` | `R.conversation.thinking_mode` | `R.conversation.reasoning_effort` |
| --- | --- | --- |
| `none` | `false` | `None` |
| 除 `none` 外的合法值 | `true`，即使 `default_thinking_mode=false` 也开启 | 按下表映射 |
| 未指定（含 `reasoning` 缺省、`null` 或空对象） | `options.default_thinking_mode`，默认 `true` | 开启为 `Some(High)`，关闭为 `None` |

| 思考已开启时的 `reasoning.effort` | `ReasoningEffort` |
| --- | --- |
| `minimal`、`low` | `Low` |
| `medium`、`high` | `High` |
| `xhigh` | `Xhigh` |
| `ultra`、`max` | `Max` |

注意：`reasoning.effort` 为 `none` 时即使 `default_thinking_mode=true` 也会关闭思考；`reasoning` 对象只含 `summary` 或为空对象时 `effort` 为 `None`，回退到默认开关；顶层 `thinking` 字段不是 Responses 结构的一部分，会被当作未知键忽略。

### 3.4 `thinking_mode` 的连带影响

同一个 `thinking_mode` 还决定：

- 历史助手消息的 `reasoning_content` 是否清空、是否因缺失被拒绝（§4.9）；
- `tool_choice` 为 `required` 或点名工具时是否报错（§5.3）；
- 使用哪套 `max_output_tokens` 上限（§7.4）；
- `temperature` 是否强制 `1.0`、`top_p` 如何重算（§7.2、§7.3）；
- `parsing_options.thinking_initial_stage` 是否有值（思考开启固定 `Some(ReasoningStart)`，关闭为 `None`）。

## 4 输入与消息

### 4.1 `$.instructions`、`$.input` 与输入项分派

[convert 主流程：convert.rs:761–787][convert-entry] · [输入定义：schema.rs:37–97][input-schema]。

`instructions` 非空时先向 `messages` 插入一条 `InputMessage::System { content: Prompt::plain(instructions), image_sources: [], tools: None }`，它不经过 `validate_data_url_sources`（本身没有图片），也不参与工具调用配对。`instructions` 只做 `is_empty()` 判断，不裁剪空白；全空白字符串仍生成 `System`。

顶层 `input` 形态：

| `input` 形态 | 转换结果 | 错误 |
| --- | --- | --- |
| 字符串 `s` | 追加一条 `User { content: Prompt::plain(s), image_sources: [] }`，空串也生成空 `User` | 无 |
| 输入项数组 `items` | 走 §4.6 的 `transform_input_items` | 空数组报 `Input items array must not be empty` |
| 缺省或 `null`，且 `instructions` 非空 | 只有开头那条 `System` | 无 |
| 缺省或 `null`，且 `instructions` 缺省或空串 | — | 报 `Either input or instructions must be provided` |

输入项按 `ResponsesInputItem` 分派：对象有 `type` 键走 `ResponsesTypedInputItem`，否则有 `role` 键走无类型消息 `ResponsesInputMessage`；两者都没有则反序列化报 `invalid input item`。

| 输入项 | 字段 | 转换行为 |
| --- | --- | --- |
| `type: "message"` 或无 `type` 但有 `role` | `role`、`content` | 按 §4.2 转换消息；见 §1.3 第 7 步 |
| `type: "function_call"` | `arguments: String`、`call_id: String`、`name: String`、`namespace?` | 转 `ToolCall` 并加入调用组，见 §4.6 |
| `type: "function_call_output"` | `call_id: Option<String>`、`output` 必填 | 无 `call_id` 时生成 `tool_call_id=None` 的 `Tool`；有 `call_id` 时配对调用组，见 §4.6 |
| `type: "custom_tool_call"` | `call_id`、`name`、`input: String` | 转 `ToolCall { id: call_id, name, arguments: {"input": input} 的紧凑 JSON }` 并加入调用组 |
| `type: "custom_tool_call_output"` | `call_id`、`output?` | 配对调用组；`output` 缺省时内容为空 `Prompt` |
| `type: "reasoning"` | `content?[]`、`encrypted_content?` | 拼出推理文本写入助手消息，见 §4.5 |
| `type: "tool_search_call"` | `call_id`、`execution?`、`arguments: JSON 对象` | **仅 V4.1**：转 `ToolCall { name: "tool_search", arguments: 对象重新序列化 }` 加入调用组；V4 Pro 直接跳过该输入项 |
| `type: "tool_search_output"` | `call_id`、`execution?`、`tools: ResponsesTool[]` | **仅 V4.1**：把 `tools` 序列化成紧凑 JSON 文本作为 `Tool` 内容并配对调用组，同时在消息后追加携带发现工具的 `System`，见 §4.7；V4 Pro 直接跳过 |
| `type: "web_search_call"` | 任意字段 | 不产生消息。不论 `responses_web_search` 取 `Drop` 还是 `Reject` 都会先检查此前是否存在未回答调用，再刷出已完成调用组；它本身始终被丢弃 |
| 其他 `type` | — | `Unsupported`，直接跳过；**不**检查此前是否存在未回答调用，也不产生消息 |

### 4.2 消息的角色与内容块

[`push_message`：convert.rs:418–490][push-message] · [消息定义：schema.rs:75–112][message-schema] · [InputMessage][input-message]。消息的 `content` 可以是字符串，也可以是块数组；块数组各块转成 `Prompt` 后用 `\n\n` **合并为一条消息**，这与 Messages 中 `user` 每块单独成消息不同。

| `role` | 目标模型 | `content` 字符串 | `content` 块数组 | 输出消息 |
| --- | --- | --- | --- | --- |
| `user` | 任意 | `Prompt::plain` | 各块 `\n\n` 拼接 | 一条 `User { content, image_sources }` |
| `system` | 任意 | 同上 | 同上 | 一条 `System { content, image_sources, tools: None }`；图片 / 数据 URL 会校验 |
| `developer` | V4.1 | 同上 | 同上 | `InputMessage::System`，语义同 `system`；图片 / 数据 URL 会校验 |
| `developer` | V4 Pro | 同上 | 同上 | 转为 `InputMessage::User`（**不包裹** `<system-reminder>`），图片 / 数据 URL 会校验；图片因 V4 无图片能力退化为 `[Unsupported Image]` |
| `assistant` | 任意 | 转为字符串，缺省 `reasoning_content=None`、`tool_calls=None`、`prefix=false` | 各块 `\n\n` 拼接 | 按下面的合并规则写入或新建 `Assistant`；出现图片时 V4.1 报错、V4 转占位文本 |

**assistant 消息的合并规则**：

- 若当前最后一条消息是 `InputMessage::Assistant { tool_calls: None, .. }`（例如纯文本助手消息，或前面 `reasoning` 项刚创建的空助手消息），则把这条消息的非空 `content` 追加到该助手的 `content`：两边都非空时插 `\n\n`；自身内容为空时不做任何修改，也不新建消息。
- 否则（最后一条不是 `Assistant`，或是带 `tool_calls: Some(...)` 的 `Assistant`）新建一条 `Assistant { content, reasoning_content: None, tool_calls: None, prefix: false }`。块数组为空或字符串为空串时也可能新建一条空 `Assistant`。
- assistant 消息不能携带图片：V4.1 在内容转换完成后报 `{item_path}: Image in assistant message is unsupported`（若图片 URL 非法或 `file_id` 不支持，来源校验的错误会先报）；V4 Pro 没有图片能力，`input_image` 直接转为 `[Unsupported Image]` 文本，不报错。
- `prefix` 恒为 `false`：Responses 没有前缀续写字段。

消息块定义（`ResponsesContentBlock`）：

| `type` | 字段 | 转换行为 |
| --- | --- | --- |
| `input_text` | `text: String` 必填 | `Prompt::plain(text)` |
| `output_text` | `text: String` 必填 | 同 `input_text`；消息块数组接受它，工具输出块不接受 |
| `input_image` | `image_url?`、`detail?`、`file_id?` | 按 §4.3 处理 |
| `input_file` | 无字段要求，所有键忽略 | 一律转 `Prompt::plain("[Unsupported Document]")`，不区分模型和角色，见 §4.4 |

块数组为空时 `Prompt::join(&[], "\n\n")` 得到空 `Prompt`。字符串形态不做任何解析：不裁剪、不把其中的图片 token 字面量识别为特殊 token，也不会生成 `image_sources`。

### 4.3 图片块与图片来源

[`push_input_image`：convert.rs:48–70][image-push] · [`input_image_source`：convert.rs:178–201][image-source] · [image.rs][image] · [ImageSource 与 URL 判定][multimodal]。图片可出现在消息块数组的 `input_image` 和工具输出的 `input_image`；模型分叉发生在读取 `image_url` / `file_id` 之外：

| 目标模型 | `input_image` 处理 | 来源字段校验 |
| --- | --- | --- |
| `DeepseekV4Pro` | 直接生成纯文本 `Prompt::plain("[Unsupported Image]")`，不生成 `ImageSource` | 完全跳过：`image_url`、`file_id` 同时存在或都不存在、非法 URL、恶意 `detail` 类型不在此报错；但 `detail` 枚举非法仍会在反序列化失败 |
| `DeepseekV41Flash` | 成功时生成一个 `Prompt::special(image_token)` 和一个 `ImageSource` | 按下面规则校验，失败返回 `BadRequest` |

V4.1 的 `input_image` 字段规则：

| 输入组合 | 结果或错误 |
| --- | --- |
| `image_url` 缺失、`null` 或空串 `""`，且 `file_id` 缺失或 `null` | 报 `{path}: input_image must have image_url or file_id` |
| `image_url` 非空且 `file_id` 非空 | 报 `{path}: input_image cannot have both image_url and file_id` |
| 只有 `file_id` | 报 `{path}: file_id is not supported. Pass the image as a base64 data url instead.` |
| 只有 `image_url`，前 4 个 UTF-8 字节忽略 ASCII 大小写等于 `http` | 构造 `ImageSource::Url { url, detail: detail.unwrap_or(High), path: item_path }`；UTF-8 字节长度超过 `8192` 报 `{path}: image_url external link length {len} too long, max link length 8192. Consider passing file data directly with base64 data url instead.` |
| 只有 `image_url`，不以 `http` 开头 | 当作 data URL 构造 `ImageSource::DataUrl { data_url, detail: detail.unwrap_or(High), path: item_path }`，此时不解析 |

其中：

- `path` 是块的定位串：消息块为 `input[{i}].content[{block_index}]`；工具输出块为 `input[{i}].output[{output_index}]`。
- `item_path` 是输入项定位串 `input[{i}]`；**`ImageSource.path` 记的是 `item_path`**，不是块路径（这与 Messages 部分上下文记块路径不同）。
- `detail` 缺省为 `High`（`ImageDetail::default()`），可选 `low`、`high`、`original`、`auto`，大小写由 serde 枚举控制。
- **data URL 的二次校验**：`validate_data_url_sources` 只在以下转换路径调用：`system` / `developer` / `user` 消息和工具输出（`function_call_output`、`custom_tool_call_output`）。`assistant` 消息和 `tool_output` 的 V4.1 分支在构造来源后：assistant 先因图片被拒绝，工具输出则统一校验。错误前缀为 `item_path`（例如 `input[{i}]`），不是块路径：
  - data URL 不含字面量 `base64,` 或不是合法 data URL：`{item_path}: Unsupported image_url format`；
  - MIME 类型不是 `image/jpeg`（含 `image/jpg` 别名）、`image/png`、`image/gif`、`image/webp`：`{item_path}: You have uploaded an unsupported image. ...`；
  - base64 体不可解码：`{item_path}: Invalid base64 data`。
- 特殊 token：V4.1 每个图片块写作 `Prompt::special(image_token)`，默认 `<｜image｜>`（13 字节），来自 [特殊 token 映射][special]；`special_ranges` 只标记转换器插入的占位符，消息文本中手写同一字符串不产生特殊区间。V4 的 `[Unsupported Image]` 是纯文本。
- `detail` 只保存到 `ImageSource`，不在 `convert` 阶段缩放或下载图片。

### 4.4 文档块 → 占位文本

[块转换：convert.rs:101–103][content-convert]。`input_file` 不区分模型、角色或上下文，一律转为纯文本：

```text
[Unsupported Document]
```

其所有字段都被忽略（结构体变体为空），例如 `{"type":"input_file","file_id":"file-1","filename":"a.pdf"}` 仍生成 `[Unsupported Document]`；不会报错，也不会发起文件服务请求。

### 4.5 `reasoning` 输入项 → `reasoning_content`

[`push_reasoning`：convert.rs:492–527][push-reasoning] · [输入定义：schema.rs:164–177][reasoning-item]。

处理过程：

1. 先把 `content` 的每项 `text` 用 `\n` 拼接；`content` 缺省或为 `null` 时结果为空串。`encrypted_content` 只做 Option 字符串反序列化，丢弃。
2. 若拼接出的文本为空串（`text.is_empty()`），**不产生任何消息**；注意 `content: [{"text":""},{"text":""}]` 拼出 `"\n"` 是非空串，会继续处理。
3. 若最后一条消息是 `Assistant` 且 `content` 为空串，则把文本并入它的 `reasoning_content`：原有 `Some(s)` 时追加 `\n` 再追加文本，`None` 时设为 `Some(text)`。
4. 否则新建一条空的 `Assistant { content: "", reasoning_content: Some(text), tool_calls: None, prefix: false }`。

因为合并只认“最后一条 `Assistant` 且 `content` 为空”，所以：

- 输入项顺序为 `reasoning` → `assistant` 文本时，推理文本先创建空助手消息，随后 assistant 消息把正文并入同一条消息，最终得到一条同时带 `reasoning_content` 和 `content` 的 `Assistant`。
- 顺序为已含非空正文的 `assistant` 消息 → `reasoning` 时，不会并入已有正文助手，而是**新建一条空正文、只带推理内容的 `Assistant`**，于是变成两条助手消息。
- 连续多个 `reasoning` 项，如果每次最后一条仍为空正文助手，则用 `\n` 拼接进同一 `reasoning_content`。
- 遇到 `reasoning` 项前会先检查此前是否有未回答的工具调用，并刷出已完成调用组（§4.6），所以推理项不能插在未完成的工具调用与输出之间。

### 4.6 工具调用分组、配对与输出

[`transform_input_items`：convert.rs:546–729][transform-input] · [`ResponsesToolCallGroup`：convert.rs:269–331][tool-group] · [call ID 校验：convert.rs:203–267][call-id]。输入项中的工具调用和工具输出是**分离的输入项**，转换器用两组集合和一个待聚合组建立配对：

- `pending_call_ids: HashSet<String>`：已看到调用、尚未看到输出的 `call_id`。
- `resolved_call_ids: HashSet<String>`：已经完成的调用 ID，**跨整个请求保留**，用于识别重复调用 ID 和重复输出。
- `pending_group: Option<ResponsesToolCallGroup>`：聚合当前这一组调用的 `calls`、按 `call_id` 索引的 `outputs`，以及动态发现工具的 `declarations`。

规则如下：

1. **调用的来源**：`function_call`、`custom_tool_call`、`tool_search_call`（仅 V4.1）。每个调用先调用 `validate_new_call_id`：
   - `call_id` 为空串：`Invalid 'input[{i}].call_id': empty string. Expected a string with minimum length 1, but got an empty string instead.`；
   - 与 `pending_call_ids` 或 `resolved_call_ids` 中任一已见 ID 相同：`Duplicate 'call_id': {call_id}.`；
   - 通过后加入 `pending_call_ids`，并把 `ToolCall` 追加到 `pending_group.calls`。同一个调用组可包含多条调用，不要求连续出现。
2. **输出的来源**：`function_call_output` 与 `custom_tool_call_output`。
   - 先转换 `output` 内容（字符串或块数组，块规则同 §4.2 的 `input_text` / `input_image` / `input_file`，按 `\n\n` 合并），并对工具输出调用 `validate_data_url_sources`；内容错误可能先于 `call_id` 错误报出。
   - `function_call_output.call_id` 为 `Some(id)`、或 `custom_tool_call_output` 时：调用 `mark_call_resolved` 检查并转移状态：
     - 空串报同样的 empty string 错误；
     - 不在 `pending_call_ids` 但已在 `resolved_call_ids`：`Duplicate tool output for call_id: {id}.`；
     - 不在任何一个集合：`No tool call found for tool output with call_id {id}.`；
     - 成功则从 `pending_call_ids` 移除并加入 `resolved_call_ids`。
   - 随后调用 `take_tool_output_messages` 生成该调用的输出消息列表：一条 `Tool { content, image_sources, tool_call_id: Some(id) }`，V4.1 下还可能紧跟一条缩放提示 `System`（§4.8）。把输出按 `call_id` 放入 `pending_group.outputs`；当 `outputs.len() >= calls.len()`（组内每个调用都有输出）时立即调用 `append_messages` 落盘。
   - `function_call_output.call_id` 为 `None` 时视为“不回答任何调用”：先 `ensure_no_pending_calls`（有任何未回答调用报 `No tool output found for tool call {call_id}.`），再刷出已完成调用组，并直接压入一条 `Tool { content, image_sources, tool_call_id: None }`。它不占用 `resolved_call_ids`，后续可正常使用新的调用。
3. **未回答检查**：下面这些输入项在转换自身之前都会调用 `ensure_no_pending_calls` 并刷出已完成组：`message`（含无类型消息）、`reasoning`、`web_search_call`、`function_call_output` 无 `call_id` 分支。只要有尚未回答的调用，就报 `No tool output found for tool call {call_id}.`（多个未回答时取 `HashSet` 迭代到的第一个，顺序不保证固定）。输入项遍历结束后也会先刷出组、再执行一次 `ensure_no_pending_calls`，因此最后仍缺输出也会报同一错误。
4. **`Unsupported` 输入项**直接跳过，既不检查 pending，也不刷出组；`web_search_call` 则检查并刷出但不产生消息。

**`append_messages` 的落盘顺序**：把调用按 `call_id` 的字典序排序（`sort_by(|a, b| a.id.cmp(&b.id))`，稳定排序；同一组内 ID 不会重复）。若最后一条消息不是 `Assistant`，先补一条空 `Assistant`；若最后一条是 `Assistant`，则把调用追加到它的 `tool_calls`（已有 `Some` 则扩展，`None` 则设为 `Some(calls)`）。随后按同样排序遍历调用，依次把每个调用保存的输出消息（`Tool`，可能带缩放提示 `System`）追加到消息列表末尾。最后把 `declarations` 中每条工具声明数组分别追加为一条 `InputMessage::System { content: Prompt::new(), image_sources: [], tools: Some(tools) }`（目前只有 `tool_search_output` 产生声明，见 §4.7）。

这带来几个直接结果：

- 一次 assistant 轮次里多次调用的 `tool_calls` 顺序由排序后的 `call_id` 决定，与输入出现顺序无关；对应的 `Tool` 顺序也按 `call_id` 排序，与输出输入项出现的先后无关。例如先调用 `b`、再调用 `a`，先输出 `b`、再输出 `a`，落盘是 `Assistant.tool_calls=[a,b]`，随后 `Tool(a)`、`Tool(b)`。
- `reasoning` 项先创建的空 `Assistant` 会接收随后完成组的 `tool_calls`，因此推理与工具调用可共处一条助手消息（如 §9 示例）。
- 调用未全部完成时，任何消息/推理/`web_search_call`/无 ID 输出都会失败；`Unsupported` 项可以穿插但无效果。
- 如果请求最终有未回答调用，错误发生在遍历结束处（消息列表可能已积累，但整个 `convert` 返回错误）。

**字段与解析细节**：

| 输入项 | 字段 | 转换细节 |
| --- | --- | --- |
| `function_call` | `arguments`、`call_id`、`name`、`namespace?` | `arguments` 是纯字符串，**原样保存**为 `ToolCall.arguments`，不校验是否为合法 JSON，也不重新排版；`name` 不校验、不核对是否已在 `tools` 中声明。若 `namespace` 为 `None`，直接用 `name`；若为 `Some(ns)`，先匹配已声明的命名空间工具（`(namespace, local_name)` 相同则用展开后的函数名），否则按 §5.1 的展开规则生成历史名并去重，缓存到本次请求的 `historical_names` 中（不加入最终工具列表） |
| `custom_tool_call` | `call_id`、`name`、`input` | `arguments` 固定为 `serde_json::json!({"input": input}).to_string()`，即紧凑 JSON 形如 `{"input":"..."}`，`input` 中的引号等会按 JSON 转义；`name` 不校验 |
| `tool_search_call` | `call_id`、`arguments` 对象、`execution?` | 仅 V4.1 处理；`name` 固定为 `"tool_search"`，`arguments` 用 `serde_json::Value::Object(arguments).to_string()` 紧凑重序列化；`execution` 字段只反序列化不参与本分支判断 |
| `tool_search_output` | `call_id`、`tools`、`execution?` | 仅 V4.1 处理；`execution` 忽略；`tools` 的序列化与声明见 §4.7 |

### 4.7 `tool_search_output` 与动态发现工具

[`tool_search_output_content`：convert.rs:151–176][tool-search-output] · [`from_declarations` 的发现分支：tools.rs:59–70、189–198][from-declarations] · [`ToolSearchOutput` 处理：convert.rs:684–715][transform-input]。

**只在 V4.1（`supports_mid_conversation_system()` 为真）处理**；V4 Pro 的 `tool_search_call` / `tool_search_output` 输入项在分发处就 `continue`，不校验 pending、不生成消息，也不把其 `tools` 加进工具集合。

V4.1 下的行为分两部分：

1. **工具声明预先收集**。`from_declarations` 在读取顶层 `tools` 之外，还会按输入项下标扫描所有 `tool_search_output.tools`，把它们放到独立的声明组里，用相同的校验与分支规则转换成 `ClientToolDeclaration`，随后把该组新增的每个声明 `defer_loading` 置为 `true`，生成 `Vec<ToolDefinition>` 存入 `discovered_tools[item_index]`。这些工具**同时进入全局 `client_tools`**，所以会参与后续 `convert_tools` 的判重、Schema 校验、点名筛选，也可能出现在最终 `conversation.tools` 中；它们与顶层 `tools` 一样受工具名、Schema、`strict`、命名空间等规则约束。由于声明组顺序排在顶层工具之后，发现工具的错误路径写作 `input[{i}].tools[{j}]`（顶层是 `tools[{j}]`），且它们逐个追加在顶层工具之后参与重名检查。
2. **输出项处理**。`tool_search_output` 先 `mark_call_resolved`，再把 `tools` 用 `tool_search_output_content` 序列化为紧湊 JSON 字符串：
   - 普通工具（`function`、`custom`、`web_search` 等）：按 `ResponsesTool` 的 serde 形态 `to_value`。
   - `namespace { name, description, tools }`：展开为 `namespace` 对象 `{"name": name, "description": description.unwrap_or_default()}`（`None` 变成空串）；每个内部工具单独序列化为扁平对象，并在对象外层追加 `"namespace": {"name":..., "description":...}` 字段。
   - 遇到 `Unsupported`（例如 `type` 未知的工具）时序列化失败，错误包装为 `input[{i}]: {serde 错误}`。
   生成的文本作为 `Tool { content: Prompt::plain(json_text), image_sources: [], tool_call_id: Some(output.call_id) }` 进入调用组的输出。
   - 若该下标的 `discovered_tools` 非空且当前存在 `pending_group`，把这份声明数组推进 `group.declarations`；`append_messages` 会在该组所有 `Tool` 输出之后追加对应的空正文 `System { content: "", tools: Some([...defer_loading=true...]) }`。
   - 组的输出完成后，`normalize_message_tools` 会把这些声明消息里的工具按**最终** `conversation.tools` 过滤：发现工具若因点名 `tool_choice` 被筛选掉，则声明列表变空且正文为空，整条 `System` 被删除；若仍在最终工具集合中则保留（定义取最终校验后的版本，`defer_loading` 仍为 `true`）。

### 4.8 `developer` 的 `<image_resize_notice>` 消息

[`take_tool_output_messages` 与 `image_resize_notice`：convert.rs:365–416][tool-output-messages]。

仅 V4.1 生效：在**带 `call_id` 的** `function_call_output` 或 `custom_tool_call_output` 处理完后，转换器用 `Peekable` 窥视紧邻的下一输入项。如果该项满足以下全部条件，就被消费并从后续主循环中移除，其文本改为紧跟在该调用 `Tool` 消息之后的一条 `System`：

- 是消息输入项（`type: "message"` 或无类型但有 `role`），且 `role` 为 `developer`；
- `content` 是**块数组**，且数组长度恰好为 1；
- 唯一的块是 `input_text`；
- 文本以 `<image_resize_notice>` 开头并以 `</image_resize_notice>` 结尾（大小写敏感、不裁剪空白）。

被消费的消息生成 `InputMessage::System { content: Prompt::plain(原文), image_sources: [], tools: None }`，不会参与主循环的 developer 转换，也不会被当作普通 `User`（V4 Pro）或普通 `System`。若条件不满足（例如 `content` 是字符串、数组里有两块、用 `output_text` 或标签拼错），它不会被消费，仍按 §4.2 正常转换；V4 Pro 完全不执行此窥视，消息按普通 developer 消息处理。该窥视只发生在 `function_call_output` 有 `call_id` 分支和 `custom_tool_call_output`，`tool_search_output` 后不消费。

### 4.9 `reasoning_content` 的第二次处理

[normalize_reasoning_content][reasoning-content]。转换完全部输入后统一调用，先找**转换后**消息列表中最后一条 `InputMessage::User`，只修改 `Assistant`；拒绝时错误文本替换为：

```text
The `reasoning_text` in the thinking mode must be passed back to the API.
```

`has_tools` 参数来自 `tool_set.has_tools()`，即 `from_declarations` 产出的 `client_tools` 是否非空：包含顶层函数、命名空间内部函数、`apply_patch`、顶层客户端 `tool_search`（仅 V4.1 会加入）、以及 `tool_search_output` 发现的工具；不包含被丢弃或被拒绝的 `web_search`，也不随后续 `tool_choice` 筛选、`none` 短路或工具 Schema 校验失败而变化。

| 条件 | 结果 |
| --- | --- |
| 思考关闭 | 所有 `Assistant.reasoning_content` 置 `None`，即使输入提供了 `reasoning` 项 |
| 思考开启，`reasoning_content` 有值（包括 `reasoning` 项生成的文本、空字符串 `Some("")`） | 原样保留 |
| 思考开启，缺省（没有 `reasoning` 项合并到该助手，或助手消息没有推理） | 默认 `FillEmpty` 策略补成 `Some("")` |
| 思考开启，缺省，策略为 `Reject` | 仅下列三个条件同时成立时报错；否则仍补成 `Some("")` |

拒绝条件与 Messages 相同：

1. 该 `Assistant` 位于**转换后的**最后一条 `User` 之后，或者转换后的消息里没有任何 `User`。Responses 中 `developer` 在 V4 Pro 转过后的消息是 `User`，能充当最后一条 `User`；V4.1 的 `developer`/`system` 是 `System`，`Tool` 也不是 `User`。
2. 该 `Assistant` 自己带 `tool_calls`，**或** `has_tools` 为 `true`（见上，包含后来会被过滤掉或 `tool_choice: none` 清空的客户端工具）。
3. 该 `Assistant` 的调用 ID 中没有任何一个命中[空思考标记][empty-thinking]（ASCII ID 的字节切片 `[8,11)` 为 `ET_` 或 `[6,8)` 为 `ET`）。

由于 `normalize_reasoning_content` 在 `convert_tools` 之前执行，后续即使 `tool_choice: none` 清空最终工具，条件 2 仍按原始 `client_tools` 判断。

## 5 工具声明与选择

### 5.1 `$.tools` 的声明形态与预处理

[工具定义：schema.rs:270–342][tools-schema] · [`ResponsesToolSet::from_declarations`：tools.rs:42–201][from-declarations] · [`convert_client_tools`][client-tools] · [ToolDefinition][tools-core]。

`tools` 缺省、`null`、`[]` 都视为空数组。`ResponsesTool` 是内部标签枚举，按 `type` 分派：

| `type` | 字段 | 处理 |
| --- | --- | --- |
| `function` | `name`、`description?`、`parameters?`、`strict?` | `validate_tool_name(name, path)` 后加入 `client_tools`，`defer_loading=false`，`strict` 原样保留（`true` / `false` / 缺省 `null`）；`parameters` 缺失在 `ToolDefinition` 中变 `{}`，`strict: true` 时则变为严格空对象 Schema，见 §5.2 |
| `namespace` | `name`、`description?`、`tools[]` | 校验命名空间名和内部函数名，展开为扁平函数名加入 `client_tools`；内部只允许 `function` 或 `custom`，`custom` 一律报错 `Currently custom tools are not allowed inside a namespace. Found custom tool '{custom_name}' in {path}.tools[{inner_index}].`；同名内部函数报 `Tool names within a namespace must be unique.`；`tools` 缺失反序列化失败，空数组合法 |
| `custom` | `name` 必填 | 只接受 `apply_patch`，其他名字报 `Unsupported custom tool: '{name}'. Only 'apply_patch' is supported.`；`apply_patch` 替换为内置函数工具，见下 |
| `tool_search` | `execution?`、`description?`、`parameters?` | `execution == Some(Client)` 才视为客户端工具搜索。`response_options.client_tool_search` 只在**顶层**声明（`item_index` 为 `None`）且 `execution` 为 `client` 时置 `true`（V4 Pro 也会置真）；只有 V4.1 且客户端执行时才向 `client_tools` 追加名为 `tool_search` 的声明（`strict=None`、`defer_loading=false`） |
| `web_search` / `web_search_2025_08_26` | `search_context_size?`、`user_location?` | 按 `options.responses_web_search` 处理，默认 `Drop`：`Drop` 时静默丢弃；`Reject` 时报 `Server tools are not supported`（错误没有 `tools[{i}]` 前缀）。即使 `Drop`，声明仍进入回显 `responses_echo.tools` |
| 其他 `type` | — | `Unsupported`，忽略；不校验字段，也不进入回显 `tools` |

`from_declarations` 的完整流程：

1. 先构造声明组列表：第一组是顶层 `tools`（下标靠 `tools[{index}]`），若模型为 V4.1 且 `input` 是数组，再按输入项顺序为每个 `tool_search_output` 追加一组 `(Some(item_index), output.tools.clone())`。
2. 收集 `top_level_names`：所有组里 `type=function` 的 `name` 集合（不包含命名空间名、命名空间内部函数名、`apply_patch`、`tool_search`）。
3. 逐组逐工具按上表处理。每个工具的路径前缀：顶层为 `tools[{index}]`，发现组为 `input[{item_index}].tools[{index}]`。
4. 工具名校验使用 [validate_tool_name][name-check]：非空、UTF-8 字节长度不超过 128、只允许 ASCII 字母/数字/`_`/`-`，按原串比较。**顶层函数与命名空间名字都校验**，但展开后的扁平函数名不再做字符或长度校验。
5. 最后对每个发现组，把本次新增的 `client_tools[start..]` 逐个设 `defer_loading = true`，再转换为 `ToolDefinition` 存入 `discovered_tools[item_index]`。由于这段切片属于全局 `client_tools`，发现工具在最终 `conversation.tools` 中也带 `defer_loading=true`。

#### 5.1.1 命名空间工具的展开

[`join_namespace`、`unique_name`、`Historical` 解析：tools.rs:222–366][names]。

- 命名空间名与内部函数名分别通过 `validate_tool_name`；同一命名空间内局部名唯一。
- **V4.1**：描述前置：若命名空间 `description` 为 `Some(s)` 且 `s` 非空，内部函数的描述变为 `"{namespace_description}\n{function_description}"`（原 `description` 为 `None` 时按空串处理，结果是末尾带换行）。函数名用 `{namespace}::{name}` 拼接。
- **V4 Pro**：描述不加前缀；函数名若 `namespace` 以 `_` 结尾或 `name` 以 `_` 开头，则直接拼接 `{namespace}{name}`，否则用 `{namespace}__{name}`。
- **重名去重**：拼接后的名字若被 `is_name_taken` 判定已占用，则依次尝试 `{base}_1`、`{base}_2`……直到不冲突。已占用的定义是 `top_level_names` 中的函数名或已注册的命名空间展开函数名。因为顶层合法函数名不含 `:`，V4.1 的 `ns::name` 不会与合法顶层函数名冲突；V4 Pro 的 `ns__name` 可能上冲突并得到 `_1` 后缀。
- 每个展开工具记录 `namespace_tools: Vec<(function_name, (namespace, local_name))>`，最终构成 `R.response_options.namespace_tool_map`（函数名 → `[namespace, local_name]`，JSON 示意里是数组，Rust 里是二元组）。
- `function_call` 的历史调用查找先匹配已注册的 `(namespace, local_name)` 得到注册的展开名（同样遵循 `namespace_tools` 的注册顺序，取第一个匹配）；没有匹配时用同样的规则生成名字，但只检查 `top_level_names`、已注册命名空间函数名和 `historical_names` 里已产生的名字，结果只保存在本次转换的 `historical_names` 映射，不加入 `tools`。`function_call.namespace` 为 `None` 时原样使用 `name`，不做上述处理。

#### 5.1.2 `apply_patch` 内置工具

[`apply_patch_tool`：tools.rs:368–420][apply-patch]。声明 `{"type":"custom","name":"apply_patch"}` 时，转换器生成固定函数工具：

- `name`: `"apply_patch"`；`strict`: `None`；`defer_loading`: `false`。
- `parameters` 固定为：

```json
{
  "type": "object",
  "additionalProperties": false,
  "properties": {
    "input": {
      "type": "string",
      "description": "The entire contents of the apply_patch command (the *** Begin Patch ... *** End Patch envelope)."
    }
  },
  "required": ["input"]
}
```

- `description` 使用内置长文案；V4 Pro 会把第一处 `"envelope:\n\n*** Begin Patch"` 替换为 `"envelope:\n*** Begin Patch"`（少一个换行），V4.1 与原文一致。
- 同时把 `"apply_patch"` 写入 `R.response_options.custom_tool_names`（`HashSet`，重复声明只保留一个名字；重复声明本身会在后续 `convert_tools` 的重名检查报 `Tool names must be unique.`）。
- 自定义工具声明里除 `name` 外的其他字段会被 serde 忽略。

### 5.2 参数 Schema 与 `strict`

[`normalize_tool_parameters`][normalize-tool-params] · [`normalize_strict_schema`：json_schema.rs:149–287][json-schema]。

`convert_client_tools` 按声明顺序逐个处理每个 `ClientToolDeclaration`：

1. 先查重名：用 `HashSet` 插入 `tool.name`，重复立即报 `Tool names must be unique.`（在第二个重复项自己的 Schema 校验之前）。
2. 再按 `strict` 分支校验参数 Schema：
   - `strict == Some(true)`：缺省 `parameters` 先变成默认 `JsonSchema`（`{"type":"object","properties":{},"additionalProperties":false,"required":[]}`），再执行严格规范化，**顶级空对象允许**（`allow_empty_object = true`）。每个对象节点必须列出全部 `properties` 为 `required`、`additionalProperties` 不能为 `true`、嵌套对象不能没有属性；错误如 `Invalid tool parameters schema : {serde 错误}`、`An object with no properties is not allowed.`、`Required property 'x' not found in object`、`Required properties must match all properties in the object`、`additionalProperties should not be true`；顶层不是对象报 `The top level of the function parameters schema must be an object.`。规范化后的 Schema 存入 `ToolDefinition.parameters`，`strict` 保留 `Some(true)`。
   - `strict == Some(false)` 或 `None`：走非严格分支。`parameters` 缺失时返回 `None`，最终 `ToolDefinition.parameters` 填 `{}`；存在时用 `jsonschema` 离线校验（未知/不支持的 Schema 关键字按 JSON Schema 处理），失败报 `Invalid schema for function '{name}': {err}`；通过后要求根 `type` 精确等于字符串 `"object"`，否则报 `Invalid schema for function '{name}': schema must be a JSON Schema of 'type: "object"', got 'type: {JSON 值}'.`（例如缺失 `type` 得到 `null`，`"string"` 带引号）。原 Schema 原样保存，不补 `required` 或 `additionalProperties`。
3. `ToolDefinition.strict` 按输入保留：`Some(true)`、`Some(false)` 或 `None`，转换器只透传，不强制实施。严格规范化只改变 `parameters` 内容，不改变 `strict` 标志。

**与工具选择/输出约束的交互**：见 §6.3 的严格工具规则。注意 `Some(false)` 和 `None` 都被视为“非严格”，只有 `Some(true)` 是严格工具；但它们之间混用仍会触发“严格与非严格混用”错误。

### 5.3 `$.tool_choice` 的解析与最终选择

[输入定义：schema.rs:344–383][tool-choice-schema] · [`ResponsesToolSet::convert_tools`：tools.rs:270–321][toolset-convert] · [`convert_client_tools`][client-tools]。

`tool_choice` 是 `Option<ResponsesToolChoice>`，缺省或 `null` 等价于未指定。反序列化支持：

| JSON 形态 | 分支 | 说明 |
| --- | --- | --- |
| `"none"` | `ResponsesToolChoice::None` | 关闭工具；`convert_tools` 直接返回空工具和 `ToolChoice::None` |
| `"auto"` | `Auto`（默认） | 模型可回答或调用工具 |
| `"required"` | `Required` | 强制调用工具（若工具集合非空且非思考模式） |
| `{"type":"function","name":"x"}` | `Named(NamedToolChoice::Function { name })` | 点名函数，映射为 `ClientToolChoice::Named("x")` |
| `{"type":"custom","name":"x"}` | `Named(NamedToolChoice::Custom { name })` | 同样映射为点名 `"x"`；若 `x` 恰好是 `apply_patch` 等已声明工具名则可命中，否则按未知工具处理 |
| `{"type":"web_search"}` / `{"type":"web_search_2025_08_26"}` | 服务器工具点名 | 按 `options.responses_web_search` 处理：`Drop`（默认）时把该选择丢弃为“未指定”，`Reject` 时报 `Server tools are not supported` |
| 其他字符串 / 对象缺 `type` / 未知 `type` | — | 反序列化失败；字符串错误为 `expected one of \`none\`, \`auto\`, \`required\` or a tool choice object` |

`convert_tools` 的最终决策顺序（`thinking_mode` 来自 §3.3）：

1. 若选择是命名 `web_search` / `web_search_2025_08_26`：`Reject` 直接报 `Server tools are not supported`；`Drop` 把选择置为未指定（`None` 选项），不是 `ToolChoice::None`。
2. 若选择是 `"none"`：立即返回 `(vec![], ToolChoice::None)`，**跳过**后续的重名检查、Schema 校验、思考限制与点名检查。注意 `from_declarations` 阶段的名称校验、自定义工具限制、`web_search` 拒绝已经在第 4 步执行，仍会先报错。
3. 若 `client_tools` 为空（缺省、`null`、`[]`，或只有被丢弃的 `web_search`、或只有无法生成客户端工具的声明）：返回 `(vec![], ToolChoice::Auto)`，**不**检查点名或 `required`，也不会因思考模式报错。即 `"required"` 或点名函数但没有客户端工具时退化为 `Auto`。
4. 把剩余的 `tool_choice` 映射为 `ClientToolChoice`：`Named(Function|Custom)` → `Named(name)`；`Required` → `Required`；其他（缺省、`Auto`、被 `Drop` 的 `web_search`）、`_` → `Auto`。
5. 调用 `convert_client_tools`：
   - 先按声明顺序对**所有** `client_tools` 执行重名检查和 Schema 校验（即使最终会因点名被筛选掉，未点名的非法 Schema 也会让请求失败）。
   - 若为 `Named(name)`：`name` 不在已声明的客户端工具名中报 `Invalid value for 'tool_call': no function named '{name}' was specified in the 'tools' parameter.`；存在则只保留该工具定义，`required=true`。
   - 若为 `Required`：`required=true`。
   - `Auto`：`required=false`。
   - 若 `required && thinking_mode`：报 `Thinking mode does not support this tool_choice`。因此点名或 `required` 只在思考关闭时成功。
   - 返回 `Required` 或 `Auto` 与筛选后的 `definitions`（在工具为非空时，`Named`/`Required` 得到 `Required`，其余得到 `Auto`）。

### 5.4 四种“有工具”判断与系统消息过滤

| 判断 / 映射 | 计算时机与条件 | 用途 |
| --- | --- | --- |
| `client_tools` / `has_tools` | `from_declarations` 结束后的 `!client_tools.is_empty()`；包含顶层函数、命名空间函数、`apply_patch`、顶/发现组中的 V4.1 客户端 `tool_search`、V4.1 `tool_search_output` 发现工具；不包含被 `Drop` 的 `web_search`，也不含 `Reject` 的工具 | `normalize_reasoning_content` 的第 2 个条件；`convert_tools` 判空短路 |
| `discovered_tools` | 每个 V4.1 `tool_search_output` 下标的工具定义数组，构建时 `defer_loading=true` | 组输出后追加声明 `System`；也已在全局 `client_tools` 中参与校验和最终工具 |
| 最终 `conversation.tools` | `convert_tools` 经过判重、Schema 校验、点名筛选后的定义 | 渲染工具提示、输出约束、`normalize_message_tools` 过滤声明消息 |
| `parse_tool_calls` | `!tools.is_empty() && tool_choice != ToolChoice::None`（最终值） | 写入 `parsing_options.parse_tool_calls`；参与 V4 思考时的 `top_p` |

[tool_choice] `normalize_message_tools` 在 `convert_tools` 之后执行一次；它只处理 `InputMessage::System { content, tools: Some(tools), .. }`。Responses 中这类消息只来自 §4.7 的 `tool_search_output` 声明（V4.1）：

1. 把声明中的每个工具按 `name` 映射到最终 `conversation.tools` 里的定义（保留原顺序，重复项保留）；不在最终工具集合的删除。
2. 过滤后若 `content` 为空且工具列表为空，则整条 `System` 删除；否则保留。
3. `tools: None` 的 `System`（`instructions`、`system`/`developer` 消息产生的）不受影响。

例如：`tool_choice: {"type":"function","name":"weather"}` 且发现工具里有 `weather` 与 `lookup` 时，最终工具只保留 `weather` 的定义，声明 `System` 的 `tools` 也只剩 `weather`；若点名了顶层另一个工具且发现工具全部被筛掉，则空正文声明 `System` 被删除。`tool_choice: "none"` 时最终工具为空，所有声明 `System` 被删除，但 `has_tools` 仍为真并影响 §4.9 的推理缺失检查。

## 6 输出格式与输出约束

### 6.1 `$.text` → `conversation.response_format`

[`ResponsesTextConfig`、`ResponsesTextFormat`：schema.rs:235–268][text-schema] · [`convert_text_format`：convert.rs:936–969][text-format] · [解析选项][parser]。`text` 可缺省或 `null`；`text` 对象中 `format` 缺省时默认 `{"type":"text"}`，`verbosity` 只做枚举反序列化后忽略。

| `text.format` | 转换结果 | `response_format` | `constraint_format` | 是否要求 `"json"` 提示词 |
| --- | --- | --- | --- | --- |
| 缺省或 `{"type":"text"}` | 文本格式 | `ResponseFormat::Text` | `ResponseFormat::Text` | 否 |
| `{"type":"json_object"}` | 目标为 JSON 对象；调用 `contains_json_instruction` 检查转换后的消息内容是否含 ASCII 不区分大小写的子串 `json` | `ResponseFormat::JsonObject` | `ResponseFormat::JsonObject` | 是；否则报 `Response input messages must contain the word 'json' in some form to use 'text.format' of type 'json_object'.` |
| `{"type":"json_schema","name":...,"schema":...,"description?":...,"strict?":...}` | 校验 `schema` 得到约束用 Schema；`name`、`description` 忽略 | `ResponseFormat::JsonSchema(原始 schema)` | `ResponseFormat::JsonSchema(原始或规范化 schema)` | 否 |

`json_schema` 的校验：

- `strict == Some(true)`：调用 `normalize_strict_schema(schema, false, ...)`，**顶级空对象不允许**（`allow_empty_object=false`）；每个对象要求所有属性列入 `required`、禁止 `additionalProperties: true`，嵌套空对象同样报错；返回规范化后的 Schema 作为 `constraint_format`。错误文案带 `Invalid json schema: {错误}` 或 `The top level of the json schema must be an object.`。
- `strict` 为 `None` 或 `Some(false)`：只调用 `validate_schema(schema)`（`jsonschema` 离线构建）校验合法性，失败报 `Invalid json schema: {err}`；通过后原样返回，`constraint_format` 与原始相同。
- 无论哪种情况，`conversation.response_format` 保存的都是**原始写入的** `schema`（严格规范化的结果只用于输出约束），且 `parsing_options.parse_json_output` 对 `JsonSchema` 仍是 `false`——它只对 `JsonObject` 为 `true`。
- `name`、`schema` 必填；`format` 对象缺 `type` 或未知 `type` 在反序列化失败。
- `contains_json_instruction` 只检查转换后的 `InputMessage` 的正文 `content`：`System` / `User` / `Tool` 的 `Prompt` 文本，以及 `Assistant.content`（**不检查 `reasoning_content`**）。`instructions` 生成的 `System` 计入；工具名、描述、参数 Schema 不计入；图片占位符与 `[Unsupported Document]` 不计入。图片提示词里的 `json` 字面量若是消息正文也会计入。

### 6.2 `parse_json_output` 与 `ResponseFormat`

| `response_format` | `parsing_options.parse_json_output` | 输出约束（无工具时） |
| --- | --- | --- |
| `Text` | `false` | `None` |
| `JsonObject` | `true` | `Json { schema: None }` |
| `JsonSchema` | `false` | `Json { schema: Some(constraint_format 中的规范化或原始 Schema) }` |
| `Regex` | 不可能出现 | — |

### 6.3 `resolve_output_constraint` 的选择规则

[`resolve_output_constraint`：output_constraint.rs:28–60][output-constraint]。转换器以如下参数调用：

```text
resolve_output_constraint(&tools, tool_choice, &constraint_format, !matches!(response_format, ResponseFormat::Text))
```

其中 `has_response_format` 在 `Text` 时为 `false`，在 `JsonObject` / `JsonSchema` 时为 `true`（注意：显式写 `"format":{"type":"text"}` 时它也是 `false`，与 Chat Completions 把显式 `text` 计入不同）。

选择规则：

1. **最终工具非空且 `tool_choice != ToolChoice::None`**：
   - 若工具中存在 `strict == Some(true)`：
     - 同时又存在 `strict != Some(true)`（`Some(false)` 或 `None`）的工具：报 `Cannot use strict tool with non-strict tool in the same request`；
     - 全部严格且 `has_response_format` 为 `true`（指定了 `json_object` 或 `json_schema`）：报 `response_format should not be used with tools`；
     - 否则得到 `ToolCalls { tools: 全部最终工具, required: tool_choice == Required }`。
   - 若没有任何严格工具（全部 `None` 或 `Some(false)`）：无论是否同时有 JSON 格式，都得到 `ToolCalls { tools: 全部最终工具, required: tool_choice == Required }`（`response_format` 仍然保存在 conversation 中并参与提示词渲染）。
2. **最终工具为空，或 `tool_choice == ToolChoice::None`**：
   - `JsonObject` → `Json { schema: None }`；
   - `JsonSchema` → `Json { schema: Some(constraint_format 中的 Schema) }`；
   - `Text` → `None`；
   - `Regex` 不会由 Responses 产生。

因此 `tool_choice: "none"` 会禁用工具约束并落入响应格式分支（如果同时写了 `text.format.json_object` 且满足 `json` 关键词要求，仍会得到 `Json { schema: None }`）；而工具非空、`Auto` 时即使写了 JSON 格式，只要工具非严格，输出约束仍是 `ToolCalls`。

[`OutputConstraint` 的访问方法][constraint-api]：

- `kind()` 在 Responses 中可能是 `"json"`（格式约束）、`"tool_call"`（`required=false`）或 `"tool_call_required"`（`required=true`）；不会出现 `"regex"`。
- `schema()`：`Json` 无 schema 返回空串，有 schema 返回紧凑 JSON；`ToolCalls` 返回工具数组的紧湊 JSON，每个元素形如 `{"type":"function","function":{"name":...,"description":...,"parameters":...,"strict":...}}`；工具的 `defer_loading` 为 `true` 时（例如 `tool_search_output` 发现的工具）在**外层工具对象**追加 `"defer_loading":true`：

```json
[
  {
    "type": "function",
    "function": {
      "name": "weather",
      "description": "查天气",
      "parameters": {"type": "object", "properties": {"city": {"type": "string"}}},
      "strict": null
    },
    "defer_loading": true
  }
]
```

`convert` 只负责选择并保存约束，是否真正由后端执行约束解码由调用方决定。

## 7 采样参数、日志概率与流式控制

### 7.1 `stream`、无停止序列与无 `stream_options`

| 输入路径 | 写到哪里 | 规则 |
| --- | --- | --- |
| `$.stream` | `R.stream` | 只有显式 `true` 为真，缺省或 `false` 为假 |
| 无 `stop_sequences` 字段 | `R.parsing_options.stop_sequences` | 始终为 `[]`（`ParsingOptions::default()`）；传入 `stop_sequences` 是未知顶层键被忽略 |
| 无 `stream_options` 字段 | `R.response_options.include_usage` | 始终为 `false`；传入未知键被忽略 |
| `$.user` | 只写入 `responses_echo.user` | 不参与转换 |

Responses 请求没有停止序列字段；停止匹配完全交给调用方或默认空列表。`include_usage` 如何影响响应流不在 `convert` 内决定。

### 7.2 `temperature`、`top_p`、`max_output_tokens`、`top_logprobs`

[`RawInferenceOptions::into_inference_options`：validation.rs:29–126][sampling]。转换器只向 `RawInferenceOptions` 填 `thinking_mode`、`temperature`、`top_p`、`logprobs`（由 `top_logprobs.is_some()` 派生 `Some(true)`）、`top_logprobs`、`max_tokens`（来自 `max_output_tokens`）；`n`、`presence_penalty`、`frequency_penalty`、`seed` 保持默认 `None`，`clamp_max_tokens` 保持默认 `false`（**不截断**）。

共享函数检查顺序是 `n → presence_penalty → frequency_penalty → temperature → top_p → logprobs/top_logprobs → max_tokens → seed`；Responses 实际只会触发 `temperature`、`top_p`、`top_logprobs`（因 `logprobs` 总为 `Some(true)` 当 `top_logprobs` 有值）和 `max_tokens` 检查：

| 输入 | 通过条件 | 最终结果 |
| --- | --- | --- |
| `temperature` | 缺省，或值在 `[0, 2]` | 思考开启固定 `Some(1.0)`；思考关闭为 `Some(请求值或 1.0)`。即使思考会覆盖，非法原值仍先报错 |
| `top_p` | 缺省，或有限数且 `0 < top_p ≤ 1` | 先暂存输入，再由 §7.3 覆盖为 `Some(最终值)`；`0`、负数、`>1`、非有限数报 `Invalid top_p value, the valid range of top_p is (0, 1.0]` |
| `max_output_tokens` | 值须在 `[1, 当前模式上限]`；**没有截断** | `Some(请求值)`；缺省保持 `None`；`0` 或超过上限直接报 `Invalid max_tokens value, the valid range of max_tokens is [1, {bound}]`（错误字段名是 `max_tokens`，不是 `max_output_tokens`） |
| `top_logprobs` | 缺省，或值在 `[0, 20]` | 有值即 `logprobs=true` 且 `top_logprobs=Some(value)`；`>20` 报 `Invalid top_logprobs value, the valid range of top_logprobs is [0, 20].`；`0` 也意味着 `logprobs=true` |
| `n` / `presence_penalty` / `frequency_penalty` / `seed` | 请求结构无对应字段，恒为默认 | `seed=null` 等 |

`output_constraint` 不在 `into_inference_options` 内决定，先被初始化为 `None`，由主流程第 12 步的 `resolve_output_constraint` 结果写回。

### 7.3 `top_p` 的最终值

[ModelVersion::resolve_top_p][top-p]。令 `p` 为请求值，缺省取 `1.0`；参与判断的是最终 `parse_tool_calls`（最终工具非空且 `tool_choice != None`），不是原始 `client_tools`。

| 模型 | 思考关闭 | 思考开启、无有效工具 | 思考开启、有有效工具 |
| --- | --- | --- | --- |
| `DeepseekV4Pro` | `p` | `1.0` | `0.95` |
| `DeepseekV41Flash` | `1.0` | `max(p, 0.95)` | `max(p, 0.95)` |

例如：`top_p=0.7`、思考关闭时，V4 Pro 保留 `0.7`，V4.1 Flash 改为 `1.0`；`top_p=0` 在重算前就被校验拒绝。思考开启、V4 Pro 且有效工具非空时，即使输入 `0.99` 也固定为 `0.95`；V4.1 Flash 则保留 `0.99`。`tool_choice: "none"` 或 `tool_choice: "required"` 但工具为空时，`parse_tool_calls=false`，走“无有效工具”一列。

### 7.4 `max_output_tokens` 的两个时间点

1. **`convert` 内**：按思考开关选择上限（[resolve_max_tokens_upper_bound][upper-bound]）。`thinking_max_tokens_upper_bound` 与 `non_thinking_max_tokens_upper_bound` 默认为 `393216`，可由调用方分别调整。Responses 不设置 `clamp_max_tokens`，所以直接检查 `1..=upper_bound`：
   - `max_output_tokens: 0` 报 `Invalid max_tokens value, the valid range of max_tokens is [1, {bound}]`；
   - `max_output_tokens: 500000` 在默认思考模式下**报错**（不会像 Messages 那样截成 `393216`）；
   - 缺省保持 `None`，不根据上下文或模型名估一个值；上限选择只看 `thinking_mode`。
2. **编码后，调用方另调** [R.resolve_max_tokens(prompt_tokens, context_limit)][max-tokens]：先用 `prompt_tokens.saturating_add(显式请求值或 0)` 检查是否超过上下文，超过报 `BadRequest`（错误文本给出上下文上限、请求总数、消息数和补全数）。未传时，非思考默认 `8192`，思考且档位 `Max` 默认 `131072`，其余思考默认 `65536`；最终取请求值或默认值与剩余上下文 `context_limit - prompt_tokens` 的较小者，再至少取 `1`。该方法返回数值，不改写 `R.inference_options.max_tokens`。

例如 `prompt_tokens=1000`、`context_limit=4096`、默认思考且未传 `max_output_tokens`：`convert` 的结果仍为 `None`，后续方法返回 `3096`；显式传 `4000` 能通过转换上限检查（`4000 ≤ 393216`），但后续会因合计 `5000` 超出上下文报错，而不是自动截到 `3096`。

## 8 从输出反查来源

[最终装配：convert.rs:837–852][assemble]。这里直接构造 `ConversationRequest`，`Conversation` 显式写入全部六个成员：`response_format` 来自 `text.format`；`response_options` 由 `tool_set.response_options` 填入 `namespace_tool_map` 与 `responses_echo`。

### 8.1 `R` 的六个根成员

| 输出路径 | Rust 类型 | 直接来源 |
| --- | --- | --- |
| `R.conversation` | `Conversation` | `messages` 来自 §4（含 `normalize_message_tools` 过滤）；`thinking_mode`、`reasoning_effort` 来自 §3；`tools`、`tool_choice` 来自 §5；`response_format` 来自 §6 |
| `R.inference_options` | `InferenceOptions` | `max_tokens`、`temperature`、`top_p`、`logprobs`、`top_logprobs` 来自 §7；`seed=None`；`output_constraint` 来自 §6 |
| `R.parsing_options` | `ParsingOptions` | 由思考、工具、文本格式、特殊 token 映射派生，见 §8.2 |
| `R.model_version` | `ModelVersion` | 输入 `model` 查配置表，见 §3.1 |
| `R.stream` | `bool` | 输入 `stream` 或 `false` |
| `R.response_options` | `ResponseOptions` | `include_usage=false`、`custom_tool_names`、`client_tool_search`、`namespace_tool_map=Some(...)`、`responses_echo=Some(...)`，见 §8.3 |

### 8.2 `R.parsing_options` 的六个成员

[构造：convert.rs:829–836][assemble] · [解析器定义与初始状态][parser]。

| 输出成员 | 来源 | 含义 |
| --- | --- | --- |
| `parse_tool_calls` | 最终 `tools` 非空且最终 `tool_choice != None` | 是否识别模型工具调用标记 |
| `starts_in_tool_calls` | 最终 `tool_choice == Required` | 解析从工具块内部开始；`required` 或成功点名客户端工具且思考关闭时为真，`auto` 与退化为 `Auto` 的情况为假 |
| `parse_json_output` | 仅 `response_format == JsonObject` 时为真 | `JsonSchema` 为假，见 §6.2 |
| `thinking_initial_stage` | `thinking_mode == true` 时 `Some(ReasoningStart)`，否则 `None` | Responses 没有前缀续写，永远从新推理开始，不出现 `ReasoningContinuation` / `ContentContinuation` |
| `stop_sequences` | 始终 `[]` | 结构没有停止序列字段，回退到 `ParsingOptions::default()` |
| `special_tokens` | `Arc::clone(&options.special_tokens)` | 共享调用方的特殊 token 映射；同一映射在第 5 步也用于取图片占位符 token |

### 8.3 `R.response_options` 的五个成员与 `ResponsesEcho`

[`ResponseOptions`][response-options] · [`ResponsesEcho` 定义：responses/response/schema.rs:65–107][echo-schema] · [`ResponsesRequest::echo`：convert.rs:868–897][echo]。

| 输出成员 | Responses 下的值 |
| --- | --- |
| `include_usage` | `false`（无 `stream_options` 字段，结构未提供用量选项） |
| `custom_tool_names` | 声明过 `custom: apply_patch` 时含 `"apply_patch"` 的 `HashSet`，否则为空 |
| `client_tool_search` | 顶层 `tools[]` 中存在 `{"type":"tool_search","execution":"client"}` 时为 `true`（即使模型是 V4 Pro 也会置真）；发现组内的 `tool_search` 不置位 |
| `namespace_tool_map` | 总是 `Some(HashMap)`；每个成功展开的命名空间工具把展开后的函数名映射到 `(namespace, local_name)`，无命名空间工具时是空表 |
| `responses_echo` | 总是 `Some(ResponsesEcho)`，保存请求的原始报告设置与原始工具声明，供 `ResponsesChunkGenerator` 回显到响应对象 |

`ResponsesEcho` 在 `convert` 开头（工具声明处理之前）通过 `self.echo()` 生成，字段取值如下：

| `echo` 字段 | 来源与规则 |
| --- | --- |
| `instructions` | 原始 `instructions`，含空串与 `null` |
| `max_output_tokens` | 原始 `max_output_tokens`，未传为 `None` |
| `reasoning` | 克隆原始 `reasoning`（缺省默认空对象）；若 `summary` 为 `None`，把 `generate_summary.take()` 赋给 `summary`；随后把 `generate_summary` 置 `None` |
| `temperature` | 请求原值，缺省 `1.0`；不是思考模式覆盖后的采样温度 |
| `text` | 克隆原始 `text`，缺省默认 `format=Text` |
| `tool_choice` | 克隆原始 `tool_choice`，缺省 `"auto"`；保留 `web_search` 点名等原样值 |
| `tools` | 原始顶层 `tools` 中除 `Unsupported` 外的全部声明，保持原顺序；被 `Drop` 或会在转换中拒绝的 `web_search`、`custom` 等仍按原始声明保留（拒绝时转换会失败） |
| `top_logprobs` | 请求原值，缺省 `0`；不是 `Option` |
| `top_p` | 请求原值，缺省 `1.0`；不是按模型重算后的采样 `top_p` |
| `user` | 原始 `user` |

`ConversionOptions` 是独立入参，不是请求里的同名对象。参与本路径的配置有：`model_versions_by_name`、`default_thinking_mode`、`reasoning_content_behavior`、`responses_web_search`（默认 `Drop`）、`thinking_max_tokens_upper_bound`、`non_thinking_max_tokens_upper_bound`、`special_tokens`。`messages_web_search` 属于 Messages 适配器，在这里不生效。

另外，[`ResponsesRequest::namespace_tool_map(&self, &options)`：convert.rs:899–933][ns-map-helper] 是独立公开方法：解析模型后，只保留顶层 `function` 与 `namespace` 声明（其余替换为 `Unsupported` 以免触发 `web_search` 拒绝或自定义工具错误），重新走 `from_declarations(..., input=None)` 并返回命名空间映射。它不处理输入项中的发现工具，失败时返回对应工具名错误。

## 9 完整请求前后对照

下例一次提供全部 13 个根字段，包含 `instructions`、`developer` 消息、消息内文本与图片块合并、`reasoning` 项、带 `namespace` 的 `function_call`、函数输出后的 `<image_resize_notice>` 消费、命名空间工具、严格标志为 `false` 的函数工具、被丢弃的 `web_search`、`tool_choice: "auto"`、`reasoning.effort` 与 `summary`、`text.format.json_object` 与 `verbosity`、`top_logprobs`、流式与 `user`。

### 9.1 输入：ResponsesRequest

```json
{
  "model": "DeepSeek-V4.1-Flash",
  "instructions": "请用 JSON 回复。",
  "input": [
    {
      "role": "developer",
      "content": [{"type": "input_text", "text": "补充规则。"}]
    },
    {
      "role": "user",
      "content": [
        {"type": "input_text", "text": "看图"},
        {
          "type": "input_image",
          "image_url": "https://example.com/map.png",
          "detail": "high"
        }
      ]
    },
    {
      "type": "reasoning",
      "content": [{"text": "先查编号。"}]
    },
    {
      "type": "function_call",
      "call_id": "c1",
      "name": "lookup",
      "namespace": "geo",
      "arguments": "{\"id\":1}"
    },
    {
      "type": "function_call_output",
      "call_id": "c1",
      "output": "杭州"
    },
    {
      "role": "developer",
      "content": [
        {
          "type": "input_text",
          "text": "<image_resize_notice>图片已缩放</image_resize_notice>"
        }
      ]
    },
    {
      "role": "user",
      "content": "只给城市名。"
    }
  ],
  "tools": [
    {
      "type": "namespace",
      "name": "geo",
      "description": "地理工具",
      "tools": [
        {
          "type": "function",
          "name": "lookup",
          "description": "按编号查城市",
          "parameters": {
            "type": "object",
            "properties": {"id": {"type": "integer"}}
          }
        }
      ]
    },
    {
      "type": "function",
      "name": "search",
      "description": "搜索",
      "parameters": {
        "type": "object",
        "properties": {"q": {"type": "string"}}
      },
      "strict": false
    },
    {"type": "web_search", "search_context_size": "low"}
  ],
  "tool_choice": "auto",
  "reasoning": {"effort": "ultra", "summary": "concise"},
  "text": {
    "format": {"type": "json_object"},
    "verbosity": "low"
  },
  "max_output_tokens": 1024,
  "temperature": 0.3,
  "top_p": 0.7,
  "top_logprobs": 2,
  "stream": true,
  "user": "u1"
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
        "tools": null
      },
      {
        "role": "User",
        "content": {"text": "看图\n\n<｜image｜>", "special_ranges": [[8, 21]]},
        "image_sources": [
          {
            "Url": {
              "url": "https://example.com/map.png",
              "detail": "High",
              "path": "input[1]"
            }
          }
        ]
      },
      {
        "role": "Assistant",
        "content": "",
        "reasoning_content": "先查编号。",
        "tool_calls": [
          {
            "id": "c1",
            "name": "geo::lookup",
            "arguments": "{\"id\":1}"
          }
        ],
        "prefix": false
      },
      {
        "role": "Tool",
        "content": {"text": "杭州", "special_ranges": []},
        "image_sources": [],
        "tool_call_id": "c1"
      },
      {
        "role": "System",
        "content": {
          "text": "<image_resize_notice>图片已缩放</image_resize_notice>",
          "special_ranges": []
        },
        "image_sources": [],
        "tools": null
      },
      {
        "role": "User",
        "content": {"text": "只给城市名。", "special_ranges": []},
        "image_sources": []
      }
    ],
    "thinking_mode": true,
    "tools": [
      {
        "name": "geo::lookup",
        "description": "地理工具\n按编号查城市",
        "parameters": {
          "type": "object",
          "properties": {"id": {"type": "integer"}}
        },
        "strict": null,
        "defer_loading": false
      },
      {
        "name": "search",
        "description": "搜索",
        "parameters": {
          "type": "object",
          "properties": {"q": {"type": "string"}}
        },
        "strict": false,
        "defer_loading": false
      }
    ],
    "tool_choice": "Auto",
    "reasoning_effort": "Max",
    "response_format": "JsonObject"
  },
  "inference_options": {
    "max_tokens": 1024,
    "temperature": 1.0,
    "top_p": 0.95,
    "logprobs": true,
    "top_logprobs": 2,
    "seed": null,
    "output_constraint": {
      "ToolCalls": {
        "tools": [
          {
            "name": "geo::lookup",
            "description": "地理工具\n按编号查城市",
            "parameters": {
              "type": "object",
              "properties": {"id": {"type": "integer"}}
            },
            "strict": null,
            "defer_loading": false
          },
          {
            "name": "search",
            "description": "搜索",
            "parameters": {
              "type": "object",
              "properties": {"q": {"type": "string"}}
            },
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
    "stop_sequences": [],
    "special_tokens": "DefaultSpecialTokens"
  },
  "model_version": "DeepseekV41Flash",
  "stream": true,
  "response_options": {
    "include_usage": false,
    "custom_tool_names": [],
    "client_tool_search": false,
    "namespace_tool_map": {"geo::lookup": ["geo", "lookup"]},
    "responses_echo": {
      "instructions": "请用 JSON 回复。",
      "max_output_tokens": 1024,
      "reasoning": {
        "effort": "ultra",
        "summary": "concise",
        "generate_summary": null
      },
      "temperature": 0.3,
      "text": {
        "format": {"type": "json_object"},
        "verbosity": "low"
      },
      "tool_choice": "auto",
      "tools": [
        {
          "type": "namespace",
          "name": "geo",
          "description": "地理工具",
          "tools": [
            {
              "type": "function",
              "name": "lookup",
              "description": "按编号查城市",
              "parameters": {
                "type": "object",
                "properties": {"id": {"type": "integer"}}
              },
              "strict": null
            }
          ]
        },
        {
          "type": "function",
          "name": "search",
          "description": "搜索",
          "parameters": {
            "type": "object",
            "properties": {"q": {"type": "string"}}
          },
          "strict": false
        },
        {
          "type": "web_search",
          "search_context_size": "low",
          "user_location": null
        }
      ],
      "top_logprobs": 2,
      "top_p": 0.7,
      "user": "u1"
    }
  }
}
```

### 9.3 逐项核对变化

1. `instructions` 非空，先插入一条 `System`，正文 `"请用 JSON 回复。"`，`tools=null`，并且它同时满足 `json_object` 对 `json` 关键词的要求（ASCII 不区分大小写）。
2. `input[0]` 是 V4.1 的 `developer` 消息：转 `System`，正文 `"补充规则。"`；V4 Pro 下它会转成普通 `User`（不包 `<system-reminder>`）。`system` 角色消息在两种模型下都保持 `System`。
3. `input[1]` 的文本块与图片块**合并为一条 `User`**：内容 `"看图\n\n<｜image｜>"`（`"看图"` 6 字节 + `\n\n` 2 字节 + `<｜image｜>` 13 字节），特殊区间 `[8,21)`；`detail` 显式 `high` 得到 `High`；图片 `path` 用输入项路径 `input[1]`，而不是块路径 `input[1].content[1]`。
4. `input[2]` 的 `reasoning` 项先创建一条空正文 `Assistant`，`reasoning_content="先查编号。"`。`input[3]` 的 `function_call` 加入调用组；`input[4]` 的输出使组完成，调用落盘时并入上一步的空助手消息：名称按注册命名空间解析为 `geo::lookup`，`arguments` 原样保留 `"{\"id\":1}"`；`tool_calls` 带 `c1`，`prefix=false`。
5. 调用组完成时依次产出：`Assistant`（工具调用）、其后的 `Tool`（正文 `"杭州"`、`tool_call_id="c1"`）。`input[5]` 的 `developer` 消息是数组仅一个 `input_text` 且被 `<image_resize_notice>` 包裹，被 V4.1 消费，作为 `System` 紧跟在该 `Tool` 之后，不再按普通消息转换；V4 Pro 下不会被消费，会按 `developer` 转 `User` 并出现在 `input[6]` 之前。
6. `input[6]` 的字符串消息生成最后一条 `User`，正文 `"只给城市名。"`。
7. `tools` 中：`namespace` 展开出 `geo::lookup`，V4.1 的描述变成 `"地理工具\n按编号查城市"`；`search` 的 `strict: false` 原样进入 `ToolDefinition`，两者 `defer_loading=false`；`web_search` 在默认 `responses_web_search=Drop` 下被丢弃。最终 `tools` 只剩两个，`tool_choice: "auto"` 得到 `Auto`。全部工具都非严格（一个 `null`、一个 `false`），因此尽管 `response_format` 是 `JsonObject`，`output_constraint` 仍然是 `ToolCalls { tools: 全部最终工具, required: false }`，不报错；`response_format` 保持 `JsonObject`，`parse_json_output=true`。
8. `reasoning.effort: "ultra"` 开启思考且档位为 `Max`（覆盖默认的 `High`）；`summary: "concise"` 只进入回显；`temperature` 从 `0.3` 被覆盖为 `1.0`；V4.1 思考时 `top_p` 从 `0.7` 抬到 `0.95`。`top_logprobs: 2` 使 `logprobs=true`、`top_logprobs=2`。`max_output_tokens: 1024` 在 `[1, 393216]` 内原样保留。`verbosity: "low"` 与 `user: "u1"` 不参与转换；`user` 只进入回显。`stream: true` 留在根层。
9. `response_options.namespace_tool_map` 为 `{"geo::lookup": ["geo", "lookup"]}`；`responses_echo` 保留请求原始值：`temperature=0.3`、`top_p=0.7`（不是覆盖后的 `1.0`/`0.95`），`tools` 是原始三条声明（**包含已被丢弃的 `web_search`**），`reasoning` 保留 `summary` 且 `generate_summary` 为 `None`。
10. `parsing_options`：`parse_tool_calls=true`（最终工具非空且 `tool_choice=Auto`）、`starts_in_tool_calls=false`、`parse_json_output=true`（`JsonObject`）、`thinking_initial_stage="ReasoningStart"`、`stop_sequences=[]`（结构没有该字段）。

## 10 容易混淆的输入

以下均以 §1.1 的最小请求为底，只替换或补充表中字段。每行独立，未指定的配置沿用默认值（默认开启思考、`responses_web_search = Drop`、`reasoning_content_behavior = FillEmpty`）。

| 改动 | 结果 | 原因 |
| --- | --- | --- |
| `"input": []` | 转换失败：`Input items array must not be empty` | 输入项数组要求非空 |
| 省略 `input` 与 `instructions` | 转换失败：`Either input or instructions must be provided` | 两者都没有可用消息 |
| 省略 `input`，`"instructions": ""` | 转换失败：同上 | 空 `instructions` 被忽略，不生成 `System` |
| 省略 `input`，`"instructions": "规则"` | 成功：仅一条 `System` `"规则"` | 非空 `instructions` 单独满足要求 |
| `"input": ""` | 成功：一条空正文 `User` | 字符串形态允许空串，与 `instructions` 不同 |
| `"input": {"role":"user","content":"hi"}` | 反序列化失败：`input should be a string or a list of input items` | `input` 非空时只能是字符串或数组 |
| `"input": [{"content":"hi"}]` | 反序列化失败：`invalid input item` | 对象既没有 `type` 也没有 `role` |
| `"input": [{"type":"unknown_item"}]` | 成功，无消息；即使前面有未回答工具调用也不报错 | `Unsupported` 输入项直接跳过，不做 pending 检查 |
| `"input": [{"type":"web_search_call"}]` | 成功，无消息；`responses_web_search="reject"` 下仍被丢弃 | 历史 `web_search_call` 始终丢弃；但若此前有未回答调用则报 `No tool output found...` |
| `{"type":"message","role":"developer","content":"规则"}` | V4.1：`System` `"规则"`；V4 Pro：普通 `User` `"规则"` | `developer` 角色按模型转换，V4 Pro 不包 `<system-reminder>` |
| `{"type":"message","role":"system","content":"规则"}` | 两种模型都是 `System` `"规则"` | `system` 角色不按模型降级 |
| `[reasoning, assistant("x")]`，reasoning 文本 `"r"` | 一条 `Assistant { content:"x", reasoning_content:"r" }` | reasoning 先建空正文助手，后续 assistant 消息合并正文 |
| `[assistant("x"), reasoning("r")]` | 两条 `Assistant`：第一条正文 `"x"`、无推理；第二条空正文、推理 `"r"` | reasoning 只并入最后一条空正文助手，不并入已有正文助手 |
| `[assistant("a"), assistant("b")]` | 一条 `Assistant`，`content="a\n\nb"` | 相邻助手消息在最后一条为无工具调用助手时用 `\n\n` 合并 |
| `{"type":"reasoning","content":[]}` 或省略 `content` | 不产生消息 | 拼接文本为空直接返回；但若有未回答调用仍先报 pending 错误 |
| `reasoning.content: [{"text":""},{"text":""}]` | 生成空正文 `Assistant`，`reasoning_content="\n"` | 两项用 `\n` 拼接得到非空串 `"\n"` |
| `reasoning.encrypted_content: 123` | 反序列化失败 | 字段类型是 `Option<String>`；字符串则可反序列化但被丢弃 |
| `"reasoning": {"effort":"none"}` | `thinking_mode=false`、`reasoning_effort=null` | `none` 即使默认开启思考也会关闭 |
| 无 `reasoning` | `thinking_mode=true`、`reasoning_effort=High` | 回退到 `default_thinking_mode=true` |
| `"text": {"format":{"type":"json_object"}}` 且所有消息内容都没有 `json` | 转换失败：`Response input messages must contain the word 'json' in some form to use 'text.format' of type 'json_object'.` | `contains_json_instruction` 只检查消息正文；`instructions` 或工具输出含 `json` 也算 |
| `{"type":"json_schema","name":"s","schema":{"type":"object","properties":{"a":{"type":"string"}}},"strict":true}` | `conversation.response_format` 保留原 Schema；`output_constraint` 用补全 `required:["a"]`、`additionalProperties:false` 的规范化 Schema；`parse_json_output=false` | 严格规范化只用于约束；`parse_json_output` 只对 `json_object` 为真 |
| `"max_output_tokens": 500000` | 转换失败：`Invalid max_tokens value...` | Responses 不截断，直接按 `[1, 393216]` 检查 |
| `"max_output_tokens": 0` | 转换失败：同上 | 下限为 1 |
| `"temperature": 3.0` | 转换失败 | 即使思考会覆盖为 `1.0`，也先按原值检查 `[0, 2]` |
| `"top_logprobs": 21` | 转换失败：`Invalid top_logprobs value, the valid range of top_logprobs is [0, 20].` | u8 允许反序列化通过，转换检查上限 |
| `"top_logprobs": 0` | `logprobs=true`、`top_logprobs=0` | 只要 `Some(0)` 就派生 `logprobs=true` |
| `"stop_sequences": ["END"]` | 忽略该键，`parsing_options.stop_sequences=[]` | Responses 结构没有停止序列字段，未知顶层键忽略 |
| `"thinking": {"type":"disabled"}` | 忽略该键，仍按默认开启思考 | 顶层 `thinking` 不是 Responses 字段，思考只由 `reasoning.effort` 决定 |
| `tools: [{"name":"lookup","parameters":{"type":"object"}}]` | 反序列化失败：`missing field \`type\`` | Responses 每个工具必须带 `type`，与 Messages 的客户端工具相反 |
| `tools: [{"type":"file_search"}]` | 忽略该工具，不报错 | 未知 `type` 落入 `ResponsesTool::Unsupported` |
| `tools: [{"type":"web_search"}]`，默认配置 | 丢弃，不报错，`tools=[]`、`tool_choice=Auto` | `responses_web_search` 默认 `Drop`；设为 `Reject` 才报 `Server tools are not supported` |
| `tools: [{"type":"custom","name":"shell"}]` | 转换失败：`Unsupported custom tool: 'shell'. Only 'apply_patch' is supported.` | 自定义工具只支持 `apply_patch` |
| `namespace` 内含 `{"type":"custom","name":"x"}` | 转换失败：`Currently custom tools are not allowed inside a namespace...` | 命名空间内部不允许自定义工具 |
| 顶层声明函数 `geo__lookup`，同时命名空间 `geo` 内有 `lookup`（V4 Pro） | 顶层保留 `geo__lookup`；命名空间展开名被占用，变成 `geo__lookup_1` | `unique_name` 在冲突时依次尝试 `_1`、`_2`…；V4.1 展开为 `geo::lookup`，不与合法顶层函数名冲突 |
| 一个 `strict:true` 工具与一个 `strict:false` 或未写 `strict` 的工具同时存在，且 `tool_choice` 非 `none` | 转换失败：`Cannot use strict tool with non-strict tool in the same request` | `None` 和 `Some(false)` 都算非严格，只要有一个 `Some(true)` 就触发混用检查 |
| 全部工具 `strict:true`，同时写 `text.format=json_object` 或 `json_schema` | 转换失败：`response_format should not be used with tools` | 严格工具自动产生约束，不能与显式输出格式同时指定；`text` 格式时允许 |
| `strict:true` 的函数工具省略 `parameters` | 参数变成默认空对象 Schema `{"type":"object","properties":{},"additionalProperties":false,"required":[]}` | 顶层空对象在严格工具参数中允许 |
| `strict:true` 的 Schema 含嵌套无属性对象 `{"type":"object"}` | 转换失败：`An object with no properties is not allowed.` | 仅顶层允许空对象；嵌套对象必须声明属性 |
| `"tool_choice": "required"`，但没有客户端工具（无 `tools`，或只有被 `Drop` 的 `web_search`） | `tool_choice=Auto`、`tools=[]`，不报错 | `client_tools` 为空时在思考检查之前短路 |
| 声明 `lookup` 客户端工具，`"tool_choice":"required"`，思考开启 | 转换失败：`Thinking mode does not support this tool_choice` | 强制调用或点名在思考模式不允许 |
| 同上，但 `"reasoning":{"effort":"none"}` 关闭思考 | `Required`、`starts_in_tool_calls=true` | 关闭思考后允许强制调用 |
| 声明 `lookup` 与 `search`，`"tool_choice":{"type":"function","name":"lookup"}`，思考关闭 | 只保留 `lookup`，`tool_choice=Required`；`lookup` 缺推理内容时受 `Reject` 检查影响 | 点名筛选只保留该定义，并将其映射为强制调用 |
| `"tool_choice":{"type":"web_search"}`，默认 `Drop`，且还有客户端工具 | 该选择被丢弃为未指定，客户端工具保留，`tool_choice=Auto` | 丢弃服务器工具选择后回退到 `Auto`；`Reject` 则报错 |
| `"tool_choice":"none"`，但工具名重复或参数 Schema 非法 | 成功：`tools=[]`、`tool_choice=None` | `convert_tools` 在 `none` 分支提前返回，跳过重名与 Schema 检查；但 `from_declarations` 的名称/自定义/`web_search=Reject` 错误仍会先报 |
| `function_call` 的 `arguments` 为 `"not json"` | 正常保留为 `ToolCall.arguments` | 参数是纯字符串，不做 JSON 解析或重排 |
| `custom_tool_call` 的 `input` 为 `"abc"` | `arguments` 变成 `{"input":"abc"}` | 生成紧凑 JSON 包装 |
| 先 `function_call` 后再次使用同一 `call_id`（即使前一个已有输出） | 转换失败：`Duplicate 'call_id': c1.` | `resolved_call_ids` 在整个请求内保留 |
| 先 `function_call c1`，再 `function_call_output c1`，再 `function_call_output c1` | 第二次输出报 `Duplicate tool output for call_id: c1.` | 输出重复回答同一调用 |
| `function_call_output` 的 `call_id` 指向不存在的调用 | 转换失败：`No tool call found for tool output with call_id x.` | `mark_call_resolved` 要求落在 `pending_call_ids` |
| 先 `function_call c1`，后直接跟一个 `message` | 转换失败：`No tool output found for tool call c1.` | 消息项要求此前所有调用都有输出 |
| `function_call_output` 省略 `call_id`（`call_id` 为 `null`） | 允许生成 `Tool { tool_call_id: null }`，但仅当此前没有未回答调用 | 无 ID 输出不回答任何调用；有未回答调用时先报 `No tool output found...` |
| `function_call_output` 的 `output` 含非法 data URL 图片，同时 `call_id` 也不存在 | 先报图片错误（如 `input[i]: Unsupported image_url format`），而不是 `No tool call found...` | 输出内容转换与 data URL 校验在 `mark_call_resolved` 之前 |
| `input_image` 同时有 `image_url` 和 `file_id`（V4.1） | 转换失败：`input[i].content[j]: input_image cannot have both image_url and file_id` | V4.1 校验来源字段；V4 Pro 直接生成 `[Unsupported Image]`，不检查 |
| `input_image` 只有 `file_id`（V4.1） | 转换失败：`...file_id is not supported. Pass the image as a base64 data url instead.` | 本库不提供文件服务 |
| `input_image` 的 `image_url` 为 `""` 且无 `file_id`（V4.1） | 转换失败：`...input_image must have image_url or file_id` | 空串被视作没有 `image_url` |
| assistant 消息块含 `input_image`（V4.1） | 转换失败：`input[i]: Image in assistant message is unsupported` | 助手消息不允许图片；V4 Pro 变成 `[Unsupported Image]` 文本 |
| `{"type":"input_file","file_id":"f1"}` | 转纯文本 `[Unsupported Document]`，不报错 | 所有字段忽略，不访问文件服务 |
| `tool_search_call` / `tool_search_output` 出现在 V4 Pro 请求中 | 静默忽略，不配对、不报错，也不把其 `tools` 加入最终工具 | V4 Pro 不支持会话中系统消息与动态工具发现 |
| V4.1 `tool_search_output.tools` 声明了一个 `weather` 函数 | `weather` 进入全局 `client_tools`，接受判重和 Schema 校验，最终 `conversation.tools` 中带 `defer_loading=true`，并在对应工具输出后生成声明 `System` | 发现工具同时参与全局工具集合与声明消息 |
| V4.1 发现工具 `weather`，但 `tool_choice` 点名了另一个工具 `lookup` | 最终工具只剩 `lookup`；声明 `System` 的工具过滤为空且正文为空，整条被删除；`weather` 仍接受了 Schema 校验 | `normalize_message_tools` 按最终工具过滤并删除空正文空工具的 `System`；所有工具在点名筛选前先校验 |
| V4.1 `tool_search_output` 后紧跟 `developer` 消息，但 `content` 是字符串而非数组 | 不会被当作缩放提示消费，按普通 `developer` 转 `System` | 识别要求 `content` 是仅含一个 `input_text` 的数组且标签精确匹配 |
| V4.1 `function_call_output` 后紧跟带 `<image_resize_notice>...</image_resize_notice>` 的 `developer` 消息 | 消息被消费，作为 `System` 紧跟在该 `Tool` 之后；不再走普通消息分支 | `take_tool_output_messages` 窥视并消费下一项；V4 Pro 不消费，按普通 `developer` 转 `User` |

[schema]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/responses/request/schema.rs#L17-L35
[input-schema]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/responses/request/schema.rs#L37-L97
[message-schema]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/responses/request/schema.rs#L75-L112
[reasoning-item]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/responses/request/schema.rs#L164-L177
[reasoning-schema]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/responses/request/schema.rs#L213-L233
[text-schema]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/responses/request/schema.rs#L235-L268
[tools-schema]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/responses/request/schema.rs#L270-L342
[tool-choice-schema]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/responses/request/schema.rs#L344-L383
[convert-entry]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/responses/request/convert.rs#L731-L866
[assemble]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/responses/request/convert.rs#L837-L852
[content-convert]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/responses/request/convert.rs#L72-L149
[image-push]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/responses/request/convert.rs#L48-L70
[image-source]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/responses/request/convert.rs#L178-L201
[call-id]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/responses/request/convert.rs#L203-L267
[tool-group]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/responses/request/convert.rs#L269-L331
[tool-output-messages]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/responses/request/convert.rs#L365-L416
[push-message]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/responses/request/convert.rs#L418-L490
[push-reasoning]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/responses/request/convert.rs#L492-L527
[transform-input]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/responses/request/convert.rs#L546-L729
[tool-search-output]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/responses/request/convert.rs#L151-L176
[echo]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/responses/request/convert.rs#L868-L897
[ns-map-helper]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/responses/request/convert.rs#L899-L933
[text-format]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/responses/request/convert.rs#L936-L969
[from-declarations]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/responses/request/tools.rs#L42-L201
[toolset-convert]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/responses/request/tools.rs#L217-L321
[names]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/responses/request/tools.rs#L222-L366
[apply-patch]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/responses/request/tools.rs#L368-L420
[request]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/request/mod.rs#L20-L153
[constraint-api]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/request/mod.rs#L57-L126
[response-options]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/request/mod.rs#L128-L136
[max-tokens]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/request/mod.rs#L181-L235
[errors]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/request/mod.rs#L260-L292
[status]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/error_response.rs#L33-L42
[server]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/server-rs/src/main.rs#L55-L70
[aliases]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/server-rs/src/lib.rs#L61-L68
[client-tools]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/client_tools.rs#L63-L105
[normalize-message-tools]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/client_tools.rs#L109-L133
[name-check]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/validation.rs#L128-L153
[normalize-tool-params]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/validation.rs#L200-L240
[sampling]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/validation.rs#L29-L126
[output-constraint]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/output_constraint.rs#L28-L60
[image]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/image.rs#L23-L124
[multimodal]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe-core/src/multimodal/mod.rs#L100-L161
[special]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe-core/src/special_tokens.rs#L53-L80
[reasoning-mode]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/reasoning.rs#L51-L78
[reasoning-content]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/reasoning_content.rs#L31-L82
[parser]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/stream/output_parser.rs#L10-L129
[json-schema]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/json_schema.rs#L149-L287
[model-config]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/request/options.rs#L52-L93
[lookup]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/request/options.rs#L205-L228
[top-p]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/request/options.rs#L79-L93
[upper-bound]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/request/options.rs#L230-L240
[input-message]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe-core/src/messages.rs#L5-L56
[tools-core]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe-core/src/tools.rs#L3-L37
[echo-schema]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/openai/responses/response/schema.rs#L65-L107
[empty-thinking]: https://github.com/ZenOfAutumn/deepseek-recipe/blob/935817c66f5d6e64838f419692545f06787e485f/deepseek-recipe/src/protocol/tool_call_id.rs#L37-L45

