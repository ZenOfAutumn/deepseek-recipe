# OutputParser 状态机转移

`OutputParser`（`deepseek-recipe/src/stream/output_parser.rs`）是一个按字节推进的增量状态机：

- `Stage`：当前所处的上下文阶段（答案、JSON、工具调用、思考、已结束等）；
- `State`：某个 `Stage` 下的完整状态，包含该阶段按优先级注册的匹配分支 `MatchBranches`、未匹配字节的默认动作 `action_on_unmatched`，以及尚未归属的缓冲字节数 `buffered_len`；
- 每个分支由匹配模式（`MatchPattern`）、命中的动作（`action_on_matched`）和下一阶段（`next_stage`）组成，匹配命中后按 `next_stage` 重建 `State`；
- 标记由普通片段（`Segment::Plain`）与特殊 token 片段（`Segment::Special`）组成，匹配时结合 `ChunkKind`（`Text` / `PlainTokens` / `SpecialToken`）判定是否匹配。

下文用 Mermaid 图表示状态转移，并附逐阶段明细表。

## 1. 初始状态选择

`OutputParser::new` 根据 `ParsingOptions` 选择初始 `Stage`，优先级：`starts_in_tool_calls` > `thinking_initial_stage` > 默认。

```mermaid
flowchart TD
    Start(["ParsingOptions"]) --> Q1{"starts_in_tool_calls?"}
    Q1 -->|"true"| TC["ToolCalls"]
    Q1 -->|"false"| Q2{"thinking_initial_stage?"}
    Q2 -->|"Some(ReasoningStart)"| R1["Reasoning<br/>strips_leading_newlines = true"]
    Q2 -->|"Some(ReasoningContinuation)"| R2["Reasoning<br/>strips_leading_newlines = false"]
    Q2 -->|"Some(ContentContinuation)"| C2["Content<br/>strips_leading_newlines = false"]
    Q2 -->|"None"| C1["Content<br/>strips_leading_newlines = true"]
```

## 2. 主状态机转移图

节点为 `Stage`，边标签为触发转移的匹配条件（具体命中动作与默认动作见第 3 节明细表）。为便于阅读，拆分为顶层阶段转移与工具调用内部子状态机两张图。

### 2.1 顶层阶段转移

```mermaid
%%{init: {"themeVariables": {"fontSize": "16px"}, "flowchart": {"nodeSpacing": 25, "rankSpacing": 35, "padding": 6, "curve": "linear"}}}%%
flowchart TD
    Content["Content<br/>答案内容"]
    Reasoning["Reasoning<br/>思考内容"]
    Json["Json<br/>JSON 内容"]
    AfterJson["AfterJson<br/>JSON 围栏之后"]
    ToolCalls["ToolCalls<br/>工具调用块"]
    Finished["Finished<br/>已结束"]

    Content -->|"JSON 围栏 / 裸 JSON（需 parse_json_output）"| Json
    Content -->|"DSML 开启（需 parse_tool_calls）"| ToolCalls
    Content -->|"停用词（未开启 JSON 识别）"| Finished
    Content -->|"ThinkingEnd 或 开头换行"| Content

    Reasoning -->|"DSML 开启（需 parse_tool_calls）"| ToolCalls
    Reasoning -->|"换行* + ThinkingEnd"| Content
    Reasoning -->|"开头换行"| Reasoning

    Json -->|"停用词"| Finished
    Json -->|"结束围栏"| AfterJson

    AfterJson -->|"DSML 开启（需 parse_tool_calls）"| ToolCalls

    ToolCalls -->|"DSML 块结束"| Finished

    Finished -->|"任意后续字节"| Finished
```

### 2.2 工具调用内部子状态机

```mermaid
%%{init: {"themeVariables": {"fontSize": "16px"}, "flowchart": {"nodeSpacing": 25, "rankSpacing": 35, "padding": 6, "curve": "linear"}}}%%
flowchart TD
    ToolCalls["ToolCalls"]
    ToolName["ToolName<br/>工具名"]
    ArgsFirst["ToolCallArguments<br/>first = true"]
    ArgsRest["ToolCallArguments<br/>first = false"]
    ArgName["ToolCallArgumentName<br/>参数名"]
    ArgAttr["ToolCallArgumentStringAttribute<br/>string 属性"]
    ArgValueStr["ToolCallArgumentValue<br/>is_string_value = true"]
    ArgValueRaw["ToolCallArgumentValue<br/>is_string_value = false"]

    ToolCalls -->|"invoke name 标记"| ToolName
    ToolName -->|"双引号"| ArgsFirst
    ArgsFirst -->|"parameter name="| ArgName
    ArgsFirst -->|"DSML 关闭"| ToolCalls
    ArgsRest -->|"parameter name="| ArgName
    ArgsRest -->|"DSML 关闭"| ToolCalls

    ArgName -->|"空格"| ArgAttr
    ArgAttr -->|"string=true 结尾"| ArgValueStr
    ArgAttr -->|"string=false 结尾"| ArgValueRaw
    ArgValueStr -->|"DSML 关闭"| ArgsRest
    ArgValueRaw -->|"DSML 关闭"| ArgsRest
```

## 3. 各阶段转移明细

以下按注册顺序（即匹配优先级）列出每个阶段的分支；最后一行是未命中任何分支时的默认动作。

### Content { strips_leading_newlines }

| 顺序 | 匹配条件 | 命中动作 | 下一阶段 |
| --- | --- | --- | --- |
| 1 | `parse_json_output = true` 时：```` ```json\n ```` 或 ```` ```\n ```` | `Skip` | `Json` |
| 2 | `parse_json_output = true` 时：`{` 或 `[` | `Label("{")` / `Label("[")` | `Json` |
| 3 | `parse_json_output = false` 时：每个停用词 | `StopSequence` | `Finished` |
| 4 | `parse_tool_calls = true` 时：任意数量换行 + `<｜DSML｜`（DSML 特定 token） | `Skip` | `ToolCalls` |
| 5 | `strips_leading_newlines = true` 且阶段首字节为换行 | `Skip` | `Content { strips_leading_newlines: true }` |
| 6 | ThinkingEnd 特殊 token（如 `</think>`） | `SkipInvalid { kind: ExtraEndOfThinking }` | `Content { strips_leading_newlines: false }` |
| 默认 | 其他字节 | `parse_json_output ? ToSpace : Content` | 留在 `Content` |

> 第 1–2 条与第 3 条互斥：开启 JSON 识别时不再注册停用词分支。

### Json

| 顺序 | 匹配条件 | 命中动作 | 下一阶段 |
| --- | --- | --- | --- |
| 1 | 每个停用词 | `StopSequence` | `Finished` |
| 2 | 结束围栏（换行 + 三个反引号） | `Skip` | `AfterJson` |
| 默认 | 其他字节 | `Content` | 留在 `Json` |

### AfterJson

| 顺序 | 匹配条件 | 命中动作 | 下一阶段 |
| --- | --- | --- | --- |
| 1 | `parse_tool_calls = true` 时：任意数量换行 + `<｜DSML｜` | `Skip` | `ToolCalls` |
| 默认 | 其他字节 | `ToSpace` | 留在 `AfterJson` |

### ToolCalls

| 顺序 | 匹配条件 | 命中动作 | 下一阶段 |
| --- | --- | --- | --- |
| 1 | `invoke name="` | `ToolCallBegin` | `ToolName` |
| 2 | `</｜DSML｜tool_calls>` 或 `</｜DSML｜ calls>` | `Skip` | `Finished` |
| 默认 | 其他字节 | `Skip` | 留在 `ToolCalls` |

### ToolName

| 顺序 | 匹配条件 | 命中动作 | 下一阶段 |
| --- | --- | --- | --- |
| 1 | `"`（结束引号） | `ToolNameEnd` | `ToolCallArguments { is_first_argument: true }` |
| 默认 | 其他字节 | `ToolName` | 留在 `ToolName` |

### ToolCallArguments { is_first_argument }

| 顺序 | 匹配条件 | 命中动作 | 下一阶段 |
| --- | --- | --- | --- |
| 1 | `parameter name=` | `LabelToolCallArguments(ObjectOpen)`（首个参数）或 `LabelToolCallArguments(ArgumentSeparator)` | `ToolCallArgumentName` |
| 2 | `</｜DSML｜`（DSML 关闭标记） | `ToolCallArgumentsEnd("{}")`（首个参数）或 `ToolCallArgumentsEnd("}")` | `ToolCalls` |
| 默认 | 其他字节 | `Skip` | 留在 `ToolCallArguments` |

### ToolCallArgumentName

| 顺序 | 匹配条件 | 命中动作 | 下一阶段 |
| --- | --- | --- | --- |
| 1 | 空格 | `LabelToolCallArguments(KeyValueSeparator)` | `ToolCallArgumentStringAttribute` |
| 默认 | 其他字节 | `ToolCallArgumentsText { is_string_value: false }` | 留在 `ToolCallArgumentName` |

### ToolCallArgumentStringAttribute

| 顺序 | 匹配条件 | 命中动作 | 下一阶段 |
| --- | --- | --- | --- |
| 1 | `true">` | `LabelToolCallArguments(StringOpen)` | `ToolCallArgumentValue { is_string_value: true }` |
| 2 | `false">` | `Skip` | `ToolCallArgumentValue { is_string_value: false }` |
| 默认 | 其他字节 | `Skip` | 留在 `ToolCallArgumentStringAttribute` |

### ToolCallArgumentValue { is_string_value }

| 顺序 | 匹配条件 | 命中动作 | 下一阶段 |
| --- | --- | --- | --- |
| 1 | `</｜DSML｜`（DSML 关闭标记） | `is_string_value` 时 `LabelToolCallArguments(StringClose)`，否则 `Skip` | `ToolCallArguments { is_first_argument: false }` |
| 默认 | 其他字节 | `ToolCallArgumentsText { is_string_value }` | 留在 `ToolCallArgumentValue` |

### Reasoning { strips_leading_newlines }

| 顺序 | 匹配条件 | 命中动作 | 下一阶段 |
| --- | --- | --- | --- |
| 1 | `parse_tool_calls = true` 时：任意数量换行 + `<｜DSML｜` | `Skip` | `ToolCalls` |
| 2 | `strips_leading_newlines = true` 且阶段首字节为换行 | `Skip` | `Reasoning { strips_leading_newlines }` |
| 3 | 任意数量换行 + ThinkingEnd 特殊 token | `Skip` | `Content { strips_leading_newlines: true }` |
| 默认 | 其他字节 | `Reasoning` | 留在 `Reasoning` |

### Finished

| 顺序 | 匹配条件 | 命中动作 | 下一阶段 |
| --- | --- | --- | --- |
| 默认 | 任何字节 | `SkipInvalid { kind: ContentAfterFinished }` | 留在 `Finished` |

## 4. 单次 `feed` 的处理流程

```mermaid
flowchart TD
    B["新字节到达"] --> Buf["buffered_len += 1"]
    Buf --> Loop["按注册顺序推进各分支的 KMP 匹配"]
    Loop --> M{"某分支完整匹配?"}
    M -->|"是"| Pre{"matching_len < buffered_len?"}
    Pre -->|"是"| OutPre["匹配前的字节按 action_on_unmatched 产出"]
    Pre -->|"否"| NoPre["不产出"]
    OutPre --> OutMatch["匹配到的字节按 action_on_matched 产出"]
    NoPre --> OutMatch
    OutMatch --> Next["按 next_stage 调用 State::new 重建状态"]
    Next --> More["处理下一个字节"]
    M -->|"否"| More
    More --> Done["本 chunk 所有字节处理完"]
    Done --> Keep["仅保留所有分支中最长 KMP 匹配前缀长度"]
    Keep --> OutRest["其余缓冲字节按 action_on_unmatched 产出"]
```

- `feed` 把未完成匹配的标记前缀保留在 `buffered_len` 中，等待后续 chunk 继续匹配；
- `finish` 在输入结束时把剩余 `buffered_len` 字节按当前阶段的 `action_on_unmatched` 一次性产出；
- 标记中的特殊 token 片段（`Segment::Special`）只匹配 `ChunkKind::SpecialToken` 的字节，普通 token 拼出的同名文本（`ChunkKind::PlainTokens`）不会触发标记；`ChunkKind::Text` 没有 token 边界，忽略该标志，仅按字面匹配。

