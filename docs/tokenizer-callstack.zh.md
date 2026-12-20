# Tokenizer 调用栈与函数职责

[使用 tokenizer](tokenizer.zh.md) | [流式响应](streaming.zh.md) | [开发指南](development.md)

本文按「准备 → 编码 → 解码」三个阶段，梳理 tokenizer 相关函数从公开 API 到 `tokenizers` crate 的完整调用栈，并说明每个函数的作用。使用方式与参数含义见[使用 tokenizer](tokenizer.zh.md)，这里只讲调用关系和实现细节。

涉及三个 crate：

| 层 | crate | 目录 | 职责 |
| --- | --- | --- | --- |
| 协议与推理流 | `deepseek-recipe` | `deepseek-recipe/src/stream/` | 把后端 token IDs 解码成文本，解析成协议响应 |
| prompt 渲染与编码 | `deepseek-recipe-encoding` | `deepseek-recipe-encoding/src/` | 渲染 prompt、切分 special token、编码为 token IDs |
| 公共类型 | `deepseek-recipe-core` | `deepseek-recipe-core/src/` | `Prompt`、`SpecialToken`、`Conversation` 等类型 |

## 1. 总览

```
编码（请求方向）
  DeepseekV41Encoding::new()
      └─ EncodingComponents::new()
  .with_tokenizer(PromptTokenizer::new(&tokenizer))
  .encode(&conversation)
      ├─ render_conversation()        → RenderedPrompt { prompt, special_ranges, image_sources }
      └─ EncodingComponents::encode() → TokenizerEncoder::encode_ids()
             ├─ Tokenizer::encode_batch_fast()   （plain text 区域）
             └─ PromptTokenizer::special_token_id()（显式 special token）

解码（响应方向）
  StreamProcessor::with_tokenizer(tokenizer)
      └─ StreamDecoder::new()
  into_protocol_stream(inference).next()
      ├─ StreamDecoder::decode_incrementally()
      │     ├─ StreamTokenizer::is_special_token()
      │     ├─ StreamDecoder::push_id()
      │     ├─ StreamDecoder::flush()
      │     │     └─ StreamTokenizer::decode_ids() → Tokenizer::decode()
      │     └─ create_logprobs() → StreamTokenizer::id_to_token()
      └─ finish: StreamTokenizer::count_tokens() → Tokenizer::encode_fast()
```

两条链路共用同一个 `tokenizers::Tokenizer`，但用法完全不同：

- **编码**不能直接 `tokenizer.encode(prompt)`，因为那会按 added vocabulary 把用户文本里写出的 `<｜User｜>` 也识别成控制 token。编码必须先由渲染阶段标记出「哪些字节是显式 special token」。
- **解码**必须保留 special token（`skip_special_tokens = false`），否则输出解析器无法区分「token 形式的 `</think>`」和「普通 token 拼出的 `</think>` 文本」。

## 2. 准备阶段

### 2.1 加载 tokenizer

Rust 直接用 `tokenizers::Tokenizer`：

```rust
fn load() -> Result<Tokenizer, Box<dyn std::error::Error>> {
    Ok(Tokenizer::from_file("static/tokenizers/v41/tokenizer.json")?)
}
```

Python 侧包了一层 `PyTokenizer`：

| 函数 | 作用 |
| --- | --- |
| `Tokenizer.from_file(path)` | 读 `tokenizer.json`，内部 `Tokenizer::from_file` |
| `Tokenizer.from_str(text)` | 从字符串加载，内部 `Tokenizer::from_bytes` |
| `Tokenizer.from_pretrained(id, revision, token)` | 从 Hugging Face Hub 下载并缓存 |
| `Tokenizer.encode(text)` | 普通分词，内部 `encode(text, false)`，不添加 BOS 等额外 token；**不是** prompt 编码 |

### 2.2 `PromptTokenizer::new(&tokenizer)`

`PromptTokenizer` 把一个 tokenizer 拆成两份能力：

来源：`deepseek-recipe-encoding/src/tokenizer.rs`

```text
impl PromptTokenizer {
    pub fn new(tokenizer: &Tokenizer) -> Self {
        let added_vocabulary = tokenizer
            .get_added_vocabulary()
            .get_vocab()
            .iter()
            .map(|(token, &id)| (token.clone(), id))
            .collect();
        let mut plain_tokenizer = tokenizer.clone();
        plain_tokenizer.with_added_vocabulary(AddedVocabulary::new());
        Self {
            plain_tokenizer,
            added_vocabulary,
        }
    }
```

| 步骤 | 调用 | 作用 |
| --- | --- | --- |
| ① | `get_added_vocabulary().get_vocab()` | 取出 added vocabulary 的 `拼写 → token ID` 映射，存成 `HashMap<String, u32>` |
| ② | `tokenizer.clone()` | 复制一份 tokenizer（这是唯一一次克隆） |
| ③ | `plain_tokenizer.with_added_vocabulary(AddedVocabulary::new())` | 把副本的 added vocabulary 清空，得到只做普通分词的 `plain_tokenizer` |
| ④ | 保存两者 | `special_token_id` 用 ①，plain text 分词用 ③ |

清空 added vocabulary 是这套编码的核心技巧：plain 区域里即使出现 `<｜User｜>` 这种拼写，也只会被切成普通字符 token，而不会被当成控制 token。

### 2.3 构造 encoding 并附加 tokenizer

`DeepseekV4Encoding` / `DeepseekV41Encoding` 本身只持有 `EncodingComponents`，两者共用同一套组件：

来源：`deepseek-recipe-encoding/src/v4/dsv41.rs`

```text
pub struct DeepseekV41Encoding {
    components: EncodingComponents,
}

impl DeepseekV41Encoding {
    pub fn new() -> Self {
        Self {
            components: EncodingComponents::new(),
        }
    }

    pub fn with_tokenizer(self, tokenizer: impl TokenizerEncoder + 'static) -> Self {
        Self {
            components: self.components.with_tokenizer(tokenizer),
        }
    }
```

`EncodingComponents` 的构造与附加：

来源：`deepseek-recipe-encoding/src/v4/mod.rs`

```text
impl EncodingComponents {
    fn new() -> Self {
        Self::with_mapping(None, default_special_tokens())
    }

    fn with_mapping(
        tokenizer: Option<Arc<dyn TokenizerEncoder>>,
        special_tokens: Arc<dyn SpecialTokens>,
    ) -> Self {
        let spellings = ASSISTANT_SPECIAL_TOKENS
            .iter()
            .map(|&token| special_tokens.token(token));
        let assistant_special_tokens =
            AhoCorasick::new(spellings).expect("the special token spellings build a matcher");
        Self {
            tokenizer,
            special_tokens,
            assistant_special_tokens: Arc::new(assistant_special_tokens),
        }
    }

    fn with_tokenizer(mut self, tokenizer: impl TokenizerEncoder + 'static) -> Self {
        self.tokenizer = Some(Arc::new(tokenizer));
        self
    }
```

| 函数 | 作用 |
| --- | --- |
| `DeepseekV4Encoding::new()` / `DeepseekV41Encoding::new()` | 建一个没有 tokenizer 的 encoding，special token 用默认拼写 |
| `.with_tokenizer(t)` | 把任意 `TokenizerEncoder` 装箱成 `Arc<dyn TokenizerEncoder>`；传入 `PromptTokenizer` 即使用标准实现 |
| `.with_special_tokens(map)` | 替换 special token 拼写表，并重建 Aho-Corasick 匹配器（V4 不写 system token，覆盖 `System` 只影响 V4.1） |
| `EncodingComponents::new()` | `tokenizer = None` + `default_special_tokens()` |
| `EncodingComponents::with_mapping()` | 同时设置 tokenizer 和 special token 表，构建 grounding token 的 Aho-Corasick 匹配器 |
| `EncodingComponents::with_tokenizer()` | 仅替换 tokenizer |
| `EncodingComponents::special()` | 返回 `Special<&str>`，供 `prompt!` 把该拼写写成显式 special token |

准备阶段的调用顺序：

```
Tokenizer::from_file
  └─ PromptTokenizer::new
       ├─ get_added_vocabulary().get_vocab()
       ├─ Tokenizer::clone
       └─ with_added_vocabulary(AddedVocabulary::new())
DeepseekV41Encoding::new
  └─ EncodingComponents::new
       ├─ default_special_tokens()
       └─ AhoCorasick::new(ASSISTANT_SPECIAL_TOKENS 的拼写)
.with_tokenizer(PromptTokenizer)
  └─ EncodingComponents::with_tokenizer
       └─ Arc::new(PromptTokenizer)
```

## 3. 编码链路

### 3.1 `PromptEncoding::encode`

来源：`deepseek-recipe-encoding/src/v4/dsv41.rs`

```text
impl PromptEncoding for DeepseekV41Encoding {
    fn encode(&self, conversation: &Conversation) -> Result<Vec<u32>, EncodingError> {
        self.components
            .encode(&self.render_conversation(conversation))
    }
```

`PromptEncoding` 只有两个方法：

| 方法 | 作用 |
| --- | --- |
| `render_conversation(&Conversation) -> RenderedPrompt` | 只渲染，不碰 tokenizer；返回 prompt 文本、显式 special token 的字节区间、按占位符顺序排列的图片来源 |
| `encode(&Conversation) -> Result<Vec<u32>, EncodingError>` | 先 `render_conversation`，再把结果交给 `EncodingComponents::encode` |

`RenderedPrompt` 的三个字段：

| 字段 | 作用 |
| --- | --- |
| `prompt: String` | 完整模型输入文本 |
| `special_ranges: Vec<Range<usize>>` | `prompt` 中显式 special token 的字节区间，升序、互不重叠、落在 char 边界上 |
| `image_sources: Vec<ImageSource>` | 与 prompt 中图片占位符一一对应，供多模态预处理使用 |

### 3.2 `render_conversation` 内部调用树

以 V4.1 为例（V4 复用同一套组件，差异集中在 system 消息的排布和 reasoning effort 文案）：

```
render_conversation
├─ normalize_messages
│    └─ sort_tool_results_by_call_order
├─ renders_tool_prompt
├─ render_tool_prompt
│    ├─ tool_definition_json / stringify_python_style
│    └─ tool_call_instructions
│         └─ EncodingComponents::special
├─ render_message（对每条消息）
│    ├─ reasoning_effort_template（首条 + 思考模式）
│    ├─ user_or_separator
│    ├─ render_tool_calls（assistant 的工具调用）
│    │    ├─ parse_tool_call_arguments
│    │    └─ EncodingComponents::special
│    └─ EncodingComponents::push_assistant_content
│         ├─ AhoCorasick::find_iter
│         ├─ Prompt::push_plain
│         └─ Prompt::push_special
└─ into_rendered_prompt
     ├─ collect_image_sources
     └─ Prompt::into_parts
```

| 函数 | 作用 |
| --- | --- |
| `normalize_messages` | 合并连续 user 消息、丢弃紧跟的重复 latest reminder、按工具调用顺序重排工具结果 |
| `sort_tool_results_by_call_order` | 在一段 user/tool 消息内，按前一条 assistant 的 `tool_calls` 顺序排列带 ID 的结果；匹配不到的结果排最前 |
| `renders_tool_prompt` | 判断是否渲染工具提示：`tool_choice != None` 且至少定义一个工具 |
| `render_tool_prompt` | 生成工具说明 + 工具 JSON Schema（延迟加载的工具被过滤掉） |
| `tool_call_instructions` | 生成 DSML 工具调用格式说明，把 `<｜DSML｜>`、`<think>`、`</think>` 写成显式 special token |
| `tool_definition_json` | 把 `ToolDefinition` 转成 `{name, description, parameters}` |
| `render_tool_calls` | 把历史 assistant 的 `tool_calls` 渲染成 DSML 块，参数值按字符串/JSON 两种形式写入 |
| `render_message` | 渲染单条消息：system/user/latest reminder/tool/assistant 各自的分支；决定 `</think>`、`<think>`、EOS 是否出现 |
| `push_assistant_content` | 扫描 assistant 内容与 reasoning 内容，把 grounding token（ref/box/point/polygon）写成 special token，其余为 plain text |
| `into_rendered_prompt` | 调用 `Prompt::into_parts` 拆出 `(String, Vec<Range>)`，并收集图片来源 |
| `collect_image_sources` | 按 prompt 顺序收集 system/user/tool 消息里的 `image_sources` |
| `is_prefix_continuation` | 末条消息是 `prefix: true` 的 assistant 时，不再追加下一轮 assistant 起始标记 |

`Prompt` 侧的关键函数：

| 函数 | 作用 |
| --- | --- |
| `Prompt::new()` | 空 prompt |
| `Prompt::plain(text)` | 纯文本 prompt，无 special 区间 |
| `Prompt::push_plain(text)` | 追加 plain text，不记录区间 |
| `Prompt::push_special(token)` | 追加 special 拼写并记录区间；空串直接忽略 |
| `Prompt::special_ranges()` | 读取只读区间列表 |
| `Prompt::into_parts()` | 消费 prompt，返回 `(text, ranges)`，即 `RenderedPrompt` 的 `prompt` 与 `special_ranges` |
| `Prompt::split_off(at)` | 在字节位置切分；跨切分点的 special token 在两侧都退化为 plain text |
| `Prompt::join(items, sep)` | 用 plain 分隔符拼接多个 prompt，保留各自的 special 区间 |
| `Special<T>` | 包装类型，经 `prompt!` 传入时表示「这是显式 special token」 |
| `prompt!` | 按 `PromptFragment` 分派：`str`/`String` → `push_plain`，`Special` → `push_special`，`Prompt` → 原样拼接 |

### 3.3 `EncodingComponents::encode` 与 `encode_ids`

来源：`deepseek-recipe-encoding/src/v4/mod.rs`

```text
    fn encode(&self, rendered: &RenderedPrompt) -> Result<Vec<u32>, EncodingError> {
        let tokenizer = self
            .tokenizer
            .as_ref()
            .ok_or(EncodingError::MissingTokenizer)?;
        tokenizer
            .encode_ids(&rendered.prompt, &rendered.special_ranges)
            .map_err(EncodingError::Encode)
    }
```

`PromptTokenizer::encode_ids` 是真正做切分与拼接的地方：

来源：`deepseek-recipe-encoding/src/tokenizer.rs`

```text
    fn encode_ids(&self, text: &str, special_ranges: &[Range<usize>]) -> Result<Vec<u32>, String> {
        // The plain region before each special range, then the one after the
        // last range; a region can be empty.
        let mut regions = Vec::with_capacity(special_ranges.len() + 1);
        let mut start = 0;
        for range in special_ranges {
            regions.push(&text[start..range.start]);
            start = range.end;
        }
        regions.push(&text[start..]);
        let encodings = self
            .plain_tokenizer
            .encode_batch_fast(regions, false)
            .map_err(|error| error.to_string())?;

        let mut ids = Vec::new();
        let mut encodings = encodings.iter();
        for range in special_ranges {
            if let Some(encoding) = encodings.next() {
                ids.extend_from_slice(encoding.get_ids());
            }
            ids.push(self.special_token_id(&text[range.clone()])?);
        }
        if let Some(encoding) = encodings.next() {
            ids.extend_from_slice(encoding.get_ids());
        }
        Ok(ids)
    }
```

| 步骤 | 调用 | 作用 |
| --- | --- | --- |
| ① | 切分 `regions` | 按 `special_ranges` 把 prompt 切成 `n+1` 个 plain 区域（允许空串） |
| ② | `plain_tokenizer.encode_batch_fast(regions, false)` | 一次性批量编码所有 plain 区域；第二个参数 `false` 表示不添加特殊 token。是否并行取决于 `TOKENIZERS_PARALLELISM` |
| ③ | `special_token_id(&text[range])` | 在 added vocabulary 中查该拼写的 ID；找不到返回 `Err`，最终成为 `EncodingError::Encode` |
| ④ | 交错拼接 | `plain[0] + special[0] + plain[1] + special[1] + …` |

`encode_ids` 的契约（trait 文档）：

- `special_ranges` 必须升序、不重叠、落在 `text` 内、起止都在 char 边界；不满足会 panic。
- 每个区间编码为「其拼写对应的 token ID」，区间之间的文本不使用 added vocabulary。
- 不得额外添加 BOS 等 token。

其它实现细节：

| 项 | 说明 |
| --- | --- |
| `special_token_id` | `HashMap::get` 查表；缺失时报 `special token "…" is not in the added vocabulary` |
| `impl TokenizerEncoder for Arc<T>` | 转发到内部实现，便于共享同一 tokenizer |
| `EncodingError::MissingTokenizer` | 未附加 tokenizer 时由 `EncodingComponents::encode` 返回 |
| `EncodingError::Encode(String)` | tokenizer 编码失败或 special 拼写缺失时返回 |

### 3.4 完整编码调用栈

```
DeepseekV41Encoding::encode
├─ DeepseekV41Encoding::render_conversation
│   ├─ normalize_messages
│   ├─ render_tool_prompt            （可选）
│   │    └─ tool_call_instructions
│   ├─ render_message × N
│   │    ├─ EncodingComponents::special
│   │    ├─ render_tool_calls        （可选）
│   │    └─ EncodingComponents::push_assistant_content
│   └─ into_rendered_prompt
│        ├─ collect_image_sources
│        └─ Prompt::into_parts
└─ EncodingComponents::encode
     └─ TokenizerEncoder::encode_ids（PromptTokenizer）
          ├─ Tokenizer::encode_batch_fast
          └─ PromptTokenizer::special_token_id
```

## 4. 解码链路

### 4.1 `StreamProcessor::with_tokenizer`

来源：`deepseek-recipe/src/stream/processor.rs`

```text
pub fn with_tokenizer(mut self, tokenizer: impl StreamTokenizer + 'static) -> Self {
    self.decoder = Some(StreamDecoder::new(Box::new(tokenizer)));
    self
}
```

`StreamTokenizer` 是解码侧抽象，`tokenizers::Tokenizer` 已实现：

| 方法 | 默认实现 | `Tokenizer` 的实现 | 作用 |
| --- | --- | --- | --- |
| `decode_ids(ids, skip_special_tokens)` | 必须实现 | `Tokenizer::decode` | 把 token IDs 解码为文本；流式处理传 `false` 以保留 special token |
| `id_to_token(id)` | `None` | `(**self).id_to_token(id)` | 返回 byte-level 词表字符串（如 `Ġhi`），供 log probability 还原 token 字节 |
| `count_tokens(text)` | `None` | `encode_fast(text, false).len()` | 统计文本的 token 数，用于 `reasoning_tokens` |
| `is_special_token(id)` | `false` | `get_added_tokens_decoder().contains_key(&id)` | 判断是否 added vocabulary 中的 token；决定是否单独解码成一段 |

`impl<T: StreamTokenizer + Sync> StreamTokenizer for Arc<T>` 提供了共享实现。

### 4.2 `StreamDecoder`

来源：`deepseek-recipe/src/stream/decoder.rs`

```text
pub(super) struct StreamDecoder {
    tokenizer: Box<dyn StreamTokenizer>,
    ids: Vec<u32>,
    logprobs: Option<Vec<InferenceTokenLogprob>>,
}
```

| 函数 | 作用 |
| --- | --- |
| `StreamDecoder::new(tokenizer)` | 建立空缓冲；`logprobs` 初始为 `Some(vec![])` |
| `decode_incrementally(token_ids, logprobs)` | 处理一个 `InferenceChunk::Tokens`：先校验 logprob 数量，再逐 ID 判断是否 special，最后 flush 残余 |
| `push_id(id, logprob)` | 追加一个 token ID；任一 ID 缺 logprob 时把整个 piece 的 logprob 置 `None` |
| `flush(force, is_special_token, pieces)` | 解码当前缓冲：`force = false` 时，空文本或以 U+FFFD 结尾则继续缓冲；`force = true` 时只保留空文本 |
| `tokenizer()` | 暴露内部 tokenizer，供 `count_tokens` 统计 reasoning token |

`DecodedText` 是解码产物：

| 字段 | 作用 |
| --- | --- |
| `content` | 解码出的文本 |
| `token_count` | 这段文本占用的 token ID 数，计入 completion token |
| `logprobs` | 该段每个 token 的 log probability，全部 ID 都有值时才存在 |
| `is_special_token` | 这段是否来自单个 special token（输出解析器据此只按 token 匹配标记） |

### 4.3 解码调用栈

```
StreamProcessor::into_protocol_stream
├─ StreamDecoder::decode_incrementally
│   ├─ logprobs.len() != token_ids.len()  → StreamError::LogprobCountMismatch
│   ├─ StreamTokenizer::is_special_token(id)
│   │    ├─ true : StreamDecoder::flush(force = true)  → 先吐出前面的 plain 文本
│   │    │          StreamDecoder::push_id(id)
│   │    │          StreamDecoder::flush(force = true, is_special_token = true)
│   │    └─ false: StreamDecoder::push_id(id)
│   └─ StreamDecoder::flush(force = false)             → 吐出残余 plain 文本
├─ StreamDecoder::flush
│   ├─ StreamTokenizer::decode_ids(&ids, false)        → Tokenizer::decode
│   ├─ 以 U+FFFD 结尾且未 force → 继续缓冲（多 token 字符未完整）
│   └─ create_logprobs
│        └─ StreamTokenizer::id_to_token
└─ finish
    └─ thinking_mode 时 StreamDecoder::tokenizer().count_tokens(reasoning_content)
         └─ Tokenizer::encode_fast  → completion_usage.reasoning_tokens
```

关键行为：

- **多 token 字符**：解码结果以 U+FFFD 结尾说明字符还没拼完整，token IDs 继续留在缓冲区，等下一个 chunk 补齐后只输出一次。
- **special token 单独成段**：每个 added-vocabulary token 先 flush 前面的 plain 文本，再单独解码，并标记 `is_special_token = true`。因此输出解析器只把 token 形式的 `</think>`、DSML 标签当标记，普通 token 拼出的同名字符串仍算内容。
- **completion token 计数**：`DecodedText::token_count` 累加；输入结束时仍留在缓冲区的 token 既不出文本也不计 usage。
- **logprob**：必须与 token ID 一一对应，否则以 `StreamError::LogprobCountMismatch` 结束流；`create_logprobs` 用 `id_to_token` 取词表字符串来还原字节。
- **错误路径**：未附加 tokenizer 收到 `Tokens` chunk → `StreamError::MissingTokenizer`；解码失败 → `StreamError::Decode`。

## 5. 函数职责速查表

### 5.1 `deepseek-recipe-encoding`

| 函数 / 类型 | 文件 | 作用 |
| --- | --- | --- |
| `TokenizerEncoder` | `src/tokenizer.rs` | 编码抽象：`encode_ids(text, special_ranges)` |
| `PromptTokenizer` | `src/tokenizer.rs` | 编码标准实现：plain 分词器 + added vocabulary 映射 |
| `PromptTokenizer::new` | `src/tokenizer.rs` | 克隆 tokenizer，清空副本的 added vocabulary，缓存拼写→ID |
| `PromptTokenizer::special_token_id` | `src/tokenizer.rs` | 查 special 拼写对应的 token ID |
| `PromptTokenizer::encode_ids` | `src/tokenizer.rs` | 切 plain 区域、批量编码、与 special ID 交错拼接 |
| `PromptEncoding` | `src/lib.rs` | 渲染 + 编码的公开 trait |
| `PromptEncoding::encode` | `src/lib.rs` | 渲染后调用附加 tokenizer 编码 |
| `PromptEncoding::render_conversation` | `src/lib.rs` | 只渲染，返回 `RenderedPrompt` |
| `RenderedPrompt` | `src/lib.rs` | prompt 文本、special 区间、图片来源 |
| `EncodingError` | `src/lib.rs` | `MissingTokenizer` / `Encode` |
| `EncodingComponents::new` | `src/v4/mod.rs` | 默认 special 表、无 tokenizer |
| `EncodingComponents::with_mapping` | `src/v4/mod.rs` | 设置 tokenizer 与 special 表，构建 Aho-Corasick |
| `EncodingComponents::with_tokenizer` | `src/v4/mod.rs` | 附加 `Arc<dyn TokenizerEncoder>` |
| `EncodingComponents::with_special_tokens` | `src/v4/mod.rs` | 替换 special 表并重建匹配器 |
| `EncodingComponents::special` | `src/v4/mod.rs` | 返回 `Special<&str>` 供 `prompt!` 使用 |
| `EncodingComponents::push_assistant_content` | `src/v4/mod.rs` | grounding token → special，其余 → plain |
| `EncodingComponents::encode` | `src/v4/mod.rs` | 检查 tokenizer 是否附加，调用 `encode_ids` |
| `into_rendered_prompt` | `src/v4/mod.rs` | 拼装 `RenderedPrompt` |
| `collect_image_sources` | `src/v4/mod.rs` | 按占位符顺序收集图片 |
| `normalize_messages` | `src/v4/dsv4.rs`、`dsv41.rs` | 合并 / 去重 / 重排消息 |
| `DeepseekV4Encoding` / `DeepseekV41Encoding` | `src/v4/dsv4.rs`、`dsv41.rs` | 两代 prompt 编码 |
| `*.render_tool_prompt` / `*.render_tool_calls` / `*.render_message` | `src/v4/*.rs` | 渲染工具提示、DSML 块、单条消息 |

### 5.2 `deepseek-recipe-core`

| 函数 / 类型 | 文件 | 作用 |
| --- | --- | --- |
| `Prompt` | `src/prompt.rs` | 文本 + special 区间 |
| `Prompt::plain` / `push_plain` | `src/prompt.rs` | 纯文本构造与追加 |
| `Prompt::special` / `push_special` | `src/prompt.rs` | 显式 special token 的构造与追加 |
| `Prompt::special_ranges` / `into_parts` | `src/prompt.rs` | 读取或拆出 special 区间 |
| `Prompt::split_off` / `join` | `src/prompt.rs` | 切分 / 拼接时保持 special 语义 |
| `Special<T>` / `PromptFragment` / `prompt!` | `src/prompt.rs` | 区分 plain 与 special 的格式化机制 |
| `SpecialToken` | `src/special_tokens.rs` | 18 种特殊 token 的枚举 |
| `SpecialToken::default_str` | `src/special_tokens.rs` | V4 / V4.1 的默认拼写 |
| `SpecialTokens` / `DefaultSpecialTokens` | `src/special_tokens.rs` | 拼写映射抽象与默认实现 |
| `SpecialTokensMap` | `src/special_tokens.rs` | 可逐项覆盖的映射表 |
| `default_special_tokens` | `src/special_tokens.rs` | 返回 `Arc<dyn SpecialTokens>` |

### 5.3 `deepseek-recipe`（流式解码）

| 函数 / 类型 | 文件 | 作用 |
| --- | --- | --- |
| `StreamTokenizer` | `src/stream/decoder.rs` | 解码抽象（4 个方法，见 4.1） |
| `impl StreamTokenizer for Tokenizer` | `src/stream/decoder.rs` | 转发到 `decode` / `id_to_token` / `encode_fast` / added vocabulary |
| `StreamDecoder::new` | `src/stream/decoder.rs` | 建立解码缓冲 |
| `StreamDecoder::decode_incrementally` | `src/stream/decoder.rs` | 逐 token 处理一个 `Tokens` chunk |
| `StreamDecoder::push_id` | `src/stream/decoder.rs` | 追加 ID 与 logprob |
| `StreamDecoder::flush` | `src/stream/decoder.rs` | 解码缓冲、处理不完整字符、生成 logprob |
| `DecodedText` | `src/stream/decoder.rs` | 解码结果（文本、token 数、logprob、是否 special） |
| `StreamProcessor::with_tokenizer` | `src/stream/processor.rs` | 给处理器附加解码器 |
| `StreamProcessor::into_protocol_stream` | `src/stream/processor.rs` | 消费 `InferenceChunk` 并产出协议 chunk |

### 5.4 Python bindings

| 函数 | 文件 | 作用 |
| --- | --- | --- |
| `Tokenizer.from_file` / `from_str` / `from_pretrained` | `src/tokenizer.rs` | 三种加载方式 |
| `Tokenizer.encode` | `src/tokenizer.rs` | 普通分词（不是 prompt 编码） |
| `*.with_tokenizer` | `src/encoding.rs` | 包装成 `PromptTokenizer` 后附加 |
| `*.encode` | `src/encoding.rs` | `py.detach` 中执行 Rust 编码，失败抛 `RuntimeError` |
| `*.render_conversation` | `src/encoding.rs` | 返回 `RenderedPrompt` 的 Python 视图 |
| `StreamProcessor.__new__` | `src/response.rs` | 第三个参数 `tokenizer` 可选，转成 `Arc<Tokenizer>` |
| `StreamProcessor.__new__` → `from_generator` | `src/response.rs` | 选择 generator 类型并调用 Rust 侧 `with_tokenizer` |

## 6. 行为约束与易错点

1. **special_ranges 必须来自渲染阶段**。自己拼 prompt 后直接调 `encode_ids` 时，要保证区间升序、不重叠、在 char 边界上，否则 panic。
2. **plain 文本里的 special 拼写不是控制 token**。用户消息中写 `<｜User｜>` 会被切成普通字符 token；这一点由 `PromptTokenizer` 清空 added vocabulary 保证，也有测试覆盖（`special_token_literals_in_plain_text_encode_as_plain_text`）。
3. **不能额外加 BOS**。`encode_ids` 使用 `encode_batch_fast(regions, false)`；只要 tokenizer 没配置 padding，就不会引入额外 token。BOS 由渲染阶段显式写入 `SpecialToken::Bos`。
4. **special 拼写必须在 added vocabulary 里**。否则 `special_token_id` 返回错误 → `EncodingError::Encode`。使用自定义 tokenizer 或自定义 `SpecialTokens` 时尤其要注意。
5. **V4 与 V4.1 的渲染差异**：V4 不写 system token，system 消息按顺序平铺；V4.1 写 system token，并把工具提示、response format 追加到首条 system 消息后。编码层完全共用。
6. **图片 token 需要单独调整**。`encode` 只处理文本；prompt token 总数要加上 `MultiModalData::image_token_adjustment`，再传给 `ConversationRequest::resolve_max_tokens`。`IMAGE_SPECIAL_TOKEN_ID` 对应内置 V4.1 tokenizer。
7. **解码必须保留 special token**。`decode_ids(..., false)` 是硬性要求，否则 `</think>` 与 DSML 标签无法被输出解析器识别。
8. **解码的 token 边界**：文本 chunk 没有 token 边界，标记只能按拼写匹配；token chunk 才有「只有 token 形式才算标记」的严格语义。
9. **logprob 与 token 数必须一致**，否则整条流以错误结束，不会产出 finish chunk。
10. **并行编码**：`encode_batch_fast` 是否并行受 `TOKENIZERS_PARALLELISM` 控制；在多线程服务中如需确定性或避免线程池开销，可显式设置该环境变量。

## 7. 一次完整的编码 + 解码序列

```rust
use deepseek_recipe::openai::ChatCompletionRequest;
use deepseek_recipe::request::{ConversionOptions, ProtocolRequest};
use deepseek_recipe::stream::StreamProcessor;
use deepseek_recipe_encoding::v4::dsv41::DeepseekV41Encoding;
use deepseek_recipe_encoding::{PromptEncoding, PromptTokenizer};
use serde_json::json;
use tokenizers::Tokenizer;

fn example() -> Result<(), Box<dyn std::error::Error>> {
    let request: ChatCompletionRequest = serde_json::from_value(json!({
        "model": "DeepSeek-V4.1-Flash",
        "messages": [{"role": "user", "content": "Hello"}],
    }))?;
    let converted = request.convert(ConversionOptions::default())?;

    // 1. 准备：加载 + 拆分 added vocabulary
    let tokenizer = Tokenizer::from_file("static/tokenizers/v41/tokenizer.json")?;
    let prompt_tokenizer = PromptTokenizer::new(&tokenizer);

    // 2. 编码：渲染 → 切 region → 批量分词 → 拼 special ID
    let encoding = DeepseekV41Encoding::new().with_tokenizer(prompt_tokenizer);
    let prompt_ids = encoding.encode(&converted.conversation)?;

    // 3. 解码：后端返回 token IDs，processor 增量解码
    let generator = ChatCompletionRequest::chunk_generator(
        &converted,
        "id-1".into(),
        "DeepSeek-V4.1-Flash".into(),
    );
    let processor = StreamProcessor::new(generator, converted.parsing_options)
        .with_tokenizer(tokenizer);
    Ok(())
}
```

Python 侧一一对应：`Tokenizer.from_file` → `PromptTokenizer`（由 `with_tokenizer` 内部完成）→ `encoding.encode` → `StreamProcessor(generator, options, tokenizer)`。

## 8. 可作为行为规范的测试

| 测试 | 位置 | 验证点 |
| --- | --- | --- |
| `assistant_special_tokens_in_assistant_content_are_special` | `deepseek-recipe-encoding/src/v4/mod.rs` | 只有 grounding token 在 assistant 内容里变 special |
| `special_ranges_cover_explicit_special_tokens_only` | `deepseek-recipe-encoding/src/v4/dsv41.rs` | `special_ranges` 只覆盖显式写入的 token |
| `special_token_literals_in_plain_text_encode_as_plain_text` | `deepseek-recipe-encoding/src/v4/dsv41.rs` | 用户文本中的 special 拼写按普通字符编码 |
| `a_character_split_across_token_chunks_is_emitted_once_complete` | `deepseek-recipe/src/stream/processor.rs` | 多 token 字符的缓冲与去重 |
| `a_log_probability_count_mismatch_fails_the_stream` | `deepseek-recipe/src/stream/processor.rs` | logprob 数量校验 |
| `top_log_probabilities_decode_their_token_ids` | `deepseek-recipe/src/stream/processor.rs` | `id_to_token` 还原 logprob 词表字符串 |

